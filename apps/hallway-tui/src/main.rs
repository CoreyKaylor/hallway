//! hallway in the terminal.
//!
//! `hallway-tui --scenario busy-org --control 7990` runs on a fixture persona with the
//! control channel on port 7990 (docs/control-protocol.md); `hallway-cli send 7990 …` and
//! `hallway-cli mcp --connect 7990 …` drive it while you watch.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::io::stdout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::Parser;
use crossterm::event::{
    self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event, KeyEventKind, KeyboardEnhancementFlags, MouseButton,
    MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement};
use hallway_automation::Host;
use hallway_tui::graphics::Badge;
use hallway_tui::graphics::{
    KITTY_CLEAR, KITTY_FORGET, NO_PHOTO, PROBE, SYNC_BEGIN, SYNC_END, kitty_delete, kitty_place_sized, kitty_transmit, no_photo, paint_badge, probed,
    resample, round_corners, sixel,
};
use hallway_tui::mouse::{Gesture, mouse};
use hallway_tui::{ImageMode, Pictures, Placement, Tokens, answer, draw_with, pixels, press};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// How long the loop waits for a key before looking at control requests.
const TICK: Duration = Duration::from_millis(30);
/// How long to wait for a key when nothing is on its way.
const IDLE: Duration = Duration::from_millis(500);

/// Whether the terminal took the keyboard protocol that tells Shift+Enter from Enter, Shift+Esc
/// from Esc, and a lone Esc from the start of an Alt key (the kitty keyboard protocol).
static ENHANCED_KEYS: AtomicBool = AtomicBool::new(false);

/// Whether the mouse reports here.
static MOUSE: AtomicBool = AtomicBool::new(false);

/// Raw mode, the alternate screen, and the keyboard protocol where the terminal has it. The
/// protocol is pushed after entering the alternate screen: terminals keep one stack per screen.
fn enter_terminal(probe: bool, mouse: bool) -> Result<Option<ImageMode>, String> {
    enable_raw_mode().map_err(|e| e.to_string())?;
    if mouse {
        // Clicks and the wheel come here, as on the desktop (the wheel no longer arrives as arrow keys).
        execute!(stdout(), EnableMouseCapture).map_err(|e| e.to_string())?;
        MOUSE.store(true, Ordering::SeqCst);
    }
    // Before anything else reads the keyboard, which would take the answer for keys.
    let pictures = if probe { probe_pictures() } else { None };
    execute!(stdout(), EnterAlternateScreen).map_err(|e| e.to_string())?;
    // Terminals that report focus say when the person switched away (`app.window`).
    let _ = execute!(stdout(), EnableFocusChange);
    if supports_keyboard_enhancement().unwrap_or(false) {
        execute!(stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)).map_err(|e| e.to_string())?;
        ENHANCED_KEYS.store(true, Ordering::SeqCst);
    }
    Ok(pictures)
}

/// Ask the terminal which pictures it draws (`graphics::PROBE`); `None` when it doesn't answer
/// within a moment. Terminals rarely say so in their environment (over SSH, in multiplexers), so
/// asking is what finds them.
fn probe_pictures() -> Option<ImageMode> {
    use std::io::{Read, Write};
    let mut out = stdout().lock();
    out.write_all(PROBE.as_bytes()).ok()?;
    out.flush().ok()?;
    drop(out);
    let (tx, rx) = std::sync::mpsc::channel();
    // Every terminal answers the device attributes request, so the reader ends with it.
    std::thread::spawn(move || {
        let mut reply = Vec::new();
        let mut buf = [0u8; 256];
        let mut input = std::io::stdin().lock();
        while let Ok(n) = input.read(&mut buf) {
            if n == 0 {
                break;
            }
            reply.extend_from_slice(&buf[..n]);
            if let Some(mode) = probed(&reply) {
                let _ = tx.send(mode);
                break;
            }
        }
    });
    // Over SSH and through a multiplexer the answer can take a while; one that never comes costs
    // this much at the start.
    rx.recv_timeout(Duration::from_millis(2500)).ok()
}

