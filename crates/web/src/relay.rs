//! Browser SSE client for `hallway-relay` over `fetch()` + `ReadableStream`.
//!
//! Using `fetch()` instead of `EventSource` allows standard `Authorization: Bearer` and
//! `Last-Event-ID` headers across CORS origins without putting secrets in query strings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use hallway_graph::{RelayFeed, RelayInput};
use hallway_model::Clock as _;
use hallway_relay_protocol::{
    CreateChannelRequest, CreateChannelResponse, PokePayload, ReconnectPayload, RenewChannelResponse, ResyncPayload, SseParser,
    WatchConversationsRequest,
};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::web::js_error;

type WatchTarget = Arc<Mutex<Option<(String, String, String)>>>;

/// Browser background SSE client implementing [`RelayFeed`].
pub struct WebRelayFeed {
    inbox: Arc<Mutex<Vec<RelayInput>>>,
    watch_target: WatchTarget,
    watched: Arc<Mutex<Vec<String>>>,
    identity_token: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
}

impl WebRelayFeed {
    pub fn connect(url: String, token: Option<String>) -> Self {
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let watch_target: WatchTarget = Arc::new(Mutex::new(None));
        let watched = Arc::new(Mutex::new(Vec::new()));
        let identity_token = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let tx = Arc::clone(&inbox);
        let wt = Arc::clone(&watch_target);
        let wlist = Arc::clone(&watched);
        let id_tok = Arc::clone(&identity_token);
        let flag = Arc::clone(&stop);
        wasm_bindgen_futures::spawn_local(async move {
            run_web_relay(url, token, tx, wt, wlist, id_tok, flag).await;
        });
        Self { inbox, watch_target, watched, identity_token, stop }
    }
}

impl Drop for WebRelayFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl RelayFeed for WebRelayFeed {
    fn poll(&mut self) -> Vec<RelayInput> {
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set_watched(&mut self, conversations: Vec<String>) {
        *self.watched.lock().unwrap_or_else(PoisonError::into_inner) = conversations.clone();
        let target = self.watch_target.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some((base_url, channel_id, stream_token)) = target
            && !conversations.is_empty()
        {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = put_watched(&base_url, &channel_id, &stream_token, conversations).await;
            });
        }
    }

    fn set_identity_token(&mut self, token: Option<String>) {
        *self.identity_token.lock().unwrap_or_else(PoisonError::into_inner) = token;
    }
}

fn push(inbox: &Arc<Mutex<Vec<RelayInput>>>, input: RelayInput) {
    inbox.lock().unwrap_or_else(PoisonError::into_inner).push(input);
}

