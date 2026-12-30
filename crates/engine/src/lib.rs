//! The headless engine (`docs/architecture.md`).
//!
//! A [`Session`] holds everything the person sees and does. Every action is a registered command
//! ([`COMMANDS`]) run through [`Session::execute`]; the terminal UI, the desktop UI, the CLI, the
//! control channel and MCP all go through it, so anything a panel can do an agent can do too.
//! Commands never touch a service: they queue provider requests, and [`Session::settle`] hands
//! those to a [`Provider`] and applies the events it reports until nothing is left (effects as
//! data). Everything a person can see is in [`Session::view`]: if it is on screen, it is in the
//! view, with its final wording and order.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod account;
pub mod calls;
mod commands;
mod composer;
mod data;
mod emoji;
pub mod images;
pub mod markdown;
mod mentions;
pub use hallway_model::markup;
pub mod appearance;
pub mod notify;
mod params;
pub mod saved;
mod search;
mod settings;
mod slash;
pub mod status;
mod switcher;
pub mod time;
mod ui;
mod view;

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};

thread_local! {
    static IN_CAUGHT_EXECUTE: Cell<usize> = const { Cell::new(0) };
}

/// True on the current thread while [`Session::execute`] is inside its `catch_unwind` boundary.
/// Front-end panic hooks can check this so a caught command panic does not tear down the terminal.
pub fn in_caught_execute() -> bool {
    IN_CAUGHT_EXECUTE.with(Cell::get) > 0
}

struct ExecuteGuard;