/// Undoes [`enter_terminal`]; safe to call more than once, and from the panic hook.
fn leave_terminal() {
    if MOUSE.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout(), DisableMouseCapture);
    }
    if ENHANCED_KEYS.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableFocusChange);
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), LeaveAlternateScreen);
}

#[derive(Parser)]
#[command(version, about = "Hallway in the terminal — Skip the maze. A fast, structured Rust client for Microsoft Teams.")]
struct Args {
    /// Run offline on a fixture persona (busy-org, new-user, rtl-long-names, flaky-network) or scenario file instead of signing in.
    #[arg(long, conflicts_with = "graph")]
    scenario: Option<String>,
    /// Connect to your Microsoft Teams account through Microsoft Graph (the default when --scenario is omitted).
    #[arg(long)]
    graph: bool,
    /// Another app registration's client id; without it, your saved profile or Hallway's built-in registration (docs/graph.md).
    #[arg(long, env = "HALLWAY_CLIENT_ID")]
    client_id: Option<String>,
    /// Tenant id or domain; `organizations` by default.
    #[arg(long, env = "HALLWAY_TENANT")]
    tenant: Option<String>,
    /// Open the control channel, on this port or the default one (7990, or the next free one).
    #[arg(long, num_args = 0..=1, default_missing_value = "0")]
    control: Option<u16>,
    /// Use this control token instead of making one (or set HALLWAY_CONTROL_TOKEN).
    #[arg(long)]
    control_token: Option<String>,
    /// Colour theme: terminal (the terminal's own colours), or a theme id such as solarized-dark,
    /// catppuccin-mocha, nord. Kept in the settings file, like `appearance.set`.
    #[arg(long)]
    theme: Option<String>,
    /// How pictures show: auto (from the terminal), kitty, sixel, blocks or off.
    #[arg(long, default_value = "auto")]
    images: String,
    /// Leave the mouse to the terminal: selecting text needs no modifier, but clicks do nothing
    /// here and the wheel arrives as arrow keys. With the mouse on (the default), select text
    /// with Shift (Option on macOS) held.
    #[arg(long)]
    no_mouse: bool,
}

fn main() {
    let args = Args::parse();
    if let Err(e) = run(args) {
        leave_terminal();
        eprintln!("hallway-tui: {e}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), String> {
    let (mut manager, mut host, _) = hallway_settings::manager::AccountManager::start(hallway_settings::manager::LaunchOptions {
        scenario: args.scenario,
        client_id: args.client_id,
        tenant: args.tenant,
        theme: args.theme,
        wake: None,
    })?;
    let server = match args.control {
        Some(port) => {
            let s = hallway_control::start((port != 0).then_some(port), args.control_token, || {}).map_err(|e| format!("control channel: {e}"))?;
            match &s.token_path {
                Some(p) => eprintln!("hallway: control channel on 127.0.0.1:{}; token in {}", s.port, p.display()),
                None => eprintln!("hallway: control channel on 127.0.0.1:{} (token you chose)", s.port),
            }
            Some(s)
        }
        None => None,
    };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if hallway_engine::in_caught_execute() {
            return;
        }
        leave_terminal();
        previous(info);
    }));
    let asked = enter_terminal(args.images == "auto", !args.no_mouse)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout())).map_err(|e| e.to_string())?;
    let mode = match args.images.as_str() {
        // What the terminal says it draws; failing that, what its environment suggests.
        "auto" => match asked {
            Some(m @ (ImageMode::Kitty | ImageMode::Sixel)) => m,
            Some(_) => match ImageMode::detect(|k| std::env::var(k).ok()) {
                ImageMode::Kitty | ImageMode::Sixel => ImageMode::Blocks,
                m => m,
            },
            None => ImageMode::detect(|k| std::env::var(k).ok()),
        },
        other => ImageMode::parse(other).ok_or_else(|| format!("--images: unknown mode `{other}` (auto, kitty, sixel, blocks or off)"))?,
    };
    let mut overlay = Overlay { mode, ..Overlay::default() };
    let mut alerts = Alerts::default();
    let notifier = pick_notifier(manager.settings.prefs().notifications.via.as_deref());
    host.session.set_notification_delivery(notifier.as_ref().map(|n| n.name()).map_err(Clone::clone));
    alerts.notifier = notifier.ok();
    let result = event_loop(&mut terminal, &mut host, server.as_ref(), &mut overlay, &mut manager, &mut alerts);
    overlay.forget();
    manager.shutdown(&mut host);
    leave_terminal();
    result
}

