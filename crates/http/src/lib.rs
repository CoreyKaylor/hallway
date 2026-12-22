//! HTTP as data: [`Request`] and [`Response`] values, and the [`Transport`] seam.
//!
//! Sign-in and the Graph provider build requests and read answers here, and never open a socket.
//! A transport does the I/O: `hallway-net` on the desktop, the browser's `fetch` on the
//! web, and [`Scripted`] in tests. Transports are asynchronous by shape: [`Transport::send`]
//! starts a request and [`Transport::poll`] hands back the answers that arrived.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }
}

/// One HTTP request.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    /// The body as text (lossy), for tests and logs that read JSON or forms.
    pub fn body_text(&self) -> String {
        self.body.as_deref().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
    }

    /// A PUT with raw bytes (an upload).
    pub fn put_bytes(url: impl Into<String>, bytes: Vec<u8>, content_type: &str) -> Self {
        Self { method: Method::Put, url: url.into(), headers: vec![("Content-Type".into(), content_type.into())], body: Some(bytes) }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self { method: Method::Get, url: url.into(), headers: Vec::new(), body: None }
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self { method: Method::Delete, url: url.into(), headers: Vec::new(), body: None }
    }

    /// A POST with a JSON body.
    pub fn post_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: Some(body.to_string().into_bytes()),
        }
    }

    /// A PATCH with a JSON body.
    pub fn patch_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        Self { method: Method::Patch, ..Self::post_json(url, body) }
    }

    /// A POST with no body (an action that takes none).
    pub fn post_empty(url: impl Into<String>) -> Self {
        Self { method: Method::Post, url: url.into(), headers: Vec::new(), body: None }
    }

    /// A POST with a form body (`application/x-www-form-urlencoded`).
    pub fn post_form(url: impl Into<String>, pairs: &[(&str, &str)]) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())],
            body: Some(form(pairs).into_bytes()),
        }
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        self.headers.push((name.into(), value.into()));
        self
    }

    /// The host the request goes to (`graph.microsoft.com`).
    pub fn host(&self) -> &str {
        host_of(&self.url)
    }
}

/// Requests carry bearer tokens and form bodies with secrets: their debug form leaves values out.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.url.split('?').next().unwrap_or_default();
        write!(f, "{} {path}", self.method.as_str())
    }
}

/// One HTTP answer. A transport that could not reach the server reports an error instead.
/// Its `Debug` leaves the body out: a token answer carries secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// As received: JSON for most answers, a picture's bytes for some.
    pub body: Vec<u8>,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response").field("status", &self.status).field("body_bytes", &self.body.len()).finish_non_exhaustive()
    }
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: Vec::new(), body: body.into() }
    }

    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// A header's value, by case-insensitive name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Identifies a request so its answer can be matched.
pub type Ticket = u64;

/// Does the I/O. Neither method may block for long: providers call them from the app's loop.
pub trait Transport: Send {
    /// Start `request`.
    fn send(&mut self, ticket: Ticket, request: Request);
    /// Answers that arrived since the last call: a response, or why there is none.
    fn poll(&mut self) -> Vec<(Ticket, Result<Response, String>)>;
}

/// The host of an `https://host/path` URL; empty when there is none.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let host = rest.get(..end).unwrap_or_default();
    host.rsplit_once('@').map_or(host, |(_, h)| h)
}

