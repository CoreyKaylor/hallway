//! Microsoft Graph change-notification subscription manager (`includeResourceData: true`) driven
//! by an external [`RelayFeed`] (SSE stream in `crates/net` or `crates/web`, or a scripted feed
//! in tests).
//!
//! Pure state machine with zero I/O of its own: all Graph calls go through `GraphProvider::start`
//! and all decryption uses the client's in-memory [`EphemeralKey`].

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hallway_http::Request;
use hallway_model::{ConversationId, TeamId};
use hallway_provider::ProviderEvent;
use hallway_relay_protocol::{
    EphemeralKey, GraphNotification, GraphNotificationEnvelope, SIGNING_KEYS_URL, SigningKeys, ValidationError, client_state,
    parse_graph_conversation_id,
};
use serde_json::json;
use subtle::ConstantTimeEq;

use super::{ChatList, GraphProvider, Job, PRESENCE_BATCH, Target, channel_id, seg};
use crate::{map, wire};

/// Requested lifetime of every Graph subscription (under the 60-minute cap for presence and
/// short enough that crashed/sleeping clients auto-expire cleanly).
const SUBSCRIPTION_TTL_MINUTES: i64 = 55;
/// Renew subscriptions this many minutes before expiry.
const RENEW_BEFORE_MINUTES: i64 = 15;
/// Maximum concurrent per-chat subscriptions when `/users/{me}/chats/getAllMessages` is refused.
const MAX_CHAT_SUBS: usize = 12;
/// Maximum concurrent channel subscriptions to protect tenant-wide subscription quotas.
const MAX_CHANNEL_SUBS: usize = 12;
/// Debounce before tearing down and recreating an active presence subscription as `watched` grows.
const PRESENCE_RESUB_DEBOUNCE_SECONDS: i64 = 5;
/// Maximum orphaned presence subscriptions deleted in one reconciliation pass.
const MAX_ORPHAN_PRESENCE_DELETES: usize = 10;
/// Maximum bounded retries for transient presence subscription failures before waiting for F5/reconnect.
const MAX_PRESENCE_SUB_RETRIES: u32 = 4;
/// Base backoff (seconds) for transient presence subscription retries (30s, 60s, 120s, 240s).
const PRESENCE_RETRY_BASE_SECONDS: i64 = 30;
/// Minimum age (seconds) of the last presence batch before a newly created presence subscription
/// triggers a one-shot catch-up fetch to close the gap.
const PRESENCE_CREATED_RESYNC_STALE_SECONDS: i64 = 5;
/// Coalesce window for bursts of `Poke` events on the same conversation.
const POKE_COALESCE_MILLIS: i64 = 250;
/// Maximum concurrent Graph message fetches started by relay pokes/unverified notifications.
const MAX_INFLIGHT_POKE_CHECKS: usize = 4;
/// Maximum queued conversations waiting for a poke check slot.
const MAX_PENDING_POKES: usize = 64;
/// Minimum interval between relay-poke-triggered `/me/chats` list refreshes.
const POKE_CHATS_COOLDOWN_SECONDS: i64 = 5;
/// Minimum interval between relay-poke-triggered `/teams/{team}/allChannels` refreshes per team.
const POKE_TEAM_COOLDOWN_SECONDS: i64 = 30;
/// Bounds on queued unknown-channel pokes awaiting team-channel discovery.
const MAX_PENDING_TEAM_POKE_TEAMS: usize = 32;
const MAX_PENDING_TEAM_POKES_PER_TEAM: usize = 8;
/// Minimum interval between relay-initiated full resync checks (`Resync` / notification fallbacks).
const RELAY_RESYNC_COOLDOWN_SECONDS: i64 = 10;
/// Minimum interval between relay-triggered OAuth token refreshes after a `401` on channel register.
const RELAY_AUTH_REFRESH_COOLDOWN_SECONDS: i64 = 60;

/// Microsoft rotates its signing keys: read them again this often.
const SIGNING_KEYS_MAX_AGE_HOURS: i64 = 24;
/// Least time between two reads of the signing keys, whatever the relay sends.
const SIGNING_KEYS_RETRY_MINUTES: i64 = 5;

/// Events delivered from the relay SSE client to [`GraphProvider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayInput {
    /// Connected to the relay and ready to receive webhooks at `hook_url`.
    /// When `org_fanout` is true, the relay holds tenant-wide message subscriptions and delivers
    /// lightweight `Poke` events, so the client only registers its delegated presence subscription.
    Ready { hook_url: String, org_fanout: bool },
    /// Temporarily disconnected (reconnecting); fallback polling resumes automatically.
    Reconnecting { reason: String },
    /// Relay stopped or disabled.
    Disconnected,
    /// Raw Microsoft Graph webhook JSON envelope delivered over SSE.
    Notification { payload: String },
    /// Org fan-out lightweight poke: fetch latest changes for `conversation` directly from Graph.
    Poke { conversation: String, change_type: Option<String> },
    /// Relay reported a replay gap or slow-consumer lag; trigger an immediate catch-up check.
    Resync { reason: String },
    /// Relay rejected channel registration with HTTP 401/403 (e.g. expired 1h OIDC `id_token`);
    /// triggers a rate-limited OAuth token refresh so a fresh `id_token` is supplied.
    AuthRequired,
}

/// Non-blocking stream of relay events polled by [`GraphProvider::poll`].
pub trait RelayFeed: Send {
    fn poll(&mut self) -> Vec<RelayInput>;
    /// Tell an org fan-out relay which canonical conversation IDs this client wants pokes for.
    fn set_watched(&mut self, _conversations: Vec<String>) {}
    /// Supply the signed-in user's Microsoft Entra OpenID Connect `id_token` (proves user identity
    /// to an org fan-out relay; never a Microsoft Graph access token).
    fn set_identity_token(&mut self, _token: Option<String>) {}
}

/// Live relay diagnostic state surfaced to settings and diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RelayStatus {
    #[default]
    Off,
    Connecting,
    Live {
        subscriptions: usize,
        org_fanout: bool,
        presence: bool,
        chats_all: bool,
        chats: usize,
        channels: usize,
    },
    Reconnecting {
        reason: String,
    },
}

