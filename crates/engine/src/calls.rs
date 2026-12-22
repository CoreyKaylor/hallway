//! Calls and meetings: launching Teams calls (`/call`) and meeting cards (`/meet`),
//! tracking active calls from Graph system events, and raising calm floating alerts +
//! OS notifications for incoming meeting invites, started calls, and upcoming calendar meetings.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use hallway_model::{CallEvent, Conversation, ConversationId, ConversationKind, Message, PersonId, Presence};
use serde::{Deserialize, Serialize};

use crate::State;
use crate::notify::BoundedSet;

/// Where Teams call and meeting links open (`[calls] launcher` in `config.toml`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CallLauncher {
    /// Use `msteams://` when the OS has a registered handler, else open `https://` in the browser.
    #[default]
    Auto,
    /// Always launch via the `msteams://` desktop protocol handler.
    App,
    /// Always open `https://` in the web browser.
    Web,
}

impl CallLauncher {
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::App => "app",
            Self::Web => "web",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "app" | "desktop" | "client" => Some(Self::App),
            "web" | "browser" => Some(Self::Web),
            _ => None,
        }
    }
}

/// `[calls]` preferences (`calls.set`; kept in `config.toml`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CallPrefs {
    pub launcher: CallLauncher,
    /// Whether `/call` enables video (`withVideo=true`) by default.
    pub video: bool,
    /// Surface floating alerts & notifications for incoming meeting invites and started calls.
    pub call_notifications: bool,
    /// Surface floating alerts & notifications 2 minutes before calendar Teams meetings start.
    pub meeting_reminders: bool,
}

impl Default for CallPrefs {
    fn default() -> Self {
        Self { launcher: CallLauncher::Auto, video: false, call_notifications: true, meeting_reminders: true }
    }
}

/// A pending direct call waiting on `loadProfile` to resolve participant emails/UPNs.
#[derive(Clone, Debug)]
pub(crate) struct PendingCall {
    pub(crate) targets: Vec<PersonId>,
    pub(crate) waiting: HashSet<PersonId>,
    pub(crate) video: bool,
}

/// An ongoing call observed in a conversation (`callStarted` without a matching `callEnded`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveCall {
    pub(crate) call_id: Option<String>,
    pub(crate) initiator: Option<PersonId>,
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) join_url: Option<String>,
}

/// Why a calm floating alert is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CallAlertKind {
    /// Someone shared a Teams meeting link in a conversation.
    MeetingInvite,
    /// A call/meeting started in a conversation (`callStartedEventMessageDetail`).
    CallStarted,
    /// A calendar Teams meeting is starting now / in the next couple of minutes.
    CalendarReminder,
}

/// One calm floating alert shown at top-right without shifting layout or stealing focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CallAlert {
    pub(crate) id: String,
    pub(crate) kind: CallAlertKind,
    pub(crate) conversation: ConversationId,
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) join_url: Option<String>,
    pub(crate) at: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
}

/// Maximum alert IDs retained in [`CallState::dismissed`] and [`CallState::os_notified`].
const MAX_CALL_ALERT_IDS: usize = 512;

/// All transient call state on [`crate::ui::Ui`].
#[derive(Clone, Debug)]
pub(crate) struct CallState {
    pub(crate) prefs: CallPrefs,
    /// Whether the host OS reported a registered `msteams://` protocol handler.
    pub(crate) has_teams_app: bool,
    /// A direct `/call` currently waiting on `loadProfile` answers.
    pub(crate) pending: Option<PendingCall>,
    /// Live calls observed per conversation.
    pub(crate) active: HashMap<ConversationId, ActiveCall>,
    /// Floating alerts currently live (newest/highest-priority rendered first, capped to 2).
    pub(crate) alerts: Vec<CallAlert>,
    /// Alert ids dismissed or already joined so they don't resurface (FIFO bounded).
    pub(crate) dismissed: BoundedSet<String>,
    /// Alert ids for which an OS notification was already sent (FIFO bounded).
    pub(crate) os_notified: BoundedSet<String>,
}

impl Default for CallState {
    fn default() -> Self {
        Self {
            prefs: CallPrefs::default(),
            has_teams_app: false,
            pending: None,
            active: HashMap::new(),
            alerts: Vec::new(),
            dismissed: BoundedSet::with_limit(MAX_CALL_ALERT_IDS),
            os_notified: BoundedSet::with_limit(MAX_CALL_ALERT_IDS),
        }
    }
}