/// Percent-encodes everything but unreserved characters (RFC 3986 section 2.3).
pub fn percent(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes `%XX` escapes and `+` (as in form and query strings). Bad escapes stay as written.
pub fn unpercent(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=1&b=two%20words`.
pub fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", percent(k), percent(v))).collect::<Vec<_>>().join("&")
}

/// The pairs of a query or form string, decoded.
pub fn parse_form(s: &str) -> Vec<(String, String)> {
    s.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (unpercent(k), unpercent(v))).collect()
}

/// A route of a [`Scripted`] transport.
#[derive(Clone, Debug)]
struct Route {
    method: Method,
    /// Matches when the URL contains this.
    pattern: String,
    answers: VecDeque<Result<Response, String>>,
    /// The last answer repeats once the others are used.
    repeat: bool,
}

/// A transport for tests: answers from routes, in the order they were added, and records every
/// request. An unmatched request answers 404, so a test sees what it forgot.
#[derive(Clone, Default)]
pub struct Scripted {
    routes: Vec<Route>,
    ready: Vec<(Ticket, Result<Response, String>)>,
    /// Every request sent, in order.
    pub seen: Arc<Mutex<Vec<Request>>>,
    /// Hold answers back until [`Scripted::release`]: requests stay in flight.
    pub hold: bool,
    held: Vec<(Ticket, Result<Response, String>)>,
}

impl Scripted {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer requests whose URL contains `pattern` with `status` and `body`, every time.
    #[must_use]
    pub fn on(mut self, method: Method, pattern: &str, status: u16, body: &str) -> Self {
        self.routes.push(Route { method, pattern: pattern.into(), answers: VecDeque::from([Ok(Response::new(status, body))]), repeat: true });
        self
    }

    /// Answer requests whose URL contains `pattern` with `status` and `body`, every time, ahead
    /// of the routes added before it.
    #[must_use]
    pub fn instead(mut self, method: Method, pattern: &str, status: u16, body: &str) -> Self {
        self.routes.insert(0, Route { method, pattern: pattern.into(), answers: VecDeque::from([Ok(Response::new(status, body))]), repeat: true });
        self
    }

    /// Answer the next matching request once with `answer`; later ones fall through to other routes.
    #[must_use]
    pub fn once(mut self, method: Method, pattern: &str, answer: Result<Response, String>) -> Self {
        self.routes.insert(0, Route { method, pattern: pattern.into(), answers: VecDeque::from([answer]), repeat: false });
        self
    }

    /// Deliver what [`Scripted::hold`] kept back.
    pub fn release(&mut self) {
        self.ready.append(&mut self.held);
    }

    /// How many requests went to URLs containing `pattern`.
    pub fn count(&self, pattern: &str) -> usize {
        self.seen.lock().map_or(0, |s| s.iter().filter(|r| r.url.contains(pattern)).count())
    }

    fn answer(&mut self, request: &Request) -> Result<Response, String> {
        for route in &mut self.routes {
            if route.method != request.method || !request.url.contains(&route.pattern) || route.answers.is_empty() {
                continue;
            }
            let answer = if route.repeat && route.answers.len() == 1 { route.answers.front().cloned() } else { route.answers.pop_front() };
            if let Some(a) = answer {
                return a;
            }
        }
        Ok(Response::new(
            404,
            format!("{{\"error\":{{\"code\":\"NotScripted\",\"message\":\"no route for {} {}\"}}}}", request.method.as_str(), request.url),
        ))
    }
}

impl Transport for Scripted {
    fn send(&mut self, ticket: Ticket, request: Request) {
        let answer = self.answer(&request);
        if let Ok(mut s) = self.seen.lock() {
            s.push(request);
        }
        if self.hold { self.held.push((ticket, answer)) } else { self.ready.push((ticket, answer)) }
    }

    fn poll(&mut self) -> Vec<(Ticket, Result<Response, String>)> {
        std::mem::take(&mut self.ready)
    }
}

#[cfg(test)]
mod tests {
    use super::{host_of, parse_form, percent, unpercent};

    #[test]
    fn hosts_come_from_urls_of_every_shape() {
        assert_eq!(host_of("https://graph.microsoft.com/v1.0/me"), "graph.microsoft.com");
        assert_eq!(host_of("https://login.microsoftonline.com?x=1"), "login.microsoftonline.com");
        assert_eq!(host_of("http://u:p@localhost:8080/cb"), "localhost:8080");
        assert_eq!(host_of("https://evil.example\\@graph.microsoft.com/v1.0/me"), "evil.example");
        assert_eq!(host_of("not a url"), "not a url");
    }

    #[test]
    fn percent_encoding_round_trips() {
        let s = "a b&c=d/é?~";
        assert_eq!(unpercent(&percent(s)), s);
        assert!(!percent(s).contains(' '));
        assert_eq!(
            parse_form("code=a%2Bb&state=x+y&bare"),
            vec![("code".into(), "a+b".into()), ("state".into(), "x y".into()), ("bare".into(), String::new())]
        );
        assert_eq!(unpercent("100%"), "100%");
    }
}
