//! The sign-in flows: synchronous for the CLI, and cancellable background handles for the
//! desktop and terminal apps so the UI stays responsive while waiting on Microsoft.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use chrono::Utc;
use hallway_auth::{
    AuthError, Config, DeviceCode, Pkce, Tokens, authorize_url_with_prompt, code_request, device_code_request, device_token_request,
    parse_device_code, parse_redirect, parse_tokens, state_from_random,
};

use hallway_http::parse_form;

use crate::{fetch, random32};

/// How long the browser flow waits for the person.
const BROWSER_WAIT: chrono::Duration = chrono::Duration::minutes(5);

/// Open an `https://` URL in the operating system's default browser without invoking a shell.
pub fn open_browser(url: &str) {
    let _ = open_url(url);
}

/// Open an `https://` or `msteams://` URL using the OS launcher without invoking a shell.
/// If an `msteams://` launch fails to spawn or exits non-zero (no registered handler),
/// automatically falls back to opening the `https://` equivalent in the browser.
///
/// # Errors
/// When the OS launcher command itself cannot be spawned.
pub fn open_url(url: &str) -> Result<(), String> {
    let spawn = |target: &str| -> Result<std::process::Child, String> {
        let mut cmd = if cfg!(target_os = "macos") {
            std::process::Command::new("open")
        } else if cfg!(windows) {
            let mut c = std::process::Command::new("rundll32");
            c.arg("url.dll,FileProtocolHandler");
            c
        } else {
            std::process::Command::new("xdg-open")
        };
        cmd.arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())
    };
    let fallback = url.strip_prefix("msteams://").map(|rest| format!("https://{rest}"));
    match spawn(url) {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let ok = child.wait().is_ok_and(|s| s.success());
                if !ok
                    && let Some(https) = fallback
                    && let Ok(mut fb) = spawn(&https)
                {
                    let _ = fb.wait();
                }
            });
            Ok(())
        }
        Err(err) => {
            if let Some(https) = fallback {
                let mut child = spawn(&https).map_err(|e| format!("{err}; browser fallback failed: {e}"))?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

/// Progress updates emitted by a background [`SignInHandle`].
#[derive(Clone, Debug)]
pub enum SignInUpdate {
    /// Browser flow started; this URL was handed to the OS browser (and can be copied manually).
    BrowserUrl(String),
    /// Device code flow started; show this code and verification URL to the person.
    DeviceCode(DeviceCode),
    /// Sign-in completed and produced fresh tokens.
    Succeeded(Tokens),
    /// Sign-in failed with a user-facing explanation.
    Failed(String),
    /// Sign-in was cancelled by the user before completing.
    Cancelled,
}

/// A cancellable background sign-in task for the desktop and terminal apps.
pub struct SignInHandle {
    cancel: Arc<AtomicBool>,
    updates: Receiver<SignInUpdate>,
}

impl SignInHandle {
    /// Start browser PKCE sign-in on a background thread and open the system browser.
    pub fn start_browser(config: Config, select_account: bool) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let outcome = run_browser(&config, select_account, Some(&flag), |url| {
                open_browser(url);
                let _ = tx.send(SignInUpdate::BrowserUrl(url.to_string()));
            });
            let msg = match outcome {
                Ok(tokens) => SignInUpdate::Succeeded(tokens),
                Err(_) if flag.load(Ordering::Relaxed) => SignInUpdate::Cancelled,
                Err(e) => SignInUpdate::Failed(e),
            };
            let _ = tx.send(msg);
        });
        Self { cancel, updates: rx }
    }

    /// Start RFC 8628 device-code sign-in on a background thread.
    pub fn start_device_code(config: Config) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let outcome = run_device_code(&config, Some(&flag), |code| {
                let _ = tx.send(SignInUpdate::DeviceCode(code.clone()));
            });
            let msg = match outcome {
                Ok(tokens) => SignInUpdate::Succeeded(tokens),
                Err(_) if flag.load(Ordering::Relaxed) => SignInUpdate::Cancelled,
                Err(e) => SignInUpdate::Failed(e),
            };
            let _ = tx.send(msg);
        });
        Self { cancel, updates: rx }
    }

    /// Ask the background sign-in thread to stop waiting.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Drain any updates that arrived since the last tick.
    pub fn poll(&self) -> Vec<SignInUpdate> {
        self.updates.try_iter().collect()
    }
}

impl Drop for SignInHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// What a sign-in flow tells the person along the way.
pub trait SignIn {
    /// Show the device code and where to enter it.
    fn show_code(&mut self, code: &DeviceCode);
    /// Open (or show) the sign-in page.
    fn open(&mut self, url: &str);
}