/// Logical resource a Graph subscription watches.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum SubTarget {
    Presence,
    ChatsAll,
    Chat(ConversationId),
    Channel(ConversationId),
}

#[derive(Clone, Debug)]
struct ActiveSub {
    id: String,
    target: SubTarget,
    client_state: String,
    expires_at: DateTime<Utc>,
    renewing: bool,
}

#[derive(Default)]
pub(super) struct RelayState {
    feed: Option<Box<dyn RelayFeed>>,
    crypto_seed: [u8; 32],
    key: Option<EphemeralKey>,
    key_failed: bool,
    signing_keys: Option<SigningKeys>,
    signing_keys_at: Option<DateTime<Utc>>,
    signing_keys_asked: Option<DateTime<Utc>>,
    signing_key_unknown: bool,
    hook_url: Option<String>,
    org_fanout: bool,
    connected: bool,
    ever_ready: bool,
    had_disconnect: bool,
    reconnecting: Option<String>,
    next_seq: u64,
    active: HashMap<String, ActiveSub>,
    by_target: HashMap<SubTarget, String>,
    pending: HashSet<SubTarget>,
    refused: HashSet<SubTarget>,
    chats_all_refused: bool,
    presence_covered: Vec<String>,
    presence_dirty_since: Option<DateTime<Utc>>,
    presence_deleting: usize,
    presence_reconciling: bool,
    presence_reconciled_for_hook: bool,
    presence_retries: u32,
    presence_retry_at: Option<DateTime<Utc>>,
    presence_last_error: Option<String>,
    watched_sent: Vec<String>,
    identity_token_sent: Option<String>,
    last_poke_check: HashMap<ConversationId, DateTime<Utc>>,
    recheck_pokes: HashSet<ConversationId>,
    last_poke_chats_at: Option<DateTime<Utc>>,
    last_poke_team_at: HashMap<TeamId, DateTime<Utc>>,
    pub(super) pending_team_pokes: HashMap<TeamId, Vec<ConversationId>>,
    last_resync_at: Option<DateTime<Utc>>,
    last_auth_refresh_at: Option<DateTime<Utc>>,
    pub(super) recheck_chats: bool,
}

impl RelayState {
    pub(super) fn attach(&mut self, feed: Box<dyn RelayFeed>, crypto_seed: [u8; 32]) {
        self.feed = Some(feed);
        self.crypto_seed = crypto_seed;
        self.key = None;
        self.key_failed = false;
        self.org_fanout = false;
        self.connected = false;
        self.ever_ready = false;
        self.had_disconnect = false;
        self.reconnecting = None;
        self.presence_deleting = 0;
        self.presence_reconciling = false;
        self.presence_reconciled_for_hook = false;
        self.presence_retries = 0;
        self.presence_retry_at = None;
        self.presence_last_error = None;
        self.watched_sent.clear();
        self.identity_token_sent = None;
        self.last_poke_check.clear();
        self.recheck_pokes.clear();
        self.last_poke_chats_at = None;
        self.last_poke_team_at.clear();
        self.pending_team_pokes.clear();
        self.last_resync_at = None;
        self.last_auth_refresh_at = None;
        self.recheck_chats = false;
    }

    pub(super) fn configured(&self) -> bool {
        self.feed.is_some()
    }

    pub(super) fn is_live(&self) -> bool {
        self.connected && (self.org_fanout || !self.active.is_empty())
    }

    pub(super) fn covers_presence(&self) -> bool {
        self.connected && self.by_target.contains_key(&SubTarget::Presence)
    }

    pub(super) fn reset_presence_retry(&mut self) {
        self.refused.remove(&SubTarget::Presence);
        self.presence_retries = 0;
        self.presence_retry_at = None;
        self.presence_reconciled_for_hook = false;
    }

    pub(super) fn status_line(&self) -> Option<String> {
        match self.status() {
            RelayStatus::Off => None,
            RelayStatus::Connecting => Some("Relay connecting…".into()),
            RelayStatus::Reconnecting { reason } => Some(format!("Relay reconnecting ({reason})")),
            RelayStatus::Live { org_fanout, presence, chats_all, chats, channels, .. } => {
                let msg_mode = if org_fanout {
                    "org fan-out".to_string()
                } else if chats_all {
                    if channels > 0 { format!("chats + {channels} channels") } else { "chats".into() }
                } else if chats > 0 || channels > 0 {
                    format!("{chats} chats, {channels} channels")
                } else {
                    "messages on open/F5".into()
                };
                let presence_note = if presence {
                    "presence push active".to_string()
                } else if self.presence_reconciling || self.presence_deleting > 0 {
                    "reconciling presence subscription…".to_string()
                } else if self.refused.contains(&SubTarget::Presence) {
                    match &self.presence_last_error {
                        Some(err) => format!("presence push unavailable ({err}); refreshing on focus/open"),
                        None => "presence push unavailable; refreshing on focus/open".into(),
                    }
                } else if self.presence_retry_at.is_some() {
                    "presence push retrying; refreshing on focus/open".into()
                } else {
                    "presence starting…".into()
                };
                Some(format!("Relay live · {msg_mode} · {presence_note}"))
            }
        }
    }

    pub(super) fn covers_conversation(&self, conv: &ConversationId) -> bool {
        if !self.connected {
            return false;
        }
        if self.org_fanout {
            return true;
        }
        if self.by_target.contains_key(&SubTarget::Channel(conv.clone())) || self.by_target.contains_key(&SubTarget::Chat(conv.clone())) {
            return true;
        }
        !conv.as_str().contains('/') && self.by_target.contains_key(&SubTarget::ChatsAll)
    }

    pub(super) fn status(&self) -> RelayStatus {
        if self.feed.is_none() {
            return RelayStatus::Off;
        }
        if let Some(reason) = &self.reconnecting {
            return RelayStatus::Reconnecting { reason: reason.clone() };
        }
        if !self.connected {
            return RelayStatus::Connecting;
        }
        let presence = self.by_target.contains_key(&SubTarget::Presence);
        let chats_all = self.by_target.contains_key(&SubTarget::ChatsAll);
        let chats = self.by_target.keys().filter(|k| matches!(k, SubTarget::Chat(_))).count();
        let channels = self.by_target.keys().filter(|k| matches!(k, SubTarget::Channel(_))).count();
        RelayStatus::Live { subscriptions: self.active.len(), org_fanout: self.org_fanout, presence, chats_all, chats, channels }
    }

