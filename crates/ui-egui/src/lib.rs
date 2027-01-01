//! The desktop front-end. [`ChatApp`] draws [`hallway_engine::View`] with egui and turns
//! keys and clicks into commands; every decision (order, wording, what is unread) is the
//! engine's, exactly as in the terminal. Keys go through the shared keymap
//! (`hallway_automation::keys`), so a shortcut works the same in both front-ends and over
//! the control channel.
//!
//! Panels change nothing themselves: a click becomes a command run through the session
//! (AGENTS.md rule 14). The focused pane holds egui's focus, so screen readers follow it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod brand;
mod composer;
mod draw;
pub mod fonts;
mod keys;
mod markdown;
mod markup;
mod settings;
mod theme;

use base64::Engine;
use hallway_automation::keys::{KeyEvent, press};
use hallway_automation::{Host, dispatch};
use hallway_engine::Focus;
use serde_json::{Value, json};

pub use brand::{app_icon, app_icon_with_badge};
pub use draw::{Actions, draw};
pub use hallway_notify::IconBadge;
pub use keys::key_of;
pub use theme::{Theme, contrast};

#[cfg(not(target_arch = "wasm32"))]
type UrlOpener = Box<dyn FnMut(&str) -> Result<(), String>>;

/// The app: a host, and how it looks.
pub struct ChatApp {
    pub host: Host,
    pub dark: bool,
    /// Follow `ctx.system_theme()` when the person's theme is "auto" and `--dark` wasn't forced.
    pub follow_system: bool,
    /// Reserve a themed top bar on macOS where the transparent titlebar overlays the window.
    pub macos_titlebar: bool,
    /// The theme egui's own widgets were last given, and whether it followed the OS theme.
    applied: Option<(&'static str, bool)>,
    /// Set when a key asked to quit.
    pub quit: bool,
    /// Pictures uploaded to the GPU, by image id.
    /// Uploaded pictures, by id, with which picture each is (a photo asked for again comes
    /// back as a new one, uploaded again).
    textures: std::collections::HashMap<String, (usize, egui::TextureHandle)>,
    /// Files dropped on a browser window, waiting to be read.
    #[cfg(target_arch = "wasm32")]
    dropped: Vec<egui::DroppedFileHandle>,
    /// Whether the window had focus and showed, as last told to the engine (`app.window`).
    window: Option<(bool, bool)>,
    /// Where notifications show (`set_notifier`); none until the app says.
    notifier: Option<Box<dyn hallway_notify::Notifier>>,
    /// Whether the last notification showed, so a change is said once.
    delivered: Option<bool>,
    /// The window's own title, the count last put in front of it, and the icon badge last applied.
    pub title: String,
    badge: Option<usize>,
    icon_badge: Option<IconBadge>,
    /// Optional native OS file picker invoked by the composer's Attach button (desktop binary only).
    #[cfg(not(target_arch = "wasm32"))]
    file_picker: Option<Box<dyn FnMut() -> Vec<std::path::PathBuf>>>,
    /// Optional native OS URL launcher (desktop binary uses xdg-open / open / rundll32 so both
    /// `https://` and `msteams://` work without needing eframe's `webbrowser` feature).
    #[cfg(not(target_arch = "wasm32"))]
    url_opener: Option<UrlOpener>,
    /// Sequence counter for naming clipboard-pasted screenshots (`pasted-image-1.png`, …).
    paste_seq: u64,
}

impl ChatApp {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            dark: false,
            follow_system: false,
            macos_titlebar: false,
            applied: None,
            quit: false,
            textures: std::collections::HashMap::new(),
            #[cfg(target_arch = "wasm32")]
            dropped: Vec::new(),
            window: None,
            notifier: None,
            delivered: None,
            title: "Hallway".into(),
            badge: None,
            // The initial window icon is built unbadged (`app_icon()`), so avoid re-rendering on
            // frame 1 when there is nothing unread.
            icon_badge: Some(IconBadge::None),
            #[cfg(not(target_arch = "wasm32"))]
            file_picker: None,
            #[cfg(not(target_arch = "wasm32"))]
            url_opener: None,
            paste_seq: 0,
        }
    }

    /// Clear cached GPU textures and window badge when switching or signing out of an account.
    pub fn reset_account_cache(&mut self) {
        self.textures.clear();
        self.badge = None;
        self.icon_badge = None;
    }

    /// Install a native file picker for the composer's Attach button (used by the desktop binary).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_file_picker(&mut self, picker: impl FnMut() -> Vec<std::path::PathBuf> + 'static) {
        self.file_picker = Some(Box::new(picker));
    }

    /// Install a native URL launcher (`https://` and `msteams://`) used by the desktop binary.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_url_opener(&mut self, opener: impl FnMut(&str) -> Result<(), String> + 'static) {
        self.url_opener = Some(Box::new(opener));
    }

    /// Open `url` through the installed native launcher (desktop) or `ctx.open_url` (web/tests).
    fn open_external_url(&mut self, ctx: &egui::Context, url: String) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(opener) = self.url_opener.as_mut() {
            if let Err(e) = opener(&url) {
                let _ = self.host.execute("notice.show", &json!({"text": format!("Couldn't open {url}: {e}")}));
            }
            return;
        }
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }

    /// The colours: the theme the person chose, or ours, light or dark as `dark` says (the
    /// system's preference or `--dark`).
    pub fn theme(&self) -> Theme {
        Theme::from_palette(self.host.session.appearance().palette(self.dark))
    }

    /// Input and the provider, before drawing.
    pub fn logic(&mut self, ctx: &egui::Context) {
        let follow_os = self.follow_system && self.host.session.appearance().theme.is_none();
        if follow_os && let Some(sys) = ctx.system_theme() {
            self.dark = sys == egui::Theme::Dark;
        }
        let palette = self.host.session.appearance().palette(self.dark);
        let key = (palette.id, follow_os);
        if self.applied != Some(key) {
            let pref = if follow_os {
                egui::ThemePreference::System
            } else if palette.dark {
                egui::ThemePreference::Dark
            } else {
                egui::ThemePreference::Light
            };
            self.theme().apply_with_preference(ctx, pref);
            self.applied = Some(key);
        }
        // Files dropped on the window stage inside the focused composer (or main composer) so the
        // person can preview images, add a caption, or remove a mistaken drop before sending.
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for f in dropped {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let params = hallway_automation::file_params(f.path());
                self.stage_attachment(params);
            }
            #[cfg(target_arch = "wasm32")]
            self.dropped.push(f);
        }
        // Away from the window, messages wait unread and checks for new ones slow down.
        let window = ctx.input(|i| (i.focused, !i.viewport().minimized.unwrap_or(false)));
        if self.window != Some(window) {
            self.window = Some(window);
            let _ = self.host.execute("app.window", &json!({"focused": window.0, "visible": window.1}));
        }
        let egui_typing = matches!(self.host.session.focus(), Focus::Settings | Focus::SignIn) && ctx.egui_wants_keyboard_input();
        let events = ctx.input(|i| i.events.clone());
        // An open menu takes the keys (Esc closes it, arrows move in it): the keymap waits.
        let menu_open = egui::Popup::is_any_open(ctx);
        for e in events {
            if menu_open && matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)) {
                continue;
            }
            if egui_typing {
                // Let native egui TextEdit widgets inside Settings handle typing, paste, and selection.
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = e
                    && self.host.session.focus() == Focus::Settings
                {
                    let _ = self.host.execute("settings.close", &json!({}));
                }
                continue;
            }
            match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    // Ctrl+C / Cmd+C with a composer selection copies instead of quitting.
                    let is_copy_chord = key == egui::Key::C && (modifiers.ctrl || modifiers.command) && !modifiers.shift && !modifiers.alt;
                    if is_copy_chord && self.has_composer_selection() {
                        let _ = self.host.execute("composer.copy", &json!({}));
                        continue;
                    }
                    if let Some(k) = key_of(key, modifiers)
                        && press(&mut self.host, k) == Ok(true)
                    {
                        self.quit = true;
                    }
                }
                egui::Event::Text(t) => {
                    for c in t.chars() {
                        let _ = press(&mut self.host, KeyEvent::char(c));
                    }
                }
                egui::Event::Copy => {
                    if matches!(self.host.session.focus(), Focus::Composer | Focus::Thread) {
                        let _ = self.host.execute("composer.copy", &json!({}));
                    }
                }
                egui::Event::Cut => {
                    if matches!(self.host.session.focus(), Focus::Composer | Focus::Thread) {
                        let _ = self.host.execute("composer.cut", &json!({}));
                    }
                }
                egui::Event::Paste(t) => self.paste(&t),
                egui::Event::PasteImage(img) => self.paste_image(&img),
                _ => {}
            }
        }
        self.host.settle();
        for url in self.host.session.take_opened() {
            self.open_external_url(ctx, url);
        }
        for text in self.host.session.take_copied() {
            ctx.copy_text(text);
        }
        self.deliver(ctx);
    }

    /// Show notifications here: the desktop's or the browser's, or why there are none.
    pub fn set_notifier(&mut self, notifier: Result<Box<dyn hallway_notify::Notifier>, String>) {
        let delivery = notifier.as_ref().map(|n| n.name()).map_err(Clone::clone);
        self.host.session.set_notification_delivery(delivery);
        self.notifier = notifier.ok();
    }

    /// Hand the engine's notifications to the notifier, open what the person clicked, and keep
    /// the unread badge in the window title.
    fn deliver(&mut self, ctx: &egui::Context) {
        let waiting = self.host.session.take_notifications();
        let mut clicks = Vec::new();
        if let Some(n) = self.notifier.as_mut() {
            if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { .. } | egui::Event::PointerButton { .. }))) {
                n.on_input();
            }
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
                    self.host.session.set_notification_delivery(outcome.map(|()| n.name()));
                }
            }
            clicks = n.clicked_actions();
        }
        for click in clicks {
            match click {
                hallway_notify::Click::Conversation(conversation) => {
                    let _ = self.host.execute("nav.select", &json!({"conversation": conversation}));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                hallway_notify::Click::OpenUrl(url) => {
                    self.open_external_url(ctx, url);
                }
            }
        }
        let view = self.host.session.view_arc();
        let badge = view.badge;
        if self.badge != Some(badge) {
            self.badge = Some(badge);
            let title = if badge > 0 { format!("({badge}) {}", self.title) } else { self.title.clone() };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
        let icon_badge = IconBadge::from_counts(badge, view.has_unread);
        if self.icon_badge != Some(icon_badge) {
            self.icon_badge = Some(icon_badge);
            #[cfg(not(target_arch = "wasm32"))]
            {
                let icon = std::sync::Arc::new(brand::app_icon_with_badge(icon_badge));
                ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(icon)));
            }
        }
    }

    /// The window title with the unread badge, as `deliver` last set it.
    pub fn badge(&self) -> usize {
        self.badge.unwrap_or(0)
    }

    /// The desktop app icon badge state (`None`, `Dot`, or `Count(n)`), as `deliver` last set it.
    pub fn icon_badge(&self) -> IconBadge {
        self.icon_badge.unwrap_or_default()
    }

    /// Upload the pictures the view says are ready and the GPU doesn't have yet, and leave the
    /// textures where drawing finds them (`draw::Pictures`).
    fn upload_pictures(&mut self, ctx: &egui::Context, view: &hallway_engine::View) {
        let mut found = std::collections::HashMap::new();
        let mut ready: Vec<String> = Vec::new();
        for m in draw::messages_of(view) {
            ready.extend(m.images.iter().filter(|i| matches!(i.state, hallway_engine::ImageState::Ready { .. })).map(|i| i.id.to_string()));
            ready.extend(
                m.previews
                    .iter()
                    .filter_map(|p| p.image.as_ref())
                    .filter(|i| matches!(i.state, hallway_engine::ImageState::Ready { .. }))
                    .map(|i| i.id.to_string()),
            );
            ready.extend(m.reactions.iter().filter_map(|r| r.picture.as_ref()).map(ToString::to_string));
            ready.extend(m.avatar.photo.iter().map(ToString::to_string));
        }
        ready.extend(view.sidebar.sections.iter().flat_map(|s| &s.rows).filter_map(|r| r.avatar.as_ref()?.photo.as_ref()).map(ToString::to_string));
        if let Some(b) = &view.browser {
            ready.extend(b.rows.iter().filter_map(|r| r.avatar.as_ref()?.photo.as_ref()).map(ToString::to_string));
        }
        ready.extend(view.viewer.iter().map(|i| i.id.to_string()));
        if let Some(c) = &view.composer {
            ready.extend(c.attachments.iter().filter_map(|a| a.preview_image.as_ref()).map(ToString::to_string));
        }
        if let Some(t) = &view.thread {
            ready.extend(t.composer.attachments.iter().filter_map(|a| a.preview_image.as_ref()).map(ToString::to_string));
        }
        {
            for id in ready {
                if let Some(p) = self.host.session.image(&id) {
                    let which = std::sync::Arc::as_ptr(&p).addr();
                    if self.textures.get(&id).is_none_or(|(w, _)| *w != which) {
                        let size = [usize::try_from(p.width).unwrap_or(0), usize::try_from(p.height).unwrap_or(0)];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, &p.rgba);
                        self.textures.insert(id.clone(), (which, ctx.load_texture(format!("picture:{id}"), color, egui::TextureOptions::LINEAR)));
                    }
                }
                if let Some((_, t)) = self.textures.get(&id) {
                    found.insert(id, (t.id(), t.size_vec2()));
                }
            }
        }
        // A picture no longer shown gives its texture back; shown again, it is uploaded again.
        // Kept, every picture of every conversation opened stays on the GPU.
        self.textures.retain(|id, _| found.contains_key(id));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(draw::PICTURES), std::sync::Arc::new(found)));
    }

    fn has_composer_selection(&self) -> bool {
        let view = self.host.session.view_arc();
        match view.focus {
            Focus::Composer => view.composer.as_ref().is_some_and(|c| c.anchor.is_some()),
            Focus::Thread => view.thread.as_ref().is_some_and(|t| t.composer.anchor.is_some()),
            _ => false,
        }
    }

    /// Stage a dropped or picked file in the focused composer (keeping thread focus if in a thread,
    /// otherwise moving focus to the main composer so the attachment tray and caption box appear).
    fn stage_attachment(&mut self, params: Result<Value, String>) {
        let outcome = params.and_then(|p| {
            if !matches!(self.host.session.focus(), Focus::Composer | Focus::Thread) {
                self.host.execute("focus.set", &json!({"pane": "composer"}))?;
            }
            self.host.execute("composer.attach", &p)
        });
        if let Err(e) = outcome {
            let _ = self.host.execute("notice.show", &json!({"text": e}));
        }
    }

    /// Encode a clipboard image to PNG and stage it in the focused composer (sent inline via
    /// Graph `hostedContents` when <= 3 MB, or as a file attachment when larger).
    fn paste_image(&mut self, image: &egui::ColorImage) {
        let [w, h] = image.size;
        if w == 0 || h == 0 {
            return;
        }
        let (Ok(w32), Ok(h32)) = (u32::try_from(w), u32::try_from(h)) else { return };
        let mut rgba = Vec::with_capacity(w * h * 4);
        for p in &image.pixels {
            rgba.extend_from_slice(&p.to_srgba_unmultiplied());
        }
        let mut png = Vec::new();
        if let Err(e) = craft_png::write_8bit(&mut png, w32, h32, craft_png::Layout::Rgba, &rgba) {
            let _ = self.host.execute("notice.show", &json!({"text": format!("could not encode pasted image: {e:?}")}));
            return;
        }
        self.paste_seq += 1;
        let name = format!("pasted-image-{}.png", self.paste_seq);
        let data = base64::engine::general_purpose::STANDARD.encode(&png);
        self.stage_attachment(Ok(json!({"name": name, "data": data})));
    }

    /// Files dropped on a browser window since the last call, for the web app to read.
    #[cfg(target_arch = "wasm32")]
    pub fn take_dropped(&mut self) -> Vec<egui::DroppedFileHandle> {
        std::mem::take(&mut self.dropped)
    }

    /// Stage a file the web app read: its name and bytes.
    pub fn share_bytes(&mut self, name: &str, bytes: &[u8]) {
        self.stage_attachment(Ok(json!({"name": name, "data": base64::engine::general_purpose::STANDARD.encode(bytes)})));
    }

    /// Pasted text goes where typing would: the switcher's query, or a composer (the main one
    /// when the sidebar or timeline has focus). Ctrl+C is copy here, not quit as in the
    /// terminal: egui turns it into `Event::Copy`, and Ctrl+Q quits.
    fn paste(&mut self, text: &str) {
        let outcome = match self.host.session.focus() {
            Focus::QuickSwitcher => {
                let query = self.host.session.view_arc().quick_switcher.as_ref().map(|s| s.query.clone()).unwrap_or_default();
                self.host.execute("quickSwitch.setQuery", &json!({"query": query + text}))
            }
            Focus::Search => {
                let query = self.host.session.view_arc().search.as_ref().map(|s| s.query.clone()).unwrap_or_default();
                self.host.execute("search.setQuery", &json!({"query": query + text}))
            }
            Focus::Browser => {
                let query = self.host.session.view_arc().browser.as_ref().map(|b| b.query.clone()).unwrap_or_default();
                self.host.execute("browse.setQuery", &json!({"query": query + text}))
            }
            Focus::Composer | Focus::Thread => self.host.execute("composer.paste", &json!({"text": text})),
            // Nothing to paste into here (Settings TextEdit widgets receive Paste directly from egui).
            Focus::Viewer | Focus::Document | Focus::Profile | Focus::Pinned | Focus::ChannelDetails | Focus::Settings | Focus::SignIn => {
                Ok(Value::Null)
            }
            Focus::Picker => {
                let query = self.host.session.view_arc().picker.as_ref().map(|p| p.query.clone()).unwrap_or_default();
                self.host.execute("picker.setQuery", &json!({"query": query + text}))
            }
            Focus::Status => {
                let draft = self.host.session.view_arc().status_editor.as_ref().map(|s| s.text.clone()).unwrap_or_default();
                self.host.execute("status.setDraft", &json!({"text": draft + text}))
            }
            Focus::ChannelRename => {
                let draft = self.host.session.view_arc().channel_rename.as_ref().map(|r| r.text.clone()).unwrap_or_default();
                self.host.execute("channel.renameSetText", &json!({"text": draft + text}))
            }
            Focus::Sidebar | Focus::Timeline | Focus::Reader => {
                self.host.execute("focus.set", &json!({"pane": "composer"})).and_then(|_| self.host.execute("composer.paste", &json!({"text": text})))
            }
        };
        if let Err(e) = outcome {
            let _ = self.host.execute("notice.show", &json!({"text": e}));
        }
    }

    /// Draw, then run what the pointer asked for.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let view = self.host.session.view_arc();
        self.upload_pictures(ui.ctx(), &view);
        let theme = self.theme();
        if self.macos_titlebar {
            egui::Panel::top("macos-titlebar").exact_size(28.0).frame(egui::Frame::new().fill(theme.sidebar).stroke(egui::Stroke::NONE)).show(
                ui,
                |ui| {
                    let rect = ui.max_rect();
                    let r = ui.interact(rect, ui.scope_id().with("drag"), egui::Sense::click_and_drag());
                    if r.drag_started_by(egui::PointerButton::Primary) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if r.double_clicked() {
                        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    }
                    ui.painter().hline(rect.left()..=rect.right(), rect.bottom(), egui::Stroke::new(1.0, theme.rule));
                },
            );
        }
        let mut actions = Actions::new();
        draw(ui, &view, &theme, &mut actions);
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            let target = if view.focus == Focus::Thread {
                view.thread.as_ref().map(|t| t.title.as_str()).unwrap_or("thread")
            } else {
                view.composer.as_ref().map(|c| c.target.as_str()).unwrap_or("current conversation")
            };
            composer::draw_drop_overlay(ui.ctx(), target, &theme);
        }
        if ui.ctx().will_discard() {
            return;
        }
        let any = !actions.is_empty();
        for (id, params) in actions {
            if id == "__ui.pickFile" {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(picker) = self.file_picker.as_mut() {
                    let paths = picker();
                    for path in paths {
                        let p = hallway_automation::file_params(&path);
                        self.stage_attachment(p);
                    }
                    continue;
                }
                let _ = self
                    .host
                    .execute("notice.show", &json!({"text": "Drop files or images onto the window, paste an image, or use /upload <path>."}));
                continue;
            }
            if let Err(e) = self.host.execute(&id, &params) {
                let _ = self.host.execute("notice.show", &json!({"text": e}));
            }
        }
        // Open links right on the click frame so browsers treat them as user gestures.
        let ui_ctx = ui.ctx().clone();
        for url in self.host.session.take_opened() {
            self.open_external_url(&ui_ctx, url);
        }
        for text in self.host.session.take_copied() {
            ui.ctx().copy_text(text);
        }
        if any {
            ui.ctx().request_repaint();
        }
    }
}

