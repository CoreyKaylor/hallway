//! External web link previews on desktop and terminal: OpenGraph / `<title>` metadata and
//! `og:image` thumbnails fetched outside Microsoft's hosts, with zero Microsoft tokens and strict
//! SSRF protections.
//!
//! `GraphProvider` and `MicrosoftOnly` stay untouched; [`WebPreviewProvider`] intercepts only
//! non-Microsoft `LoadPreview` requests and `web-preview:` `LoadImage` requests.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_html::{Lexer, Options, Token, unescape};
use hallway_model::{ImageId, ImageRef, LinkPreview};
use hallway_provider::{Provider, ProviderEvent, ProviderInfo, ProviderRequest};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// Prefix for external `og:image` ids so `GraphProvider` can never be asked for them.
pub const WEB_IMAGE_PREFIX: &str = "web-preview:";

/// Dedicated worker count for external web previews (kept off Graph's worker pool).
const WORKERS: usize = 2;
/// Maximum HTML bytes read for `<head>` metadata.
const MAX_HTML_BYTES: u64 = 192 << 10;
/// Maximum external preview image bytes read.
const MAX_IMAGE_BYTES: u64 = 6 << 20;
/// Maximum URL length accepted.
const MAX_URL_LEN: usize = 1500;
/// Maximum validated HTTPS redirect hops.
const MAX_REDIRECTS: u8 = 2;
/// Network timeout per external request.
const TIMEOUT: Duration = Duration::from_secs(6);

enum Task {
    Preview(String),
    Image { id: ImageId, url: String },
}

/// Wraps any [`Provider`] (typically [`hallway_graph::GraphProvider`]) to resolve
/// non-Microsoft `https://` links into OpenGraph previews without sending Microsoft tokens outside
/// Microsoft hosts.
pub struct WebPreviewProvider<P> {
    inner: P,
    jobs: Sender<Task>,
    answers: Receiver<ProviderEvent>,
    inflight: Arc<AtomicUsize>,
}

impl<P: Provider> WebPreviewProvider<P> {
    pub fn new(inner: P) -> Self {
        let (jobs, job_rx) = channel::<Task>();
        let (answer_tx, answers) = channel::<ProviderEvent>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let inflight = Arc::new(AtomicUsize::new(0));
        let agent = external_agent();
        for _ in 0..WORKERS {
            let rx = Arc::clone(&job_rx);
            let tx = answer_tx.clone();
            let agent = agent.clone();
            let inflight = Arc::clone(&inflight);
            std::thread::spawn(move || {
                loop {
                    let task = match rx.lock() {
                        Ok(r) => r.recv(),
                        Err(_) => return,
                    };
                    let Ok(task) = task else { return };
                    let event = run_task(&agent, task);
                    inflight.fetch_sub(1, Ordering::AcqRel);
                    if tx.send(event).is_err() {
                        return;
                    }
                }
            });
        }
        Self { inner, jobs, answers, inflight }
    }

