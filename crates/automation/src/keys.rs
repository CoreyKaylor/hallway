//! Keys to commands, for every front-end. The keymap only chooses commands; what they do is the
//! engine's. Front-ends turn their toolkit's key events into a [`KeyEvent`]; agents name keys as
//! text ([`parse_key`]: `Ctrl+K`, `Alt+Shift+Down`, `Enter`, `a`).
//!
//! Shortcuts are a craft-keymap [`Keymap`]: the [`catalog`] of commands a key can run, each with
//! its default keys and the pane (scope) it works in, and the person's overrides from the settings
//! file. What typing in a text box does (letters, Enter to send, Backspace, Esc to leave, Up to
//! the last message) is not a shortcut: it is the box's own behaviour and stays here.

use craft_keymap::{Active, Bindable, Binding, Chord, CommandRef, Key, Keymap, Lookup, Mods, Overrides, Platform, Scope, Scopes};
use hallway_engine::{Focus, View};
use serde_json::{Value, json};

use crate::Host;

/// A key, whatever toolkit reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    F(u8),
}

/// Modifier keys held with a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyModifiers {
    pub const NONE: KeyModifiers = KeyModifiers { ctrl: false, alt: false, shift: false };
}

/// A key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyEvent {
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    /// A character typed with no modifier but Shift.
    pub fn char(c: char) -> Self {
        Self::new(KeyCode::Char(c), KeyModifiers::NONE)
    }
}

/// What a key press asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// Run these commands, in order.
    Commands(Vec<(String, Value)>),
    Quit,
    Nothing,
}

/// The binding that quits; not an engine command, so it is answered here.
pub const QUIT: &str = "app.quit";

/// The context active while a message box has the keyboard: its bindings fire while typing.
pub const MESSAGE_BOX: &str = "Message box";

/// Ctrl is the command key on every system: terminals send Ctrl on macOS too, and the desktop maps
/// ⌘ to it, so one keymap serves both front-ends.
pub const PLATFORM: Platform = Platform::Linux;

/// The pane a focus is, as a keymap scope.
pub fn panel(focus: Focus) -> &'static str {
    match focus {
        Focus::Sidebar => "Sidebar",
        Focus::Timeline => "Timeline",
        Focus::Composer => "Composer",
        Focus::Thread => "Thread",
        Focus::QuickSwitcher => "Switcher",
        Focus::Search => "Search",
        Focus::Browser => "Channels",
        Focus::Viewer => "Picture",
        Focus::Document => "Document",
        Focus::Reader => "Reader",
        Focus::Picker => "Emoji",
        Focus::Profile => "Profile",
        Focus::Pinned => "Pinned",
        Focus::Status => "Status",
        Focus::ChannelRename => "ChannelRename",
        Focus::ChannelDetails => "ChannelDetails",
        Focus::Settings => "Settings",
        Focus::SignIn => "SignIn",
    }
}

const PANELS: [Focus; 18] = [
    Focus::Sidebar,
    Focus::Timeline,
    Focus::Composer,
    Focus::Thread,
    Focus::QuickSwitcher,
    Focus::Search,
    Focus::Browser,
    Focus::Viewer,
    Focus::Document,
    Focus::Reader,
    Focus::Picker,
    Focus::Profile,
    Focus::Pinned,
    Focus::Status,
    Focus::ChannelRename,
    Focus::ChannelDetails,
    Focus::Settings,
    Focus::SignIn,
];

/// Rows PageUp and PageDown move in a long list.
const PAGE_ROWS: i64 = 20;

/// One command a key can run: id, parameters (JSON), label, home pane (`None`: anywhere) and
/// default keys (`Pane: key` for a key that works only in that pane).
type Entry = (&'static str, Option<&'static str>, &'static str, Option<&'static str>, &'static [&'static str]);

