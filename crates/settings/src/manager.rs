//! Live account lifecycle manager shared by the desktop and terminal apps.
//!
//! Owns the settings store, resolves CLI/env/profile Entra registration overrides, runs
//! cancellable background OAuth flows (`hallway-net`), manages OS keychain entries per profile,
//! and hot-swaps [`Host`] cleanly between Signed-Out, Live Graph, and Demo workspaces without
//! restarting the application.

use std::collections::HashMap;

use hallway_auth::Config;
use hallway_automation::Host;
use hallway_engine::{AccountAction, AccountMode, AccountProfileState, AccountState, Session};
use hallway_net::{DEFAULT_RELAY_URL, Keychain, RelayClientConfig, RelayKeychain, SignInHandle, SignInUpdate, SystemClock, WakeCallback};
use hallway_provider::{CapabilitySet, PROTOCOL_VERSION, Provider, ProviderEvent, ProviderInfo, ProviderRequest};

use crate::{AccountProfile, Settings, saved};

/// Launch options parsed by the desktop or terminal binary.
#[derive(Clone, Default)]
pub struct LaunchOptions {
    /// Explicit `--scenario <name>` (offline fixture/demo mode). `None` launches account-managed mode.
    pub scenario: Option<String>,
    /// Optional `--client-id` / `HALLWAY_CLIENT_ID` override.
    pub client_id: Option<String>,
    /// Optional `--tenant` / `HALLWAY_TENANT` override.
    pub tenant: Option<String>,
    /// Optional `--theme` override.
    pub theme: Option<String>,
    /// Optional UI wakeup callback fired when a live relay event arrives.
    pub wake: Option<WakeCallback>,
}

impl std::fmt::Debug for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchOptions")
            .field("scenario", &self.scenario)
            .field("client_id", &self.client_id)
            .field("tenant", &self.tenant)
            .field("theme", &self.theme)
            .field("wake", &self.wake.is_some())
            .finish()
    }
}

/// Zero-I/O placeholder provider used while the user is on the Welcome / Sign-In screen.
struct SignedOutProvider;

impl Provider for SignedOutProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo { id: "signed-out".into(), name: "Hallway".into(), protocol_version: PROTOCOL_VERSION, capabilities: CapabilitySet::default() }
    }

    fn handle(&mut self, _: &ProviderRequest) -> Vec<ProviderEvent> {
        Vec::new()
    }

    fn poll(&mut self) -> Vec<ProviderEvent> {
        Vec::new()
    }
}

struct InFlightSignIn {
    profile_id: String,
    config: Config,
    handle: SignInHandle,
}

/// Coordinates `Settings`, OS keychain tokens, background OAuth flows, and live `Host` swaps.
pub struct AccountManager {
    pub settings: Settings,
    managed: bool,
    cli_client_id: Option<String>,
    cli_tenant: Option<String>,
    wake: Option<WakeCallback>,
    in_flight: Option<InFlightSignIn>,
    /// Cached per-profile `(signed_in, token_status)` so UI/account refreshes do not repeatedly
    /// hit the OS keychain (and trigger OS unlock prompts).
    profile_status: HashMap<String, (bool, Option<String>)>,
    /// Cached optional bearer token from `RelayKeychain`, loaded at most once and only when a
    /// custom (non-default) relay URL is configured.
    relay_keychain_token: Option<Option<String>>,
}

fn token_status_from(tokens: &hallway_auth::Tokens) -> (bool, Option<String>) {
    let status = if tokens.refresh_token.is_some() {
        "Session active (renews automatically)".to_string()
    } else {
        format!("Access token until {}", tokens.expires_at.format("%H:%M UTC"))
    };
    (true, Some(status))
}