    fn enqueue(&self, task: Task) {
        self.inflight.fetch_add(1, Ordering::AcqRel);
        if self.jobs.send(task).is_err() {
            self.inflight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl<P: Provider> Provider for WebPreviewProvider<P> {
    fn info(&self) -> ProviderInfo {
        self.inner.info()
    }

    fn handle(&mut self, request: &ProviderRequest) -> Vec<ProviderEvent> {
        match request {
            ProviderRequest::LoadPreview { url } if !is_microsoft_url(url) => {
                self.enqueue(Task::Preview(url.clone()));
                Vec::new()
            }
            ProviderRequest::LoadImage { id } if id.as_str().starts_with(WEB_IMAGE_PREFIX) => {
                if let Some(url) = id.as_str().strip_prefix(WEB_IMAGE_PREFIX) {
                    self.enqueue(Task::Image { id: id.clone(), url: url.to_string() });
                } else {
                    return vec![ProviderEvent::ImageFailed { id: id.clone(), error: "invalid preview image".into() }];
                }
                Vec::new()
            }
            _ => self.inner.handle(request),
        }
    }

    fn poll(&mut self) -> Vec<ProviderEvent> {
        let mut events = self.inner.poll();
        events.extend(self.answers.try_iter());
        events
    }

    fn working(&self) -> bool {
        self.inner.working() || self.inflight.load(Ordering::Acquire) > 0
    }

    fn shutdown(&mut self) {
        self.inner.shutdown();
    }

    fn live_status(&self) -> Option<String> {
        self.inner.live_status()
    }
}

/// Whether `url` belongs to Microsoft SharePoint/OneDrive/Teams and should stay on `GraphProvider`.
fn is_microsoft_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    if hallway_graph::file_host(&host) || host == "1drv.ms" || host == "onedrive.live.com" {
        return true;
    }
    (host == "teams.microsoft.com" || host == "teams.cloud.microsoft") && rest[host.len()..].starts_with("/l/message/")
}

/// Custom `ureq` DNS resolver that enforces public-IP-only checks on the exact socket addresses
/// handed to the TCP connector, eliminating DNS rebinding TOCTOU between validation and connect.
#[derive(Debug, Default)]
struct PublicOnlyResolver {
    inner: DefaultResolver,
}

impl Resolver for PublicOnlyResolver {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let normalized = host.trim_end_matches('.').to_ascii_lowercase();
        if !is_allowed_preview_host(&normalized) {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refused local or non-public host {host}"),
            )));
        }
        let resolved = self.inner.resolve(uri, config, timeout)?;
        if resolved.is_empty() || !resolved.iter().all(|addr| is_public_ip(addr.ip())) {
            return Err(ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("refused non-public address for {host}"))));
        }
        Ok(resolved)
    }
}

fn external_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .https_only(true)
        .max_redirects(0)
        .proxy(None)
        .user_agent(concat!("hallway/", env!("CARGO_PKG_VERSION"), " (link preview)"))
        .build();
    ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnlyResolver::default())
}

fn run_task(agent: &ureq::Agent, task: Task) -> ProviderEvent {
    match task {
        Task::Preview(url) => match fetch_preview(agent, &url) {
            Some(preview) => ProviderEvent::LinkPreview { preview },
            None => ProviderEvent::LinkPreviewFailed { url },
        },
        Task::Image { id, url } => match fetch_image(agent, &url) {
            Ok((media_type, bytes)) => ProviderEvent::Image { id, media_type, bytes },
            Err(error) => ProviderEvent::ImageFailed { id, error },
        },
    }
}

fn fetch_preview(agent: &ureq::Agent, url: &str) -> Option<LinkPreview> {
    let (final_url, content_type, bytes) = fetch_public(agent, url, "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1", MAX_HTML_BYTES).ok()?;
    let ct = content_type.as_deref().unwrap_or_default().to_ascii_lowercase();
    if !ct.contains("text/html") && !ct.contains("application/xhtml") {
        return None;
    }
    let html = String::from_utf8_lossy(&bytes);
    parse_html(url, &final_url, &html)
}

fn fetch_image(agent: &ureq::Agent, url: &str) -> Result<(Option<String>, Vec<u8>), String> {
    let (_, content_type, bytes) = fetch_public(agent, url, "image/*,*/*;q=0.1", MAX_IMAGE_BYTES)?;
    check_image_content_type(content_type.as_deref())?;
    Ok((content_type, bytes))
}

fn check_image_content_type(content_type: Option<&str>) -> Result<(), String> {
    let Some(ct) = content_type else {
        return Err("preview thumbnail was missing a Content-Type".into());
    };
    let mime = ct.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if !mime.starts_with("image/") || mime.starts_with("image/svg") {
        return Err("preview thumbnail was not an image".into());
    }
    Ok(())
}