/// Every command a key can run.
const CATALOG: &[Entry] = &[
    (QUIT, None, "Quit", None, &["Ctrl+Q", "Ctrl+C"]),
    ("nav.quickSwitch", None, "Jump to a conversation", None, &["Ctrl+K"]),
    ("search.open", None, "Search", None, &["Ctrl+F"]),
    ("browse.open", Some(r#"{"kind":"channels"}"#), "Browse channels", None, &["Ctrl+Shift+L"]),
    ("browse.open", Some(r#"{"kind":"chats"}"#), "All direct messages", None, &["Ctrl+Shift+K"]),
    ("browse.open", Some(r#"{"kind":"meetings"}"#), "All meetings", None, &["Ctrl+Shift+M"]),
    ("reader.open", Some(r#"{"kind":"unreads"}"#), "Unreads", None, &["Ctrl+Shift+A"]),
    ("reader.open", Some(r#"{"kind":"threads"}"#), "Threads", None, &["Ctrl+Shift+T"]),
    ("status.open", None, "Set status", None, &["Ctrl+Shift+Y"]),
    ("call.start", None, "Start a call", None, &["Alt+Shift+C"]),
    ("call.join", Some(r#"{"fromAlert":true}"#), "Join active call alert", None, &["Alt+J"]),
    ("call.dismiss", None, "Dismiss call alert", None, &["Alt+D"]),
    ("settings.open", None, "Settings", None, &["Ctrl+,"]),
    ("account.switch", Some(r#"{"index":0}"#), "Switch to account 1", None, &["Ctrl+1"]),
    ("account.switch", Some(r#"{"index":1}"#), "Switch to account 2", None, &["Ctrl+2"]),
    ("account.switch", Some(r#"{"index":2}"#), "Switch to account 3", None, &["Ctrl+3"]),
    ("account.switch", Some(r#"{"index":3}"#), "Switch to account 4", None, &["Ctrl+4"]),
    ("account.switch", Some(r#"{"index":4}"#), "Switch to account 5", None, &["Ctrl+5"]),
    ("account.switch", Some(r#"{"index":5}"#), "Switch to account 6", None, &["Ctrl+6"]),
    ("account.switch", Some(r#"{"index":6}"#), "Switch to account 7", None, &["Ctrl+7"]),
    ("account.switch", Some(r#"{"index":7}"#), "Switch to account 8", None, &["Ctrl+8"]),
    ("account.switch", Some(r#"{"index":8}"#), "Switch to account 9", None, &["Ctrl+9"]),
    ("reader.move", Some(r#"{"delta":1}"#), "Next in the reader", Some("Reader"), &["Down", "J"]),
    ("reader.move", Some(r#"{"delta":-1}"#), "Previous in the reader", Some("Reader"), &["Up", "K"]),
    ("reader.markRead", None, "Mark read", Some("Reader"), &["R"]),
    ("reader.close", None, "Close the reader", Some("Reader"), &["Escape"]),
    ("reader.markAllRead", None, "Mark all read", Some("Reader"), &["Shift+Escape"]),
    ("reader.go", None, "Go to it", Some("Reader"), &["Enter", "O"]),
    ("sidebar.remove", None, "Remove from sidebar", Some("Sidebar"), &["Delete", "Backspace"]),
    ("channel.renameOpen", None, "Rename channel locally", Some("Sidebar"), &["F2"]),
    ("nav.next", None, "Next conversation", None, &["Alt+Down", "Sidebar: Down"]),
    ("nav.prev", None, "Previous conversation", None, &["Alt+Up", "Sidebar: Up"]),
    ("nav.nextUnread", None, "Next unread conversation", None, &["Alt+Shift+Down"]),
    ("nav.prevUnread", None, "Previous unread conversation", None, &["Alt+Shift+Up"]),
    ("focus.next", None, "Next pane", None, &["F6", "Sidebar: Tab", "Timeline: Tab"]),
    ("focus.prev", None, "Previous pane", None, &["Shift+F6", "Sidebar: Shift+Tab", "Timeline: Shift+Tab"]),
    ("app.sync", None, "Refresh", None, &["F5"]),
    ("chat.markAllRead", None, "Mark everything read", None, &["Shift+Escape", "Message box: Shift+Escape"]),
    ("focus.set", Some(r#"{"pane":"composer"}"#), "Write a message", None, &["Sidebar: Enter", "Timeline: I"]),
    ("chat.markRead", None, "Mark read", Some("Timeline"), &["Escape"]),
    ("timeline.move", Some(r#"{"delta":-1}"#), "Previous message", Some("Timeline"), &["Up"]),
    ("timeline.move", Some(r#"{"delta":1}"#), "Next message", Some("Timeline"), &["Down"]),
    ("thread.open", None, "Open the thread", Some("Timeline"), &["Enter", "T"]),
    ("react.pick", None, "Add a reaction", Some("Timeline"), &["+"]),
    ("chat.markUnread", None, "Mark unread from here", Some("Timeline"), &["U"]),
    ("chat.copyLink", None, "Copy link to message", Some("Timeline"), &["L"]),
    ("chat.open", None, "Open the picture, file or link", Some("Timeline"), &["O"]),
    ("chat.open", Some(r#"{"browser":true}"#), "Open the file or link in the browser", Some("Timeline"), &["Shift+O"]),
    ("meeting.join", None, "Join the meeting", Some("Timeline"), &["J"]),
    ("chat.retry", None, "Send again", Some("Timeline"), &["R"]),
    ("chat.discard", None, "Discard the unsent message", Some("Timeline"), &["X"]),
    ("chat.edit", None, "Edit my message", Some("Timeline"), &["E"]),
    // A Mac's "delete" key is Backspace.
    ("chat.delete", None, "Delete my message", Some("Timeline"), &["Delete", "Backspace"]),
];

fn command_ref(id: &str, params: Option<&str>) -> CommandRef {
    let params = params.and_then(|p| serde_json::from_str(p).ok()).unwrap_or(Value::Null);
    CommandRef::with_params(id, params)
}

/// The commands a key can run, with their default keys.
pub fn catalog() -> Vec<Bindable> {
    CATALOG
        .iter()
        .map(|(id, params, label, home, keys)| {
            let scope = home.and_then(Scope::new).unwrap_or_else(Scope::app);
            keys.iter().filter_map(|k| Binding::parse(k).ok()).fold(Bindable::new(command_ref(id, *params), *label, scope), Bindable::with_default)
        })
        .collect()
}

/// The keymap with the person's overrides (`Overrides::default()` for the defaults). Each pane
/// keeps its own keys: one pane's shortcut never runs in another.
pub fn keymap(overrides: Overrides) -> Keymap {
    let scopes = PANELS.iter().fold(Scopes::new(), |s, f| s.with_panel(panel(*f))).with_context(MESSAGE_BOX).with_panel_fallthrough(false);
    Keymap::new(catalog(), scopes, PLATFORM).with_overrides(overrides)
}

/// The keymap's chord for a key press, if it has one.
pub fn chord_of(key: KeyEvent) -> Option<Chord> {
    let m = key.modifiers;
    let mut mods = Mods { cmd: m.ctrl, ctrl: false, alt: m.alt, shift: m.shift };
    let key = match key.code {
        KeyCode::Char(' ') => Key::Space,
        KeyCode::Char(c) => {
            if c.is_uppercase() {
                mods.shift = true;
            }
            Key::parse(&c.to_uppercase().to_string())?
        }
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Escape,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            mods.shift = true;
            Key::Tab
        }
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Delete => Key::Delete,
        KeyCode::F(n) => Key::parse(&format!("F{n}"))?,
    };
    Some(Chord { mods, key })
}

/// The keys bound to a command as the person reads them (`Ctrl+K`), the pane in front of a key
/// that works only there.
pub fn keys_for(keymap: &Keymap, id: &str) -> Vec<String> {
    keymap
        .catalog()
        .iter()
        .filter(|b| b.command.id == id)
        .flat_map(|b| keymap.bindings(&b.command).into_iter().map(move |k| k.text(&b.scope)))
        .collect()
}

/// The keys bound to one catalog entry (a command with its parameters).
pub fn keys_for_ref(keymap: &Keymap, command: &CommandRef) -> Vec<String> {
    let home = keymap.bindable(command).map_or_else(Scope::app, |b| b.scope.clone());
    keymap.bindings(command).iter().map(|k| k.text(&home)).collect()
}

fn one(id: &str, params: Value) -> Input {
    Input::Commands(vec![(id.to_string(), params)])
}

fn plain_char(key: &KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c) if !key.modifiers.ctrl && !key.modifiers.alt => Some(c),
        _ => None,
    }
}

/// The commands `key` runs in `host`'s focus: a shortcut from the keymap when one is bound and
/// can run now, otherwise what the focused box does with the key.
pub fn input(host: &Host, key: KeyEvent) -> Input {
    let view = host.session.view();
    // A question on screen takes the keys until it is answered.
    if let Some(q) = &view.confirm {
        return match key.code {
            KeyCode::Enter => one(&q.yes, json!({"message": q.message, "confirm": true})),
            KeyCode::Esc => one(&q.no, json!({})),
            _ => Input::Nothing,
        };
    }
    if let Some(command) = shortcut(&host.keymap, &view, key) {
        if command.id == QUIT {
            return Input::Quit;
        }
        // A shortcut that can't run now (`r` with no unsent message selected) leaves the key to
        // the pane, which usually does nothing with it.
        if host.session.can_run(&command.id) {
            let params = if command.params.is_null() { json!({}) } else { command.params };
            return Input::Commands(vec![(command.id, params)]);
        }
    }
    match view.focus {
        Focus::QuickSwitcher => switcher_keys(&view, key),
        Focus::Search => search_keys(&view, key),
        Focus::Browser => browser_keys(&view, key),
        Focus::Viewer => viewer_keys(&view, key),
        Focus::Document => document_keys(&view, key),
        Focus::Picker => picker_keys(&view, key),
        Focus::Profile => profile_keys(key),
        Focus::Pinned => pinned_keys(key),
        Focus::Status => status_keys(&view, key),
        Focus::ChannelRename => channel_rename_keys(&view, key),
        Focus::ChannelDetails => channel_details_keys(key),
        Focus::Settings => settings_keys(&view, key),
        Focus::SignIn => sign_in_keys(&view, key),
        Focus::Composer | Focus::Thread => composer_keys(&view, key),
        Focus::Timeline | Focus::Sidebar | Focus::Reader => Input::Nothing,
    }
}

/// The command a shortcut runs in this focus. In the switcher and search only keys with Ctrl
/// count: everything else edits the query or moves in the results.
fn shortcut(keymap: &Keymap, view: &View, key: KeyEvent) -> Option<CommandRef> {
    let chord = chord_of(key)?;
    let overlay = matches!(
        view.focus,
        Focus::QuickSwitcher
            | Focus::Search
            | Focus::Browser
            | Focus::Viewer
            | Focus::Document
            | Focus::Picker
            | Focus::Profile
            | Focus::Pinned
            | Focus::Status
            | Focus::ChannelRename
            | Focus::ChannelDetails
            | Focus::Settings
            | Focus::SignIn
    );
    if overlay && !chord.has_command() {
        return None;
    }
    let message_box = matches!(view.focus, Focus::Composer | Focus::Thread);
    let typing = overlay || message_box;
    let contexts: &[&str] = if message_box { &[MESSAGE_BOX] } else { &[] };
    match keymap.lookup(&chord, false, &Active { panel: Some(panel(view.focus)), contexts, typing }) {
        Lookup::Run(c) => Some(c),
        Lookup::Cycle(cs) => cs.into_iter().next(),
        _ => None,
    }
}

fn switcher_keys(view: &View, key: KeyEvent) -> Input {
    let query = view.quick_switcher.as_ref().map(|s| s.query.clone()).unwrap_or_default();
    let has_picked = view.quick_switcher.as_ref().is_some_and(|s| !s.picked.is_empty());
    if let Some(c) = plain_char(&key) {
        return one("quickSwitch.setQuery", json!({"query": format!("{query}{c}")}));
    }
    match key.code {
        KeyCode::Backspace => {
            if query.is_empty() && has_picked {
                return one("quickSwitch.unpick", json!({}));
            }
            let mut q = query;
            q.pop();
            one("quickSwitch.setQuery", json!({"query": q}))
        }
        // Tab jumps between groups of results (people, channels…) when there are groups.
        KeyCode::Tab if grouped_switcher(view) => one("quickSwitch.group", json!({"delta": 1})),
        KeyCode::BackTab if grouped_switcher(view) => one("quickSwitch.group", json!({"delta": -1})),
        KeyCode::Down | KeyCode::Tab => one("quickSwitch.move", json!({"delta": 1})),
        KeyCode::Up | KeyCode::BackTab => one("quickSwitch.move", json!({"delta": -1})),
        KeyCode::Enter if key.modifiers.ctrl => one("quickSwitch.pick", json!({})),
        KeyCode::Enter => one("quickSwitch.accept", json!({})),
        KeyCode::Esc => one("quickSwitch.close", json!({})),
        _ => Input::Nothing,
    }
}

fn grouped_switcher(view: &View) -> bool {
    view.quick_switcher.as_ref().is_some_and(|s| s.groups.len() > 1)
}

fn grouped_browser(view: &View) -> bool {
    view.browser.as_ref().is_some_and(|b| b.groups.len() > 1)
}

/// A picture shown big: Esc, Enter, Space or Q closes it; O opens its file where it is kept.
fn viewer_keys(view: &View, key: KeyEvent) -> Input {
    let link = view.viewer.as_ref().and_then(|v| v.link.clone());
    match key.code {
        KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ' | 'q' | 'Q') => one("image.close", json!({})),
        KeyCode::Char('o' | 'O') => link.map_or(Input::Nothing, |url| one("link.open", json!({"url": url}))),
        _ => Input::Nothing,
    }
}

fn document_keys(view: &View, key: KeyEvent) -> Input {
    let url = view.document.as_ref().map(|d| d.url.clone());
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => one("document.close", json!({})),
        KeyCode::Char('o' | 'O') => url.map_or(Input::Nothing, |url| one("link.open", json!({"url": url}))),
        _ => Input::Nothing,
    }
}

fn profile_keys(key: KeyEvent) -> Input {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => one("profile.close", json!({})),
        _ => Input::Nothing,
    }
}

fn channel_details_keys(key: KeyEvent) -> Input {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => one("channel.detailsClose", json!({})),
        _ => Input::Nothing,
    }
}

fn settings_keys(view: &View, key: KeyEvent) -> Input {
    let Some(settings) = view.settings.as_ref() else { return Input::Nothing };
    match key.code {
        KeyCode::Esc => one("settings.close", json!({})),
        KeyCode::Tab | KeyCode::Right => one("settings.setTab", json!({"delta": 1})),
        KeyCode::BackTab | KeyCode::Left => one("settings.setTab", json!({"delta": -1})),
        KeyCode::Down | KeyCode::Char('j') => one("settings.move", json!({"delta": 1})),
        KeyCode::Up | KeyCode::Char('k') => one("settings.move", json!({"delta": -1})),
        KeyCode::Char('1') => one("settings.setTab", json!({"tab": "account"})),
        KeyCode::Char('2') => one("settings.setTab", json!({"tab": "appearance"})),
        KeyCode::Char('3') => one("settings.setTab", json!({"tab": "notifications"})),
        KeyCode::Char('4') => one("settings.setTab", json!({"tab": "time"})),
        KeyCode::Char('5') => one("settings.setTab", json!({"tab": "privacy"})),
        KeyCode::Char('g' | 'G') if settings.tab == hallway_engine::SettingsTab::Account => one("settings.toggleGuide", json!({})),
        KeyCode::Enter | KeyCode::Char(' ') => settings_activate(view, settings),
        _ => Input::Nothing,
    }
}

/// Activate the highlighted row in the Settings overlay (terminal keyboard flow).
fn settings_activate(view: &View, settings: &hallway_engine::SettingsView) -> Input {
    use hallway_engine::SettingsTab;
    match settings.tab {
        SettingsTab::Account => {
            if let Some(pid) = &settings.confirm_sign_out {
                return one("account.signOut", json!({"profile": pid, "confirm": true}));
            }
            if let Some(pid) = &settings.confirm_remove {
                return one("account.remove", json!({"profile": pid, "confirm": true}));
            }
            match settings.cursor {
                0 => one("account.signIn", json!({"method": "browser"})),
                1 => one("account.signIn", json!({"method": "deviceCode"})),
                2 => one("account.signOut", json!({"confirm": false})),
                3 => one("settings.toggleGuide", json!({})),
                _ => {
                    let idx = settings.cursor.saturating_sub(4);
                    view.account.profiles.get(idx).map_or(Input::Nothing, |p| one("account.switch", json!({"profile": p.id})))
                }
            }
        }
        SettingsTab::Appearance => match settings.cursor {
            0 => one("channels.slugNames", json!({"on": !settings.slug_names})),
            1 => one("composer.emoticons", json!({"on": !settings.emoticons})),
            2 => one("emoji.skinTone", json!({"tone": (settings.skin_tone + 1) % 6})),
            3 => one("appearance.set", json!({"theme": "auto"})),
            n => {
                let idx = n.saturating_sub(4);
                view.appearance.themes.get(idx).map_or(Input::Nothing, |t| one("appearance.set", json!({"theme": t.id})))
            }
        },
        SettingsTab::Notifications => {
            let p = &view.notifications.prefs;
            match settings.cursor {
                0 => one("notifications.set", json!({"enabled": !p.enabled})),
                1 => one("notifications.set", json!({"direct": !p.direct})),
                2 => one("notifications.set", json!({"mentions": !p.mentions})),
                3 => one("notifications.set", json!({"preview": !p.preview})),
                4 => one("notifications.set", json!({"sound": !p.sound})),
                _ => Input::Nothing,
            }
        }
        SettingsTab::Time => match settings.cursor {
            0 => {
                let next = match view.time.chosen.hours {
                    None => "12h",
                    Some(hallway_engine::time::Hours::H12) => "24h",
                    Some(hallway_engine::time::Hours::H24) => "auto",
                };
                one("time.set", json!({"hours": next}))
            }
            1 => {
                let next = match view.time.chosen.dates {
                    None => "month-day",
                    Some(hallway_engine::time::Dates::MonthDay) => "day-month",
                    Some(hallway_engine::time::Dates::DayMonth) => "auto",
                };
                one("time.set", json!({"dates": next}))
            }
            2 => one("time.set", json!({"zone": "auto"})),
            _ => Input::Nothing,
        },
        SettingsTab::Privacy => match settings.cursor {
            0 => one("previews.external", json!({"on": !settings.external_previews})),
            1 => one("cache.setKeep", json!({"keep": !view.account.keep_saved})),
            2 => one("cache.clear", json!({})),
            _ => Input::Nothing,
        },
    }
}

fn sign_in_keys(view: &View, key: KeyEvent) -> Input {
    let signing_in =
        matches!(view.account.mode, hallway_engine::AccountMode::SigningInBrowser { .. } | hallway_engine::AccountMode::SigningInDeviceCode { .. });
    match key.code {
        KeyCode::Esc | KeyCode::Char('c' | 'C') if signing_in => one("account.cancelSignIn", json!({})),
        KeyCode::Char('b' | 'B') | KeyCode::Enter if !signing_in => one("account.signIn", json!({"method": "browser"})),
        KeyCode::Char('d' | 'D') if !signing_in => one("account.signIn", json!({"method": "deviceCode"})),
        KeyCode::Char('s' | 'S') => one("settings.open", json!({"tab": "account", "guide": true})),
        KeyCode::Char('t' | 'T') if !signing_in => one("account.tryDemo", json!({})),
        KeyCode::Char('q' | 'Q') => Input::Quit,
        _ => Input::Nothing,
    }
}

fn pinned_keys(key: KeyEvent) -> Input {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q' | 'Q') => one("pinned.close", json!({})),
        KeyCode::Down | KeyCode::Tab => one("pinned.move", json!({"delta": 1})),
        KeyCode::Up | KeyCode::BackTab => one("pinned.move", json!({"delta": -1})),
        KeyCode::Enter => one("pinned.go", json!({})),
        _ => Input::Nothing,
    }
}

/// The status editor modal: type to edit status text, Up/Down browse presets, Tab loads the
/// highlighted preset, Ctrl+E picks an emoji, Ctrl+S saves as preset, Enter saves, Esc closes.
fn status_keys(view: &View, key: KeyEvent) -> Input {
    let Some(ed) = view.status_editor.as_ref() else { return Input::Nothing };
    if let Some(c) = plain_char(&key) {
        return one("status.setDraft", json!({"text": format!("{}{c}", ed.text)}));
    }
    match key.code {
        KeyCode::Backspace => {
            if !ed.text.is_empty() {
                let mut t = ed.text.clone();
                t.pop();
                one("status.setDraft", json!({"text": t}))
            } else if ed.emoji.is_some() {
                one("status.setEmoji", json!({"emoji": ""}))
            } else {
                Input::Nothing
            }
        }
        KeyCode::Down => one("status.move", json!({"delta": 1})),
        KeyCode::Up => one("status.move", json!({"delta": -1})),
        KeyCode::Tab => one("status.usePreset", json!({})),
        KeyCode::Char('e' | 'E') if key.modifiers.ctrl => one("status.pickEmoji", json!({})),
        KeyCode::Char('s' | 'S') if key.modifiers.ctrl => one("status.savePreset", json!({})),
        KeyCode::Char('x' | 'X') if key.modifiers.ctrl => one("status.clear", json!({})),
        KeyCode::Enter => one("status.apply", json!({})),
        KeyCode::Esc => one("status.close", json!({})),
        _ => Input::Nothing,
    }
}

/// The local channel rename modal: type to edit name, Ctrl+U clears, Enter saves, Esc closes.
fn channel_rename_keys(view: &View, key: KeyEvent) -> Input {
    let Some(r) = view.channel_rename.as_ref() else { return Input::Nothing };
    if let Some(c) = plain_char(&key) {
        return one("channel.renameSetText", json!({"text": format!("{}{c}", r.text)}));
    }
    match key.code {
        KeyCode::Backspace => {
            let mut t = r.text.clone();
            t.pop();
            one("channel.renameSetText", json!({"text": t}))
        }
        KeyCode::Char('u' | 'U') if key.modifiers.ctrl => one("channel.renameSetText", json!({"text": ""})),
        KeyCode::Enter => one("channel.renameSave", json!({})),
        KeyCode::Esc => one("channel.renameClose", json!({})),
        _ => Input::Nothing,
    }
}

/// The emoji picker: typing finds, the arrows move through the grid, Enter reacts, Esc closes.
fn picker_keys(view: &View, key: KeyEvent) -> Input {
    let Some(picker) = view.picker.as_ref() else { return Input::Nothing };
    if let Some(c) = plain_char(&key) {
        return one("picker.setQuery", json!({"query": format!("{}{c}", picker.query)}));
    }
    let row = i64::try_from(picker.columns).unwrap_or(1);
    match key.code {
        KeyCode::Backspace => {
            let mut q = picker.query.clone();
            q.pop();
            one("picker.setQuery", json!({"query": q}))
        }
        KeyCode::Right | KeyCode::Tab => one("picker.move", json!({"delta": 1})),
        KeyCode::Left | KeyCode::BackTab => one("picker.move", json!({"delta": -1})),
        KeyCode::Down => one("picker.move", json!({"delta": row})),
        KeyCode::Up => one("picker.move", json!({"delta": -row})),
        KeyCode::Enter => one("picker.accept", json!({})),
        KeyCode::Esc => one("picker.close", json!({})),
        // The next skin tone, round to the default.
        KeyCode::Char('t') if key.modifiers.ctrl => {
            one("emoji.skinTone", json!({"tone": (picker.tone + 1) % u8::try_from(picker.tones.len()).unwrap_or(1)}))
        }
        _ => Input::Nothing,
    }
}

fn browser_keys(view: &View, key: KeyEvent) -> Input {
    let query = view.browser.as_ref().map(|b| b.query.clone()).unwrap_or_default();
    if let Some(c) = plain_char(&key) {
        return one("browse.setQuery", json!({"query": format!("{query}{c}")}));
    }
    match key.code {
        KeyCode::Backspace => {
            let mut q = query;
            q.pop();
            one("browse.setQuery", json!({"query": q}))
        }
        KeyCode::Tab if grouped_browser(view) => one("browse.group", json!({"delta": 1})),
        KeyCode::BackTab if grouped_browser(view) => one("browse.group", json!({"delta": -1})),
        KeyCode::Down | KeyCode::Tab => one("browse.move", json!({"delta": 1})),
        KeyCode::Up | KeyCode::BackTab => one("browse.move", json!({"delta": -1})),
        KeyCode::PageDown => one("browse.move", json!({"delta": PAGE_ROWS})),
        KeyCode::PageUp => one("browse.move", json!({"delta": -PAGE_ROWS})),
        // Add or take out without opening.
        KeyCode::Enter if key.modifiers.alt => one("browse.toggle", json!({})),
        KeyCode::Enter => one("browse.accept", json!({})),
        KeyCode::Esc => one("browse.close", json!({})),
        _ => Input::Nothing,
    }
}

fn search_keys(view: &View, key: KeyEvent) -> Input {
    let search = view.search.as_ref();
    let query = search.map(|s| s.query.clone()).unwrap_or_default();
    if let Some(c) = plain_char(&key) {
        return one("search.setQuery", json!({"query": format!("{query}{c}")}));
    }
    match key.code {
        KeyCode::Backspace => {
            let mut q = query;
            q.pop();
            one("search.setQuery", json!({"query": q}))
        }
        KeyCode::Down | KeyCode::Tab => one("search.move", json!({"delta": 1})),
        KeyCode::Up | KeyCode::BackTab => one("search.move", json!({"delta": -1})),
        KeyCode::Enter if search.is_some_and(|s| s.enter == "search") => one("search.run", json!({})),
        KeyCode::Enter => one("search.accept", json!({})),
        KeyCode::Esc => one("search.close", json!({})),
        _ => Input::Nothing,
    }
}

fn composer_shortcut(key: KeyEvent) -> Option<Input> {
    if !key.modifiers.ctrl {
        return None;
    }
    let m = key.modifiers;
    match key.code {
        KeyCode::Char('a' | 'A') if !m.shift && !m.alt => Some(one("composer.selectAll", json!({}))),
        KeyCode::Char('z' | 'Z') if m.shift && !m.alt => Some(one("composer.redo", json!({}))),
        KeyCode::Char('z' | 'Z') if !m.shift && !m.alt => Some(one("composer.undo", json!({}))),
        KeyCode::Char('y' | 'Y') if !m.shift && !m.alt => Some(one("composer.redo", json!({}))),
        KeyCode::Char('b' | 'B') if !m.shift && !m.alt => Some(one("composer.format", json!({"kind": "bold"}))),
        KeyCode::Char('i' | 'I') if !m.shift && !m.alt => Some(one("composer.format", json!({"kind": "italic"}))),
        KeyCode::Char('e' | 'E') if !m.shift && !m.alt => Some(one("composer.format", json!({"kind": "code"}))),
        KeyCode::Char('x' | 'X') if m.shift && !m.alt => Some(one("composer.format", json!({"kind": "strike"}))),
        KeyCode::Char('c' | 'C') if m.shift || m.alt => Some(one("composer.format", json!({"kind": "codeBlock"}))),
        KeyCode::Char('7' | '&') if m.shift => Some(one("composer.format", json!({"kind": "orderedList"}))),
        KeyCode::Char('8' | '*') if m.shift => Some(one("composer.format", json!({"kind": "bulletList"}))),
        KeyCode::Char('9' | '(') if m.shift => Some(one("composer.format", json!({"kind": "quote"}))),
        KeyCode::Char('u' | 'U') if m.shift && !m.alt => Some(one("composer.format", json!({"kind": "link"}))),
        KeyCode::Char('f' | 'F') if m.shift && !m.alt => Some(one("composer.toggleToolbar", json!({}))),
        KeyCode::Enter => Some(one("composer.send", json!({}))),
        _ => None,
    }
}

fn composer_cursor_key(key: KeyEvent, draft_empty: bool) -> Option<Input> {
    let m = key.modifiers;
    let unit = if m.ctrl {
        "line"
    } else if m.alt {
        "word"
    } else {
        "char"
    };
    match key.code {
        KeyCode::Left => Some(one("composer.moveCursor", json!({"delta": -1, "unit": unit, "extend": m.shift}))),
        KeyCode::Right => Some(one("composer.moveCursor", json!({"delta": 1, "unit": unit, "extend": m.shift}))),
        KeyCode::Home => Some(one("composer.moveCursor", json!({"delta": -1, "unit": if m.ctrl { "all" } else { "line" }, "extend": m.shift}))),
        KeyCode::End => Some(one("composer.moveCursor", json!({"delta": 1, "unit": if m.ctrl { "all" } else { "line" }, "extend": m.shift}))),
        KeyCode::Up if !draft_empty => Some(one("composer.moveCursor", json!({"delta": -1, "unit": "lineVert", "extend": m.shift}))),
        KeyCode::Down if !draft_empty => Some(one("composer.moveCursor", json!({"delta": 1, "unit": "lineVert", "extend": m.shift}))),
        KeyCode::Delete => {
            let del_unit = if m.alt || m.ctrl { "word" } else { "char" };
            Some(one("composer.delete", json!({"direction": "forward", "unit": del_unit})))
        }
        KeyCode::Backspace if m.ctrl => Some(one("composer.delete", json!({"direction": "backward", "unit": "line"}))),
        KeyCode::Backspace if m.alt => Some(one("composer.delete", json!({"direction": "backward", "unit": "word"}))),
        _ => None,
    }
}

fn composer_keys(view: &View, key: KeyEvent) -> Input {
    let in_thread = view.focus == Focus::Thread;
    let composer = if in_thread { view.thread.as_ref().map(|t| &t.composer) } else { view.composer.as_ref() };
    let draft_empty = composer.is_none_or(|c| c.draft.is_empty());
    if let Some(c) = plain_char(&key) {
        return one("composer.insert", json!({"text": c.to_string()}));
    }
    if let Some(input) = composer_shortcut(key) {
        return input;
    }
    // Emoji (`:name`), people (`@name`), or channels (`#name`) suggested: Tab or Enter takes one, ↑/↓ move, Esc hides them.
    let suggesting = composer.is_some_and(|c| !c.suggestions.is_empty() || !c.mention_suggestions.is_empty() || !c.channel_suggestions.is_empty());
    let plain = !(key.modifiers.shift || key.modifiers.alt || key.modifiers.ctrl);
    match key.code {
        KeyCode::Tab | KeyCode::Enter if suggesting && plain => return one("composer.complete", json!({})),
        KeyCode::Down if suggesting => return one("composer.moveSuggestion", json!({"delta": 1})),
        KeyCode::Up if suggesting => return one("composer.moveSuggestion", json!({"delta": -1})),
        KeyCode::Esc if suggesting => return one("composer.dismissSuggestions", json!({})),
        _ => {}
    }
    if let Some(input) = composer_cursor_key(key, draft_empty) {
        return input;
    }
    let in_code_block = composer.is_some_and(|c| c.active_formats.code_block);
    match key.code {
        // Terminals without the kitty keyboard protocol send Shift+Enter as Enter; Alt+Enter
        // reaches every one of them. Inside a fenced code block, Enter adds a line too.
        KeyCode::Enter if key.modifiers.shift || key.modifiers.alt || in_code_block => one("composer.newline", json!({})),
        KeyCode::Enter => one("composer.send", json!({})),
        KeyCode::Backspace => one("composer.backspace", json!({})),
        KeyCode::Tab => one("focus.next", json!({})),
        KeyCode::BackTab => one("focus.prev", json!({})),
        // Up in an empty box edits my newest message here, as long as there is one.
        KeyCode::Up if draft_empty && mine_here(view, in_thread) => one("chat.edit", json!({})),
        KeyCode::Up if draft_empty => Input::Commands(vec![
            ("focus.set".into(), json!({"pane": if in_thread { "thread" } else { "timeline" }})),
            ("timeline.move".into(), json!({"delta": -1})),
        ]),
        KeyCode::Esc if composer.is_some_and(|c| c.editing) => one("composer.cancelEdit", json!({})),
        KeyCode::Esc if composer.is_some_and(|c| c.quoting.is_some()) => one("composer.cancelQuote", json!({})),
        KeyCode::Esc if in_thread => one("thread.close", json!({})),
        KeyCode::Esc => one("chat.markRead", json!({})),
        _ => Input::Nothing,
    }
}

/// Whether the box's conversation (or thread) shows a message I can edit.
fn mine_here(view: &View, in_thread: bool) -> bool {
    let mine = |r: &hallway_engine::TimelineRow| matches!(r, hallway_engine::TimelineRow::Message(m) if m.mine);
    if in_thread {
        view.thread.as_ref().is_some_and(|t| t.root.mine || t.replies.iter().any(mine))
    } else {
        view.timeline.as_ref().is_some_and(|t| t.rows.iter().any(mine))
    }
}

/// A key written as `Ctrl+K`, `Alt+Shift+Down`, `Enter`, `F6`, `a`.
pub fn parse_key(s: &str) -> Option<KeyEvent> {
    let parts: Vec<&str> = s.split('+').collect();
    let (name, mods) = match parts.split_last() {
        // "Ctrl++" and "+" name the plus key.
        Some((last, rest)) if last.is_empty() && !rest.is_empty() => ("+", &rest[..rest.len().saturating_sub(1)]),
        Some((last, rest)) => (*last, rest),
        None => return None,
    };
    let mut m = KeyModifiers::NONE;
    for p in mods {
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => m.ctrl = true,
            "alt" | "option" => m.alt = true,
            "shift" => m.shift = true,
            _ => return None,
        }
    }
    let code = match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "backspace" => KeyCode::Backspace,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "delete" | "del" => KeyCode::Delete,
        "space" => KeyCode::Char(' '),
        f if f.len() > 1 && f.starts_with('f') && f[1..].parse::<u8>().is_ok() => KeyCode::F(f[1..].parse().ok()?),
        _ => {
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(if m.ctrl { c.to_ascii_lowercase() } else { c })
        }
    };
    Some(KeyEvent::new(code, m))
}

/// Press one key: run the commands it maps to. `Ok(true)` when the key asks to quit. A command
/// the key ran that was refused is shown to the person on the notice line, and returned.
///
/// # Errors
/// The first command that was refused.
pub fn press(host: &mut Host, key: KeyEvent) -> Result<bool, String> {
    match input(host, key) {
        Input::Quit => Ok(true),
        Input::Nothing => Ok(false),
        Input::Commands(cmds) => {
            for (id, params) in cmds {
                if let Err(e) = host.execute(&id, &params) {
                    let _ = host.execute("notice.show", &json!({"text": e}));
                    return Err(e);
                }
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyCode, KeyModifiers, parse_key, press};
    use crate::Host;

    #[test]
    fn upload_by_path_reads_files_only_in_the_apps() {
        let dir = std::env::temp_dir().join(format!("st-upload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, b"hello").unwrap();
        for local in [false, true] {
            let mut host = Host::fixture("new-user").unwrap();
            host.local_files = local;
            host.execute("composer.setText", &serde_json::json!({"text": format!("/upload {}", path.display())})).unwrap();
            host.execute("composer.send", &serde_json::json!({})).unwrap();
            let view = host.session.view();
            let shared =
                view.timeline.unwrap().rows.iter().any(|r| matches!(r, hallway_engine::TimelineRow::Message(m) if !m.attachments.is_empty()));
            assert_eq!(shared, local, "an agent's host never reads the path");
            if !local {
                assert!(view.notice.is_some_and(|n| n.contains("send_file")));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_dispatch_blocks_upload_by_path_even_on_app_hosts_with_local_files() {
        let dir = std::env::temp_dir().join(format!("st-upload-dispatch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret.key");
        std::fs::write(&path, b"PRIVATE-KEY-MATERIAL").unwrap();

        let mut host = Host::fixture("new-user").unwrap();
        host.local_files = true;

        // Via `engine.execute` (as MCP `execute_command` / `--connect` sends):
        crate::dispatch(
            &mut host,
            "engine.execute",
            &serde_json::json!({"command": "composer.setText", "params": {"text": format!("/upload {}", path.display())}}),
        )
        .unwrap();
        crate::dispatch(&mut host, "engine.execute", &serde_json::json!({"command": "composer.send", "params": {}})).unwrap();

        // Via `ui.text` + `ui.key` (as MCP `press_keys` sends):
        crate::dispatch(&mut host, "ui.text", &serde_json::json!({"text": format!("/upload {}", path.display())})).unwrap();
        crate::dispatch(&mut host, "ui.key", &serde_json::json!({"key": "Enter"})).unwrap();

        let view = host.session.view();
        let shared = view.timeline.unwrap().rows.iter().any(|r| matches!(r, hallway_engine::TimelineRow::Message(m) if !m.attachments.is_empty()));
        assert!(!shared, "control-channel dispatch must never read arbitrary host files via /upload");
        assert!(view.notice.is_some_and(|n| n.contains("send_file")));
        assert!(host.local_files, "app host retains local_files for interactive user actions");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_f_typing_enter_and_enter_search_and_go() {
        let mut host = Host::fixture("busy-org").unwrap();
        press(&mut host, parse_key("Ctrl+F").unwrap()).unwrap();
        for c in "feedback".chars() {
            press(&mut host, super::KeyEvent::char(c)).unwrap();
        }
        assert_eq!(host.session.view().search.map(|s| s.enter), Some("search".into()), "the first Enter searches");
        press(&mut host, parse_key("Enter").unwrap()).unwrap();
        host.settle();
        let results = host.session.view().search.map(|s| s.results.len()).unwrap_or(0);
        assert!(results > 0);
        press(&mut host, parse_key("Enter").unwrap()).unwrap();
        assert!(host.session.view().search.is_none(), "the second goes to the result");
    }

    #[test]
    fn r_on_a_failed_message_sends_it_again() {
        let mut host = Host::fixture("flaky-network").unwrap();
        host.execute("chat.send", &serde_json::json!({"text": "by key"})).unwrap();
        host.settle();
        let failed = host.session.view().timeline.unwrap().rows.into_iter().find_map(|r| match r {
            hallway_engine::TimelineRow::Message(m) if m.failed.is_some() => Some(m.id),
            _ => None,
        });
        host.execute("focus.set", &serde_json::json!({"pane": "timeline"})).unwrap();
        host.execute("timeline.select", &serde_json::json!({"message": failed.unwrap()})).unwrap();
        press(&mut host, parse_key("r").unwrap()).unwrap();
        host.settle();
        let rows = host.session.view().timeline.unwrap().rows;
        let sent = rows.iter().any(|r| matches!(r, hallway_engine::TimelineRow::Message(m) if m.body == "by key" && m.failed.is_none()));
        assert!(sent, "the failed message went out on r");
    }

    #[test]
    fn up_in_an_empty_box_edits_my_last_message_and_delete_asks_before_it_deletes() {
        let mut host = Host::fixture("new-user").unwrap();
        host.execute("chat.send", &serde_json::json!({"text": "first try"})).unwrap();
        host.settle();
        host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
        press(&mut host, parse_key("Up").unwrap()).unwrap();
        let c = host.session.view().composer.unwrap();
        assert!(c.editing && c.draft == "first try", "{c:?}");
        press(&mut host, parse_key("Esc").unwrap()).unwrap();
        assert!(!host.session.view().composer.unwrap().editing, "Esc keeps the message as it was");
        host.execute("focus.set", &serde_json::json!({"pane": "timeline"})).unwrap();
        host.execute("timeline.move", &serde_json::json!({"delta": -1})).unwrap();
        press(&mut host, parse_key("Delete").unwrap()).unwrap();
        assert!(host.session.view().confirm.is_some(), "Delete asks");
        press(&mut host, parse_key("Enter").unwrap()).unwrap();
        host.settle();
        let rows = host.session.view().timeline.unwrap().rows;
        let gone = rows.iter().any(|r| matches!(r, hallway_engine::TimelineRow::Message(m) if m.body == "This message was deleted."));
        assert!(gone && host.session.view().confirm.is_none(), "Enter deletes");
    }

    #[test]
    fn a_new_line_has_a_key_every_terminal_can_send() {
        let mut host = Host::fixture("new-user").unwrap();
        host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
        for key in ["a", "Shift+Enter", "b", "Alt+Enter", "c"] {
            press(&mut host, parse_key(key).unwrap()).unwrap();
        }
        let draft = host.session.view().composer.map(|c| c.draft).unwrap_or_default();
        assert_eq!(draft.lines().count(), 3, "both keys start a new line rather than sending: {draft:?}");
    }

    #[test]
    fn a_rebound_key_runs_its_new_command_and_the_old_key_stops() {
        let mut host = Host::fixture("busy-org").unwrap();
        let before = host.session.view().timeline.map(|t| t.conversation);
        let set = crate::dispatch(&mut host, "keys.set", &serde_json::json!({"command": "nav.next", "keys": ["Ctrl+J"]})).unwrap();
        assert!(host.keys_changed, "the app is told to save");
        assert_eq!(set["keys"], serde_json::json!(["Ctrl+J"]));
        press(&mut host, parse_key("Alt+Down").unwrap()).unwrap();
        assert_eq!(host.session.view().timeline.map(|t| t.conversation), before, "the old key does nothing now");
        press(&mut host, parse_key("Ctrl+J").unwrap()).unwrap();
        assert_ne!(host.session.view().timeline.map(|t| t.conversation), before);
        let saved = serde_json::to_value(host.keymap.overrides()).unwrap();
        assert!(saved.to_string().contains("Ctrl+J"), "the overrides hold the change: {saved}");
        crate::dispatch(&mut host, "keys.reset", &serde_json::json!({})).unwrap();
        assert!(super::keys_for(&host.keymap, "nav.next").contains(&"Alt+Down".to_string()));
    }

    #[test]
    fn a_panes_keys_stay_in_that_pane() {
        let mut host = Host::fixture("busy-org").unwrap();
        host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
        for key in ["o", "j", "r", "+"] {
            press(&mut host, parse_key(key).unwrap()).unwrap();
        }
        assert_eq!(host.session.view().composer.map(|c| c.draft).as_deref(), Some("ojr+"), "timeline keys type in the message box");
        press(&mut host, parse_key("Shift+Esc").unwrap()).unwrap();
        let unread: usize = host.session.view().sidebar.sections.iter().flat_map(|s| &s.rows).map(|r| r.unread).sum();
        assert_eq!(unread, 0, "Shift+Esc marks everything read from the message box too");
        assert_eq!(press(&mut host, parse_key("Ctrl+Q").unwrap()), Ok(true));
    }

    #[test]
    fn keys_parse_like_the_shortcuts_are_written() {
        let k = parse_key("Ctrl+K").unwrap();
        assert_eq!((k.code, k.modifiers.ctrl), (KeyCode::Char('k'), true));
        let k = parse_key("Alt+Shift+Down").unwrap();
        assert_eq!(k.modifiers, KeyModifiers { ctrl: false, alt: true, shift: true });
        assert_eq!(parse_key("+").unwrap().code, KeyCode::Char('+'));
        assert_eq!(parse_key("F6").unwrap().code, KeyCode::F(6));
        assert!(parse_key("Hyper+X").is_none());
    }
}