/// Maximum age of an active call before it is assumed stale (4 hours).
const ACTIVE_CALL_TTL_HOURS: i64 = 4;
/// How long an incoming meeting invite alert stays visible before auto-clearing.
const INVITE_ALERT_MINUTES: i64 = 10;
/// How long a `callStarted` alert stays visible if no `callEnded` arrives.
const STARTED_ALERT_MINUTES: i64 = 30;
/// How early before `meeting_at` a calendar Teams meeting raises its reminder.
const CALENDAR_LEAD_MINUTES: i64 = 2;
/// How long after `meeting_at` a calendar Teams meeting reminder remains actionable.
const CALENDAR_GRACE_MINUTES: i64 = 10;

/// Validate an email / Entra UPN safe to embed in a Teams `/l/call/0/0?users=...` query string.
pub fn valid_call_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || !trimmed.contains('@') {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '&' | '?' | '#' | '/' | '\\')) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Build the documented Microsoft Teams direct call deep link that rings `emails` in Teams.
pub fn direct_call_url(emails: &[String], video: bool) -> Option<String> {
    let clean: Vec<String> = emails.iter().filter_map(|e| valid_call_address(e)).collect();
    if clean.is_empty() {
        return None;
    }
    let mut url = format!("https://teams.microsoft.com/l/call/0/0?users={}&source=hallway", clean.join(","));
    if video {
        url.push_str("&withVideo=true");
    }
    Some(url)
}

/// Whether `url` is a documented Microsoft Teams call or meeting link safe to rewrite to `msteams://`.
pub fn is_teams_app_url(url: &str) -> bool {
    url.starts_with("https://teams.microsoft.com/l/call/")
        || url.starts_with("https://teams.microsoft.com/l/meetup-join/")
        || url.starts_with("https://teams.microsoft.com/l/meeting/")
}

/// Format a validated `https://` Teams call or meeting URL for the configured launcher.
///
/// Rewrites `https://teams.microsoft.com/l/...` to `msteams://teams.microsoft.com/l/...`
/// (Microsoft's documented scheme — never `msteams:https://...`) when `launcher` targets the
/// installed client; otherwise keeps the `https://` address for the browser.
pub fn launch_url(https_url: &str, launcher: CallLauncher, has_teams_app: bool) -> String {
    let use_app = match launcher {
        CallLauncher::App => true,
        CallLauncher::Web => false,
        CallLauncher::Auto => has_teams_app,
    };
    if use_app
        && is_teams_app_url(https_url)
        && let Some(rest) = https_url.strip_prefix("https://")
    {
        return format!("msteams://{rest}");
    }
    https_url.to_string()
}

/// Parse a structured meeting subject + URL from a message body containing a Teams meeting link.
pub fn parse_meeting_card(body: &str) -> Option<(String, String)> {
    let url = crate::commands::meeting_link(body)?;
    // Strip the URL (and any markdown link wrapper `<url|text>`) to recover a clean subject.
    let mut subject = body.replace(&url, "");
    subject = subject.replace(['<', '>', '|', '*'], " ").trim().trim_end_matches([':', '-', '—', '·']).trim().to_string();
    // Keep only the first line as the card title.
    if let Some((first, _)) = subject.split_once('\n') {
        subject = first.trim().trim_end_matches([':', '-', '—', '·']).trim().to_string();
    }
    if subject.is_empty() || subject.chars().count() > 100 {
        subject = "Teams meeting".to_string();
    }
    Some((subject, url))
}

/// Format a call duration in seconds cleanly (`"42s"`, `"14m 20s"`, `"1h 05m"`).
pub fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let mins = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        if secs > 0 { format!("{mins}m {secs:02}s") } else { format!("{mins}m") }
    } else {
        format!("{secs}s")
    }
}

/// Record call lifecycle events from newly loaded or pushed messages, updating active-call tracking
/// and raising calm alerts for live arrivals (after `outbox.since`).
pub(crate) fn observe_messages(state: &mut State, messages: &[Message], live: bool) {
    let now = state.now;
    let since = state.ui.outbox.since;
    for m in messages {
        if m.deleted {
            continue;
        }
        if let Some(ev) = &m.call_event {
            observe_call_event(state, m, ev, live, since, now);
        } else if live && since.is_some_and(|s| m.sent > s) {
            observe_meeting_invite(state, m, now);
        }
    }
    prune(state, now);
}