impl ExecuteGuard {
    fn enter() -> Self {
        IN_CAUGHT_EXECUTE.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for ExecuteGuard {
    fn drop(&mut self) {
        IN_CAUGHT_EXECUTE.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

use hallway_model::Clock;
use hallway_provider::{Provider, ProviderEvent, ProviderRequest};
use serde::Serialize;
use serde_json::{Value, json};

pub use account::{AccountAction, AccountMode, AccountProfileState, AccountState, AccountView, ScopeView, SettingsTab, SettingsView};
pub use calls::{CallAlertKind, CallLauncher, CallPrefs};
pub use commands::{COMMANDS, CommandInfo, CommandSpec, Effect, command};
pub use composer::ActiveFormats;
pub use hallway_model::Presence;
pub use notify::{Notification, NotifyPrefs};
pub use status::{StatusExpiry, StatusPreset};
pub use ui::{BrowseKind, Focus, ReaderKind};
pub use view::{
    ActiveCallView, Avatar, BrowserRow, BrowserView, CallAlertView, CallEventView, CallsView, ChannelDetailsView, ChannelMemberRow,
    ChannelRenameView, ChannelSuggestion, ComposerView, ConfirmView, DocumentPreviewView, DocumentView, EmojiSuggestion, ImageState, ImageView,
    LinkPreviewView, MeetingCardView, MentionSuggestion, MessageAction, MessageRow, PickedPerson, PickerItem, PickerView, PinnedView, ProfileView,
    QuickSwitcherView, ReactionView, ReaderBlock, ReaderView, ResultGroup, SearchResult, SearchView, SectionAction, SidebarRow, SidebarSection,
    SidebarShortcut, SidebarView, StagedAttachmentView, StatusEditorView, StatusExpiryChoice, StatusPresenceChoice, StatusPresetRow, SwitcherResult,
    ThreadSummary, ThreadView, TimelineRow, TimelineView, Unavailable, View,
};

use ui::Ui;

/// How many rounds of requests and events [`Session::settle`] runs at most.
const MAX_SETTLE_ROUNDS: usize = 1000;
/// Journal entries kept; past this the oldest go.
const MAX_JOURNAL: usize = 10_000;

/// Why a command did not run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommandError(pub String);

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CommandError {}

/// Everything that a command may change and that a failed command must leave as it was.
#[derive(Clone, Default)]
pub(crate) struct State {
    pub(crate) data: data::CowData,
    pub(crate) ui: Ui,
    pub(crate) queue: VecDeque<ProviderRequest>,
    /// The clock's time when the last command or event came in (what "recent" is measured from).
    pub(crate) now: chrono::DateTime<chrono::Utc>,
}

impl State {
    /// Whether `conv` is muted either by the provider or locally in this app's roamed settings.
    pub(crate) fn is_muted(&self, conv: &hallway_model::Conversation) -> bool {
        conv.muted || self.ui.muted.contains(&conv.id)
    }

    /// Whether `conv` asks for attention: unread and not muted.
    pub(crate) fn wants_attention(&self, conv: &hallway_model::Conversation) -> bool {
        if self.data.transient.contains(&conv.id) {
            return false;
        }
        let (unread, _) = self.data.unread(conv);
        unread > 0 && !self.is_muted(conv)
    }
}

/// One command that ran, as `engine.journal` reports it and `run --script` replays it.
#[derive(Clone, Debug, Serialize)]
pub struct JournalEntry {
    pub seq: u64,
    pub command: String,
    pub params: Value,
}

/// A person's session: their data, what they see, and the commands that change it.
pub struct Session {
    state: State,
    clock: Box<dyn Clock + Send>,
    journal: VecDeque<JournalEntry>,
    next_seq: u64,
    revision: u64,
    /// The last view built: for this revision and minute, it is the view (building it sorts
    /// every conversation, and front-ends ask for it each frame).
    view_cache: std::sync::Mutex<Option<(u64, i64, std::sync::Arc<View>)>>,
}

impl Session {
    /// A session that has not heard from a provider yet; its first [`Session::settle`] loads
    /// the snapshot.
    pub fn new(clock: impl Clock + Send + 'static) -> Self {
        let mut state = State { now: clock.now(), ..State::default() };
        state.ui.last_input = state.now;
        state.queue.push_back(ProviderRequest::Snapshot);
        Self { state, clock: Box::new(clock), journal: VecDeque::new(), next_seq: 1, revision: 0, view_cache: std::sync::Mutex::new(None) }
    }

    /// Run command `id` with `params` (an object; `null` means none).
    ///
    /// A command that is unknown, unavailable or refuses its parameters changes nothing. A
    /// command that fails unexpectedly is rolled back (never-crash guard).
    ///
    /// # Errors
    /// Why the command did not run, in words a person or an agent can act on.
    pub fn execute(&mut self, id: &str, params: &Value) -> Result<Value, CommandError> {
        let Some(spec) = command(id) else {
            return Err(CommandError(commands::unknown_message(id)));
        };
        if let Err(reason) = commands::check_enabled(spec, self) {
            return Err(CommandError(format!("{} is unavailable: {reason}", spec.id)));
        }
        let params = if params.is_null() { json!({}) } else { params.clone() };
        if !params.is_object() {
            return Err(CommandError(format!("{}: params must be an object", spec.id)));
        }
        self.state.now = self.clock.now();
        let before = self.state.clone();
        let prev_revision = self.revision;
        let composer_snap = spec.id.starts_with("composer.").then(|| {
            (
                Self::has_any_draft(&before.ui),
                before.queue.len(),
                before.ui.focus,
                before.ui.selected.clone(),
                before.ui.thread.clone(),
                before.ui.reader.is_some(),
                before.ui.notice.clone(),
                before.ui.editing.is_some(),
                before.ui.picker.is_none()
                    && before.ui.confirm_delete.is_none()
                    && before.ui.status_editor.is_none()
                    && before.ui.channel_rename.is_none(),
            )
        });
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let _guard = ExecuteGuard::enter();
            (spec.run)(self, &params)
        }));
        // Anything the person does counts as being here; the window reporting itself does not.
        let input = spec.id != "app.window";
        let result = self.finish(spec, params, before, outcome);
        let mut marked_read = false;
        if input {
            self.state.ui.last_input = self.state.now;
            if result.is_ok()
                && let Some(conv) = self.state.ui.selected.clone()
                && data::reading_conversation(&self.state, &conv)
                && let Some(c) = self.state.data.conversation(&conv)
                && {
                    let (u, m) = self.state.data.unread(c);
                    u > 0 || m > 0
                }
            {
                data::mark_read(&mut self.state, &conv);
                self.revision += 1;
                marked_read = true;
            }
        }
        // Fast-path: a pure composer edit (typing, cursor moves, backspace, formatting) that does
        // not change draft presence, focus, selection, modals, notices, or queued requests only
        // affects the composer slice — patch the cached View in place (Arc::make_mut) instead of
        // rebuilding the entire sidebar and timeline on every keystroke.
        if result.is_ok()
            && !marked_read
            && self.revision == prev_revision + 1
            && let Some((had_draft, q_len, focus, selected, thread, had_reader, notice, was_editing, no_modals)) = composer_snap
            && no_modals
            && had_draft == Self::has_any_draft(&self.state.ui)
            && self.state.queue.len() == q_len
            && self.state.ui.focus == focus
            && self.state.ui.selected == selected
            && self.state.ui.thread == thread
            && self.state.ui.reader.is_some() == had_reader
            && self.state.ui.notice == notice
            && self.state.ui.editing.is_some() == was_editing
            && self.state.ui.picker.is_none()
            && self.state.ui.confirm_delete.is_none()
            && self.state.ui.status_editor.is_none()
            && self.state.ui.channel_rename.is_none()
        {
            let minute = self.state.now.timestamp().div_euclid(60);
            if let Ok(mut cache) = self.view_cache.lock()
                && let Some((rev, at, view)) = cache.as_mut()
                && *rev == prev_revision
                && *at == minute
                && view::patch_composer(&self.state, std::sync::Arc::make_mut(view))
            {
                *rev = self.revision;
            }
        }
        result
    }

    fn has_any_draft(ui: &ui::Ui) -> bool {
        let target_key = match (&ui.selected, &ui.thread, ui.focus) {
            (Some(c), Some(root), Focus::Thread) => Some((c.clone(), Some(root.clone()))),
            (Some(c), _, _) => Some((c.clone(), None)),
            _ => None,
        };
        target_key.is_some_and(|key| {
            ui.drafts.get(&key).is_some_and(|d| !d.trim().is_empty()) || ui.draft_attachments.get(&key).is_some_and(|s| !s.is_empty())
        })
    }

    fn finish(
        &mut self,
        spec: &CommandSpec,
        params: Value,
        before: State,
        outcome: std::thread::Result<Result<Value, CommandError>>,
    ) -> Result<Value, CommandError> {
        match outcome {
            Ok(Ok(result)) => {
                if spec.effect == Effect::Edits {
                    self.revision += 1;
                }
                if spec.id.starts_with("sidebar.") {
                    self.state.ui.settings_dirty = true;
                }
                if spec.journal {
                    self.record(spec.id, params);
                }
                Ok(result)
            }
            Ok(Err(e)) => {
                self.state = before;
                Err(e)
            }
            Err(_) => {
                self.state = before;
                Err(CommandError(format!("{} failed unexpectedly; nothing changed", spec.id)))
            }
        }
    }

    fn record(&mut self, command: &str, mut params: Value) {
        strip_journal_blobs(&mut params);
        self.journal.push_back(JournalEntry { seq: self.next_seq, command: command.into(), params });
        self.next_seq += 1;
        while self.journal.len() > MAX_JOURNAL {
            self.journal.pop_front();
        }
    }

    /// Hand queued requests to `provider` and apply what it reports, until both are quiet.
    /// Returns the number of events applied.
    pub fn settle(&mut self, provider: &mut dyn Provider) -> usize {
        let info = provider.info();
        if self.state.data.provider.as_ref() != Some(&info) {
            self.state.data.provider = Some(info.clone());
            self.revision += 1;
        }
        let mut applied = 0;
        self.state.now = self.clock.now();
        let before_alerts = self.state.ui.calls.alerts.clone();
        calls::refresh_calendar_alerts(&mut self.state);
        if self.state.ui.calls.alerts != before_alerts {
            self.revision += 1;
        }
        let mut hit_cap = true;
        for _ in 0..MAX_SETTLE_ROUNDS {
            data::request_previews(&mut self.state);
            data::request_images(&mut self.state);
            data::sync_settings(&mut self.state);
            data::request_listing(&mut self.state);
            data::request_people(&mut self.state);
            data::watch_presence(&mut self.state);
            data::watch_conversations(&mut self.state);
            let mut events = Vec::new();
            if !self.state.queue.is_empty() {
                // Asking changes what shows (pictures loading, earlier messages on their way).
                self.revision += 1;
            }
            while let Some(request) = self.state.queue.pop_front() {
                if info.capabilities.has(request.capability()) {
                    events.extend(provider.handle(&request));
                } else {
                    events.push(ProviderEvent::Unsupported { request: request.name().into(), capability: request.capability() });
                }
            }
            events.extend(provider.poll());
            if events.is_empty() && self.state.queue.is_empty() {
                hit_cap = false;
                break;
            }
            for event in events {
                self.apply(event);
                applied += 1;
            }
        }
        if hit_cap {
            self.state.ui.notice = Some("Sync paused after too many consecutive updates; press F5 to refresh.".into());
            self.revision += 1;
        }
        let before_alerts = self.state.ui.calls.alerts.clone();
        calls::refresh_calendar_alerts(&mut self.state);
        if self.state.ui.calls.alerts != before_alerts {
            self.revision += 1;
        }
        applied
    }

    /// Apply one provider event.
    pub fn apply(&mut self, event: ProviderEvent) {
        self.state.now = self.clock.now();
        if data::apply(&mut self.state, event) {
            self.revision += 1;
        }
    }

    /// Whether `conversation`'s messages have arrived. When they have not, ask for them: the next
    /// settle loads them. False for an unknown conversation.
    pub fn ensure_loaded(&mut self, conversation: &str) -> bool {
        let Some(id) = self.state.data.find_conversation(conversation).map(|c| c.id.clone()) else { return false };
        if self.state.data.loaded.contains(&id) {
            return true;
        }
        data::request_load(&mut self.state, id);
        false
    }

    /// A picture's pixels, once it has arrived and been decoded (`ImageState::Ready` in the view).
    pub fn image(&self, id: &str) -> Option<std::sync::Arc<images::Picture>> {
        match self.state.data.images.get(&hallway_model::ImageId::new(id)) {
            Some(data::Pic::Ready(p)) => Some(p.clone()),
            _ => None,
        }
    }

    /// The pictures kept: how many have arrived, and the memory their pixels and downloaded
    /// bytes take.
    pub fn picture_memory(&self) -> (usize, usize) {
        let data = &self.state.data;
        let ready: Vec<_> = data.images.iter().filter(|(_, p)| matches!(p, data::Pic::Ready(_))).map(|(id, _)| id).collect();
        (ready.len(), ready.iter().map(|id| data::picture_bytes(data, id)).sum())
    }

    /// The most memory pictures off screen may keep (48 MB unless set); those off screen longest
    /// are let go first, and fetched again when shown.
    pub fn set_picture_memory(&mut self, bytes: usize) {
        self.state.data.picture_memory = Some(bytes);
    }

    /// Links the person asked to open since the last call, oldest first. The front-end hands
    /// them to the browser or the app that owns them; headless hosts report them.
    pub fn take_opened(&mut self) -> Vec<String> {
        std::mem::take(&mut self.state.ui.opened)
    }

    /// Strings the person asked to copy to the clipboard since the last call, oldest first.
    pub fn take_copied(&mut self) -> Vec<String> {
        std::mem::take(&mut self.state.ui.copied)
    }

    /// Notifications to show now, oldest first (`docs/notifications.md`). A notification for a
    /// conversation replaces the one before it for that conversation.
    pub fn take_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.state.ui.outbox.waiting)
    }

    /// What notifies (`notifications.set` changes it; the apps keep it in the settings file).
    pub fn notify_prefs(&self) -> &NotifyPrefs {
        &self.state.ui.notify
    }

    /// Start with these choices, as the settings file holds them.
    pub fn set_notify_prefs(&mut self, prefs: NotifyPrefs) {
        self.state.ui.notify = prefs;
        self.revision += 1;
    }

    /// Calls and meetings preferences (`calls.set`; kept in `config.toml`).
    pub fn call_prefs(&self) -> &CallPrefs {
        &self.state.ui.calls.prefs
    }

    /// Start with these calls preferences, as the settings file holds them.
    pub fn set_call_prefs(&mut self, prefs: CallPrefs) {
        self.state.ui.calls.prefs = prefs;
        calls::refresh_calendar_alerts(&mut self.state);
        self.revision += 1;
    }

    /// Tell the engine whether this computer has an OS handler registered for `msteams://` links.
    pub fn set_has_teams_app(&mut self, available: bool) {
        if self.state.ui.calls.has_teams_app != available {
            self.state.ui.calls.has_teams_app = available;
            self.revision += 1;
        }
    }

    /// Whether external (non-Microsoft) `https://` links fetch OpenGraph previews (`previews.external`).
    pub fn external_previews(&self) -> bool {
        !self.state.ui.external_previews_off
    }

    /// Enable or disable external (non-Microsoft) web link previews.
    pub fn set_external_previews(&mut self, on: bool) {
        self.state.ui.external_previews_off = !on;
        self.revision += 1;
    }

    /// Whether channel names are normalized to lowercase `#slug-names` (`channels.slugNames`).
    pub fn channel_slugs(&self) -> bool {
        !self.state.ui.channel_slugs_off
    }

    /// Enable or disable lowercase `#slug-names` formatting for channels.
    pub fn set_channel_slugs(&mut self, on: bool) {
        self.state.ui.channel_slugs_off = !on;
        self.revision += 1;
    }

    /// How this front-end shows notifications ("desktop notifications", "terminal"), or why it
    /// can't; the view says which.
    pub fn set_notification_delivery(&mut self, delivery: Result<String, String>) {
        self.state.ui.outbox.delivery = Some(delivery);
        self.revision += 1;
    }

    /// Files the person asked to share by path (`/upload`) since the last call. Only a host that
    /// may read the computer's files acts on them (the apps); others say it can't.
    pub fn take_file_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.state.ui.file_requests)
    }

    /// Requests waiting for a provider.
    pub fn queued(&self) -> usize {
        self.state.queue.len()
    }

    /// Everything the person can see, as it is now (shared `Arc` for zero-clone front-end reads).
    pub fn view_arc(&self) -> std::sync::Arc<View> {
        let now = self.clock.now();
        let minute = now.timestamp().div_euclid(60);
        if let Ok(cache) = self.view_cache.lock()
            && let Some((revision, at, view)) = cache.as_ref()
            && *revision == self.revision
            && *at == minute
        {
            return std::sync::Arc::clone(view);
        }
        let view = std::sync::Arc::new(view::build(&self.state, now));
        if let Ok(mut cache) = self.view_cache.lock() {
            *cache = Some((self.revision, minute, std::sync::Arc::clone(&view)));
        }
        view
    }

    /// Everything the person can see, as it is now.
    pub fn view(&self) -> View {
        (*self.view_arc()).clone()
    }

    /// The focused pane.
    pub fn focus(&self) -> Focus {
        self.state.ui.focus
    }

    /// Every command with whether it can run now.
    pub fn commands(&self) -> Vec<CommandInfo> {
        COMMANDS.iter().map(|c| c.info(self)).collect()
    }

    /// Whether the command `id` can run now (it exists and is enabled).
    pub fn can_run(&self, id: &str) -> bool {
        COMMANDS.iter().find(|c| c.id == id).is_some_and(|c| c.info(self).enabled)
    }

    /// What `ui.inspect` answers: the revision, the focus, the view, and the commands that can
    /// run now (with their parameter schemas).
    pub fn inspect(&self) -> Value {
        let available: Vec<Value> =
            self.commands().into_iter().filter(|c| c.enabled).map(|c| json!({"id": c.id, "label": c.label, "params": c.params})).collect();
        json!({
            "revision": self.revision,
            "focus": self.state.ui.focus,
            "view": self.view(),
            "commands": available,
        })
    }

    /// Messages of a conversation as the timeline shows them (newest last), whether or not it is
    /// open. `None` when there is no such conversation.
    pub fn messages(&self, conversation: &str, limit: usize) -> Option<Vec<MessageRow>> {
        view::messages_of(&self.state, self.clock.now(), conversation, limit)
    }

    /// The commands run so far, oldest first. `redact` replaces message text, drafts and
    /// queries with their length, so a journal can be shared.
    pub fn journal(&self, redact: bool) -> Vec<JournalEntry> {
        self.journal
            .iter()
            .map(|e| {
                let mut e = e.clone();
                if redact {
                    redact_params(&mut e.params);
                }
                e
            })
            .collect()
    }

    /// The colour theme the person chose (`appearance.set`; the apps keep it in the settings file).
    pub fn appearance(&self) -> &appearance::Appearance {
        &self.state.ui.appearance
    }

    /// Start with this theme, as the settings file holds it. An id no theme has is dropped
    /// (auto), and said on the notice line.
    pub fn set_appearance(&mut self, mut a: appearance::Appearance) {
        if let Some(id) = a.theme.as_deref()
            && appearance::palette(id).is_none()
        {
            self.state.ui.notice = Some(format!("No colour theme \"{id}\"; using the default."));
            a.theme = None;
        }
        self.state.ui.appearance = a;
        self.revision += 1;
    }

    /// How the system reads times: what "auto" means for the zone, clock and date order.
    pub fn set_system_time(&mut self, system: time::Local) {
        self.state.ui.system_time = system;
        self.revision += 1;
    }

    /// The person's time choices (`time.set` changes them; the apps keep them in the settings
    /// file).
    pub fn time_choices(&self) -> &time::TimeChoices {
        &self.state.ui.time
    }

    /// Start with these choices, as the settings file holds them. A zone that isn't one is
    /// dropped (auto), and said on the notice line.
    pub fn set_time_choices(&mut self, mut choices: time::TimeChoices) {
        if let Some(z) = choices.zone.as_deref()
            && time::Zone::parse(z).is_none()
        {
            self.state.ui.notice = Some(format!("Time zone \"{z}\" isn't one; times follow the system's."));
            choices.zone = None;
        }
        self.state.ui.time = choices;
        self.revision += 1;
    }

    /// Changes every time something visible may have changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The current signed-in user's id and display name, once known from the provider.
    pub fn me_identity(&self) -> Option<(String, String)> {
        let id = self.state.data.me.as_ref()?;
        Some((id.to_string(), self.state.data.person_name(id)))
    }

    /// Replace the engine's account & multi-profile state (synced from `hallway-settings` and the
    /// OS keychain by the desktop/terminal app shell).
    pub fn set_account_state(&mut self, account: account::AccountState) {
        let show_sign_in = account.shows_sign_in_screen();
        self.state.ui.account = account;
        if show_sign_in {
            if self.state.ui.settings_modal.is_none() {
                self.state.ui.focus = Focus::SignIn;
            }
        } else if self.state.ui.focus == Focus::SignIn {
            self.state.ui.focus = Focus::Composer;
        }
        self.revision += 1;
    }

    /// Inspect current account state.
    pub fn account_state(&self) -> &account::AccountState {
        &self.state.ui.account
    }

    /// Update the live relay diagnostic line when the provider's state changes.
    pub fn set_relay_status(&mut self, status: Option<String>) {
        if self.state.ui.account.relay_status != status {
            self.state.ui.account.relay_status = status;
            self.revision += 1;
        }
    }

    /// Update browser sign-in URL once the loopback listener has started.
    pub fn set_sign_in_browser_url(&mut self, profile_id: String, url: String) {
        self.state.ui.account.error = None;
        self.state.ui.account.mode = account::AccountMode::SigningInBrowser { profile_id, url: Some(url) };
        self.revision += 1;
    }

    /// Update device-code sign-in challenge once Microsoft returns the user code.
    pub fn set_sign_in_device_code(&mut self, profile_id: String, user_code: String, verification_uri: String, message: String) {
        self.state.ui.account.error = None;
        self.state.ui.account.mode = account::AccountMode::SigningInDeviceCode {
            profile_id,
            user_code: Some(user_code),
            verification_uri: Some(verification_uri),
            message: (!message.is_empty()).then_some(message),
        };
        self.revision += 1;
    }

    /// Report a sign-in failure and return to the signed-out state (or keep live session if re-authing).
    pub fn set_sign_in_error(&mut self, error: String) {
        self.state.ui.account.error = Some(error.clone());
        if self.state.ui.account.is_signing_in() {
            self.state.ui.account.mode = account::AccountMode::SignedOut;
            if self.state.ui.settings_modal.is_none() {
                self.state.ui.focus = Focus::SignIn;
            }
        }
        self.state.ui.notice = Some(error);
        self.revision += 1;
    }

    /// Clear an in-flight sign-in after cancellation.
    pub fn set_sign_in_cancelled(&mut self) {
        if self.state.ui.account.is_signing_in() {
            self.state.ui.account.mode = account::AccountMode::SignedOut;
            if self.state.ui.settings_modal.is_none() {
                self.state.ui.focus = Focus::SignIn;
            }
        }
        self.state.ui.account.error = None;
        self.revision += 1;
    }

    /// Drain side-effecting account/cache actions requested by commands (`account.*`, `cache.*`).
    pub fn take_account_actions(&mut self) -> Vec<account::AccountAction> {
        std::mem::take(&mut self.state.ui.account.actions)
    }

    /// Update `[saved] keep` flag and display path shown in Settings -> Privacy & Cache.
    pub fn set_cache_info(&mut self, keep: bool, cache_dir: Option<String>) {
        self.state.ui.account.keep_saved = keep;
        self.state.ui.account.cache_dir = cache_dir;
        self.revision += 1;
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn state_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

/// Parameter keys that carry only structural/UI state (never message text, file bytes, URLs,
/// names, people, tokens, or arbitrary extra data) and stay readable in redacted journals.
const SAFE_JOURNAL_KEYS: &[&str] = &[
    "activity",
    "all",
    "autoJoin",
    "channelEdits",
    "clear",
    "collapsed",
    "compact",
    "confirm",
    "delta",
    "density",
    "direction",
    "enabled",
    "expiry",
    "extend",
    "focus",
    "focused",
    "format",
    "height",
    "index",
    "kind",
    "limit",
    "mark",
    "mode",
    "muted",
    "offset",
    "on",
    "open",
    "order",
    "page",
    "pane",
    "presence",
    "preset",
    "redact",
    "reset",
    "scale",
    "scope",
    "starred",
    "step",
    "style",
    "tab",
    "theme",
    "toggle",
    "unit",
    "visible",
    "width",
    "zoom",
];

/// Strip raw base64 file payloads (`data`) before storing a command in the in-memory journal so
/// uploaded file bytes are neither retained in memory nor exposed by `engine.journal`.
fn strip_journal_blobs(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if k == "data" {
                    let len = val.as_str().map_or(0, str::len);
                    *val = Value::String(format!("<omitted: {len} base64 chars>"));
                } else {
                    strip_journal_blobs(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_journal_blobs(item);
            }
        }
        _ => {}
    }
}