impl AccountManager {
    /// Open settings and construct the initial [`Host`] according to `opts`.
    ///
    /// # Errors
    /// When an explicit `--scenario` cannot be loaded or an explicit `--theme` is invalid.
    pub fn start(opts: LaunchOptions) -> Result<(Self, Host, Vec<String>), String> {
        let (settings, problems) = Settings::open();
        let managed = opts.scenario.is_none();
        let mut manager = Self {
            settings,
            managed,
            cli_client_id: opts.client_id,
            cli_tenant: opts.tenant,
            wake: opts.wake,
            in_flight: None,
            profile_status: HashMap::new(),
            relay_keychain_token: None,
        };

        let mut host = if let Some(scenario) = opts.scenario {
            manager.settings.keep_saved_in(None);
            let mut h = Host::fixture(&scenario)?;
            h.local_files = true;
            manager.settings.apply(&mut h);
            let state = manager.build_account_state(AccountMode::Live, None);
            h.session.set_account_state(state);
            h
        } else {
            let active_id = manager.settings.accounts().active;
            manager.connect_or_sign_in_host(&active_id)
        };

        if let Some(p) = problems.first() {
            let _ = host.execute("notice.show", &serde_json::json!({"text": p}));
        }
        if let Some(t) = &opts.theme {
            let id = if t == "terminal" { "auto" } else { t.as_str() };
            host.execute("appearance.set", &serde_json::json!({"theme": id}))?;
            manager.settings.tick(&mut host);
        }
        Ok((manager, host, problems))
    }