fn observe_call_event(state: &mut State, m: &Message, ev: &CallEvent, live: bool, since: Option<DateTime<Utc>>, now: DateTime<Utc>) {
    match ev {
        CallEvent::Started { call_id, initiator, .. } => {
            if now - m.sent > Duration::hours(ACTIVE_CALL_TTL_HOURS) {
                return;
            }
            // Don't revive an active call if we already have a newer `Ended` event for it.
            let ended = state.data.messages(&m.conversation).iter().any(|other| {
                matches!(&other.call_event, Some(CallEvent::Ended { call_id: end_id, .. })
                    if other.sent >= m.sent && (call_id.is_none() || end_id == call_id))
            });
            if ended {
                return;
            }
            let join_url = join_url_for_conversation(state, &m.conversation, m.web_url.as_deref());
            state.ui.calls.active.insert(
                m.conversation.clone(),
                ActiveCall { call_id: call_id.clone(), initiator: initiator.clone(), started_at: m.sent, join_url: join_url.clone() },
            );
            let is_mine = initiator.as_ref().is_some_and(|id| state.data.is_me(id));
            if live
                && !is_mine
                && state.ui.calls.prefs.call_notifications
                && since.is_some_and(|s| m.sent > s)
                && !is_quiet_for_conversation(state, &m.conversation)
                && join_url.is_some()
            {
                let place = conversation_display(state, &m.conversation);
                let who = initiator.as_ref().map(|id| state.data.person_name(id));
                let is_meeting = state.data.conversation(&m.conversation).is_some_and(|c| c.meeting);
                let (title, detail) = if is_meeting {
                    let detail = match who {
                        Some(name) => format!("Meeting started by {name}"),
                        None => "Meeting started".into(),
                    };
                    (place, detail)
                } else {
                    let title = match who {
                        Some(name) => format!("Call from {name}"),
                        None => format!("Call in {place}"),
                    };
                    (title, format!("Started in {place}"))
                };
                let id = format!("call:{}:{}", m.conversation, call_id.as_deref().unwrap_or(m.id.as_str()));
                push_alert(
                    state,
                    CallAlert {
                        id,
                        kind: CallAlertKind::CallStarted,
                        conversation: m.conversation.clone(),
                        title,
                        detail,
                        join_url,
                        at: now,
                        expires_at: now.checked_add_signed(Duration::minutes(STARTED_ALERT_MINUTES)).unwrap_or(DateTime::<Utc>::MAX_UTC),
                    },
                );
            }
        }
        CallEvent::Ended { call_id, .. } => {
            let remove =
                state.ui.calls.active.get(&m.conversation).is_some_and(|active| {
                    m.sent >= active.started_at && (call_id.is_none() || active.call_id.is_none() || active.call_id == *call_id)
                });
            if remove {
                state.ui.calls.active.remove(&m.conversation);
                state.ui.calls.alerts.retain(|a| !(a.conversation == m.conversation && a.kind == CallAlertKind::CallStarted));
            }
        }
        CallEvent::Recording { .. } | CallEvent::Transcript { .. } => {}
    }
}

fn observe_meeting_invite(state: &mut State, m: &Message, now: DateTime<Utc>) {
    if !state.ui.calls.prefs.call_notifications || state.data.is_me(&m.author) {
        return;
    }
    let Some((subject, url)) = parse_meeting_card(&m.body) else { return };
    if is_quiet_for_conversation(state, &m.conversation) {
        return;
    }
    let Some(conv) = state.data.conversation(&m.conversation) else { return };
    // Avoid spamming muted or unmentioned background channels unless it's a DM/group or mentions me.
    let should_alert = match conv.kind {
        ConversationKind::Direct | ConversationKind::Group => true,
        ConversationKind::Channel { .. } => {
            let open_here = state.ui.selected.as_ref() == Some(&m.conversation);
            let mentions_me = state.data.me.as_ref().is_some_and(|me| m.mentions.contains(me));
            open_here || mentions_me
        }
    };
    if !should_alert {
        return;
    }
    let author = state.data.person_name(&m.author);
    let place = conversation_display(state, &m.conversation);
    let detail = match conv.kind {
        ConversationKind::Direct => format!("{author} shared a meeting"),
        _ => format!("{author} in {place}"),
    };
    push_alert(
        state,
        CallAlert {
            id: format!("msg:{}", m.id),
            kind: CallAlertKind::MeetingInvite,
            conversation: m.conversation.clone(),
            title: subject,
            detail,
            join_url: Some(url),
            at: now,
            expires_at: now.checked_add_signed(Duration::minutes(INVITE_ALERT_MINUTES)).unwrap_or(DateTime::<Utc>::MAX_UTC),
        },
    );
}