/// A cell's size in pixels, from the terminal; 8 × 16 when it doesn't say.
fn cell_pixels() -> (u16, u16) {
    match crossterm::terminal::window_size() {
        Ok(w) if w.columns > 0 && w.rows > 0 && w.width > 0 && w.height > 0 => ((w.width / w.columns).max(1), (w.height / w.rows).max(1)),
        _ => (8, 16),
    }
}

/// A picture as placed: its id, its size in cells (columns, rows it takes) and its badge.
type SentKey = (String, u16, u16, Option<Badge>);

/// Pictures drawn over the half blocks with the kitty protocol or sixel, redrawn only when they
/// move (or, for sixel, which text overwrites, when anything may have changed).
#[derive(Default)]
struct Overlay {
    mode: ImageMode,
    shown: Vec<Placement>,
    revision: u64,
    /// Kitty image numbers by picture id, size in cells and badge, with which picture was sent
    /// under each and its transmitted pixel dimensions (so cache hits skip resampling). A photo
    /// that comes back changed is sent under a new number and the old image deleted (sending again
    /// under the same number loses it in some terminals and multiplexers), so the terminal holds
    /// one image per picture on screen.
    sent: std::collections::HashMap<SentKey, (u32, usize, u32, u32)>,
    /// The picture of someone with no photo, made once for the colours it is in.
    blank: Option<([u8; 3], [u8; 3], std::sync::Arc<hallway_engine::images::Picture>)>,
    /// The last kitty image number used.
    last_image: u32,
    /// How far the panes are scrolled, and what the mouse can reach, as last drawn.
    scroll: hallway_tui::mouse::Scroll,
    hits: hallway_tui::mouse::Hits,
    /// The pictures last shown, so one that changed under the same placement is sent again.
    pictures: Vec<usize>,
}

impl Overlay {
    fn show(
        &mut self,
        placements: &[Placement],
        cell: (u16, u16),
        revision: u64,
        get: &dyn Fn(&str) -> Option<std::sync::Arc<hallway_engine::images::Picture>>,
    ) {
        // Which pictures they are: a photo asked for again comes back as a new one.
        let pictures: Vec<usize> = placements.iter().map(|p| get(&p.id).map_or(0, |pic| std::sync::Arc::as_ptr(&pic).addr())).collect();
        let moved = placements != self.shown.as_slice() || pictures != self.pictures;
        let sixel_stale = self.mode == ImageMode::Sixel && revision != self.revision;
        if !moved && !sixel_stale {
            return;
        }
        let mut out = String::new();
        match self.mode {
            ImageMode::Kitty => {
                out.push_str(KITTY_CLEAR);
                for p in placements {
                    let Some(pic) = get(&p.id) else { continue };
                    let which = std::sync::Arc::as_ptr(&pic).addr();
                    let key = (p.id.clone(), p.cols, p.total, p.badge.clone());
                    let (image, width, height) = match self.sent.get(&key) {
                        Some(&(image, sent, w, h)) if sent == which => (image, w, h),
                        old => {
                            if let Some(&(gone, ..)) = old {
                                out.push_str(&kitty_delete(gone));
                            }
                            let sized = scaled(&pic, p, cell);
                            self.last_image = self.last_image.saturating_add(1);
                            out.push_str(&kitty_transmit(self.last_image, &sized));
                            self.sent.insert(key, (self.last_image, which, sized.width, sized.height));
                            (self.last_image, sized.width, sized.height)
                        }
                    };
                    out.push_str(&kitty_place_sized(image, width, height, p));
                }
            }
            ImageMode::Sixel => {
                for p in placements {
                    if let Some(pic) = get(&p.id) {
                        out.push_str(&sixel(&scaled(&pic, p, cell), p, cell));
                    }
                }
            }
            ImageMode::Blocks | ImageMode::Text => {}
        }
        if !out.is_empty() {
            use std::io::Write;
            let mut so = stdout().lock();
            let _ = so.write_all(out.as_bytes());
            let _ = so.flush();
        }
        self.shown = placements.to_vec();
        self.pictures = pictures;
        self.revision = revision;
    }