/// Answer an automation method the desktop answers without a frame: everything but
/// `ui.screenshot` (the app takes that from its next frame). `ui.render` gives the terminal
/// rendering of the same view, for agents that read text.
///
/// # Errors
/// As [`dispatch`].
pub fn answer(host: &mut Host, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        #[cfg(not(target_arch = "wasm32"))]
        "ui.render" => hallway_tui::answer(host, method, params, (120, 32)),
        _ => dispatch(host, method, params),
    }
}

/// A screenshot as the control channel returns it: PNG in base64, with its size.
///
/// # Errors
/// When the image cannot be encoded.
pub fn screenshot_reply(image: &egui::ColorImage, revision: u64) -> Result<Value, String> {
    let [w, h] = image.size;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for p in &image.pixels {
        rgba.extend_from_slice(&p.to_srgba_unmultiplied());
    }
    let mut png = Vec::new();
    let (w32, h32) = (u32::try_from(w).map_err(|e| e.to_string())?, u32::try_from(h).map_err(|e| e.to_string())?);
    craft_png::write_8bit(&mut png, w32, h32, craft_png::Layout::Rgba, &rgba).map_err(|e| format!("{e:?}"))?;
    Ok(json!({"width": w, "height": h, "revision": revision, "png": base64::engine::general_purpose::STANDARD.encode(png)}))
}
