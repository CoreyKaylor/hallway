//! Which arrivals notify, and what the notification says. The engine decides; each front-end
//! only shows what [`crate::Session::take_notifications`] hands it (the desktop and the
//! terminal through `hallway-notify`, the browser through its own).
//!
//! One-to-one chats notify for every new message; group chats and channels only when the
//! message mentions the person. Never for their own messages, a muted conversation, while they
//! show as Do not disturb, for the conversation open in front of them, or for what was already
//! there when the app opened.

use chrono::{DateTime, Duration, Utc};
use hallway_model::{Attachment, ConversationId, ConversationKind, Message, MessageId, Presence, markup};
use serde::{Deserialize, Serialize};

use crate::State;

/// Kept in the view for agents and tests: what was shown lately, newest last.
const RECENT: usize = 20;
/// Maximum message IDs retained in [`Outbox::notified`] before FIFO eviction.
const MAX_NOTIFIED: usize = 2_000;
/// Another message in the same conversation this soon replaces the notification ("3 new").
const BURST_SECONDS: i64 = 60;
const BODY_CHARS: usize = 120;

/// FIFO-bounded deduplication set so long-running sessions do not grow ID tracking sets forever.
#[derive(Clone, Debug)]
pub(crate) struct BoundedSet<T> {
    set: std::collections::HashSet<T>,
    order: std::collections::VecDeque<T>,
    max: usize,
}

impl<T: Eq + std::hash::Hash + Clone> BoundedSet<T> {
    pub(crate) fn with_limit(max: usize) -> Self {
        Self { set: std::collections::HashSet::new(), order: std::collections::VecDeque::new(), max: max.max(1) }
    }

    pub(crate) fn contains<Q: ?Sized + std::hash::Hash + Eq>(&self, value: &Q) -> bool
    where
        T: std::borrow::Borrow<Q>,
    {
        self.set.contains(value)
    }

    pub(crate) fn insert(&mut self, value: T) -> bool {
        if !self.set.insert(value.clone()) {
            return false;
        }
        self.order.push_back(value);
        while self.order.len() > self.max {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.set.len()
    }
}

impl<T: Eq + std::hash::Hash + Clone> Default for BoundedSet<T> {
    fn default() -> Self {
        Self::with_limit(MAX_NOTIFIED)
    }
}

/// What notifies (`notifications.set`; `[notifications]` in the settings file).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyPrefs {
    pub enabled: bool,
    /// Every new message in a one-to-one chat.
    pub direct: bool,
    /// Messages that mention the person, in group chats and channels.
    pub mentions: bool,
    /// Show the message's words; off, only who wrote (for screens others see).
    pub preview: bool,
    pub sound: bool,
}

impl Default for NotifyPrefs {
    fn default() -> Self {
        Self { enabled: true, direct: true, mentions: true, preview: true, sound: true }
    }
}

/// One notification to show. A later one with the same `conversation` replaces it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub conversation: ConversationId,
    pub message: MessageId,
    pub title: String,
    pub body: String,
    /// New messages it stands for (a burst counts as one notification).
    pub count: usize,
    pub sound: bool,
    pub at: DateTime<Utc>,
    /// Optional primary action button label on OS notifications (e.g. `"Join"` for call alerts).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    /// Optional URL to open immediately if the user clicks the OS notification's action button.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_url: Option<String>,
}

/// Notifications waiting for the front-end, and the recent ones the view lists.
#[derive(Clone, Debug, Default)]
pub(crate) struct Outbox {
    pub(crate) waiting: Vec<Notification>,
    pub(crate) recent: std::collections::VecDeque<Notification>,
    /// Messages already notified (or seen as they arrived), bounded FIFO so long sessions don't leak.
    pub(crate) notified: BoundedSet<MessageId>,
    /// Arrivals count from here: the first answer from the provider. Earlier is backlog.
    pub(crate) since: Option<DateTime<Utc>>,
    /// How the front-end shows them, or why it can't (`Session::set_notification_delivery`).
    pub(crate) delivery: Option<Result<String, String>>,
}

/// Whether `m` should notify the person now.
fn wanted(state: &State, m: &Message) -> bool {
    let data = &state.data;
    let prefs = &state.ui.notify;
    let Some(since) = state.ui.outbox.since else { return false };
    let Some(c) = data.conversation(&m.conversation) else { return false };
    let Some(me) = data.me.as_ref() else { return false };
    let looking = state.ui.selected.as_ref() == Some(&m.conversation) && state.ui.window.in_front();
    let busy = data.people.get(me).is_some_and(|p| p.presence == Presence::DoNotDisturb);
    let read = c.last_read_at.is_some_and(|r| m.sent <= r) || c.last_read.as_ref() == Some(&m.id);
    let asked = match c.kind {
        ConversationKind::Direct => prefs.direct,
        ConversationKind::Group if c.meeting => prefs.direct || (prefs.mentions && m.mentions.contains(me)),
        ConversationKind::Group | ConversationKind::Channel { .. } => prefs.mentions && m.mentions.contains(me),
    };
    prefs.enabled
        && asked
        && m.sent > since
        && &m.author != me
        && !m.deleted
        && !m.is_call_event()
        && !state.is_muted(c)
        && !looking
        && !busy
        && !read
        && !state.ui.outbox.notified.contains(&m.id)
}