    /// The picture of someone with no photo, in the sidebar's colours: the same one each time,
    /// so it is sent to the terminal once.
    fn blank_for(&mut self, tokens: &Tokens) -> std::sync::Arc<hallway_engine::images::Picture> {
        let (back, fore) = (pixels(tokens.dim), pixels(tokens.sidebar.unwrap_or(ratatui::style::Color::White)));
        match &self.blank {
            Some((b, f, pic)) if *b == back && *f == fore => pic.clone(),
            _ => {
                let pic = std::sync::Arc::new(no_photo(back, fore));
                self.blank = Some((back, fore, pic.clone()));
                pic
            }
        }
    }

    /// Free what the terminal stored, on the way out.
    fn forget(&self) {
        if self.mode == ImageMode::Kitty {
            use std::io::Write;
            let _ = stdout().lock().write_all(KITTY_FORGET.as_bytes());
        }
    }
}

/// The picture at the pixel size its cells show it, so a large one isn't sent whole.
fn scaled(p: &hallway_engine::images::Picture, pl: &Placement, cell: (u16, u16)) -> hallway_engine::images::Picture {
    let w = (u32::from(pl.cols) * u32::from(cell.0)).min(p.width).max(1);
    let h = (u32::from(pl.total) * u32::from(cell.1)).min(p.height).max(1);
    let rgba = resample(p, w, h).into_iter().flatten().collect();
    let mut sized = hallway_engine::images::Picture { width: w, height: h, rgba };
    // Slightly rounded, as on the desktop: a fifth of a photo's side, at most half a cell's height.
    round_corners(&mut sized, (f64::from(w.min(h)) * 0.2).min(f64::from(cell.1) * 0.5));
    if let Some(b) = &pl.badge {
        paint_badge(&mut sized, b);
    }
    sized
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    host: &mut Host,
    server: Option<&hallway_control::Server>,
    overlay: &mut Overlay,
    manager: &mut hallway_settings::manager::AccountManager,
    alerts: &mut Alerts,
) -> Result<(), String> {
    // What was last drawn: the session's revision and the terminal's size. Nothing new, nothing
    // drawn (the terminal keeps showing it).
    let mut drawn: Option<(u64, (u16, u16))> = None;
    loop {
        if manager.tick(host) {
            drawn = None;
        }
        let size = terminal.size().map(|s| (s.width, s.height)).unwrap_or((120, 32));
        let now = (host.session.revision(), size);
        if drawn != Some(now) {
            drawn = Some(now);
            draw_once(terminal, host, overlay)?;
        }
        // Look often while the provider or sign-in is active (or agents may call), rest otherwise.
        let wait = if host.working() || manager.signing_in() || server.is_some() { TICK } else { IDLE };
        if event::poll(wait).map_err(|e| e.to_string())? {
            match event::read().map_err(|e| e.to_string())? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    // A refused command is already on the notice line: not a reason to stop.
                    if let Some(key) = hallway_tui::key_of(key)
                        && press(host, key) == Ok(true)
                    {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::Moved => {
                        if overlay.scroll.set_hover(&overlay.hits, Some((m.column, m.row))) {
                            drawn = None;
                        }
                    }
                    _ => {
                        let gesture = match m.kind {
                            MouseEventKind::Down(MouseButton::Left) => Some(Gesture::Click),
                            MouseEventKind::Down(MouseButton::Right) => Some(Gesture::RightClick),
                            MouseEventKind::ScrollUp => Some(Gesture::WheelUp),
                            MouseEventKind::ScrollDown => Some(Gesture::WheelDown),
                            _ => None,
                        };
                        if let Some(g) = gesture {
                            if let Err(e) = mouse(host, &overlay.hits, &mut overlay.scroll, g, m.column, m.row) {
                                let _ = host.execute("notice.show", &serde_json::json!({"text": e}));
                            }
                            // Scrolling changes nothing in the session: draw it here.
                            drawn = None;
                        }
                    }
                },
                // The person switched to another window, or back.
                e @ (Event::FocusGained | Event::FocusLost) => {
                    if matches!(e, Event::FocusLost) && overlay.scroll.set_hover(&overlay.hits, None) {
                        drawn = None;
                    }
                    let _ = host.execute("app.window", &serde_json::json!({"focused": matches!(e, Event::FocusGained)}));
                }
                // Drawn again below with the new size.
                _ => drawn = None,
            }
        }
        if let Some(server) = server {
            let mut quit = false;
            for req in server.requests.try_iter() {
                req.started.store(true, std::sync::atomic::Ordering::SeqCst);
                let outcome = answer(host, &req.method, &req.params, size);
                quit |= outcome.as_ref().is_ok_and(|v| v.get("quit") == Some(&serde_json::Value::Bool(true)));
                let _ = req.reply.send(hallway_control::reply(outcome));
            }
            if quit {
                return Ok(());
            }
        }
        host.settle();
        for url in host.session.take_opened() {
            if let Err(e) = open_link(&url) {
                let _ = host.execute("notice.show", &serde_json::json!({"text": format!("couldn't open {url}: {e}")}));
            }
        }
        for text in host.session.take_copied() {
            copy_osc52(&text);
        }
        alerts.deliver(host);
    }
}

