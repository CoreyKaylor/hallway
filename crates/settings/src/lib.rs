//! What the apps keep on this computer: the settings file, and the saved copy of the account
//! ([`saved`]).
//!
//! The settings file is `config.toml` in the platform's config folder (`~/.config/hallway/`
//! on Linux), read and written by craft-settings, which never fails to load, saves atomically a
//! moment after a change, keeps a backup and moves a damaged file aside.
//!
//! `HALLWAY_CONFIG_DIR` picks another folder; set to nothing, nothing is read or written
//! (tests and agents). The headless host behind the CLI and MCP never reads it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod manager;
pub mod saved;

pub use hallway_net::DEFAULT_RELAY_URL;

use craft_keymap::Overrides;
use craft_settings::{Location, SettingsStore};
use hallway_automation::Host;
use hallway_engine::time::{Local, TimeChoices, Zone};
use serde::{Deserialize, Serialize};

/// `[saved]`: whether to keep a copy of the account on this computer.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct SavedPrefs {
    pub keep: bool,
}

impl Default for SavedPrefs {
    fn default() -> Self {
        Self { keep: true }
    }
}

/// `[previews]`: whether non-Microsoft `https://` links fetch OpenGraph previews directly.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct PreviewPrefs {
    pub external: bool,
}

impl Default for PreviewPrefs {
    fn default() -> Self {
        Self { external: true }
    }
}

/// `[channels]`: whether channel names are normalized to lowercase `#channel-slug` form.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct ChannelPrefs {
    pub slug_names: bool,
}

impl Default for ChannelPrefs {
    fn default() -> Self {
        Self { slug_names: true }
    }
}

/// `[relay]`: Microsoft Graph webhook relay (`docs/relay.md`).
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct RelayPrefs {
    /// Public base URL of a `hallway-relay` instance.
    ///
    /// - Omitted (`None`): uses [`DEFAULT_RELAY_URL`].
    /// - Empty string (`Some("")`), `"off"`, or `"none"`: explicitly disables the relay (manual
    ///   `F5` and on-open refresh only).
    /// - Non-empty URL (`Some("https://...")`): uses that custom self-hosted relay.
    pub url: Option<String>,
    /// Optional bearer token fallback for headless hosts without an OS keychain.
    /// Desktop/TUI apps prefer the OS keychain (`RelayKeychain`) or `HALLWAY_RELAY_TOKEN`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl RelayPrefs {
    /// Effective relay URL: [`DEFAULT_RELAY_URL`] when unset, `None` when explicitly disabled
    /// (`""`, `"off"`, or `"none"`), or the configured custom URL.
    #[must_use]
    pub fn effective_url(&self) -> Option<&str> {
        match self.url.as_deref() {
            None => Some(DEFAULT_RELAY_URL),
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(trimmed)
                }
            }
        }
    }
}

/// One configured Microsoft Teams account profile (`[[accounts.profiles]]`).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct AccountProfile {
    /// Stable profile identifier (`"default"` for the first profile, slug for added accounts).
    pub id: String,
    /// Human-friendly label shown in the account switcher and settings.
    pub label: String,
    /// Custom Entra application (client) id; `None` / empty uses Hallway's built-in registration.
    pub client_id: Option<String>,
    /// Tenant id or domain; `None` / empty uses `"organizations"`.
    pub tenant: Option<String>,
    /// Whether to also request `ChannelMessage.ReadWrite` (requires admin consent).
    pub channel_edits: bool,
    /// Cached signed-in user display name (populated after Graph `/me` answers).
    pub user_name: Option<String>,
    /// Cached Graph user id so multi-account offline copies stay isolated per account.
    pub user_id: Option<String>,
}

impl Default for AccountProfile {
    fn default() -> Self {
        Self {
            id: "default".into(),
            label: "Primary account".into(),
            client_id: None,
            tenant: None,
            channel_edits: false,
            user_name: None,
            user_id: None,
        }
    }
}

/// `[accounts]`: multi-account profile list and which profile is currently active.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct AccountsPrefs {
    pub active: String,
    pub profiles: Vec<AccountProfile>,
}