/// Fetch `url` with SSRF checks on every redirect hop, HTTPS only, no credentials, bounded bytes.
fn fetch_public(agent: &ureq::Agent, url: &str, accept: &str, limit: u64) -> Result<(String, Option<String>, Vec<u8>), String> {
    let mut current = url.to_string();
    for hop in 0..=MAX_REDIRECTS {
        // Syntax and local-host check before sending; `PublicOnlyResolver` performs the single
        // authoritative DNS resolution and pins the validated public IPs for the TCP connection.
        check_public_url_syntax(&current)?;
        let mut resp = agent.get(&current).header("Accept", accept).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err("too many redirects".into());
            }
            let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("redirect missing location")?;
            current = resolve_url(&current, location).ok_or("invalid redirect location")?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_string);
        let bytes = read_capped(resp.body_mut().as_reader(), limit)?;
        return Ok((current, content_type, bytes));
    }
    Err("too many redirects".into())
}

/// Read up to `limit` bytes cleanly without failing when a large HTML page exceeds `limit` (we
/// only need `<head>` metadata).
fn read_capped(mut reader: impl std::io::Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    std::io::Read::take(&mut reader, limit).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Validate `url` is `https://`, syntactically safe, not a local/internal name, and (when an IP
/// literal) globally routable — without performing DNS resolution.
fn check_public_url_syntax(url: &str) -> Result<(String, u16), String> {
    let (host, port) = parse_https_authority(url)?;
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return is_public_ip(ip).then_some((host, port)).ok_or_else(|| format!("refused non-public IP {ip}"));
    }
    if is_local_hostname(&host) {
        return Err(format!("refused local host {host}"));
    }
    Ok((host, port))
}

/// Validate `url` is `https://`, syntactically safe, not a local/internal name, and resolves only
/// to public IP addresses (blocking loopback, RFC1918, link-local/metadata, CGNAT, and ULA).
pub fn check_public_url(url: &str) -> Result<(), String> {
    let (host, port) = check_public_url_syntax(url)?;
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let addrs: Vec<_> = (host.as_str(), port).to_socket_addrs().map_err(|e| format!("dns failed: {e}"))?.collect();
    if addrs.is_empty() {
        return Err("host did not resolve".into());
    }
    if addrs.iter().all(|a| is_public_ip(a.ip())) { Ok(()) } else { Err(format!("refused non-public address for {host}")) }
}

fn is_allowed_preview_host(host: &str) -> bool {
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return is_public_ip(ip);
    }
    !is_local_hostname(host)
}

fn parse_https_authority(url: &str) -> Result<(String, u16), String> {
    if url.len() > MAX_URL_LEN || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid URL".into());
    }
    let rest = url.strip_prefix("https://").ok_or("only https:// URLs are previewed")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid URL authority".into());
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let (ip, tail) = after_open.split_once(']').ok_or("invalid IPv6 host")?;
        let parsed: Ipv6Addr = ip.parse().map_err(|_| "invalid IPv6 host")?;
        let port = match tail {
            "" => 443,
            t => t.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).ok_or("invalid port")?,
        };
        return Ok((format!("[{parsed}]"), port));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "invalid port")?),
        None => (authority, 443),
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err("invalid host".into());
    }
    Ok((host, port))
}

fn is_numeric_ip_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex) = label.strip_prefix("0x").or_else(|| label.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    label.bytes().all(|b| b.is_ascii_digit())
}

fn is_local_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".localdomain")
        || !host.contains('.')
        || host.split('.').all(is_numeric_ip_label)
}