    /// True while a background browser or device-code sign-in is waiting on Microsoft.
    pub fn signing_in(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Advance settings persistence, identity capture, background OAuth polling, and account
    /// actions. Returns `true` when `host` was hot-swapped to a different session/account.
    pub fn tick(&mut self, host: &mut Host) -> bool {
        self.settings.tick(host);
        let is_live = self.managed && matches!(host.session.account_state().mode, AccountMode::Live);
        if is_live {
            self.settings.save_copy(host, false);
            self.capture_identity(host);
            if let Some(live) = host.provider.live_status() {
                let status = match host.session.account_state().relay_url.as_deref() {
                    Some(u) => format!("{live} ({u})"),
                    None => live,
                };
                host.session.set_relay_status(Some(status));
            }
        }
        let mut swapped = self.poll_sign_in(host);
        let actions = host.session.take_account_actions();
        for action in actions {
            swapped |= self.handle_action(host, action);
        }
        swapped
    }

    /// Flush saved copy, delete active relay subscriptions, and save `config.toml` on clean exit.
    pub fn shutdown(&mut self, host: &mut Host) {
        self.in_flight = None;
        self.settings.tick(host);
        if self.managed && matches!(host.session.account_state().mode, AccountMode::Live) {
            self.settings.save_copy(host, true);
        }
        Self::shutdown_provider(host);
        if let Err(e) = self.settings.flush() {
            eprintln!("hallway: settings weren't saved: {e}");
        }
    }

    /// Queue provider shutdown cleanup (e.g. `DELETE /v1.0/subscriptions/{id}`) and wait briefly
    /// for those requests to finish so subscriptions do not linger as orphans on Microsoft Graph.
    fn shutdown_provider(host: &mut Host) {
        host.provider.shutdown();
        for _ in 0..75 {
            if !host.provider.working() {
                break;
            }
            let _ = host.provider.poll();
            if !host.provider.working() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn resolve_config(&self, profile: &AccountProfile, with_channel_edits: bool) -> Result<Config, String> {
        let client_id = self.cli_client_id.clone().or_else(|| profile.client_id.clone());
        let tenant = self.cli_tenant.clone().or_else(|| profile.tenant.clone());
        let cfg = Config::resolve(client_id, tenant)?;
        Ok(if with_channel_edits { cfg.with_channel_edits() } else { cfg })
    }

    fn cached_profile_status(&mut self, profile: &AccountProfile) -> (bool, Option<String>) {
        if let Some(cached) = self.profile_status.get(&profile.id) {
            return cached.clone();
        }
        let status = match self.resolve_config(profile, false) {
            Ok(cfg) => match Keychain::for_profile(&profile.id, &cfg).load() {
                Ok(Some(tokens)) => token_status_from(&tokens),
                Ok(None) | Err(_) => (false, None),
            },
            Err(_) => (false, None),
        };
        self.profile_status.insert(profile.id.clone(), status.clone());
        status
    }

    fn cached_relay_keychain_token(&mut self) -> Option<String> {
        if let Some(cached) = &self.relay_keychain_token {
            return cached.clone();
        }
        let loaded = RelayKeychain::load().ok().flatten();
        self.relay_keychain_token = Some(loaded.clone());
        loaded
    }

    fn build_account_state(&mut self, mode: AccountMode, error: Option<String>) -> AccountState {
        let probe_keychain = self.managed && !matches!(mode, AccountMode::Demo);
        let accounts = self.settings.accounts();
        let profiles = accounts
            .profiles
            .iter()
            .map(|p| {
                let (signed_in, token_status) = if probe_keychain { self.cached_profile_status(p) } else { (false, None) };
                AccountProfileState {
                    id: p.id.clone(),
                    label: p.label.clone(),
                    client_id: p.client_id.clone(),
                    tenant: p.tenant.clone(),
                    channel_edits: p.channel_edits,
                    user_name: p.user_name.clone(),
                    signed_in,
                    token_status,
                }
            })
            .collect();
        let relay = if probe_keychain { self.resolve_relay() } else { None };
        let relay_url = relay.as_ref().map(|r| r.url.clone());
        let relay_has_token = relay.as_ref().is_some_and(|r| r.token.is_some())
            || std::env::var("HALLWAY_RELAY_TOKEN").ok().is_some_and(|s| !s.trim().is_empty())
            || self.relay_keychain_token.as_ref().is_some_and(Option::is_some)
            || self.settings.prefs().relay.token.as_deref().is_some_and(|s| !s.trim().is_empty());
        let relay_status = Some(match &relay_url {
            Some(u) => format!("Live updates via {u}"),
            None => "Manual refresh (F5) and on-open (no relay configured)".into(),
        });
        AccountState {
            managed: self.managed,
            mode,
            active_profile: accounts.active,
            profiles,
            error,
            keep_saved: self.settings.prefs().saved.keep,
            cache_dir: saved::folder().map(|d| d.display().to_string()),
            relay_url,
            relay_has_token,
            relay_status,
            needs_reauth: false,
            actions: Vec::new(),
        }
    }

    fn resolve_relay(&mut self) -> Option<RelayClientConfig> {
        let raw_url = match std::env::var("HALLWAY_RELAY_URL") {
            Ok(v) => {
                let trimmed = v.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
                    return None;
                }
                trimmed.to_string()
            }
            Err(_) => self.settings.prefs().relay.effective_url()?.to_string(),
        };
        let url = hallway_net::validate_relay_url(&raw_url).ok()?;
        let is_default = url.eq_ignore_ascii_case(DEFAULT_RELAY_URL);
        // The default public relay authenticates via each user's Entra OIDC `id_token` and never
        // needs a bearer token, so avoid waking the OS keychain for `relay:token` on default runs.
        let token = std::env::var("HALLWAY_RELAY_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| if is_default { None } else { self.cached_relay_keychain_token() })
            .or_else(|| self.settings.prefs().relay.token.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
        Some(RelayClientConfig { url, token })
    }

    fn connect_or_sign_in_host(&mut self, profile_id: &str) -> Host {
        let accounts = self.settings.accounts();
        let profile = accounts.profiles.iter().find(|p| p.id == profile_id).or_else(|| accounts.active_profile()).cloned().unwrap_or_default();
        let saved_dir = if self.settings.prefs().saved.keep { saved::folder() } else { None };
        self.settings.keep_saved_in(saved_dir);

        let config = match self.resolve_config(&profile, profile.channel_edits) {
            Ok(c) => c,
            Err(e) => return self.signed_out_host(Some(e)),
        };

        match Keychain::for_profile(&profile.id, &config).load() {
            Ok(Some(tokens)) => {
                self.profile_status.insert(profile.id.clone(), token_status_from(&tokens));
                self.live_graph_host(&profile, config, tokens)
            }
            Ok(None) => {
                self.profile_status.insert(profile.id.clone(), (false, None));
                self.signed_out_host(None)
            }
            Err(e) => {
                self.profile_status.insert(profile.id.clone(), (false, None));
                self.signed_out_host(Some(format!("Could not read OS keychain: {e}")))
            }
        }
    }

    fn live_graph_host(&mut self, profile: &AccountProfile, config: Config, tokens: hallway_auth::Tokens) -> Host {
        let relay = self.resolve_relay();
        let provider =
            hallway_net::with_web_previews(hallway_net::graph_provider_with_relay_wake(&profile.id, config, tokens, relay, self.wake.clone()));
        let session = Session::new(SystemClock);
        let mut host = Host::new(session, Box::new(provider), "graph");
        host.local_files = true;
        self.settings.apply(&mut host);
        self.settings.restore_saved_for(&mut host, profile.user_id.as_deref(), profile.id == "default");
        host.session.set_account_state(self.build_account_state(AccountMode::Live, None));
        host.settle();
        host
    }

    fn signed_out_host(&mut self, error: Option<String>) -> Host {
        let session = Session::new(SystemClock);
        let mut host = Host::new(session, Box::new(SignedOutProvider), "signed-out");
        host.local_files = true;
        self.settings.apply(&mut host);
        host.session.set_account_state(self.build_account_state(AccountMode::SignedOut, error));
        host
    }

    fn capture_identity(&mut self, host: &mut Host) {
        let Some((uid, name)) = host.session.me_identity() else { return };
        let active_id = self.settings.accounts().active;
        let needs_update = self
            .settings
            .accounts()
            .profiles
            .iter()
            .find(|p| p.id == active_id)
            .is_some_and(|p| p.user_id.as_deref() != Some(uid.as_str()) || p.user_name.as_deref() != Some(name.as_str()));
        if needs_update {
            let _ = self.settings.update_accounts(|a| {
                if let Some(p) = a.profiles.iter_mut().find(|p| p.id == active_id) {
                    p.user_id = Some(uid.clone());
                    p.user_name = Some(name.clone());
                }
            });
            let mode = host.session.account_state().mode.clone();
            let err = host.session.account_state().error.clone();
            host.session.set_account_state(self.build_account_state(mode, err));
        }
    }

    fn poll_sign_in(&mut self, host: &mut Host) -> bool {
        let updates = match &self.in_flight {
            Some(job) => (job.profile_id.clone(), job.handle.poll()),
            None => return false,
        };
        let (profile_id, list) = updates;
        let mut swapped = false;
        for u in list {
            match u {
                SignInUpdate::BrowserUrl(url) => {
                    host.session.set_sign_in_browser_url(profile_id.clone(), url);
                }
                SignInUpdate::DeviceCode(code) => {
                    host.session.set_sign_in_device_code(profile_id.clone(), code.user_code, code.verification_uri, code.message);
                }
                SignInUpdate::Succeeded(tokens) => {
                    let Some(job) = self.in_flight.take() else { break };
                    let keychain = Keychain::for_profile(&job.profile_id, &job.config);
                    if let Err(e) = keychain.save(&tokens) {
                        host.session.set_sign_in_error(format!("Signed in, but could not save token to OS keychain: {e}"));
                        break;
                    }
                    self.profile_status.insert(job.profile_id.clone(), token_status_from(&tokens));
                    let _ = self.settings.update_accounts(|a| {
                        a.active = job.profile_id.clone();
                    });
                    let profile = self.settings.accounts().profiles.into_iter().find(|p| p.id == job.profile_id).unwrap_or_default();
                    let saved_dir = if self.settings.prefs().saved.keep { saved::folder() } else { None };
                    self.settings.keep_saved_in(saved_dir);
                    Self::shutdown_provider(host);
                    *host = self.live_graph_host(&profile, job.config, tokens);
                    let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Signed in to {}.", profile.label)}));
                    swapped = true;
                    break;
                }
                SignInUpdate::Failed(err) => {
                    self.in_flight = None;
                    host.session.set_sign_in_error(err);
                    break;
                }
                SignInUpdate::Cancelled => {
                    self.in_flight = None;
                    host.session.set_sign_in_cancelled();
                    break;
                }
            }
        }
        swapped
    }

    fn start_sign_in(&mut self, host: &mut Host, profile_id: String, browser: bool, channel_edits: bool, select_account: bool) {
        self.in_flight = None;
        let accounts = self.settings.accounts();
        let Some(profile) = accounts.profiles.iter().find(|p| p.id == profile_id).cloned() else {
            host.session.set_sign_in_error(format!("Account profile `{profile_id}` was not found."));
            return;
        };
        let config = match self.resolve_config(&profile, channel_edits) {
            Ok(c) => c,
            Err(e) => {
                host.session.set_sign_in_error(e);
                return;
            }
        };
        let handle =
            if browser { SignInHandle::start_browser(config.clone(), select_account) } else { SignInHandle::start_device_code(config.clone()) };
        self.in_flight = Some(InFlightSignIn { profile_id, config, handle });
    }

    fn handle_action(&mut self, host: &mut Host, action: AccountAction) -> bool {
        match action {
            AccountAction::SignInBrowser { profile_id, channel_edits, select_account } => {
                self.start_sign_in(host, profile_id, true, channel_edits, select_account);
                false
            }
            AccountAction::SignInDeviceCode { profile_id, channel_edits } => {
                self.start_sign_in(host, profile_id, false, channel_edits, false);
                false
            }
            AccountAction::CancelSignIn => {
                self.in_flight = None;
                false
            }
            AccountAction::SignOut { profile_id } => {
                self.in_flight = None;
                let accounts = self.settings.accounts();
                let last_profile = accounts.profiles.len() <= 1;
                let mut warnings: Vec<String> = Vec::new();
                if let Some(profile) = accounts.profiles.iter().find(|p| p.id == profile_id) {
                    match self.resolve_config(profile, false) {
                        Ok(cfg) => {
                            if let Err(e) = Keychain::for_profile(&profile.id, &cfg).forget() {
                                warnings.push(format!("keychain: {e}"));
                            }
                        }
                        Err(e) => warnings.push(format!("keychain config: {e}")),
                    }
                    self.profile_status.insert(profile_id.clone(), (false, None));
                    if let Err(e) = self.settings.clear_saved_for("graph", profile.user_id.as_deref(), last_profile) {
                        warnings.push(format!("local cache: {e}"));
                    }
                }
                if let Err(e) = self.settings.update_accounts(|a| {
                    if let Some(p) = a.profiles.iter_mut().find(|p| p.id == profile_id) {
                        p.user_name = None;
                        p.user_id = None;
                    }
                }) {
                    warnings.push(format!("config: {e}"));
                }
                let notice = if warnings.is_empty() {
                    "Signed out; keychain token and local cache cleared.".to_string()
                } else {
                    format!("Signed out, but cleanup had errors ({}).", warnings.join("; "))
                };
                if self.managed && accounts.active == profile_id {
                    Self::shutdown_provider(host);
                    *host = self.signed_out_host(None);
                    let _ = host.execute("notice.show", &serde_json::json!({"text": notice}));
                    true
                } else {
                    let mode = host.session.account_state().mode.clone();
                    host.session.set_account_state(self.build_account_state(mode, None));
                    let _ = host.execute("notice.show", &serde_json::json!({"text": notice}));
                    false
                }
            }
            AccountAction::SwitchProfile { profile_id } => {
                self.in_flight = None;
                if self.managed && matches!(host.session.account_state().mode, AccountMode::Live) {
                    self.settings.save_copy(host, true);
                }
                let _ = self.settings.update_accounts(|a| {
                    a.active = profile_id.clone();
                });
                if self.managed {
                    Self::shutdown_provider(host);
                    *host = self.connect_or_sign_in_host(&profile_id);
                    true
                } else {
                    let mode = host.session.account_state().mode.clone();
                    host.session.set_account_state(self.build_account_state(mode, None));
                    false
                }
            }
            AccountAction::SaveProfile { profile_id, label, client_id, tenant, channel_edits, sign_in_after } => {
                let mut creds_changed = false;
                let _ = self.settings.update_accounts(|a| {
                    if let Some(p) = a.profiles.iter_mut().find(|p| p.id == profile_id) {
                        creds_changed = p.client_id != client_id || p.tenant != tenant;
                        p.label = label;
                        p.client_id = client_id;
                        p.tenant = tenant;
                        p.channel_edits = channel_edits;
                    }
                });
                if creds_changed {
                    self.profile_status.remove(&profile_id);
                }
                let mode = host.session.account_state().mode.clone();
                host.session.set_account_state(self.build_account_state(mode, None));
                if sign_in_after {
                    let select = self.settings.accounts().profiles.len() > 1;
                    let _ = host.execute("settings.close", &serde_json::json!({}));
                    let _ = host.execute(
                        "account.signIn",
                        &serde_json::json!({"method": "browser", "profile": profile_id, "channelEdits": channel_edits, "selectAccount": select}),
                    );
                }
                false
            }
            AccountAction::AddProfile { label, client_id, tenant, channel_edits, sign_in_after } => {
                let mut created_id = String::new();
                let _ = self.settings.update_accounts(|a| {
                    let id = a.next_id(&label);
                    created_id = id.clone();
                    a.profiles.push(AccountProfile { id: id.clone(), label, client_id, tenant, channel_edits, user_name: None, user_id: None });
                    a.active = id;
                });
                if !created_id.is_empty() {
                    self.profile_status.insert(created_id.clone(), (false, None));
                }
                let mode = host.session.account_state().mode.clone();
                host.session.set_account_state(self.build_account_state(mode, None));
                if sign_in_after && !created_id.is_empty() {
                    let _ = host.execute("settings.close", &serde_json::json!({}));
                    let _ = host.execute(
                        "account.signIn",
                        &serde_json::json!({"method": "browser", "profile": created_id, "channelEdits": channel_edits, "selectAccount": true}),
                    );
                }
                false
            }
            AccountAction::RemoveProfile { profile_id } => {
                let accounts = self.settings.accounts();
                let was_active = accounts.active == profile_id;
                let last_profile = accounts.profiles.len() <= 1;
                let mut warnings: Vec<String> = Vec::new();
                if let Some(profile) = accounts.profiles.iter().find(|p| p.id == profile_id) {
                    match self.resolve_config(profile, false) {
                        Ok(cfg) => {
                            if let Err(e) = Keychain::for_profile(&profile.id, &cfg).forget() {
                                warnings.push(format!("keychain: {e}"));
                            }
                        }
                        Err(e) => warnings.push(format!("keychain config: {e}")),
                    }
                    self.profile_status.remove(&profile_id);
                    if let Err(e) = self.settings.clear_saved_for("graph", profile.user_id.as_deref(), last_profile) {
                        warnings.push(format!("local cache: {e}"));
                    }
                }
                if let Err(e) = self.settings.update_accounts(|a| {
                    if a.profiles.len() > 1 {
                        a.profiles.retain(|p| p.id != profile_id);
                    }
                }) {
                    warnings.push(format!("config: {e}"));
                }
                let next_active = self.settings.accounts().active;
                let replaced = if self.managed && was_active {
                    Self::shutdown_provider(host);
                    *host = self.connect_or_sign_in_host(&next_active);
                    true
                } else {
                    let mode = host.session.account_state().mode.clone();
                    host.session.set_account_state(self.build_account_state(mode, None));
                    false
                };
                if !warnings.is_empty() {
                    let _ = host.execute(
                        "notice.show",
                        &serde_json::json!({"text": format!("Profile removed, but cleanup had errors ({}).", warnings.join("; "))}),
                    );
                }
                replaced
            }
            AccountAction::TryDemo => {
                self.in_flight = None;
                self.settings.keep_saved_in(None);
                match Host::fixture("busy-org") {
                    Ok(mut demo) => {
                        demo.local_files = true;
                        self.settings.apply(&mut demo);
                        demo.session.set_account_state(self.build_account_state(AccountMode::Demo, None));
                        Self::shutdown_provider(host);
                        *host = demo;
                        true
                    }
                    Err(e) => {
                        host.session.set_sign_in_error(format!("Could not open demo workspace: {e}"));
                        false
                    }
                }
            }
            AccountAction::LeaveDemo => {
                self.in_flight = None;
                let active_id = self.settings.accounts().active;
                *host = self.connect_or_sign_in_host(&active_id);
                true
            }
            AccountAction::SetKeepSaved(keep) => {
                if let Err(e) = self.settings.set_keep_saved(keep) {
                    let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Settings weren't saved: {e}")}));
                }
                host.session.set_cache_info(keep, saved::folder().map(|d| d.display().to_string()));
                false
            }
            AccountAction::ClearCache => {
                if let Err(e) = self.settings.clear_saved() {
                    let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Could not clear cache: {e}")}));
                }
                false
            }
            AccountAction::SetRelay { url, token } => self.handle_set_relay(host, url, token),
        }
    }

    fn handle_set_relay(&mut self, host: &mut Host, url: Option<String>, token: Option<Option<String>>) -> bool {
        if let Err(e) = self.settings.set_relay_url(url) {
            let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Relay settings weren't saved: {e}")}));
        }
        if let Some(tok_change) = token {
            let res = match &tok_change {
                Some(tok) => RelayKeychain::save(tok),
                None => RelayKeychain::forget(),
            };
            match res {
                Ok(()) => self.relay_keychain_token = Some(tok_change),
                Err(e) => {
                    let _ = host.execute("notice.show", &serde_json::json!({"text": format!("Relay token wasn't saved to keychain: {e}")}));
                }
            }
        }
        if self.managed && matches!(host.session.account_state().mode, AccountMode::Live) {
            self.settings.save_copy(host, true);
            Self::shutdown_provider(host);
            let active_id = self.settings.accounts().active;
            *host = self.connect_or_sign_in_host(&active_id);
            true
        } else {
            let mode = host.session.account_state().mode.clone();
            host.session.set_account_state(self.build_account_state(mode, None));
            false
        }
    }
}