impl Default for AccountsPrefs {
    fn default() -> Self {
        Self { active: "default".into(), profiles: vec![AccountProfile::default()] }
    }
}

impl AccountsPrefs {
    /// Ensure at least one profile exists and `active` names one of them.
    pub fn normalized(mut self) -> Self {
        if self.profiles.is_empty() {
            self.profiles.push(AccountProfile::default());
        }
        if !self.profiles.iter().any(|p| p.id == self.active) {
            self.active = self.profiles[0].id.clone();
        }
        self
    }

    /// The currently active profile (always present after normalization).
    pub fn active_profile(&self) -> Option<&AccountProfile> {
        self.profiles.iter().find(|p| p.id == self.active).or_else(|| self.profiles.first())
    }

    /// Generate a unique stable profile id for a new account.
    pub fn next_id(&self, label: &str) -> String {
        let base: String = label
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .trim_matches('-')
            .to_string();
        let base = if base.is_empty() || base == "default" { "account".to_string() } else { base };
        if !self.profiles.iter().any(|p| p.id == base) {
            return base;
        }
        for n in 2..10_000 {
            let candidate = format!("{base}-{n}");
            if !self.profiles.iter().any(|p| p.id == candidate) {
                return candidate;
            }
        }
        format!("{base}-new")
    }
}

/// What the file holds.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Prefs {
    /// Keys changed from their defaults, as `[[shortcuts]]` tables of `command` and `keys`
    /// (`keys.set` writes them; `keys.list` shows the result).
    #[serde(with = "craft_keymap::keymap::overrides_list")]
    pub shortcuts: Overrides,
    /// How times read (`[time]`: `zone`, `hours` = "24h" | "12h", `dates` = "month-day" |
    /// "day-month"); a key left out follows the system.
    pub time: TimeChoices,
    pub saved: SavedPrefs,
    pub appearance: AppearancePrefs,
    pub notifications: NotificationPrefs,
    pub previews: PreviewPrefs,
    pub channels: ChannelPrefs,
    pub relay: RelayPrefs,
    pub accounts: AccountsPrefs,
    pub calls: hallway_engine::CallPrefs,
}

/// `[notifications]`: what notifies (`notifications.set`), and in the terminal app how
/// (`via` = "auto" | "terminal" | "desktop" | "bell").
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct NotificationPrefs {
    pub enabled: bool,
    pub direct: bool,
    pub mentions: bool,
    pub preview: bool,
    pub sound: bool,
    pub via: Option<String>,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self::from_engine(&hallway_engine::NotifyPrefs::default(), None)
    }
}

impl NotificationPrefs {
    fn from_engine(p: &hallway_engine::NotifyPrefs, via: Option<String>) -> Self {
        Self { enabled: p.enabled, direct: p.direct, mentions: p.mentions, preview: p.preview, sound: p.sound, via }
    }

    fn engine(&self) -> hallway_engine::NotifyPrefs {
        hallway_engine::NotifyPrefs { enabled: self.enabled, direct: self.direct, mentions: self.mentions, preview: self.preview, sound: self.sound }
    }
}

/// `[appearance]`: `theme` is a theme id (`View.appearance.themes`), or `"auto"` (left out or
/// `"auto"` follows the system). Writing `"auto"` explicitly ensures switching back from a saved
/// theme overwrites the key in `config.toml` when craft-settings merges tables.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct AppearancePrefs {
    #[serde(with = "theme_serde")]
    pub theme: Option<String>,
}