/// Evaluate calendar Teams meetings for starting-soon alerts (within 2 min of `meeting_at`).
/// Safe to call repeatedly (idempotent via stable alert id + dismissed set).
pub(crate) fn refresh_calendar_alerts(state: &mut State) {
    let now = state.now;
    prune(state, now);
    if !state.ui.calls.prefs.meeting_reminders {
        state.ui.calls.alerts.retain(|a| a.kind != CallAlertKind::CalendarReminder);
        return;
    }
    let local = crate::view::local(&state.ui);
    let candidates: Vec<(ConversationId, String, DateTime<Utc>, String)> = state
        .data
        .conversations
        .iter()
        .filter_map(|c| {
            let start = c.meeting_at?;
            let url = c.meeting_url.as_ref()?.clone();
            if state.is_muted(c) {
                return None;
            }
            let lead = start.checked_sub_signed(Duration::minutes(CALENDAR_LEAD_MINUTES)).unwrap_or(DateTime::<Utc>::MIN_UTC);
            let grace = start.checked_add_signed(Duration::minutes(CALENDAR_GRACE_MINUTES)).unwrap_or(DateTime::<Utc>::MAX_UTC);
            if now >= lead && now <= grace {
                let title = c.name.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Teams meeting".into());
                Some((c.id.clone(), title, start, url))
            } else {
                None
            }
        })
        .collect();

    for (conv, title, start, url) in candidates {
        let id = format!("cal:{}:{}", conv, start.timestamp());
        let mins = (start - now).num_minutes();
        let when = local.clock(start);
        let timing = if mins > 1 {
            format!("Starts in {mins} min · {when}")
        } else if mins == 1 {
            format!("Starts in 1 min · {when}")
        } else {
            format!("Starting now · {when}")
        };
        if let Some(existing) = state.ui.calls.alerts.iter_mut().find(|a| a.id == id) {
            existing.detail = timing;
            continue;
        }
        push_alert(
            state,
            CallAlert {
                id,
                kind: CallAlertKind::CalendarReminder,
                conversation: conv,
                title,
                detail: timing,
                join_url: Some(url),
                at: now,
                expires_at: start.checked_add_signed(Duration::minutes(CALENDAR_GRACE_MINUTES)).unwrap_or(DateTime::<Utc>::MAX_UTC),
            },
        );
    }
}

fn push_alert(state: &mut State, alert: CallAlert) {
    if state.ui.calls.dismissed.contains(&alert.id) || state.ui.calls.alerts.iter().any(|a| a.id == alert.id) {
        return;
    }
    // Emit an OS notification ONLY when Hallway is not in front (no double-alerting!),
    // respecting Do Not Disturb and global notifications toggle.
    let dnd = state.data.me.as_ref().and_then(|me| state.data.people.get(me)).is_some_and(|p| p.presence == Presence::DoNotDisturb);
    if !state.ui.window.in_front() && state.ui.notify.enabled && !dnd && !state.ui.calls.os_notified.contains(&alert.id) {
        state.ui.calls.os_notified.insert(alert.id.clone());
        let action_url = alert.join_url.as_deref().map(|u| launch_url(u, state.ui.calls.prefs.launcher, state.ui.calls.has_teams_app));
        crate::notify::notify_call(state, &alert.conversation, &alert.id, &alert.title, &alert.detail, action_url);
    }
    state.ui.calls.alerts.push(alert);
    // Keep highest-urgency / newest alerts first.
    state.ui.calls.alerts.sort_by(|a, b| {
        let rank = |k: CallAlertKind| match k {
            CallAlertKind::CallStarted => 0u8,
            CallAlertKind::MeetingInvite => 1,
            CallAlertKind::CalendarReminder => 2,
        };
        rank(a.kind).cmp(&rank(b.kind)).then_with(|| b.at.cmp(&a.at))
    });
}