    fn next_client_state(&mut self) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        client_state(&self.crypto_seed, self.next_seq)
    }
}

impl GraphProvider {
    /// Attach a [`RelayFeed`] and 32-byte random seed (from OS/browser CSPRNG) to enable live
    /// Graph webhook push notifications with client-side E2E decryption.
    #[must_use]
    pub fn with_relay(mut self, feed: Box<dyn RelayFeed>, crypto_seed: [u8; 32]) -> Self {
        self.relay.attach(feed, crypto_seed);
        self.sync_relay_identity_token();
        self
    }

    /// Current live-update relay status for diagnostics and settings UI.
    pub fn relay_status(&self) -> RelayStatus {
        self.relay.status()
    }

    /// Queue best-effort `DELETE /v1.0/subscriptions/{id}` for every active subscription on quit.
    pub fn shutdown_subscriptions(&mut self) {
        self.relay.connected = false;
        self.relay.presence_deleting = 0;
        self.relay.presence_reconciling = false;
        self.relay.presence_retry_at = None;
        let ids: Vec<String> = self.relay.active.keys().cloned().collect();
        self.relay.active.clear();
        self.relay.by_target.clear();
        self.relay.pending.clear();
        for id in ids {
            let url = self.url(&format!("/subscriptions/{}", seg(&id)));
            self.start(Job::DeleteSubscription { target: None }, Request::delete(url));
        }
    }

    /// Delete active subscriptions before recreating them against a new hook URL or relay mode,
    /// waiting for any prior presence `DELETE` to finish before issuing a new presence `POST`.
    fn clear_subscriptions_for_reconnect(&mut self) {
        let entries: Vec<(String, SubTarget)> = self.relay.active.drain().map(|(id, sub)| (id, sub.target)).collect();
        self.relay.by_target.clear();
        self.relay.pending.clear();
        self.relay.refused.clear();
        self.relay.chats_all_refused = false;
        self.relay.presence_reconciling = false;
        self.relay.presence_reconciled_for_hook = false;
        self.relay.presence_retries = 0;
        self.relay.presence_retry_at = None;
        self.relay.presence_last_error = None;
        self.relay.watched_sent.clear();
        for (id, target) in entries {
            let delete_target = if target == SubTarget::Presence {
                self.relay.presence_deleting += 1;
                Some(SubTarget::Presence)
            } else {
                None
            };
            let url = self.url(&format!("/subscriptions/{}", seg(&id)));
            self.start(Job::DeleteSubscription { target: delete_target }, Request::delete(url));
        }
    }

    pub(super) fn sync_relay_identity_token(&mut self) {
        let current = self.tokens.as_ref().and_then(|t| t.id_token.as_deref());
        if self.relay.identity_token_sent.as_deref() == current {
            return;
        }
        let next = current.map(str::to_string);
        self.relay.identity_token_sent = next.clone();
        if let Some(feed) = self.relay.feed.as_mut() {
            feed.set_identity_token(next);
        }
    }

    pub(super) fn poll_relay(&mut self) {
        self.sync_relay_identity_token();
        let inputs = match self.relay.feed.as_mut() {
            Some(feed) => feed.poll(),
            None => return,
        };
        for input in inputs {
            self.handle_relay_input(input);
        }
        self.flush_coalesced_pokes();
        self.sync_subscriptions();
        self.renew_expiring_subscriptions();
    }

    /// Drop any locally tracked subscription whose expiry already passed (e.g. after sleep/wake)
    /// so `sync_subscriptions` recreates them immediately.
    pub(super) fn expire_stale_subscriptions(&mut self, now: DateTime<Utc>) {
        let expired: Vec<String> = self.relay.active.values().filter(|s| s.expires_at <= now).map(|s| s.id.clone()).collect();
        for id in expired {
            if let Some(sub) = self.relay.active.remove(&id) {
                self.relay.by_target.remove(&sub.target);
            }
        }
    }

    fn handle_relay_input(&mut self, input: RelayInput) {
        match input {
            RelayInput::Ready { hook_url, org_fanout } => {
                let hook_changed = self.relay.hook_url.as_deref() != Some(hook_url.as_str());
                let mode_changed = self.relay.org_fanout != org_fanout;
                self.relay.hook_url = Some(hook_url);
                self.relay.org_fanout = org_fanout;
                self.relay.connected = true;
                self.relay.reconnecting = None;
                if hook_changed || mode_changed {
                    // Existing Graph subscriptions point to an older hook URL or mode; recreate cleanly.
                    self.clear_subscriptions_for_reconnect();
                } else {
                    self.relay.reset_presence_retry();
                }
                let was_ready = self.relay.ever_ready;
                self.relay.ever_ready = true;
                if std::mem::take(&mut self.relay.had_disconnect) || (!was_ready && self.me.is_some()) {
                    // Catch up anything missed while disconnected, during startup between Snapshot
                    // and initial relay registration, or while subscriptions re-registered.
                    self.trigger_resync_check();
                }
                self.ensure_ephemeral_key();
            }
            RelayInput::Reconnecting { reason } => {
                let was_connected = self.relay.connected;
                self.relay.connected = false;
                self.relay.had_disconnect = true;
                self.relay.reconnecting = Some(reason);
                // Run a single catch-up check when losing a live connection (not on retry loops).
                if was_connected {
                    self.trigger_resync_check();
                }
            }
            RelayInput::Disconnected => {
                self.relay.connected = false;
                self.relay.had_disconnect = true;
                self.relay.reconnecting = None;
            }
            RelayInput::Resync { .. } => {
                self.trigger_rate_limited_resync();
            }
            RelayInput::AuthRequired => {
                self.refresh_identity_for_relay();
            }
            RelayInput::Notification { payload } => {
                self.on_relay_notification(&payload);
            }
            RelayInput::Poke { conversation, .. } => {
                self.on_relay_poke(ConversationId::new(conversation));
            }
        }
    }