/// Whether `ip` is globally routable (blocking loopback, RFC1918, link-local/cloud metadata,
/// CGNAT, multicast, broadcast, unspecified, NAT64/6to4/Teredo, and IPv6 ULA/mapped private addresses).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let private_172 = a == 172 && (16..=31).contains(&b);
    let cgnat = a == 100 && (64..=127).contains(&b);
    let ietf = a == 192 && b == 0 && c == 0;
    let relay_6to4 = a == 192 && b == 88 && c == 99;
    let bench = a == 198 && (b == 18 || b == 19);
    let doc = (a == 192 && b == 0 && c == 2) || (a == 198 && b == 51 && c == 100) || (a == 203 && b == 0 && c == 113);
    !(a == 0
        || a == 10
        || a == 127
        || (a == 169 && b == 254)
        || private_172
        || ietf
        || relay_6to4
        || (a == 192 && b == 168)
        || cgnat
        || bench
        || doc
        || a >= 224)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    // Handle dual-stack IPv4-mapped addresses (`::ffff:a.b.c.d`) via IPv4 rules.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let segs = ip.segments();
    // Only allow Global Unicast `2000::/3`, automatically blocking loopback (`::1`), unspecified
    // (`::`), deprecated IPv4-compatible (`::a.b.c.d`), SIIT (`::ffff:0:0/96`), NAT64
    // (`64:ff9b::/96`, `64:ff9b:1::/48`), discard (`100::/64`), ULA (`fc00::/7`), link-local
    // (`fe80::/10`), site-local (`fec0::/10`), and multicast (`ff00::/8`).
    if (segs[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Block IETF protocol assignments / Teredo / Benchmarking / ORCHID (`2001::/23`),
    // documentation (`2001:db8::/32`, `3fff::/20`), and deprecated 6to4 (`2002::/16`).
    let ietf_2001 = segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0x0000;
    let doc_2001 = segs[0] == 0x2001 && segs[1] == 0x0db8;
    let doc_3fff = segs[0] == 0x3fff && (segs[1] & 0xf000) == 0x0000;
    let six_to_four = segs[0] == 0x2002;
    !(ietf_2001 || doc_2001 || doc_3fff || six_to_four)
}

/// Resolve `target` (absolute `https://`, protocol-relative `//`, or root-relative `/`) against
/// `base`. Non-https targets are rejected.
pub fn resolve_url(base: &str, target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty() || t.len() > MAX_URL_LEN || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if t.starts_with("https://") {
        return Some(t.to_string());
    }
    if t.starts_with("//") {
        return Some(format!("https:{t}"));
    }
    if t.starts_with('/') {
        let rest = base.strip_prefix("https://")?;
        let origin = rest.split(['/', '?', '#']).next()?;
        return Some(format!("https://{origin}{t}"));
    }
    None
}

/// Extract OpenGraph / Twitter Card / `<title>` metadata from `html` for `original_url` (fetched
/// from `final_url`). Pure and bounded; returns `None` if no usable title was found.
pub fn parse_html(original_url: &str, final_url: &str, html: &str) -> Option<LinkPreview> {
    let mut og_title = None;
    let mut tw_title = None;
    let mut title_tag = String::new();
    let mut in_title = false;
    let mut og_desc = None;
    let mut tw_desc = None;
    let mut meta_desc = None;
    let mut og_site = None;
    let mut og_image = None;
    let mut tw_image = None;

    let opts = Options { drop: &["script", "style", "svg", "noscript"], ..Options::default() };
    for token in Lexer::with(html, opts) {
        match token {
            Token::Start(tag) => match tag.name.as_str() {
                "title" if title_tag.is_empty() => in_title = true,
                "meta" => {
                    let key = tag.attr("property").or_else(|| tag.attr("name")).map(|k| k.trim().to_ascii_lowercase()).unwrap_or_default();
                    // `craft_html::Tag::attr` already unescapes HTML character references; do not
                    // unescape a second time (e.g. `&amp;#27;` must stay `&#27;`, not ESC).
                    let val = tag.attr("content").map(|v| clean_text(&v)).filter(|v| !v.is_empty());
                    let Some(val) = val else { continue };
                    match key.as_str() {
                        "og:title" if og_title.is_none() => og_title = Some(val),
                        "twitter:title" if tw_title.is_none() => tw_title = Some(val),
                        "og:description" if og_desc.is_none() => og_desc = Some(val),
                        "twitter:description" if tw_desc.is_none() => tw_desc = Some(val),
                        "description" if meta_desc.is_none() => meta_desc = Some(val),
                        "og:site_name" if og_site.is_none() => og_site = Some(val),
                        "og:image" | "og:image:secure_url" if og_image.is_none() => og_image = Some(val),
                        "twitter:image" | "twitter:image:src" if tw_image.is_none() => tw_image = Some(val),
                        _ => {}
                    }
                }
                "body" => break,
                _ => {}
            },
            Token::End(name) if name == "title" => in_title = false,
            Token::End(name) if name == "head" => break,
            Token::Text(t) if in_title && title_tag.len() < 400 => title_tag.push_str(&unescape(t)),
            _ => {}
        }
    }

    let title_tag = clean_text(&title_tag);
    let title = og_title.or(tw_title).or_else(|| (!title_tag.is_empty()).then_some(title_tag))?;
    let title = clip(&title, 160);
    let subtitle = og_desc.or(tw_desc).or(meta_desc).map(|d| clip(&d, 220)).filter(|d| d != &title);
    let site = og_site.map(|s| clip(&s, 60)).or_else(|| display_host(original_url));
    let image =
        og_image.or(tw_image).and_then(|raw| resolve_url(final_url, &raw)).filter(|u| check_public_url_syntax(u).is_ok()).map(|img_url| ImageRef {
            id: ImageId::new(format!("{WEB_IMAGE_PREFIX}{img_url}")),
            alt: Some(title.clone()),
            width: None,
            height: None,
            link: Some(original_url.to_string()),
            preview: true,
        });

    Some(LinkPreview { url: original_url.to_string(), title, subtitle, site, image, size: None, markdown: None, markdown_error: None })
}

fn clean_text(s: &str) -> String {
    hallway_model::clean_inline(s)
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>()) }
}