/// Notifications in the terminal app, and the unread badge in the terminal's title.
#[derive(Default)]
struct Alerts {
    notifier: Option<Box<dyn hallway_notify::Notifier>>,
    /// Whether the last one showed, so a change is said once.
    delivered: Option<bool>,
    badge: Option<usize>,
}

impl Alerts {
    fn deliver(&mut self, host: &mut Host) {
        let waiting = host.session.take_notifications();
        if let Some(n) = self.notifier.as_mut() {
            for w in waiting {
                let note = hallway_notify::Note {
                    key: w.conversation.to_string(),
                    title: w.title,
                    body: w.body,
                    sound: w.sound,
                    action_label: w.action_label,
                    action_url: w.action_url,
                };
                let outcome = n.show(&note);
                if self.delivered != Some(outcome.is_ok()) {
                    self.delivered = Some(outcome.is_ok());
                    host.session.set_notification_delivery(outcome.map(|()| n.name()));
                }
            }
            // The desktop's notifications report clicks; open what was clicked or launch Join URL.
            for click in n.clicked_actions() {
                match click {
                    hallway_notify::Click::Conversation(conversation) => {
                        let _ = host.execute("nav.select", &serde_json::json!({"conversation": conversation}));
                    }
                    hallway_notify::Click::OpenUrl(url) => {
                        if let Err(e) = open_link(&url) {
                            let _ = host.execute("notice.show", &serde_json::json!({"text": format!("couldn't open {url}: {e}")}));
                        }
                    }
                }
            }
        }
        let badge = host.session.view().badge;
        if self.badge != Some(badge) {
            self.badge = Some(badge);
            let title = if badge > 0 { format!("({badge}) Hallway") } else { "Hallway".into() };
            let _ = execute!(stdout(), crossterm::terminal::SetTitle(title));
        }
    }
}

