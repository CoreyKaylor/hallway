use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use hallway_automation::Host;
use hallway_engine::Session;
use hallway_engine::time::{Local, Zone};
use hallway_ui_egui::ChatApp;
use hallway_ui_egui::fonts::{self, Installed};
use hallway_web::{WebClock, query_param};
use wasm_bindgen::JsCast;

/// The canvas `index.html` holds.
const CANVAS: &str = "hallway";

/// Files dropped on the page, read and waiting to be shared: name and bytes.
type Read = Rc<RefCell<Vec<Result<(String, Vec<u8>), String>>>>;

struct WebApp {
    app: ChatApp,
    read: Read,
    /// The badge last put in the page's title.
    title_badge: Option<usize>,
}

impl eframe::App for WebApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.logic(ctx);
        // The page's title carries the unread badge, as the desktop window's does.
        if self.title_badge != Some(self.app.badge()) {
            self.title_badge = Some(self.app.badge());
            if let Some(d) = web_sys::window().and_then(|w| w.document()) {
                let b = self.app.badge();
                d.set_title(&if b > 0 { format!("({b}) {}", self.app.title) } else { self.app.title.clone() });
            }
        }
        // A browser reads dropped files only asynchronously: read them, share them next frame.
        for f in self.app.take_dropped() {
            let read = self.read.clone();
            let ctx = ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let name = f.path().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                let outcome = f.bytes_async().await.map(|b| (name, b));
                read.borrow_mut().push(outcome);
                ctx.request_repaint();
            });
        }
        let done: Vec<_> = self.read.borrow_mut().drain(..).collect();
        for outcome in done {
            match outcome {
                Ok((name, bytes)) => self.app.share_bytes(&name, &bytes),
                Err(e) => {
                    let _ = self.app.host.execute("notice.show", &serde_json::json!({"text": e}));
                }
            }
        }
        // The provider answers between frames (fetch): look again soon while it is working.
        ctx.request_repaint_after(Duration::from_millis(if self.app.host.working() { 100 } else { 1000 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
    }
}

/// How the browser reads times: its time zone and its language's region.
fn browser_time() -> Local {
    let options = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new()).resolved_options();
    let zone = js_sys::Reflect::get(&options, &"timeZone".into()).ok().and_then(|z| z.as_string()).and_then(|z| Zone::parse(&z)).unwrap_or_default();
    let language = web_sys::window().and_then(|w| w.navigator().language()).unwrap_or_default();
    Local::for_locale(&language, zone)
}

/// The app registration named by the page's address or the build.
fn config() -> Result<hallway_auth::Config, String> {
    let client = query_param("client").or_else(|| option_env!("HALLWAY_CLIENT_ID").map(str::to_string));
    hallway_auth::Config::resolve(client, query_param("tenant"))
        .map_err(|_| "signing in needs an app registration: add ?client=<application id> to the address (docs/web.md)".to_string())
}

fn resolve_web_relay_url(query: Option<String>, env_override: Option<&str>) -> Option<String> {
    let parse = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    if let Some(q) = query {
        return parse(&q);
    }
    if let Some(env_url) = env_override {
        return parse(env_url);
    }
    Some(hallway_web::DEFAULT_RELAY_URL.to_string())
}

pub async fn start() -> Result<(), String> {
    let host = if hallway_web::returning_from_sign_in() {
        let config = config()?;
        let relay_url = resolve_web_relay_url(query_param("relay"), option_env!("HALLWAY_RELAY_URL"));
        let tokens = hallway_web::finish_sign_in(&config).await?;
        let provider = hallway_web::graph_provider_with_relay(config, tokens, relay_url, None);
        let mut host = Host::new(Session::new(WebClock), Box::new(provider), "graph");
        host.settle();
        host
    } else if query_param("graph").is_some() {
        // Leaves the page; Microsoft brings the person back with a code.
        return hallway_web::begin_sign_in(&config()?);
    } else {
        Host::fixture(&query_param("scenario").unwrap_or_else(|| "busy-org".into()))?
    };
    let mut host = host;
    host.session.set_system_time(browser_time());
    // Browser CORS prevents direct external web fetches; keep previews Microsoft-only on web.
    host.session.set_external_previews(false);
    if let Some(theme) = query_param("theme") {
        host.execute("appearance.set", &serde_json::json!({"theme": theme}))?;
    }
    let mut app = ChatApp::new(host);
    app.set_notifier(Ok(Box::new(hallway_notify::browser::Browser::new())));
    if let Some(why) = hallway_notify::browser::Browser::refusal() {
        app.host.session.set_notification_delivery(Err(why));
    }
    let prefers_dark = web_sys::window().and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten()).is_some_and(|m| m.matches());
    app.dark = query_param("dark").is_some() || prefers_dark;
    let canvas = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(CANVAS))
        .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .ok_or("the page has no canvas named hallway")?;
    let runner = eframe::WebRunner::new();
    runner
        .start(
            canvas,
            eframe::WebOptions::default(),
            Box::new(move |cc| {
                fonts::install(&cc.egui_ctx, Installed::Off);
                cc.egui_ctx.options_mut(|o| o.screen_reader = true);
                Ok(Box::new(WebApp { app, read: Rc::default(), title_badge: None }))
            }),
        )
        .await
        .map_err(|e| e.as_string().unwrap_or_else(|| "the page couldn't start drawing (WebGL 2 is needed)".into()))
}

/// Say what went wrong in the page itself, in place of the canvas.
pub fn show_error(e: &str) {
    if let Some(body) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.body()) {
        body.set_inner_text(&format!("Hallway couldn't start: {e}"));
    }
}