fn prune(state: &mut State, now: DateTime<Utc>) {
    state.ui.calls.active.retain(|_, c| now - c.started_at <= Duration::hours(ACTIVE_CALL_TTL_HOURS));
    state.ui.calls.alerts.retain(|a| now <= a.expires_at && !state.ui.calls.dismissed.contains(&a.id));
}

fn is_quiet_for_conversation(state: &State, conv_id: &ConversationId) -> bool {
    let dnd = state.data.me.as_ref().and_then(|me| state.data.people.get(me)).is_some_and(|p| p.presence == Presence::DoNotDisturb);
    let muted = state.data.conversation(conv_id).is_some_and(|c| state.is_muted(c));
    dnd || muted
}

fn join_url_for_conversation(state: &State, conv_id: &ConversationId, msg_web_url: Option<&str>) -> Option<String> {
    if let Some(u) = state.data.conversation(conv_id).and_then(|c| c.meeting_url.clone()) {
        return Some(u);
    }
    // Check recent messages in this conversation for a posted meeting link.
    if let Some(u) =
        state.data.messages(conv_id).iter().rev().take(15).find_map(|m| (!m.deleted).then(|| crate::commands::meeting_link(&m.body)).flatten())
    {
        return Some(u);
    }
    // For channel meetings, fall back to the channel message or channel webUrl in Teams.
    if let Some(u) = msg_web_url.filter(|u| u.starts_with("https://")) {
        return Some(u.to_string());
    }
    state.data.channel_details.get(conv_id).and_then(|d| d.web_url.clone())
}

fn conversation_display(state: &State, conv_id: &ConversationId) -> String {
    let Some(c) = state.data.conversation(conv_id) else { return conv_id.to_string() };
    let (prefix, label, _) = crate::view::conversation_label_for(state, c);
    if prefix == "#" { format!("#{label}") } else { label }
}

/// Complete a pending direct call once all `loadProfile` requests have answered (or failed).
pub(crate) fn maybe_finish_pending_call(state: &mut State, finished_person: Option<&PersonId>) {
    let Some(pending) = state.ui.calls.pending.as_mut() else { return };
    if let Some(id) = finished_person {
        pending.waiting.remove(id);
    }
    if !pending.waiting.is_empty() {
        return;
    }
    let Some(pending) = state.ui.calls.pending.take() else { return };
    finish_direct_call(state, &pending.targets, pending.video);
}

/// Launch a direct Teams ring call (`/l/call/0/0?users=...`) for `targets`, using their resolved
/// emails/UPNs. Reports honestly when no callable email/UPN is known.
pub(crate) fn finish_direct_call(state: &mut State, targets: &[PersonId], video: bool) {
    let mut emails = Vec::new();
    let mut missing = Vec::new();
    for id in targets {
        let email = state
            .data
            .people
            .get(id)
            .and_then(|p| p.email.as_deref())
            .or_else(|| state.data.profiles.get(id).and_then(|pr| pr.user_principal_name.as_deref().or(pr.mail.as_deref())))
            .and_then(valid_call_address);
        match email {
            Some(addr) => {
                if !emails.contains(&addr) {
                    emails.push(addr);
                }
            }
            None => missing.push(state.data.person_name(id)),
        }
    }
    let Some(https_url) = direct_call_url(&emails, video) else {
        let who = if missing.is_empty() { "this person".into() } else { missing.join(", ") };
        state.ui.notice = Some(format!("Can't ring {who} directly (no email/UPN available). Use /meet to share a Teams meeting link."));
        return;
    };
    let launched = launch_url(&https_url, state.ui.calls.prefs.launcher, state.ui.calls.has_teams_app);
    state.ui.opened.push(launched);
    let names: Vec<String> = targets.iter().map(|id| state.data.person_name(id)).collect();
    let kind = if video { "Video call" } else { "Calling" };
    let note = if missing.is_empty() {
        format!("{kind} {} in Teams…", names.join(", "))
    } else {
        format!("{kind} in Teams (couldn't include {}: no email/UPN).", missing.join(", "))
    };
    state.ui.notice = Some(note);
}

/// Default subject for a meeting created in `conv`.
pub(crate) fn default_meeting_subject(state: &State, conv: &Conversation) -> String {
    let (prefix, label, _) = crate::view::conversation_label_for(state, conv);
    match conv.kind {
        ConversationKind::Direct => format!("Meeting with {label}"),
        ConversationKind::Channel { .. } if prefix == "#" => format!("#{label} meeting"),
        _ => format!("{label} meeting"),
    }
}