fn redact_params(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if SAFE_JOURNAL_KEYS.contains(&k.as_str()) {
                    continue;
                }
                redact_value(val);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        _ => {}
    }
}

fn redact_value(val: &mut Value) {
    match val {
        Value::String(s) => {
            *val = Value::String(format!("<redacted: {} characters>", s.chars().count()));
        }
        Value::Object(_) | Value::Array(_) => redact_params(val),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use hallway_fixtures::{FixtureProvider, Scenario};
    use hallway_model::{Clock, ConversationId, Message, MessageId, PersonId};
    use serde_json::json;

    use super::{Session, view};

    struct FixedClock(DateTime<Utc>);
    impl Clock for FixedClock {
        fn now(&self) -> DateTime<Utc> {
            self.0
        }
    }

    #[test]
    fn composer_typing_shares_data_via_cow_and_fast_patches_cached_view_identically() {
        let scenario = Scenario::load("busy-org").unwrap();
        let mut provider = FixtureProvider::new(scenario);
        let clock = FixedClock(DateTime::parse_from_rfc3339("2026-11-24T15:30:00Z").unwrap().with_timezone(&Utc));
        let mut session = Session::new(clock);
        session.settle(&mut provider);

        // First char transitions draft from empty -> non-empty (updates sidebar draft indicator).
        session.execute("focus.set", &json!({"pane": "composer"})).unwrap();
        session.execute("composer.insert", &json!({"text": "H"})).unwrap();
        let v1 = session.view_arc();
        let v1_again = session.view_arc();
        assert!(std::sync::Arc::ptr_eq(&v1, &v1_again), "view_arc shares cached View without cloning");
        drop((v1, v1_again));

        // Subsequent typing neither clones `Data` nor diverges from a full `view::build`.
        let data_before = session.state.data.clone();
        session.execute("composer.insert", &json!({"text": "ello world"})).unwrap();
        assert!(session.state.data.ptr_eq(&data_before), "UI-only keystroke must not deep-clone Data");

        let fast_view = session.view_arc();
        let fresh_view = view::build(&session.state, session.clock.now());
        assert_eq!(
            serde_json::to_value(&*fast_view).unwrap(),
            serde_json::to_value(&fresh_view).unwrap(),
            "composer fast-path view must match a fresh full rebuild"
        );
    }

    #[test]
    fn insert_batch_sorts_and_deduplicates_messages_in_one_pass() {
        let mut data = crate::data::Data::default();
        let conv = ConversationId::new("c-1");
        let t = |secs: i64| DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap();
        let mk = |id: &str, secs: i64, body: &str| Message {
            id: MessageId::new(id),
            conversation: conv.clone(),
            author: PersonId::new("u-1"),
            sent: t(secs),
            body: body.into(),
            reply_to: None,
            quotes: None,
            mentions: Vec::new(),
            channel_mentions: Vec::new(),
            reactions: Vec::new(),
            images: Vec::new(),
            attachments: Vec::new(),
            edited: false,
            deleted: false,
            web_url: None,
            call_event: None,
        };
        data.insert_batch(&conv, vec![mk("m3", 30, "third"), mk("m1", 10, "first"), mk("m2", 20, "second")]);
        data.insert_batch(&conv, vec![mk("m2", 20, "second-edited"), mk("m0", 5, "zero")]);
        let msgs = data.messages(&conv);
        let ids: Vec<&str> = msgs.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["m0", "m1", "m2", "m3"]);
        assert_eq!(msgs[2].body, "second-edited");
    }

    #[test]
    fn bounded_set_evicts_oldest_and_settle_cap_surfaces_notice() {
        let mut set = crate::notify::BoundedSet::with_limit(3);
        for i in 0..5 {
            assert!(set.insert(format!("id-{i}")));
        }
        assert_eq!(set.len(), 3);
        assert!(!set.contains("id-0") && !set.contains("id-1"));
        assert!(set.contains("id-2") && set.contains("id-3") && set.contains("id-4"));

        struct EndlessProvider;
        impl hallway_provider::Provider for EndlessProvider {
            fn info(&self) -> hallway_provider::ProviderInfo {
                hallway_provider::ProviderInfo {
                    id: "endless".into(),
                    name: "endless".into(),
                    protocol_version: hallway_provider::PROTOCOL_VERSION,
                    capabilities: hallway_provider::CapabilitySet::default(),
                }
            }
            fn handle(&mut self, _: &hallway_provider::ProviderRequest) -> Vec<hallway_provider::ProviderEvent> {
                Vec::new()
            }
            fn poll(&mut self) -> Vec<hallway_provider::ProviderEvent> {
                vec![hallway_provider::ProviderEvent::People { people: Vec::new() }]
            }
        }
        let clock = FixedClock(DateTime::parse_from_rfc3339("2026-11-24T15:30:00Z").unwrap().with_timezone(&Utc));
        let mut session = Session::new(clock);
        let mut provider = EndlessProvider;
        let _ = session.settle(&mut provider);
        assert!(
            session.view().notice.as_deref().is_some_and(|n| n.contains("Sync paused")),
            "hitting MAX_SETTLE_ROUNDS should surface a notice: {:?}",
            session.view().notice
        );
    }
}