/// Sign in with a code entered on another device or browser (RFC 8628).
///
/// # Errors
/// Why it did not work: declined, expired, or the network.
pub fn sign_in_device_code(config: &Config, ui: &mut dyn SignIn) -> Result<Tokens, String> {
    run_device_code(config, None, |code| ui.show_code(code))
}

fn run_device_code(config: &Config, cancel: Option<&AtomicBool>, mut on_code: impl FnMut(&DeviceCode)) -> Result<Tokens, String> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let answer = fetch(&device_code_request(config))?;
    let code = parse_device_code(&answer).map_err(|e| e.to_string())?;
    on_code(&code);
    let deadline = Utc::now() + chrono::Duration::seconds(i64::try_from(code.expires_in).unwrap_or(900));
    let mut interval = Duration::from_secs(code.interval.max(1));
    while Utc::now() < deadline {
        // Sleep in small slices so cancellation responds promptly.
        let mut waited = Duration::ZERO;
        while waited < interval {
            if cancelled() {
                return Err("sign-in cancelled".into());
            }
            let step = Duration::from_millis(150).min(interval - waited);
            std::thread::sleep(step);
            waited += step;
        }
        if cancelled() {
            return Err("sign-in cancelled".into());
        }
        let answer = fetch(&device_token_request(config, &code.device_code))?;
        match parse_tokens(&answer, Utc::now(), None) {
            Ok(t) => return Ok(t),
            Err(AuthError::Pending) => {}
            Err(AuthError::SlowDown) => interval += Duration::from_secs(5),
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(AuthError::Expired.to_string())
}

/// Sign in in the browser, with the answer coming back to a loopback address on this machine
/// (authorization code with PKCE). The app registration needs the redirect URI
/// `http://localhost` (any port matches it).
///
/// # Errors
/// Why it did not work.
pub fn sign_in_browser(config: &Config, ui: &mut dyn SignIn) -> Result<Tokens, String> {
    run_browser(config, false, None, |url| ui.open(url))
}

fn run_browser(config: &Config, select_account: bool, cancel: Option<&AtomicBool>, mut on_url: impl FnMut(&str)) -> Result<Tokens, String> {
    let v4 = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("can't listen for the sign-in answer: {e}"))?;
    let port = v4.local_addr().map_err(|e| e.to_string())?.port();
    // Also listen on IPv6 loopback on the same port when available, so browsers resolving
    // `localhost` to `::1` first connect immediately without waiting on Happy Eyeballs fallback.
    let v6 = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port)).ok();
    let listeners: Vec<TcpListener> = std::iter::once(v4).chain(v6).collect();
    let redirect = format!("http://localhost:{port}");
    let pkce = Pkce::from_random(&random32()?);
    let mut s = [0u8; 16];
    s.copy_from_slice(&random32()?[..16]);
    let state = state_from_random(&s);
    let prompt = select_account.then_some("select_account");
    on_url(&authorize_url_with_prompt(config, &redirect, &state, &pkce, prompt));
    let (stream, query) = wait_for_redirect(&listeners, &state, cancel)?;
    // The browser hears how it ended only once it has: a refusal or a failed exchange is not
    // "signed in".
    let outcome = parse_redirect(&query, &state)
        .map_err(|e| e.to_string())
        .and_then(|code| fetch(&code_request(config, &code, &redirect, &pkce)))
        .and_then(|answer| parse_tokens(&answer, Utc::now(), None).map_err(|e| e.to_string()));
    let _ = match &outcome {
        Ok(_) => respond(&stream, "200 OK", "Signed in to Hallway", "You can close this tab and return to Hallway."),
        Err(e) => respond(&stream, "400 Bad Request", "Sign-in failed", &format!("{} You can close this tab.", html_escape(e))),
    };
    outcome
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Read the HTTP request line and drain the remaining request headers (capped at 16 KiB and a
/// strict total wall-clock budget) so a trickle/slowloris local connection cannot stall sign-in
/// while legitimate browsers still get a clean response without TCP RST (RFC 1122 §4.2.2.13).
fn read_request_target(stream: &std::net::TcpStream) -> String {
    let conn_deadline = Utc::now() + chrono::Duration::seconds(5);
    let remaining = || -> Option<Duration> {
        let ms = (conn_deadline - Utc::now()).num_milliseconds();
        u64::try_from(ms).ok().filter(|&m| m > 0).map(Duration::from_millis)
    };
    let Ok(cloned) = stream.try_clone() else { return String::new() };
    let mut reader = BufReader::new(cloned);
    let Some(t) = remaining() else { return String::new() };
    if reader.get_ref().set_read_timeout(Some(t)).is_err() {
        return String::new();
    }
    let mut first = String::new();
    if reader.by_ref().take(8192).read_line(&mut first).is_err() || first.is_empty() {
        return String::new();
    }
    let mut drained = first.len();
    let mut header = String::new();
    while drained < 16_384 {
        let Some(t) = remaining() else { break };
        if reader.get_ref().set_read_timeout(Some(t)).is_err() {
            break;
        }
        header.clear();
        match reader.by_ref().take(4096).read_line(&mut header) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                drained += n;
                if header == "\r\n" || header == "\n" {
                    break;
                }
            }
        }
    }
    first.split_whitespace().nth(1).unwrap_or_default().to_string()
}