    fn refresh_identity_for_relay(&mut self) {
        let now = self.clock.now();
        if self.relay.last_auth_refresh_at.is_some_and(|t| now - t < Duration::seconds(RELAY_AUTH_REFRESH_COOLDOWN_SECONDS)) {
            return;
        }
        if self.tokens.as_ref().and_then(|t| t.refresh_token.as_ref()).is_some() {
            self.relay.last_auth_refresh_at = Some(now);
            self.renew();
        }
    }

    fn is_known_conversation(&self, conv: &ConversationId) -> bool {
        self.live.loaded.contains(conv) || self.targets.contains_key(conv) || self.live.open.as_ref() == Some(conv)
    }

    fn inflight_poke_checks(&self) -> usize {
        self.inflight.values().filter(|call| matches!(call.job, Job::Check { .. } | Job::Messages { before: None, .. })).count()
    }

    fn schedule_poke_check_chats(&mut self) {
        let now = self.clock.now();
        if self.live.slow_until.is_some_and(|until| now < until) {
            return;
        }
        if self.relay.last_poke_chats_at.is_some_and(|t| now - t < Duration::seconds(POKE_CHATS_COOLDOWN_SECONDS)) {
            return;
        }
        self.relay.last_poke_chats_at = Some(now);
        if self.pending(|j| matches!(j, Job::CheckChats { .. })) {
            self.relay.recheck_chats = true;
        } else {
            let list = if self.two_lists { ChatList::Previews } else { ChatList::Both };
            let url = self.url(list.path());
            self.start(Job::CheckChats { list }, Request::get(url));
        }
    }

    fn schedule_poke_team_channels(&mut self, team: TeamId, conv: ConversationId) {
        // Anti-amplification: only refresh channels for a team this signed-in user belongs to.
        if !self.teams.iter().any(|t| t.id == team) {
            return;
        }
        let now = self.clock.now();
        if self.live.slow_until.is_some_and(|until| now < until) {
            return;
        }
        if self.relay.pending_team_pokes.len() < MAX_PENDING_TEAM_POKE_TEAMS || self.relay.pending_team_pokes.contains_key(&team) {
            let queued = self.relay.pending_team_pokes.entry(team.clone()).or_default();
            if !queued.contains(&conv) && queued.len() < MAX_PENDING_TEAM_POKES_PER_TEAM {
                queued.push(conv);
            }
        }
        if self.pending(|j| matches!(j, Job::RefreshTeamChannels { team: t, .. } if *t == team)) {
            return;
        }
        if self.relay.last_poke_team_at.get(&team).is_some_and(|t| now - *t < Duration::seconds(POKE_TEAM_COOLDOWN_SECONDS)) {
            return;
        }
        self.relay.last_poke_team_at.insert(team.clone(), now);
        let url = self.url(&format!("/teams/{}/allChannels?$select=id,displayName,webUrl", seg(team.as_str())));
        self.start(Job::RefreshTeamChannels { team, all: true, pages: 0, last_next: None }, Request::get(url));
    }

    fn trigger_rate_limited_resync(&mut self) {
        let now = self.clock.now();
        if self.live.slow_until.is_some_and(|until| now < until) {
            return;
        }
        if self.relay.last_resync_at.is_some_and(|t| now - t < Duration::seconds(RELAY_RESYNC_COOLDOWN_SECONDS)) {
            return;
        }
        self.relay.last_resync_at = Some(now);
        self.trigger_resync_check();
    }

    fn on_relay_poke(&mut self, conv: ConversationId) {
        if self.tokens.is_none() || self.build.is_some() || self.me.is_none() {
            return;
        }
        // Never issue direct per-conversation Graph GETs for unknown IDs supplied by a relay;
        // coalesce unknown chat IDs into a rate-limited chat-list check and unknown channel IDs
        // (for known teams only) into a rate-limited team-channels refresh.
        if !self.is_known_conversation(&conv) {
            if let Some((team_str, _)) = conv.as_str().split_once('/') {
                self.schedule_poke_team_channels(TeamId::new(team_str), conv);
            } else {
                self.schedule_poke_check_chats();
            }
            return;
        }
        let now = self.clock.now();
        let recently = self.relay.last_poke_check.get(&conv).is_some_and(|t| now - *t < Duration::milliseconds(POKE_COALESCE_MILLIS));
        let busy = self.checking(&conv)
            || self.pending(|j| matches!(j, Job::Messages { conversation, before: None } if conversation == &conv))
            || self.live.slow_until.is_some_and(|until| now < until)
            || self.inflight_poke_checks() >= MAX_INFLIGHT_POKE_CHECKS;
        if busy || recently {
            if self.relay.recheck_pokes.len() < MAX_PENDING_POKES {
                self.relay.recheck_pokes.insert(conv);
            }
            return;
        }
        self.dispatch_poke_check(conv, now);
    }

    fn is_sidebar_channel(&self, conv: &ConversationId) -> bool {
        conv.as_str().contains('/')
            && (self.live.open.as_ref() == Some(conv) || self.live.channels.contains(conv) || self.listing.first.contains(conv))
    }

    fn dispatch_poke_check(&mut self, conv: ConversationId, now: DateTime<Utc>) {
        self.relay.last_poke_check.insert(conv.clone(), now);
        if self.live.loaded.contains(&conv) {
            self.check(&conv);
            return;
        }
        // Known unloaded chat (e.g. a calendar meeting or DM not yet opened): load its newest
        // messages directly so comments arrive even if `/me/chats` lags behind the webhook,
        // and coalesce a rate-limited chat preview refresh.
        if !conv.as_str().contains('/') {
            self.load(&conv, None, super::MAX_PAGE);
            self.schedule_poke_check_chats();
        } else if self.is_sidebar_channel(&conv) {
            // Unloaded channel kept in the sidebar: load its newest messages so unread badges
            // and @mention notifications fire even before the channel is clicked.
            self.load(&conv, None, super::MAX_PAGE);
        }
    }