/// New messages from the provider: notify those that should, one notification per
/// conversation however many arrived together.
pub(crate) fn arrived(state: &mut State, messages: &[Message]) {
    let mut fresh: Vec<&Message> = messages.iter().filter(|m| wanted(state, m)).collect();
    fresh.sort_by_key(|m| m.sent);
    for m in fresh {
        state.ui.outbox.notified.insert(m.id.clone());
        notify(state, m);
    }
}

fn notify(state: &mut State, m: &Message) {
    let now = state.now;
    let outbox = &state.ui.outbox;
    // A burst in one conversation: the newest message, counted with those shortly before.
    let before = outbox
        .recent
        .iter()
        .rev()
        .find(|n| n.conversation == m.conversation)
        .filter(|n| now - n.at < Duration::seconds(BURST_SECONDS))
        .map_or(0, |n| n.count);
    let count = before + 1;
    let (title, body) = words(state, m, count);
    let n = Notification {
        conversation: m.conversation.clone(),
        message: m.id.clone(),
        title,
        body,
        count,
        sound: state.ui.notify.sound,
        at: now,
        action_label: None,
        action_url: None,
    };
    let outbox = &mut state.ui.outbox;
    outbox.waiting.retain(|w| w.conversation != n.conversation);
    outbox.waiting.push(n.clone());
    outbox.recent.push_back(n);
    while outbox.recent.len() > RECENT {
        outbox.recent.pop_front();
    }
}

/// Queue an OS notification for a call or meeting alert (with an optional direct `Join` action URL).
pub(crate) fn notify_call(state: &mut State, conversation: &ConversationId, alert_id: &str, title: &str, body: &str, action_url: Option<String>) {
    let now = state.now;
    let action_label = action_url.as_ref().map(|_| "Join".to_string());
    let n = Notification {
        conversation: conversation.clone(),
        message: MessageId::new(alert_id),
        title: title.to_string(),
        body: body.to_string(),
        count: 1,
        sound: state.ui.notify.sound,
        at: now,
        action_label,
        action_url,
    };
    let outbox = &mut state.ui.outbox;
    outbox.waiting.retain(|w| w.message != n.message);
    outbox.waiting.push(n.clone());
    outbox.recent.push_back(n);
    while outbox.recent.len() > RECENT {
        outbox.recent.pop_front();
    }
}

/// "Bo Lindqvist" for a one-to-one chat, "Bo Lindqvist in #Glazes" elsewhere; the message as
/// plain text, or only that there is one when previews are off.
fn words(state: &State, m: &Message, count: usize) -> (String, String) {
    let data = &state.data;
    let author = data.person_name(&m.author);
    let place = data.conversation(&m.conversation).map(|c| match &c.kind {
        ConversationKind::Direct => None,
        ConversationKind::Channel { .. } => Some(format!("#{}", crate::view::conversation_label_for(state, c).1)),
        ConversationKind::Group => Some(crate::view::conversation_label_for(state, c).1),
    });
    let mut title = match place.flatten() {
        Some(p) => format!("{author} in {p}"),
        None => author,
    };
    if count > 1 {
        title = format!("{title} ({count} new)");
    }
    let body = if state.ui.notify.preview { plain(m) } else { "New message".to_string() };
    (title, body)
}

/// A message as one line of plain text: markup removed, pictures and files named.
pub(crate) fn plain(m: &Message) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (kind, line) in markup::lines(&m.body) {
        let text: String = match kind {
            markup::LineKind::Fence => continue,
            markup::LineKind::Code => line.to_string(),
            _ => markup::inline(line, &[]).iter().map(markup::Run::shown).collect(),
        };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if m.images.iter().any(|i| !i.preview) {
        parts.push("[image]".into());
    }
    for a in &m.attachments {
        match a {
            Attachment::File { name, .. } => parts.push(format!("📎 {name}")),
            Attachment::Card { title, .. } => parts.push(title.clone().unwrap_or_else(|| "[card]".into())),
        }
    }
    let text = parts.join(" ");
    let cut: String = text.chars().take(BODY_CHARS).collect();
    if text.chars().count() > BODY_CHARS { format!("{cut}…") } else { cut }
}