#[cfg(test)]
mod tests {
    use super::{CallLauncher, direct_call_url, format_duration, launch_url, parse_meeting_card};

    #[test]
    fn direct_call_url_builds_and_sanitizes() {
        let url = direct_call_url(&["ada@contoso.com".into(), "bo@contoso.com".into()], false).unwrap();
        assert_eq!(url, "https://teams.microsoft.com/l/call/0/0?users=ada@contoso.com,bo@contoso.com&source=hallway");
        let vid = direct_call_url(&["ada@contoso.com".into()], true).unwrap();
        assert!(vid.ends_with("&withVideo=true"));
        assert!(direct_call_url(&["not-an-email".into(), "bad,addr@x.com".into()], false).is_none());
    }

    #[test]
    fn launcher_rewrites_only_teams_urls_to_msteams_scheme() {
        let call = "https://teams.microsoft.com/l/call/0/0?users=ada@contoso.com";
        assert_eq!(launch_url(call, CallLauncher::Auto, true), "msteams://teams.microsoft.com/l/call/0/0?users=ada@contoso.com");
        assert_eq!(launch_url(call, CallLauncher::Auto, false), call);
        assert_eq!(launch_url(call, CallLauncher::App, false), "msteams://teams.microsoft.com/l/call/0/0?users=ada@contoso.com");
        assert_eq!(launch_url(call, CallLauncher::Web, true), call);
        // Untrusted / non-Teams URL never rewrites.
        let other = "https://example.com/l/call/0/0";
        assert_eq!(launch_url(other, CallLauncher::App, true), other);
    }

    #[test]
    fn parse_meeting_card_extracts_subject_and_url() {
        let (subj, url) = parse_meeting_card("Kiln review: https://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0").unwrap();
        assert_eq!(subj, "Kiln review");
        assert_eq!(url, "https://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0");

        for valid in [
            "https://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0",
            "https://teams.cloud.microsoft/l/meetup-join/19%3ameeting_1/0",
            "https://teams.microsoft.us/l/meetup-join/19%3ameeting_1/0",
            "https://teams.live.com/meet/931234567890",
            "<https://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0|Join meeting>",
        ] {
            assert!(crate::commands::meeting_link(valid).is_some(), "expected valid meeting link: {valid}");
        }
        for spoofed in [
            "https://evil.example/l/meetup-join/19%3ameeting_1/0",
            "https://teams.microsoft.com.evil.example/l/meetup-join/19%3ameeting_1/0",
            "https://teams.microsoft.com@evil.example/l/meetup-join/19%3ameeting_1/0",
            "https://evil.example/?next=/l/meetup-join/19%3ameeting_1/0",
            "https://teams.microsoft.com/redirect?next=/l/meetup-join/19%3ameeting_1/0",
            "https://teams.microsoft.com/l/meetup-join/",
            "http://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0",
        ] {
            assert!(crate::commands::meeting_link(spoofed).is_none(), "spoofed link must be rejected: {spoofed}");
            assert!(parse_meeting_card(spoofed).is_none(), "spoofed card must be rejected: {spoofed}");
        }
    }

    #[test]
    fn duration_formats_cleanly() {
        assert_eq!(format_duration(45), "45s");
        assert_eq!(format_duration(125), "2m 05s");
        assert_eq!(format_duration(3660), "1h 01m");
    }

    #[test]
    fn extreme_meeting_timestamps_do_not_panic_in_calendar_alerts() {
        use chrono::{DateTime, Utc};
        use hallway_model::{Conversation, ConversationId, ConversationKind};

        let mut state = crate::State::default();
        for (id, when) in [("min", DateTime::<Utc>::MIN_UTC), ("max", DateTime::<Utc>::MAX_UTC)] {
            state.data.upsert(Conversation {
                id: ConversationId::new(id),
                kind: ConversationKind::Group,
                name: Some(format!("Meeting {id}")),
                primary: false,
                members: Vec::new(),
                meeting: true,
                meeting_url: Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_1/0".into()),
                meeting_at: Some(when),
                muted: false,
                last_read: None,
                last_read_at: None,
                last_activity: None,
                last_message: None,
            });
        }
        state.now = DateTime::<Utc>::MIN_UTC;
        super::refresh_calendar_alerts(&mut state);
        state.now = DateTime::<Utc>::MAX_UTC;
        super::refresh_calendar_alerts(&mut state);
    }
}