    fn flush_coalesced_pokes(&mut self) {
        if self.relay.recheck_pokes.is_empty() || self.tokens.is_none() || self.build.is_some() || self.me.is_none() {
            return;
        }
        let now = self.clock.now();
        if self.live.slow_until.is_some_and(|until| now < until) {
            return;
        }
        let budget = MAX_INFLIGHT_POKE_CHECKS.saturating_sub(self.inflight_poke_checks());
        if budget == 0 {
            return;
        }
        let ready: Vec<ConversationId> = self
            .relay
            .recheck_pokes
            .iter()
            .filter(|c| {
                !self.checking(c)
                    && !self.pending(|j| matches!(j, Job::Messages { conversation, before: None } if conversation == *c))
                    && self.relay.last_poke_check.get(*c).is_none_or(|t| now - *t >= Duration::milliseconds(POKE_COALESCE_MILLIS))
            })
            .take(budget)
            .cloned()
            .collect();
        for conv in ready {
            self.relay.recheck_pokes.remove(&conv);
            if self.is_known_conversation(&conv) {
                self.dispatch_poke_check(conv, now);
            }
        }
    }

    fn ensure_ephemeral_key(&mut self) {
        if self.relay.key.is_some() || self.relay.key_failed {
            return;
        }
        let now = self.clock.now();
        match EphemeralKey::generate_from_seed(self.relay.crypto_seed, now) {
            Ok(key) => self.relay.key = Some(key),
            Err(err) => {
                self.relay.key_failed = true;
                self.out.push(ProviderEvent::Failed {
                    request: "relay".into(),
                    client_ref: None,
                    error: format!("couldn't generate relay encryption key ({err}); live push disabled, press F5 to refresh"),
                });
            }
        }
    }

    /// Read Microsoft's signing keys when there are none, they are old, or a token named another.
    fn refresh_signing_keys(&mut self) {
        let now = self.clock.now();
        let old = self.relay.signing_keys_at.is_none_or(|t| now - t >= Duration::hours(SIGNING_KEYS_MAX_AGE_HOURS));
        let asked = self.relay.signing_keys_asked.is_some_and(|t| now - t < Duration::minutes(SIGNING_KEYS_RETRY_MINUTES));
        if !(old || self.relay.signing_key_unknown) || asked || self.pending(|j| matches!(j, Job::SigningKeys)) {
            return;
        }
        self.relay.signing_keys_asked = Some(now);
        self.start(Job::SigningKeys, Request::get(SIGNING_KEYS_URL));
    }

    pub(super) fn on_signing_keys(&mut self, keys: SigningKeys) {
        // An answer without usable keys doesn't replace working ones.
        if keys.is_empty() {
            return;
        }
        self.relay.signing_keys = Some(keys);
        self.relay.signing_keys_at = Some(self.clock.now());
        self.relay.signing_key_unknown = false;
    }

    /// Whether `tokens` prove that Microsoft Graph sent a notification for this app and tenant.
    fn sent_by_graph(&mut self, tokens: &[String]) -> bool {
        let (Some(keys), Some(tenant)) = (self.relay.signing_keys.as_ref(), self.tenant.as_deref()) else { return false };
        let checked = keys.verify_all(tokens, &self.config.client_id, tenant, self.clock.now());
        if checked == Err(ValidationError::UnknownKey) {
            self.relay.signing_key_unknown = true;
        }
        checked.is_ok()
    }

    fn sync_subscriptions(&mut self) {
        if !self.relay.connected || self.tokens.is_none() || self.build.is_some() || self.me.is_none() {
            return;
        }
        self.ensure_ephemeral_key();
        if self.relay.key.is_none() || self.relay.hook_url.is_none() {
            return;
        }

        self.refresh_signing_keys();

        // 1. Presence subscription (1 delegated subscription covering up to 650 watched people).
        self.sync_presence_subscription();

        // 2. When the relay maintains org-wide message subscriptions, push our watched conversation
        //    list to the relay instead of creating colliding per-chat / per-channel Graph subscriptions.
        if self.relay.org_fanout {
            self.sync_watched_conversations();
            return;
        }

        // 3. Delegated-only relay: probe `/users/{me}/chats/getAllMessages`, fallback to top active chats.
        if !self.relay.chats_all_refused {
            self.ensure_subscription(SubTarget::ChatsAll);
        } else {
            let chat_targets = self.desired_chat_targets();
            for conv in chat_targets {
                self.ensure_subscription(SubTarget::Chat(conv));
            }
        }

        // 4. Channel messages for open and loaded channels (within quota cap).
        for conv in self.desired_channel_targets() {
            self.ensure_subscription(SubTarget::Channel(conv));
        }
    }

    fn sync_watched_conversations(&mut self) {
        let mut desired: Vec<String> = self.targets.keys().map(|id| id.as_str().to_string()).collect();
        if let Some(open) = &self.live.open {
            desired.push(open.as_str().to_string());
        }
        desired.sort();
        desired.dedup();
        if desired.is_empty() || desired == self.relay.watched_sent {
            return;
        }
        self.relay.watched_sent = desired.clone();
        if let Some(feed) = self.relay.feed.as_mut() {
            feed.set_watched(desired);
        }
    }

    fn sync_presence_subscription(&mut self) {
        if !self.relay.connected
            || self.watched.is_empty()
            || self.relay.refused.contains(&SubTarget::Presence)
            || self.relay.presence_deleting > 0
            || self.relay.presence_reconciling
            || self.relay.pending.contains(&SubTarget::Presence)
        {
            return;
        }
        let now = self.clock.now();
        if self.relay.presence_retry_at.is_some_and(|at| now < at) {
            return;
        }
        let mut desired: Vec<String> = self.watched.iter().filter(|id| valid_presence_id(id)).take(PRESENCE_BATCH).cloned().collect();
        desired.sort();
        desired.dedup();
        if desired.is_empty() {
            return;
        }
        // If watched set expanded beyond what the active presence subscription covers, debounce
        // replacement briefly so scrolling does not churn DELETE/POST on Graph. Keep previously
        // covered IDs up to Graph's 650-ID cap so switching conversations does not churn.
        if let Some(existing_id) = self.relay.by_target.get(&SubTarget::Presence).cloned() {
            let covered_all = desired.iter().all(|id| self.relay.presence_covered.binary_search(id).is_ok());
            if covered_all {
                self.relay.presence_dirty_since = None;
                return;
            }
            let dirty_since = *self.relay.presence_dirty_since.get_or_insert(now);
            if now - dirty_since < Duration::seconds(PRESENCE_RESUB_DEBOUNCE_SECONDS) {
                return;
            }
            self.relay.presence_dirty_since = None;
            self.relay.presence_covered = merge_presence_ids(&desired, &self.relay.presence_covered);
            // Wait for DELETE to finish before POSTing the replacement so we never collide with
            // Microsoft Graph's 1-presence-subscription-per-(app, user) cap.
            self.remove_subscription(&existing_id);
            return;
        }
        self.relay.presence_covered = merge_presence_ids(&desired, &self.relay.presence_covered);
        self.ensure_subscription(SubTarget::Presence);
    }

