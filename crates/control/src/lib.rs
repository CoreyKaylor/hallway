//! The control channel (`docs/control-protocol.md`), on craft-control: loopback only, a token
//! per launch in a file only the user can read, one JSON line per request and reply.
//!
//! The running app calls [`start`] and answers the [`ControlRequest`]s it receives on its own
//! thread, between frames. `hallway-cli send` and `mcp --connect` use [`Remote`].
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::ffi::OsString;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

pub use craft_control::ControlRequest;
use craft_control::auth::{App, PORT_TRIES, TokenFile, bind_with_fallback};
use craft_control::client::{Connection, Request};
use craft_control::server::{Hub, Protocol, Stop, Summary, new_token};
use serde_json::{Value, json};

/// The port the app tries first.
pub const DEFAULT_PORT: u16 = 7990;
/// Minimum length for a caller-supplied `HALLWAY_CONTROL_TOKEN` (at least 128 bits of hex entropy).
pub const MIN_TOKEN_LEN: usize = 32;
/// Longest request line accepted.
pub const MAX_LINE: usize = 16 << 20;
/// Methods only the running app answers (they need its screen).
pub const UI_METHODS: [(&str, &str); 2] = [
    ("ui.render", "{width?, height?}: the screen as text, as the person sees it now."),
    ("ui.screenshot", "{}: the desktop window as a PNG (base64), from its next frame. Desktop app only."),
];

fn data_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d).join("hallway"));
    }
    if let Some(d) = std::env::var_os("APPDATA").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d).join("hallway"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/hallway"))
}

fn env(name: &str) -> Option<OsString> {
    std::env::var_os(format!("HALLWAY_{name}"))
}

fn utc(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map_or_else(|| secs.to_string(), |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

/// The app as craft-control knows it: its name, data folder, environment prefix
/// (`HALLWAY_CONTROL_TOKEN`, `HALLWAY_CONTROL_DIR`) and first port.
pub fn app() -> App {
    App { name: "hallway", data_dir, env, utc, default_port: DEFAULT_PORT }
}

struct Proto;

impl Protocol for Proto {
    fn summary(&self, method: &str, params: &Value) -> Summary {
        let read_only = matches!(method, "ui.render" | "ui.screenshot") || hallway_automation::method(method).is_some_and(|m| m.read_only);
        let command = (method == "engine.execute")
            .then(|| params.get("command").and_then(Value::as_str).and_then(hallway_engine::command).map(|c| c.id))
            .flatten();
        Summary {
            what: command.map_or_else(|| format!("`{method}`"), |c| format!("`{method}` ({c})")),
            effect: if read_only { craft_control::Effect::ReadsOnly } else { craft_control::Effect::Changes },
            command,
            steps: None,
            long: false,
        }
    }
    fn document(&self) -> &'static str {
        "account"
    }
    fn change_event(&self) -> &'static str {
        "account.changed"
    }
    fn revision_method(&self) -> &'static str {
        "document.revision"
    }
    fn docs(&self) -> &'static str {
        "docs/control-protocol.md"
    }
    fn capabilities(&self) -> Value {
        let mut methods: Vec<&str> = hallway_automation::METHODS.iter().map(|m| m.name).collect();
        methods.extend(UI_METHODS.iter().map(|m| m.0));
        json!({"methods": methods})
    }
}

/// A listening control channel. Dropping it removes the token file; the listener lives until
/// the process ends.
pub struct Server {
    pub requests: Receiver<ControlRequest>,
    pub port: u16,
    /// Where the token is, when the app made one.
    pub token_path: Option<PathBuf>,
    _token_file: Option<TokenFile>,
    _stop: Stop,
}

fn validate_token(token: &str) -> std::io::Result<()> {
    if token.len() < MIN_TOKEN_LEN {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("control token must be at least {MIN_TOKEN_LEN} characters long")));
    }
    if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "control token must not contain whitespace or control characters"));
    }
    Ok(())
}

/// Listen on `port` (or the default port, or the next free one), with `token` if the person
/// chose one, else a new one written to the token file. `wake` is called when a request
/// arrives, so the app can look at it then instead of looking again and again.
///
/// # Errors
/// When nothing can listen, the token is too short/invalid, or the token cannot be made or written.
pub fn start(port: Option<u16>, token: Option<String>, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Server> {
    let app = app();
    let chosen = token.or_else(|| app.env_token());
    if let Some(t) = chosen.as_deref() {
        validate_token(t)?;
    }
    let listener = match (port, chosen.is_some()) {
        (Some(p), _) => TcpListener::bind(("127.0.0.1", p))?,
        // With an explicit static token, fail closed on DEFAULT_PORT instead of silently
        // shifting to another port while clients still target DEFAULT_PORT with that token.
        (None, true) => TcpListener::bind(("127.0.0.1", DEFAULT_PORT))?,
        (None, false) => bind_with_fallback(DEFAULT_PORT, PORT_TRIES)?,
    };
    let port = listener.local_addr()?.port();
    let (token, token_file) = match chosen {
        Some(t) => (t, None),
        None => {
            let t = new_token().ok_or_else(|| std::io::Error::other("no random numbers for the control token"))?;
            let path = app.token_path(port).ok_or_else(|| std::io::Error::other("no data folder for the control token"))?;
            app.write_token_file(&path, &t)?;
            (t.clone(), Some(TokenFile(path, t)))
        }
    };
    let token_path = token_file.as_ref().map(|f| f.0.clone());
    let hub = Arc::new(Hub::new(Proto, wake, MAX_LINE));
    let (tx, rx) = channel();
    let stop = hub.listen_stoppable(listener, token, tx, false)?;
    Ok(Server { requests: rx, port, token_path, _token_file: token_file, _stop: stop })
}

/// The reply line for a request's outcome.
pub fn reply(outcome: Result<Value, String>) -> Value {
    match outcome {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}

/// A running app, reached through its control channel.
pub struct Remote {
    conn: Connection,
}

impl Remote {
    /// The app listening on `port` of this machine. The token comes from
    /// `HALLWAY_CONTROL_TOKEN` or the app's token file for that port.
    pub fn new(port: u16) -> Self {
        Self { conn: Connection::new(app(), &format!("127.0.0.1:{port}"), None).with_document("account") }
    }

    /// Call one method.
    ///
    /// # Errors
    /// The app's error, or why it could not be reached (with how to start it).
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.conn.call(Request::new(method, params)).map_err(|e| e.message().to_string())
    }

    pub fn addr(&self) -> &str {
        self.conn.addr()
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_TOKEN_LEN, validate_token};

    #[test]
    fn control_token_validation_enforces_minimum_length_and_no_whitespace() {
        for bad in
            ["", "short", &"a".repeat(MIN_TOKEN_LEN - 1), &format!("{} ", "a".repeat(MIN_TOKEN_LEN)), &format!("{}\n", "a".repeat(MIN_TOKEN_LEN))]
        {
            assert!(validate_token(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(validate_token(&"a".repeat(MIN_TOKEN_LEN)).is_ok());
    }
}