async fn run_web_relay(
    raw_url: String,
    token: Option<String>,
    inbox: Arc<Mutex<Vec<RelayInput>>>,
    watch_target: WatchTarget,
    watched: Arc<Mutex<Vec<String>>>,
    identity_token: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
) {
    let base_url = raw_url.trim().trim_end_matches('/').to_string();
    if !base_url.starts_with("https://") && !base_url.starts_with("http://localhost") && !base_url.starts_with("http://127.0.0.1") {
        push(&inbox, RelayInput::Reconnecting { reason: "relay URL must start with https://".into() });
        push(&inbox, RelayInput::Disconnected);
        return;
    }

    let mut backoff_ms: i32 = 1000;
    let mut channel: Option<CreateChannelResponse> = None;
    let mut renew_stop: Option<Arc<AtomicBool>> = None;
    let mut last_event_id: Option<String> = None;

    while !stop.load(Ordering::Relaxed) {
        let active = match channel.as_ref() {
            Some(c) => c.clone(),
            None => {
                let id_tok = identity_token.lock().unwrap_or_else(PoisonError::into_inner).clone();
                match register_channel(&base_url, token.as_deref(), id_tok).await {
                    Ok(created) => {
                        last_event_id = None;
                        if let Some(prev) = renew_stop.replace(Arc::new(AtomicBool::new(false))) {
                            prev.store(true, Ordering::Relaxed);
                        }
                        if created.org_fanout {
                            let cid = created.channel_id.to_string();
                            let stok = created.stream_token.clone();
                            *watch_target.lock().unwrap_or_else(PoisonError::into_inner) = Some((base_url.clone(), cid.clone(), stok.clone()));
                            let existing = watched.lock().unwrap_or_else(PoisonError::into_inner).clone();
                            if !existing.is_empty() {
                                let _ = put_watched(&base_url, &cid, &stok, existing).await;
                            }
                        } else {
                            *watch_target.lock().unwrap_or_else(PoisonError::into_inner) = None;
                        }
                        if let Some(cancel) = renew_stop.as_ref() {
                            spawn_renew_loop(RenewCtx {
                                base_url: base_url.clone(),
                                channel_id: created.channel_id.to_string(),
                                stream_token: created.stream_token.clone(),
                                expires_at: created.expires_at,
                                org_fanout: created.org_fanout,
                                inbox: Arc::clone(&inbox),
                                stop: Arc::clone(&stop),
                                cancel: Arc::clone(cancel),
                            });
                        }
                        push(&inbox, RelayInput::Ready { hook_url: created.hook_url.clone(), org_fanout: created.org_fanout });
                        channel = Some(created.clone());
                        created
                    }
                    Err(WebRegisterErr::Unauthorized(reason)) => {
                        push(&inbox, RelayInput::AuthRequired);
                        push(&inbox, RelayInput::Reconnecting { reason });
                        sleep_ms(backoff_ms).await;
                        backoff_ms = (backoff_ms * 2).min(30_000);
                        continue;
                    }
                    Err(WebRegisterErr::Other(reason)) => {
                        push(&inbox, RelayInput::Reconnecting { reason });
                        sleep_ms(backoff_ms).await;
                        backoff_ms = (backoff_ms * 2).min(30_000);
                        continue;
                    }
                }
            }
        };

        let stream_url = if active.stream_url.starts_with("http://") || active.stream_url.starts_with("https://") {
            active.stream_url.clone()
        } else {
            format!("{base_url}{}", active.stream_url)
        };

        let started_at = crate::web::WebClock.now();
        match stream_once(&stream_url, &active.stream_token, last_event_id.as_deref(), &inbox, &stop).await {
            WebStreamOutcome::Stopped => break,
            WebStreamOutcome::Reconnect => {
                if crate::web::WebClock.now() - started_at >= chrono::Duration::seconds(10) {
                    backoff_ms = 1000;
                }
                sleep_ms(backoff_ms).await;
                backoff_ms = (backoff_ms * 2).min(30_000);
            }
            WebStreamOutcome::ChannelGone(reason) => {
                if crate::web::WebClock.now() - started_at >= chrono::Duration::seconds(10) {
                    backoff_ms = 1000;
                }
                if let Some(cancel) = renew_stop.take() {
                    cancel.store(true, Ordering::Relaxed);
                }
                channel = None;
                last_event_id = None;
                push(&inbox, RelayInput::Reconnecting { reason });
                sleep_ms(backoff_ms).await;
                backoff_ms = (backoff_ms * 2).min(30_000);
            }
            WebStreamOutcome::Error { reason, seen_id } => {
                if crate::web::WebClock.now() - started_at >= chrono::Duration::seconds(10) {
                    backoff_ms = 1000;
                }
                if let Some(id) = seen_id {
                    last_event_id = Some(id);
                }
                push(&inbox, RelayInput::Reconnecting { reason });
                sleep_ms(backoff_ms).await;
                backoff_ms = (backoff_ms * 2).min(30_000);
            }
        }
    }

    if let Some(cancel) = renew_stop.take() {
        cancel.store(true, Ordering::Relaxed);
    }
    push(&inbox, RelayInput::Disconnected);
}

enum WebRegisterErr {
    Unauthorized(String),
    Other(String),
}

async fn register_channel(base_url: &str, token: Option<&str>, identity_token: Option<String>) -> Result<CreateChannelResponse, WebRegisterErr> {
    let window = web_sys::window().ok_or_else(|| WebRegisterErr::Other("no window".into()))?;
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_mode(web_sys::RequestMode::Cors);
    let headers = web_sys::Headers::new().map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    headers.set("Content-Type", "application/json").map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        headers.set("Authorization", &format!("Bearer {tok}")).map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    }
    init.set_headers(&headers);
    let payload = serde_json::to_vec(&CreateChannelRequest { ttl_seconds: None, identity_token }).unwrap_or_else(|_| b"{}".to_vec());
    init.set_body(&js_sys::Uint8Array::from(payload.as_slice()));
    let req = web_sys::Request::new_with_str_and_init(&format!("{base_url}/v1/channels"), &init).map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    let resp: web_sys::Response = JsFuture::from(window.fetch_with_request(&req))
        .await
        .map_err(|e| WebRegisterErr::Other(js_error(&e)))?
        .dyn_into()
        .map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    let status = resp.status();
    if status == 401 || status == 403 {
        return Err(WebRegisterErr::Unauthorized("relay rejected credentials or identity token".into()));
    }
    if !(200..300).contains(&status) {
        return Err(WebRegisterErr::Other(format!("relay returned HTTP {status}")));
    }
    let buf = JsFuture::from(resp.array_buffer().map_err(|e| WebRegisterErr::Other(js_error(&e)))?)
        .await
        .map_err(|e| WebRegisterErr::Other(js_error(&e)))?;
    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
    serde_json::from_slice(&bytes).map_err(|e| WebRegisterErr::Other(format!("unexpected relay answer: {e}")))
}