    fn desired_chat_targets(&self) -> Vec<ConversationId> {
        let mut out = Vec::new();
        if let Some(open) = &self.live.open
            && !open.as_str().contains('/')
        {
            out.push(open.clone());
        }
        // Prefer the most recently active chats instead of arbitrary HashMap iteration order.
        let mut candidates: Vec<(Option<DateTime<Utc>>, ConversationId)> =
            self.targets
                .keys()
                .filter(|c| !c.as_str().contains('/') && !out.contains(c))
                .map(|c| {
                    let recency =
                        self.live.since.get(c).copied().or_else(|| {
                            self.previews.get(c.as_str()).and_then(|w| w.last_message_preview.as_ref()).and_then(|p| p.created_date_time)
                        });
                    (recency, c.clone())
                })
                .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, conv) in candidates {
            if out.len() >= MAX_CHAT_SUBS {
                break;
            }
            out.push(conv);
        }
        out
    }

    fn desired_channel_targets(&self) -> Vec<ConversationId> {
        let mut out = Vec::new();
        if let Some(open) = &self.live.open
            && open.as_str().contains('/')
        {
            out.push(open.clone());
        }
        for conv in &self.live.channels {
            if out.len() >= MAX_CHANNEL_SUBS {
                break;
            }
            if !out.contains(conv) {
                out.push(conv.clone());
            }
        }
        out
    }

    fn ensure_subscription(&mut self, target: SubTarget) {
        if self.relay.by_target.contains_key(&target) || self.relay.pending.contains(&target) || self.relay.refused.contains(&target) {
            return;
        }
        let Some(resource) = self.resource_path_for(&target) else { return };
        let Some(hook_url) = self.relay.hook_url.clone() else { return };
        let Some((cert_b64, cert_id)) = self.relay.key.as_ref().map(|k| (k.certificate_base64().to_string(), k.certificate_id().to_string())) else {
            return;
        };

        let change_type = match target {
            SubTarget::Presence => "updated",
            SubTarget::ChatsAll | SubTarget::Chat(_) | SubTarget::Channel(_) => "created,updated,deleted",
        };
        let expires_at = self.clock.now() + Duration::minutes(SUBSCRIPTION_TTL_MINUTES);
        let client_state = self.relay.next_client_state();
        let body = json!({
            "changeType": change_type,
            "notificationUrl": hook_url,
            "lifecycleNotificationUrl": hook_url,
            "resource": resource,
            "expirationDateTime": expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            "clientState": client_state,
            "includeResourceData": true,
            "encryptionCertificate": cert_b64,
            "encryptionCertificateId": cert_id,
        });
        self.relay.pending.insert(target.clone());
        let url = self.url("/subscriptions");
        self.start(Job::Subscribe { target, client_state }, Request::post_json(url, &body));
    }

    fn resource_path_for(&self, target: &SubTarget) -> Option<String> {
        match target {
            SubTarget::Presence => {
                if self.relay.presence_covered.is_empty() {
                    return None;
                }
                let list: Vec<String> = self.relay.presence_covered.iter().map(|id| format!("'{id}'")).collect();
                Some(format!("/communications/presences?$filter=id in ({})", list.join(",")))
            }
            SubTarget::ChatsAll => {
                let me = self.me.as_ref()?;
                Some(format!("/users/{}/chats/getAllMessages", seg(me.as_str())))
            }
            SubTarget::Chat(conv) => {
                let chat_id = match self.targets.get(conv) {
                    Some(Target::Chat(id)) => id.as_str(),
                    None if !conv.as_str().contains('/') => conv.as_str(),
                    _ => return None,
                };
                Some(format!("/chats/{}/messages", seg(chat_id)))
            }
            SubTarget::Channel(conv) => {
                let (team, channel) = match self.targets.get(conv) {
                    Some(Target::Channel { team, channel }) => (team.as_str(), channel.as_str()),
                    None => conv.as_str().split_once('/')?,
                    _ => return None,
                };
                Some(format!("/teams/{}/channels/{}/messages", seg(team), seg(channel)))
            }
        }
    }

    fn renew_expiring_subscriptions(&mut self) {
        if !self.relay.connected || self.tokens.is_none() {
            return;
        }
        let now = self.clock.now();
        let threshold = now + Duration::minutes(RENEW_BEFORE_MINUTES);
        let due: Vec<String> =
            self.relay.active.values().filter(|sub| !sub.renewing && sub.expires_at <= threshold).map(|sub| sub.id.clone()).collect();
        for id in due {
            self.renew_subscription(&id);
        }
    }

    fn renew_subscription(&mut self, id: &str) {
        let Some(sub) = self.relay.active.get_mut(id) else { return };
        if sub.renewing {
            return;
        }
        sub.renewing = true;
        let new_expiry = self.clock.now() + Duration::minutes(SUBSCRIPTION_TTL_MINUTES);
        let body = json!({
            "expirationDateTime": new_expiry.to_rfc3339_opts(SecondsFormat::Secs, true),
        });
        let url = self.url(&format!("/subscriptions/{}", seg(id)));
        self.start(Job::RenewSubscription { id: id.to_string() }, Request::patch_json(url, &body));
    }

    fn remove_subscription(&mut self, id: &str) {
        let target = self.relay.active.remove(id).map(|sub| {
            self.relay.by_target.remove(&sub.target);
            sub.target
        });
        let delete_target = if target == Some(SubTarget::Presence) {
            self.relay.presence_deleting += 1;
            Some(SubTarget::Presence)
        } else {
            None
        };
        let url = self.url(&format!("/subscriptions/{}", seg(id)));
        self.start(Job::DeleteSubscription { target: delete_target }, Request::delete(url));
    }

    pub(super) fn on_subscription_deleted(&mut self, target: Option<SubTarget>) {
        if target == Some(SubTarget::Presence) {
            self.relay.presence_deleting = self.relay.presence_deleting.saturating_sub(1);
            if self.relay.presence_deleting == 0 && self.relay.connected {
                self.sync_presence_subscription();
            }
        }
    }

    pub(super) fn on_subscription_created(&mut self, target: SubTarget, client_state: String, sub: wire::Subscription) {
        self.relay.pending.remove(&target);
        let now = self.clock.now();
        let expires_at = sub.expiration_date_time.unwrap_or_else(|| now + Duration::minutes(SUBSCRIPTION_TTL_MINUTES));
        self.relay.by_target.insert(target.clone(), sub.id.clone());
        let is_presence = target == SubTarget::Presence;
        self.relay.active.insert(sub.id.clone(), ActiveSub { id: sub.id, target, client_state, expires_at, renewing: false });
        if is_presence {
            self.relay.presence_retries = 0;
            self.relay.presence_retry_at = None;
            self.relay.presence_last_error = None;
            self.relay.presence_reconciled_for_hook = false;
            if self.presence_batch_at.is_none_or(|t| now - t >= Duration::seconds(PRESENCE_CREATED_RESYNC_STALE_SECONDS)) {
                self.presence_resync = true;
            }
        }
    }

    pub(super) fn on_subscription_renewed(&mut self, id: &str, sub: wire::Subscription) {
        if let Some(entry) = self.relay.active.get_mut(id) {
            entry.renewing = false;
            entry.expires_at = sub.expiration_date_time.unwrap_or_else(|| self.clock.now() + Duration::minutes(SUBSCRIPTION_TTL_MINUTES));
        }
    }

    pub(super) fn on_subscription_failed(&mut self, target: SubTarget, status: Option<u16>, error: String) {
        self.relay.pending.remove(&target);
        if target == SubTarget::ChatsAll {
            self.relay.chats_all_refused = true;
            // Immediately try per-chat subscriptions for active chats on next sync.
            self.sync_subscriptions();
        } else if target == SubTarget::Presence {
            self.relay.presence_last_error = Some(error.clone());
            let lower = error.to_ascii_lowercase();
            let perm_denied = status == Some(403)
                && (error.contains("Authorization_RequestDenied")
                    || error.contains("InsufficientPrivileges")
                    || lower.contains("missing role permissions")
                    || lower.contains("insufficient privileges"));
            let maybe_orphan = !perm_denied
                && matches!(status, Some(400 | 403 | 409))
                && !self.relay.presence_reconciled_for_hook
                && !self.relay.presence_reconciling;
            if maybe_orphan {
                self.relay.presence_reconciling = true;
                self.relay.presence_reconciled_for_hook = true;
                let url = self.url("/subscriptions");
                self.start(Job::ListSubscriptionsForPresence, Request::get(url));
            } else if perm_denied {
                self.relay.refused.insert(SubTarget::Presence);
            } else {
                self.schedule_presence_sub_retry();
            }
        } else {
            self.relay.refused.insert(target);
        }
    }

    pub(super) fn on_subscriptions_listed_for_presence(&mut self, page: wire::Page<wire::Subscription>) {
        self.relay.presence_reconciling = false;
        let orphans: Vec<String> = page
            .value
            .into_iter()
            .filter(|sub| {
                sub.resource.as_deref().is_some_and(|r| r.to_ascii_lowercase().contains("communications/presences"))
                    && !self.relay.active.contains_key(&sub.id)
            })
            .take(MAX_ORPHAN_PRESENCE_DELETES)
            .map(|sub| sub.id)
            .collect();
        if orphans.is_empty() {
            self.schedule_presence_sub_retry();
            return;
        }
        for id in orphans {
            self.relay.presence_deleting += 1;
            let url = self.url(&format!("/subscriptions/{}", seg(&id)));
            self.start(Job::DeleteSubscription { target: Some(SubTarget::Presence) }, Request::delete(url));
        }
    }

    pub(super) fn on_subscriptions_list_failed_for_presence(&mut self) {
        self.relay.presence_reconciling = false;
        self.schedule_presence_sub_retry();
    }

    fn schedule_presence_sub_retry(&mut self) {
        if self.relay.presence_retries >= MAX_PRESENCE_SUB_RETRIES {
            self.relay.refused.insert(SubTarget::Presence);
            return;
        }
        let delay = PRESENCE_RETRY_BASE_SECONDS << self.relay.presence_retries.min(4);
        self.relay.presence_retries += 1;
        self.relay.presence_retry_at = Some(self.clock.now() + Duration::seconds(delay));
    }

    pub(super) fn on_subscription_renew_failed(&mut self, id: &str) {
        if let Some(sub) = self.relay.active.remove(id) {
            self.relay.by_target.remove(&sub.target);
        }
        // Recreate on next sync and run a catch-up check in case anything was missed.
        self.trigger_resync_check();
    }

    fn matches_active_sub(&self, item: &GraphNotification) -> bool {
        let Some(sub) = self.relay.active.get(&item.subscription_id) else {
            return false;
        };
        let Some(given_state) = item.client_state.as_deref() else {
            return false;
        };
        bool::from(given_state.as_bytes().ct_eq(sub.client_state.as_bytes()))
    }

    fn on_relay_notification(&mut self, payload: &str) {
        let Ok(envelope) = serde_json::from_str::<GraphNotificationEnvelope>(payload) else {
            return;
        };
        let needs_token = envelope.value.iter().any(|i| i.lifecycle_event.is_none() && i.encrypted_content.is_some() && self.matches_active_sub(i));
        let verified = needs_token && self.sent_by_graph(&envelope.validation_tokens);
        for item in envelope.value {
            self.process_notification(item, verified);
        }
    }

    /// `verified`: the notification's validation tokens prove Graph sent it.
    fn process_notification(&mut self, item: GraphNotification, verified: bool) {
        let Some(sub) = self.relay.active.get(&item.subscription_id).cloned() else {
            return;
        };
        // Constant-time verification of clientState before trusting any notification field.
        let Some(given_state) = item.client_state.as_deref() else {
            return;
        };
        if !bool::from(given_state.as_bytes().ct_eq(sub.client_state.as_bytes())) {
            return;
        }

        if let Some(lifecycle) = item.lifecycle_event.as_deref() {
            self.handle_lifecycle_event(&sub, lifecycle);
            return;
        }

        // Content that may not come from Graph is never shown: ask Graph itself instead.
        if item.encrypted_content.is_some() && !verified {
            self.fetch_instead(&sub.target, item.resource.as_deref());
            return;
        }

        match sub.target {
            SubTarget::Presence => self.handle_presence_notification(&item),
            SubTarget::ChatsAll | SubTarget::Chat(_) | SubTarget::Channel(_) => {
                self.handle_message_notification(&sub.target, &item);
            }
        }
    }

    /// Read from Graph what an unverified notification says changed.
    fn fetch_instead(&mut self, target: &SubTarget, resource: Option<&str>) {
        if *target == SubTarget::Presence {
            self.presence_resync = true;
            return;
        }
        match resolve_fallback_conversation(target, resource) {
            // Channels not loaded yet aren't covered by pokes.
            Some(conv) if conv.as_str().contains('/') && !self.live.loaded.contains(&conv) => {
                if self.is_known_conversation(&conv) && !self.checking(&conv) && self.inflight_poke_checks() < MAX_INFLIGHT_POKE_CHECKS {
                    self.check(&conv);
                }
            }
            Some(conv) => self.on_relay_poke(conv),
            None => self.trigger_rate_limited_resync(),
        }
    }

    fn handle_lifecycle_event(&mut self, sub: &ActiveSub, event: &str) {
        match event {
            "reauthorizationRequired" => self.renew_subscription(&sub.id),
            "missed" => self.trigger_rate_limited_resync(),
            "subscriptionRemoved" => {
                self.relay.active.remove(&sub.id);
                self.relay.by_target.remove(&sub.target);
                self.trigger_rate_limited_resync();
            }
            _ => {}
        }
    }

    fn handle_presence_notification(&mut self, item: &GraphNotification) {
        if let Some(enc) = item.encrypted_content.as_ref()
            && let Some(key) = self.relay.key.as_ref()
            && let Ok(bytes) = key.decrypt(enc)
            && let Ok(presence) = serde_json::from_slice::<wire::Presence>(&bytes)
        {
            self.on_presence_items(vec![presence], true);
            return;
        }
        // Fallback when rich content is absent or unreadable: trigger immediate presence check.
        self.presence_resync = true;
    }

    fn handle_message_notification(&mut self, target: &SubTarget, item: &GraphNotification) {
        if let Some(enc) = item.encrypted_content.as_ref()
            && let Some(key) = self.relay.key.as_ref()
            && let Ok(bytes) = key.decrypt(enc)
            && let Ok(msg_wire) = serde_json::from_slice::<wire::ChatMessage>(&bytes)
        {
            let Some(conv) = resolve_message_conversation(target, &msg_wire, item.resource.as_deref()) else {
                self.trigger_resync_check();
                return;
            };
            self.ingest_pushed_message(&conv, &msg_wire, item.change_type.as_deref());
            return;
        }
        // Fallback when rich data is omitted (e.g. certain delete events): fetch conversation changes.
        if let Some(conv) = resolve_fallback_conversation(target, item.resource.as_deref()) {
            self.on_relay_poke(conv);
        } else {
            self.trigger_rate_limited_resync();
        }
    }

    fn ingest_pushed_message(&mut self, conversation: &ConversationId, w: &wire::ChatMessage, change_type: Option<&str>) {
        let root = w.reply_to_id.as_deref();
        let Some((mut message, people, mention_people)) = map::message_with_hints(conversation, w, root) else {
            return;
        };
        if change_type.is_some_and(|c| c.eq_ignore_ascii_case("deleted")) {
            message.deleted = true;
            message.body.clear();
        }
        if let Some(at) = w.last_modified_date_time.or(w.created_date_time) {
            let since = self.live.since.entry(conversation.clone()).or_insert(at);
            *since = (*since).max(at);
        }
        self.remember_attachments(conversation, w);
        self.learn(people);
        self.learn_fallback(mention_people);
        let key = (conversation.clone(), message.id.clone());
        match self.cache.get(&key) {
            None if self.sending(conversation) && self.me.as_ref() == Some(&message.author) => {}
            None => {
                self.cache.insert(key, message.clone());
                self.out.push(ProviderEvent::MessagePosted { message, client_ref: None });
            }
            Some(old) if *old != message => {
                self.cache.insert(key, message.clone());
                self.out.push(ProviderEvent::MessageChanged { message });
            }
            Some(_) => {}
        }
    }

    pub(super) fn trigger_resync_check(&mut self) {
        self.live.open_pending = true;
        self.live.resync_chats = true;
        self.live.resync_channels = true;
        self.presence_resync = true;
    }
}