/// The first request to the loopback address that is the sign-in answer (it carries this
/// request's `state`), with its query string. Anything else — including unauthenticated `?error=`
/// probes without matching `state` — is turned away and the wait goes on.
fn wait_for_redirect(listeners: &[TcpListener], state: &str, cancel: Option<&AtomicBool>) -> Result<(std::net::TcpStream, String), String> {
    for l in listeners {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    let deadline = Utc::now() + BROWSER_WAIT;
    while Utc::now() < deadline {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("sign-in cancelled".into());
        }
        let mut accepted = None;
        for l in listeners {
            match l.accept() {
                Ok((s, _)) => {
                    accepted = Some(s);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let Some(stream) = accepted else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        stream.set_nonblocking(false).map_err(|e| e.to_string())?;
        let target = read_request_target(&stream);
        let Some((_, query)) = target.split_once('?') else {
            let _ = respond(&stream, "404 Not Found", "Hallway", "Nothing here.");
            continue;
        };
        let pairs = parse_form(query);
        let ours = pairs.iter().any(|(k, v)| k == "state" && v == state);
        if !ours {
            let _ = respond(&stream, "400 Bad Request", "Hallway", "Not a sign-in answer for Hallway.");
            continue;
        }
        return Ok((stream, query.to_string()));
    }
    Err("the sign-in page did not answer in time; try again or use device code".into())
}

fn respond(mut stream: &std::net::TcpStream, status: &str, title: &str, text: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><link rel=icon href=\"data:,\"><title>{title}</title>\
         <style>body{{font:16px/1.5 -apple-system,BlinkMacSystemFont,sans-serif;display:grid;place-items:center;\
         min-height:100vh;margin:0;background:#121618;color:#e6ecef}}\
         main{{max-width:440px;padding:28px 32px;border-radius:12px;background:#1a2124;border:1px solid #2c383d}}\
         h1{{font-size:18px;margin:0 0 8px}}p{{margin:0;color:#a8b6bd}}</style>\
         <main><h1>{title}</h1><p>{text}</p></main>"
    );
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    // Half-close write side and wait briefly for the browser to finish reading before closing
    // the socket so it renders the confirmation page cleanly rather than seeing a reset.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let mut drain = [0u8; 256];
    while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    use super::{respond, wait_for_redirect};

    #[test]
    fn loopback_redirect_drains_headers_and_returns_clean_html_without_tcp_reset() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, query) = wait_for_redirect(&[listener], "st123", None).unwrap();
            assert_eq!(query, "code=abc&state=st123");
            respond(&stream, "200 OK", "Signed in to Hallway", "You can close this tab.").unwrap();
        });

        // A stray local request with ?error= and no matching state must be turned away.
        let mut stray = TcpStream::connect(addr).unwrap();
        stray.write_all(b"GET /?error=access_denied HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut stray_resp = String::new();
        stray.read_to_string(&mut stray_resp).unwrap();
        assert!(stray_resp.starts_with("HTTP/1.1 400 Bad Request"), "unexpected stray reply: {stray_resp:?}");

        let mut client = TcpStream::connect(addr).unwrap();
        let req = concat!(
            "GET /?code=abc&state=st123 HTTP/1.1\r\n",
            "Host: localhost\r\n",
            "User-Agent: Mozilla/5.0\r\n",
            "Accept: text/html,application/xhtml+xml\r\n",
            "Cookie: session=long_cookie_value_to_fill_kernel_recv_buffer\r\n",
            "\r\n",
        );
        client.write_all(req.as_bytes()).unwrap();
        client.flush().unwrap();

        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("Signed in to Hallway"), "{response}");
        server.join().unwrap();
    }
}