enum WebStreamOutcome {
    Stopped,
    Reconnect,
    ChannelGone(String),
    Error { reason: String, seen_id: Option<String> },
}

async fn stream_once(
    stream_url: &str,
    stream_token: &str,
    last_event_id: Option<&str>,
    inbox: &Arc<Mutex<Vec<RelayInput>>>,
    stop: &Arc<AtomicBool>,
) -> WebStreamOutcome {
    let Some(window) = web_sys::window() else {
        return WebStreamOutcome::Stopped;
    };
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_mode(web_sys::RequestMode::Cors);
    let Ok(headers) = web_sys::Headers::new() else {
        return WebStreamOutcome::Error { reason: "failed to construct headers".into(), seen_id: last_event_id.map(str::to_string) };
    };
    let _ = headers.set("Authorization", &format!("Bearer {stream_token}"));
    let _ = headers.set("Accept", "text/event-stream");
    if let Some(id) = last_event_id {
        let _ = headers.set("Last-Event-ID", id);
    }
    init.set_headers(&headers);
    let Ok(req) = web_sys::Request::new_with_str_and_init(stream_url, &init) else {
        return WebStreamOutcome::Error { reason: "invalid relay stream URL".into(), seen_id: last_event_id.map(str::to_string) };
    };
    let resp_val = match JsFuture::from(window.fetch_with_request(&req)).await {
        Ok(v) => v,
        Err(e) => return WebStreamOutcome::Error { reason: js_error(&e), seen_id: last_event_id.map(str::to_string) },
    };
    let Ok(resp) = resp_val.dyn_into::<web_sys::Response>() else {
        return WebStreamOutcome::Error { reason: "unexpected fetch response".into(), seen_id: last_event_id.map(str::to_string) };
    };
    let status = resp.status();
    if status == 404 || status == 401 {
        return WebStreamOutcome::ChannelGone(format!("relay channel expired (HTTP {status})"));
    }
    if !(200..300).contains(&status) {
        return WebStreamOutcome::Error { reason: format!("relay stream HTTP {status}"), seen_id: last_event_id.map(str::to_string) };
    }
    let Some(body) = resp.body() else {
        return WebStreamOutcome::Error { reason: "relay stream had no body".into(), seen_id: last_event_id.map(str::to_string) };
    };
    let Ok(reader) = body.get_reader().dyn_into::<web_sys::ReadableStreamDefaultReader>() else {
        return WebStreamOutcome::Error { reason: "readable stream reader unavailable".into(), seen_id: last_event_id.map(str::to_string) };
    };

    let mut parser = SseParser::default();
    let mut seen_id = last_event_id.map(str::to_string);
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = reader.cancel();
            return WebStreamOutcome::Stopped;
        }
        let chunk_val = match JsFuture::from(reader.read()).await {
            Ok(v) => v,
            Err(e) => return WebStreamOutcome::Error { reason: js_error(&e), seen_id },
        };
        let done = js_sys::Reflect::get(&chunk_val, &wasm_bindgen::JsValue::from_str("done")).ok().and_then(|v| v.as_bool()).unwrap_or(true);
        if done {
            return WebStreamOutcome::Error { reason: "relay closed SSE stream".into(), seen_id };
        }
        let Ok(value) = js_sys::Reflect::get(&chunk_val, &wasm_bindgen::JsValue::from_str("value")) else {
            continue;
        };
        let bytes = js_sys::Uint8Array::new(&value).to_vec();
        let frames = match parser.feed(&bytes) {
            Ok(f) => f,
            Err(e) => return WebStreamOutcome::Error { reason: e.to_string(), seen_id },
        };
        for frame in frames {
            if let Some(id) = frame.id {
                seen_id = Some(id);
            }
            match frame.event.as_deref().unwrap_or("notification") {
                "notification" => push(inbox, RelayInput::Notification { payload: frame.data }),
                "poke" => {
                    if let Ok(poke) = serde_json::from_str::<PokePayload>(&frame.data) {
                        push(inbox, RelayInput::Poke { conversation: poke.conversation, change_type: poke.change_type });
                    }
                }
                "resync" => {
                    let reason = serde_json::from_str::<ResyncPayload>(&frame.data).map(|r| r.reason).unwrap_or_else(|_| "resync".into());
                    push(inbox, RelayInput::Resync { reason });
                }
                "reconnect" => {
                    let reason = serde_json::from_str::<ReconnectPayload>(&frame.data).map(|r| r.reason).unwrap_or_default();
                    if reason == "channel_expired" || reason == "channel_removed" {
                        return WebStreamOutcome::ChannelGone(format!("relay {reason}"));
                    }
                    return WebStreamOutcome::Reconnect;
                }
                _ => {}
            }
        }
    }
}