fn display_host(url: &str) -> Option<String> {
    let host = url.strip_prefix("https://")?.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::{WEB_IMAGE_PREFIX, check_image_content_type, check_public_url, is_public_ip, parse_html, resolve_url};

    #[test]
    fn opengraph_and_title_fallback_extract_clean_previews() {
        let html = r#"<!doctype html><html><head>
            <title>Fallback Title</title>
            <meta property="og:title" content="Rust &amp; Friends">
            <meta property="og:description" content="  A fast   systems language. ">
            <meta property="og:site_name" content="Rust Lang">
            <meta property="og:image" content="/assets/banner.png">
        </head><body>ignored</body></html>"#;
        let p = parse_html("https://www.rust-lang.org/learn", "https://www.rust-lang.org/learn", html).expect("preview");
        assert_eq!(p.title, "Rust & Friends");
        assert_eq!(p.subtitle.as_deref(), Some("A fast systems language."));
        assert_eq!(p.site.as_deref(), Some("Rust Lang"));
        let img = p.image.expect("og:image resolved");
        assert_eq!(img.id.as_str(), format!("{WEB_IMAGE_PREFIX}https://www.rust-lang.org/assets/banner.png"));
        assert!(img.preview && img.link.as_deref() == Some("https://www.rust-lang.org/learn"));

        let simple = "<html><head><title>Plain Page</title><meta name=\"description\" content=\"Summary\"></head></html>";
        let p2 = parse_html("https://www.example.org/doc", "https://www.example.org/doc", simple).expect("title fallback");
        assert_eq!(p2.title, "Plain Page");
        assert_eq!(p2.subtitle.as_deref(), Some("Summary"));
        assert_eq!(p2.site.as_deref(), Some("example.org"));
        assert!(p2.image.is_none());
    }

    #[test]
    fn ssrf_guards_block_private_loopback_metadata_and_local_hosts() {
        for bad in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.10",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "::ffff:0:127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::10.0.0.1",
            "2002:7f00:1::1",
            "2001::1",
            "fec0::1",
            "100::1",
            "2001:db8::1",
            "3fff::1",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(!is_public_ip(ip), "{bad} must be blocked");
        }
        for good in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111", "2001:4860:4860::8888", "::ffff:1.1.1.1"] {
            let ip: IpAddr = good.parse().unwrap();
            assert!(is_public_ip(ip), "{good} should be allowed");
        }
        for url in [
            "http://example.com/a",
            "https://localhost/admin",
            "https://127.0.0.1/secret",
            "https://0177.0.0.1/secret",
            "https://0x7f.0.0.1/secret",
            "https://127.1/secret",
            "https://2130706433/secret",
            "https://[::127.0.0.1]/secret",
            "https://[64:ff9b::127.0.0.1]/secret",
            "https://[2002:7f00:1::1]/secret",
            "https://169.254.169.254/latest/meta-data",
            "https://printer.local/",
            "https://user:pass@example.com/",
        ] {
            assert!(check_public_url(url).is_err(), "{url} must be refused");
        }
        assert!(check_public_url("https://[2606:4700:4700::1111]/").is_ok(), "public IPv6 literal should be allowed");

        // Verify the pinned ureq Resolver rejects private/local/octal targets and resolves public literals.
        let resolver = super::PublicOnlyResolver::default();
        let cfg = ureq::Agent::config_builder().build();
        let timeout = ureq::unversioned::transport::NextTimeout {
            after: ureq::unversioned::transport::time::Duration::Exact(std::time::Duration::from_secs(1)),
            reason: ureq::Timeout::Global,
            per_read: None,
            per_write: None,
        };
        for bad_uri in ["https://127.0.0.1/", "https://[::1]/", "https://[64:ff9b::127.0.0.1]/", "https://0177.0.0.1/", "https://localhost/"] {
            let uri: ureq::http::Uri = bad_uri.parse().unwrap();
            assert!(super::Resolver::resolve(&resolver, &uri, &cfg, timeout).is_err(), "resolver must refuse {bad_uri}");
        }
        for good_uri in ["https://1.1.1.1/", "https://[2606:4700:4700::1111]/"] {
            let uri: ureq::http::Uri = good_uri.parse().unwrap();
            let addrs = super::Resolver::resolve(&resolver, &uri, &cfg, timeout).expect("public IP literal resolves");
            assert!(!addrs.is_empty() && addrs.iter().all(|a| is_public_ip(a.ip())));
        }
    }

    #[test]
    fn resolve_url_handles_https_protocol_relative_and_root_relative_only() {
        assert_eq!(resolve_url("https://a.example/x/y", "/img.png").as_deref(), Some("https://a.example/img.png"));
        assert_eq!(resolve_url("https://a.example/x", "//cdn.example/p.jpg").as_deref(), Some("https://cdn.example/p.jpg"));
        assert_eq!(resolve_url("https://a.example/x", "http://insecure.example/p.jpg"), None);
        assert_eq!(resolve_url("https://a.example/x", "javascript:alert(1)"), None);
    }

    #[test]
    fn preview_html_strips_terminal_control_sequences_and_does_not_double_unescape() {
        let html = "<!doctype html><html><head>\
            <title>Hi&#27;]52;c;ZGF0YQ==&#7;\u{009b}2J</title>\
            <meta property=\"og:title\" content=\"Safe &#27;]52;c;ZGF0YQ==&#7; &amp;#27; \u{009b}31m\">\
            <meta property=\"og:description\" content=\"Line1\x1b[2J\x07\u{009d}0;pwn\x07Line2\">\
            <meta property=\"og:site_name\" content=\"Site\x1b[31mName\">\
            <meta property=\"og:image\" content=\"/banner.png\">\
        </head></html>";
        let p = parse_html("https://example.org/p", "https://example.org/p", html).expect("preview");
        assert!(!p.title.chars().any(char::is_control), "title had controls: {:?}", p.title);
        assert!(p.title.contains("&#27;"), "double-escaped entity must stay literal: {:?}", p.title);
        assert!(!p.subtitle.as_deref().unwrap_or_default().chars().any(char::is_control), "subtitle had controls: {:?}", p.subtitle);
        assert!(!p.site.as_deref().unwrap_or_default().chars().any(char::is_control), "site had controls: {:?}", p.site);
        assert!(
            !p.image.as_ref().and_then(|i| i.alt.as_deref()).unwrap_or_default().chars().any(char::is_control),
            "image alt had controls: {:?}",
            p.image
        );
    }

    #[test]
    fn image_content_type_requires_raster_image_header() {
        for bad in [None, Some(""), Some("text/html"), Some("application/octet-stream"), Some("image/svg+xml")] {
            assert!(check_image_content_type(bad).is_err(), "{bad:?} must be refused");
        }
        for good in [Some("image/png"), Some("IMAGE/JPEG; charset=binary"), Some(" image/webp ")] {
            assert!(check_image_content_type(good).is_ok(), "{good:?} should be allowed");
        }
    }
}