mod theme_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(theme: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(theme.as_deref().unwrap_or("auto"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
        let raw = Option::<String>::deserialize(deserializer)?;
        Ok(raw.and_then(|s| {
            let trimmed = s.trim();
            (!trimmed.is_empty() && trimmed != "auto").then(|| trimmed.to_string())
        }))
    }
}

impl craft_settings::Settings for Prefs {
    const APP_ID: &'static str = "hallway";
    const SCHEMA_VERSION: u32 = 1;
}

/// The open settings file, and where the saved copy goes.
pub struct Settings {
    store: SettingsStore<Prefs>,
    /// The saved copy's folder; `None` when none is kept.
    saved_in: Option<std::path::PathBuf>,
    /// The revision and time of the last saved copy.
    last_copy: (u64, Option<chrono::DateTime<chrono::Utc>>),
    /// Next retry time and consecutive failure count after a transient `config.toml` write error.
    save_retry: Option<(chrono::DateTime<chrono::Utc>, u32)>,
}

impl Settings {
    /// Open the file where craft-settings finds it. The second value lists what to tell the
    /// person: a damaged file moved aside, sections reset to defaults, a folder that can't be
    /// written.
    pub fn open() -> (Self, Vec<String>) {
        Self::open_in(Location::Auto)
    }

    /// Open the file in `location` (`Location::Dir` for a test folder).
    pub fn open_in(location: Location) -> (Self, Vec<String>) {
        let (store, report) = open_store_with_retry(location);
        let mut problems = Vec::new();
        if let Some(moved) = &report.broken_moved_to {
            problems.push(format!("The settings file was damaged; it was kept as {} and defaults are used.", moved.display()));
        }
        for e in &report.section_errors {
            problems.push(format!("Settings: {e:?}; that section uses its defaults."));
        }
        if let Some(why) = &report.read_only {
            problems.push(format!("Settings can't be saved: {why}."));
        }
        let saved_in = if store.get().saved.keep { saved::folder() } else { None };
        (Self { store, saved_in, last_copy: (0, None), save_retry: None }, problems)
    }

    pub fn prefs(&self) -> &Prefs {
        self.store.get()
    }

    /// Normalized multi-account configuration (`[accounts]`).
    pub fn accounts(&self) -> AccountsPrefs {
        self.prefs().accounts.clone().normalized()
    }

    /// Update `[accounts]` in `config.toml` and flush immediately.
    ///
    /// # Errors
    /// When the settings file can't be written.
    pub fn update_accounts(&mut self, f: impl FnOnce(&mut AccountsPrefs)) -> Result<(), String> {
        let mut next = self.accounts();
        f(&mut next);
        let next = next.normalized();
        if self.store.update(|p| p.accounts = next) {
            self.store.flush().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Update `[saved] keep` and update the active cache directory accordingly.
    ///
    /// # Errors
    /// When the settings file can't be written.
    pub fn set_keep_saved(&mut self, keep: bool) -> Result<(), String> {
        self.saved_in = if keep { saved::folder() } else { None };
        if self.store.update(|p| p.saved.keep = keep) {
            self.store.flush().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Update `[relay] url` in `config.toml` and flush immediately.
    ///
    /// Passing `None` writes an explicit empty string (`url = ""`) so disabling the relay persists
    /// across restarts rather than falling back to [`DEFAULT_RELAY_URL`].
    ///
    /// # Errors
    /// When the settings file can't be written.
    pub fn set_relay_url(&mut self, url: Option<String>) -> Result<(), String> {
        let stored = Some(url.unwrap_or_default());
        if self.store.update(|p| p.relay.url = stored) {
            self.store.flush().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Where saved copies live when enabled.
    pub fn saved_dir(&self) -> Option<&std::path::Path> {
        self.saved_in.as_deref()
    }

    /// Clear all locally saved offline copies and cached pictures.
    ///
    /// # Errors
    /// When cached files cannot be deleted.
    pub fn clear_saved(&mut self) -> Result<usize, String> {
        let Some(dir) = saved::folder() else { return Ok(0) };
        self.last_copy = (0, None);
        saved::forget(&dir)
    }

    /// Clear only the offline saved copy belonging to `user_id` under `provider`.
    ///
    /// # Errors
    /// When the cached file cannot be deleted.
    pub fn clear_saved_for(&mut self, provider: &str, user_id: Option<&str>, last_profile: bool) -> Result<(), String> {
        let Some(dir) = saved::folder() else { return Ok(()) };
        self.last_copy = (0, None);
        if let Some(id) = user_id {
            let _ = saved::forget_one(&dir, provider, id)?;
        } else if last_profile {
            let _ = saved::forget(&dir)?;
        }
        Ok(())
    }

    /// Restore the saved offline copy for a specific account (`user_id`), falling back to the
    /// newest copy only when `allow_newest` is true (default profile before first identity capture).
    pub fn restore_saved_for(&self, host: &mut Host, user_id: Option<&str>, allow_newest: bool) -> bool {
        let Some(dir) = &self.saved_in else { return false };
        let provider = host.provider.info().id;
        let Some(copy) = saved::load_for(dir, &provider, user_id, allow_newest) else { return false };
        let pictures = copy.pictures.clone();
        if !host.session.restore(copy) {
            return false;
        }
        host.session.restore_pictures(saved::load_pictures(dir, &pictures));
        true
    }

    /// Where the file is, when there is one.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.store.path()
    }

    /// Give `host` these settings: how the system reads times, the person's time choices and
    /// shortcuts. Entries that can't be used are said on the notice line and kept in the file.
    pub fn apply(&self, host: &mut Host) {
        host.session.set_system_time(system_time());
        host.session.set_time_choices(self.prefs().time.clone());
        host.session.set_appearance(hallway_engine::appearance::Appearance { theme: self.prefs().appearance.theme.clone() });
        host.session.set_notify_prefs(self.prefs().notifications.engine());
        host.session.set_call_prefs(self.prefs().calls.clone());
        host.session.set_has_teams_app(has_teams_app_handler());
        host.session.set_external_previews(self.prefs().previews.external);
        host.session.set_channel_slugs(self.prefs().channels.slug_names);
        host.keymap.set_overrides(self.prefs().shortcuts.clone());
        let problems = host.keymap.problems();
        if !problems.is_empty() {
            let text = format!("{} shortcut setting(s) couldn't be used; keys.list shows them.", problems.len());
            let _ = host.execute("notice.show", &serde_json::json!({"text": text}));
        }
    }

    /// Take what changed in `host` (shortcuts or time settings, from a command, the control
    /// channel or MCP) and save it.
    /// Call every frame or tick; it writes only after a change, which is rare, so it writes at
    /// once. A failed save is said on the notice line.
    pub fn tick(&mut self, host: &mut Host) {
        let time = host.session.time_choices();
        let theme = &host.session.appearance().theme;
        let notify = host.session.notify_prefs();
        let calls = host.session.call_prefs();
        let external_previews = host.session.external_previews();
        let slug_names = host.session.channel_slugs();
        if !host.keys_changed
            && *time == self.prefs().time
            && *theme == self.prefs().appearance.theme
            && *notify == self.prefs().notifications.engine()
            && *calls == self.prefs().calls
            && external_previews == self.prefs().previews.external
            && slug_names == self.prefs().channels.slug_names
        {
            // A previous flush may have failed transiently (e.g. a sharing violation on Windows);
            // retry with backoff until the pending write lands on disk.
            if self.store.is_dirty() {
                let now = chrono::Utc::now();
                if self.save_retry.is_none_or(|(at, _)| now >= at) {
                    match self.store.flush() {
                        Ok(()) => self.save_retry = None,
                        Err(_) => self.schedule_save_retry(now),
                    }
                }
            }
            return;
        }
        host.keys_changed = false;
        let (shortcuts, time, theme, calls) = (host.keymap.overrides().clone(), time.clone(), theme.clone(), calls.clone());
        let notifications = NotificationPrefs::from_engine(notify, self.prefs().notifications.via.clone());
        if self.store.update(|p| {
            p.shortcuts = shortcuts;
            p.time = time;
            p.appearance.theme = theme;
            p.notifications = notifications;
            p.calls = calls;
            p.previews.external = external_previews;
            p.channels.slug_names = slug_names;
        }) {
            match self.store.flush() {
                Ok(()) => self.save_retry = None,
                Err(e) => {
                    self.schedule_save_retry(chrono::Utc::now());
                    let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Settings weren't saved: {e}")}));
                }
            }
        }
    }

    fn schedule_save_retry(&mut self, now: chrono::DateTime<chrono::Utc>) {
        let failures = self.save_retry.map_or(0, |(_, n)| n).saturating_add(1);
        let delay_ms = (500i64.saturating_mul(1i64 << failures.saturating_sub(1).min(6))).min(30_000);
        self.save_retry = Some((now + chrono::Duration::milliseconds(delay_ms), failures));
    }

    /// Keep the saved copies in `dir` (tests), or none.
    pub fn keep_saved_in(&mut self, dir: Option<std::path::PathBuf>) {
        self.saved_in = dir;
    }

    /// Show the saved copy of `host`'s account until its provider answers. `true` when there
    /// was one to show.
    pub fn restore_saved(&self, host: &mut Host) -> bool {
        let Some(dir) = &self.saved_in else { return false };
        let provider = host.provider.info().id;
        let Some(copy) = saved::load(dir, &provider) else { return false };
        let pictures = copy.pictures.clone();
        if !host.session.restore(copy) {
            return false;
        }
        // The pictures of the kept messages show at once too.
        host.session.restore_pictures(saved::load_pictures(dir, &pictures));
        true
    }

    /// Save a copy of the account when it changed and the last copy is a minute old, or now with
    /// `force` (on quit). A failed save is said on the notice line.
    pub fn save_copy(&mut self, host: &mut Host, force: bool) {
        let Some(dir) = self.saved_in.clone() else { return };
        let now = chrono::Utc::now();
        let revision = host.session.revision();
        let due = self.last_copy.1.is_none_or(|t| now - t >= chrono::Duration::minutes(1));
        if revision == self.last_copy.0 || (!force && !due) {
            return;
        }
        self.last_copy = (revision, Some(now));
        if let Err(e) = saved::save(&dir, host) {
            let _ = host.execute("notice.show", &serde_json::json!({"text": format!("The copy kept for offline wasn't saved: {e}")}));
        }
    }

    /// Save now (on quit).
    ///
    /// # Errors
    /// When the file can't be written.
    pub fn flush(&mut self) -> Result<(), String> {
        self.store.flush().map_err(|e| e.to_string())
    }
}

/// Open the settings store, recovering if a transient OS file lock (such as antivirus scanning on
/// Windows) prevented craft-settings from deleting its brand-new write probe on the first attempt.
fn open_store_with_retry(location: Location) -> (SettingsStore<Prefs>, craft_settings::LoadReport) {
    let (mut store, mut report) = SettingsStore::<Prefs>::open(location.clone());
    for delay_ms in [25u64, 75, 150] {
        if !matches!(report.read_only, Some(craft_settings::ReadOnlyReason::DirNotWritable(_))) {
            break;
        }
        let Some(dir) = report.dir.as_ref() else { break };
        let probe = dir.join(format!(".craft-settings-probe-{}", std::process::id()));
        if !probe.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        let _ = std::fs::remove_file(&probe);
        (store, report) = SettingsStore::<Prefs>::open(location.clone());
    }
    (store, report)
}

/// How this computer reads times: its IANA zone (or its offset now, when it names none), and the
/// clock and date order of its locale (`LC_ALL`, `LC_TIME`, `LANG`).
pub fn system_time() -> Local {
    let zone = iana_time_zone::get_timezone()
        .ok()
        .and_then(|name| Zone::parse(&name))
        .unwrap_or_else(|| Zone::from_offset_minutes(chrono::Local::now().offset().local_minus_utc() / 60));
    let locale = ["LC_ALL", "LC_TIME", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default();
    Local::for_locale(&locale, zone)
}

/// Best-effort check for whether this computer has an OS URL handler registered for `msteams://`
/// (e.g. Microsoft Teams on Windows/macOS, or `teams-for-linux` / a `.desktop` handler on Linux).
pub fn has_teams_app_handler() -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-mime")
            .args(["query", "default", "x-scheme-handler/msteams"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        std::path::Path::new("/Applications/Microsoft Teams.app").exists()
            || std::path::Path::new("/Applications/Microsoft Teams (work or school).app").exists()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("reg").args(["query", r"HKEY_CLASSES_ROOT\msteams"]).output().ok().is_some_and(|o| o.status.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}