/// Where the terminal app shows notifications (`[notifications] via`): the terminal's own
/// (works over SSH), the desktop's, or the bell. "auto" takes the terminal's when it has them,
/// else the desktop's when there is a desktop session here, else the bell.
fn pick_notifier(via: Option<&str>) -> Result<Box<dyn hallway_notify::Notifier>, String> {
    use hallway_notify::terminal::{Protocol, Terminal, detect};
    let (found, tmux) = detect(|k| std::env::var(k).ok());
    let term = |p: Protocol| -> Box<dyn hallway_notify::Notifier> { Box::new(Terminal::new(p, tmux, stdout())) };
    match via.unwrap_or("auto") {
        "terminal" => Ok(term(found.unwrap_or(Protocol::Bell))),
        "bell" => Ok(term(Protocol::Bell)),
        "desktop" => hallway_notify::native(),
        "auto" => Ok(match found {
            Some(p) => term(p),
            None => hallway_notify::native().unwrap_or_else(|_| term(Protocol::Bell)),
        }),
        other => Err(format!("[notifications] via = \"{other}\" isn't one: auto, terminal, desktop or bell")),
    }
}

/// Draw the view once, with its pictures.
fn draw_once(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>, host: &Host, overlay: &mut Overlay) -> Result<(), String> {
    {
        let view = host.session.view();
        // The terminal's own colours unless a colour theme is chosen.
        let tokens = &Tokens::for_theme(view.appearance.theme.as_deref());
        let cell = cell_pixels();
        let session = &host.session;
        let blank = overlay.blank_for(tokens);
        let get = |id: &str| if id == NO_PHOTO { Some(blank.clone()) } else { session.image(id) };
        let pics = Pictures {
            mode: overlay.mode,
            get: &get,
            cell,
            placements: std::cell::RefCell::new(Vec::new()),
            mouse: hallway_tui::mouse::Hits::new(overlay.scroll.clone()),
        };
        {
            use std::io::Write;
            let _ = stdout().lock().write_all(SYNC_BEGIN.as_bytes());
        }
        let drawn = terminal.draw(|f| draw_with(f, &view, tokens, &pics)).map_err(|e| e.to_string());
        if let Ok(completed) = &drawn {
            overlay.show(&pics.placements.into_inner(), cell, session.revision(), &get);
            let mut so = stdout().lock();
            hallway_tui::write_hyperlinks(&mut so, completed.buffer, &pics.mouse.hyperlinks.borrow());
        }
        {
            use std::io::Write;
            let mut so = stdout().lock();
            let _ = so.write_all(SYNC_END.as_bytes());
            let _ = so.flush();
        }
        drawn.map(|_| ())?;
        overlay.scroll.drawn(&view, &pics.mouse.room.borrow());
        overlay.hits = pics.mouse;
    }
    Ok(())
}

/// Hand an `https://` or `msteams://` link to the system's opener (the browser, or the installed
/// Teams app), falling back from `msteams://` to `https://` on failure.
fn open_link(url: &str) -> Result<(), String> {
    hallway_net::open_url(url)
}

/// Copy `text` to the terminal's clipboard via OSC 52 (works locally and over SSH without
/// spawning a subprocess).
fn copy_osc52(text: &str) {
    use std::io::Write;
    let encoded = b64_encode(text.as_bytes());
    let mut so = stdout().lock();
    let _ = write!(so, "\x1b]52;c;{encoded}\x07");
    let _ = so.flush();
}

fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = usize::from(chunk[0]);
        let b1 = usize::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = usize::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}