fn resolve_message_conversation(target: &SubTarget, msg: &wire::ChatMessage, resource: Option<&str>) -> Option<ConversationId> {
    if let Some(ch) = msg.channel_identity.as_ref()
        && let (Some(team), Some(channel)) = (ch.team_id.as_deref(), ch.channel_id.as_deref())
    {
        return Some(channel_id(team, channel));
    }
    if let Some(chat_id) = msg.chat_id.as_deref().filter(|s| !s.is_empty()) {
        return Some(ConversationId::new(chat_id));
    }
    resolve_fallback_conversation(target, resource)
}

fn resolve_fallback_conversation(target: &SubTarget, resource: Option<&str>) -> Option<ConversationId> {
    match target {
        SubTarget::Chat(c) | SubTarget::Channel(c) => Some(c.clone()),
        SubTarget::ChatsAll => resource.and_then(parse_graph_conversation_id).map(ConversationId::new),
        SubTarget::Presence => None,
    }
}

/// Only allow safe Graph user IDs in OData `$filter=id in ('...')` expressions.
fn valid_presence_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Merge currently watched IDs (priority) with previously covered IDs up to [`PRESENCE_BATCH`],
/// returning a sorted, deduplicated list so switching chats does not shrink and churn the filter.
fn merge_presence_ids(desired: &[String], previous: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = desired.iter().take(PRESENCE_BATCH).cloned().collect();
    for id in previous {
        if merged.len() >= PRESENCE_BATCH {
            break;
        }
        if valid_presence_id(id) && desired.binary_search(id).is_err() {
            merged.push(id.clone());
        }
    }
    merged.sort();
    merged.dedup();
    merged
}