async fn put_watched(base_url: &str, channel_id: &str, stream_token: &str, conversations: Vec<String>) -> Result<(), String> {
    let window = web_sys::window().ok_or("no window")?;
    let payload = serde_json::to_vec(&WatchConversationsRequest { conversations }).map_err(|e| e.to_string())?;
    let url = format!("{base_url}/v1/channels/{channel_id}/watch");
    let mut backoff_ms = 2000;
    for attempt in 0..4 {
        let init = web_sys::RequestInit::new();
        init.set_method("PUT");
        init.set_mode(web_sys::RequestMode::Cors);
        let headers = web_sys::Headers::new().map_err(|e| js_error(&e))?;
        headers.set("Content-Type", "application/json").map_err(|e| js_error(&e))?;
        headers.set("Authorization", &format!("Bearer {stream_token}")).map_err(|e| js_error(&e))?;
        init.set_headers(&headers);
        init.set_body(&js_sys::Uint8Array::from(payload.as_slice()));
        let req = web_sys::Request::new_with_str_and_init(&url, &init).map_err(|e| js_error(&e))?;
        if let Ok(val) = JsFuture::from(window.fetch_with_request(&req)).await
            && let Ok(resp) = val.dyn_into::<web_sys::Response>()
        {
            let status = resp.status();
            if (200..300).contains(&status) || status == 401 || status == 404 {
                return Ok(());
            }
        }
        if attempt < 3 {
            sleep_ms(backoff_ms).await;
            backoff_ms = (backoff_ms * 2).min(15_000);
        }
    }
    Err("watch update failed after retries".into())
}

struct RenewCtx {
    base_url: String,
    channel_id: String,
    stream_token: String,
    expires_at: DateTime<Utc>,
    org_fanout: bool,
    inbox: Arc<Mutex<Vec<RelayInput>>>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

fn spawn_renew_loop(mut ctx: RenewCtx) {
    wasm_bindgen_futures::spawn_local(async move {
        while !ctx.stop.load(Ordering::Relaxed) && !ctx.cancel.load(Ordering::Relaxed) {
            let now = crate::web::WebClock.now();
            let rem_ms = (ctx.expires_at - now).num_milliseconds().max(0);
            let margin_ms = (rem_ms / 4).min(3_600_000);
            let wait_ms = (rem_ms - margin_ms).max(500).min(i64::from(i32::MAX)) as i32;
            sleep_ms(wait_ms).await;
            if ctx.stop.load(Ordering::Relaxed) || ctx.cancel.load(Ordering::Relaxed) {
                break;
            }
            match renew_channel(&ctx.base_url, &ctx.channel_id, &ctx.stream_token).await {
                Ok(renewed) => {
                    ctx.expires_at = renewed.expires_at;
                    push(&ctx.inbox, RelayInput::Ready { hook_url: renewed.hook_url, org_fanout: ctx.org_fanout });
                }
                Err(RenewErr::Gone) => break,
                Err(RenewErr::Transient) => sleep_ms(30_000).await,
            }
        }
    });
}

enum RenewErr {
    Gone,
    Transient,
}

async fn renew_channel(base_url: &str, channel_id: &str, stream_token: &str) -> Result<RenewChannelResponse, RenewErr> {
    let window = web_sys::window().ok_or(RenewErr::Transient)?;
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_mode(web_sys::RequestMode::Cors);
    let headers = web_sys::Headers::new().map_err(|_| RenewErr::Transient)?;
    headers.set("Content-Type", "application/json").map_err(|_| RenewErr::Transient)?;
    headers.set("Authorization", &format!("Bearer {stream_token}")).map_err(|_| RenewErr::Transient)?;
    init.set_headers(&headers);
    init.set_body(&js_sys::Uint8Array::from(b"{}".as_slice()));
    let url = format!("{base_url}/v1/channels/{channel_id}/renew");
    let req = web_sys::Request::new_with_str_and_init(&url, &init).map_err(|_| RenewErr::Transient)?;
    let resp: web_sys::Response =
        JsFuture::from(window.fetch_with_request(&req)).await.map_err(|_| RenewErr::Transient)?.dyn_into().map_err(|_| RenewErr::Transient)?;
    let status = resp.status();
    if status == 404 || status == 401 {
        return Err(RenewErr::Gone);
    }
    if !(200..300).contains(&status) {
        return Err(RenewErr::Transient);
    }
    let buf = JsFuture::from(resp.array_buffer().map_err(|_| RenewErr::Transient)?).await.map_err(|_| RenewErr::Transient)?;
    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
    serde_json::from_slice(&bytes).map_err(|_| RenewErr::Transient)
}

async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}
