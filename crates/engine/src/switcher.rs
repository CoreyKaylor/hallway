//! The quick switcher's ranking: what "Jump to…" offers for what was typed.

use chrono::{DateTime, Utc};
use hallway_model::{ConversationId, MessageId};

use crate::State;
use crate::ui::BrowseKind;
use crate::view::{conversation_label, conversation_label_for, current_chats, disambiguated_channel_label, full_name, shown_in_sidebar};

/// Results offered at most.
pub(crate) const MAX_RESULTS: usize = 20;

/// What a result is, for grouping results: people first (one-to-one chats), then channels,
/// group chats and meetings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    People,
    Channels,
    Chats,
    Meetings,
}

impl Group {
    pub(crate) fn of(c: &hallway_model::Conversation) -> Self {
        match &c.kind {
            _ if c.meeting => Self::Meetings,
            hallway_model::ConversationKind::Direct => Self::People,
            hallway_model::ConversationKind::Channel { .. } => Self::Channels,
            hallway_model::ConversationKind::Group => Self::Chats,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::People => "People",
            Self::Channels => "Channels",
            Self::Chats => "Group chats",
            Self::Meetings => "Meetings",
        }
    }
}

/// A search result: a conversation, or someone to start a chat with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Conversation(ConversationId),
    Person(hallway_model::PersonId),
}

/// People to offer a new chat with: in the organisation (as far as known, the directory's
/// answers included), matching `query`, not the person, and no one-to-one chat with them yet.
/// Best match first, at most `MAX_PEOPLE`.
fn people(state: &State, query: &str) -> Vec<hallway_model::PersonId> {
    let q = query.trim().to_lowercase();
    if q.chars().count() < 2 {
        return Vec::new();
    }
    let data = &state.data;
    let with_chat: std::collections::HashSet<&hallway_model::PersonId> = data
        .conversations
        .iter()
        .filter(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting)
        .flat_map(|c| &c.members)
        .collect();
    let mut found: Vec<(i64, String, hallway_model::PersonId)> = data
        .people
        .values()
        .filter(|p| !data.is_me(&p.id) && !with_chat.contains(&p.id))
        .filter_map(|p| {
            let name = p.display_name.to_lowercase();
            let s = score(&q, &name, "");
            (s > 0).then(|| (s, name, p.id.clone()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().take(MAX_PEOPLE).map(|f| f.2).collect()
}

/// Most people offered for a new chat.
const MAX_PEOPLE: usize = 5;

/// `ids` with the people to start a chat with after the conversations in the People group.
fn with_people(state: &State, query: &str, ids: Vec<ConversationId>) -> Vec<Hit> {
    let people = people(state, query);
    let is_people = |id: &ConversationId| state.data.conversation(id).is_some_and(|c| Group::of(c) == Group::People);
    let at = ids.iter().position(|id| !is_people(id)).unwrap_or(ids.len());
    let mut out: Vec<Hit> = ids.into_iter().map(Hit::Conversation).collect();
    out.splice(at..at, people.into_iter().map(Hit::Person));
    out
}

/// The quick switcher's results: conversations, and people to start a chat with.
pub(crate) fn switcher_hits(state: &State, query: &str) -> Vec<Hit> {
    let ids = rank(state, query);
    if grouped(query) && state.data.has(hallway_provider::Capability::StartChats) {
        with_people(state, query, ids)
    } else {
        ids.into_iter().map(Hit::Conversation).collect()
    }
}

/// People who can be added to a new group chat: every known person (whether or not a 1:1 chat
/// exists), excluding the signed-in user and anyone already in `picked`.
pub(crate) fn group_people(state: &State, query: &str, picked: &[hallway_model::PersonId]) -> Vec<Hit> {
    let q = query.trim().to_lowercase();
    let data = &state.data;
    // Rank recent 1:1 chat partners ahead of others when the query is empty.
    let mut recency: std::collections::HashMap<&hallway_model::PersonId, i64> = std::collections::HashMap::new();
    for c in &data.conversations {
        if matches!(c.kind, hallway_model::ConversationKind::Direct)
            && !c.meeting
            && let Some(other) = data.other_person(c)
        {
            let ts = data.last_activity(&c.id).map_or(i64::MIN, |t| t.timestamp());
            recency.entry(&other.id).and_modify(|v| *v = (*v).max(ts)).or_insert(ts);
        }
    }
    let mut found: Vec<(i64, i64, String, hallway_model::PersonId)> = data
        .people
        .values()
        .filter(|p| !data.is_me(&p.id) && !picked.contains(&p.id))
        .filter_map(|p| {
            let name = p.display_name.to_lowercase();
            let s = if q.is_empty() { 1 } else { score(&q, &name, "") };
            let r = recency.get(&p.id).copied().unwrap_or(i64::MIN);
            (s > 0).then(|| (s, r, name, p.id.clone()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)).then_with(|| a.3.cmp(&b.3)));
    found.into_iter().take(MAX_RESULTS).map(|f| Hit::Person(f.3)).collect()
}

/// The active switcher's hits: normal conversations + people, or people-only when picking for a
/// new group chat.
pub(crate) fn switcher_hits_for(state: &State, sw: &crate::ui::Switcher) -> Vec<Hit> {
    if sw.picked.is_empty() { switcher_hits(state, &sw.query) } else { group_people(state, &sw.query, &sw.picked) }
}

/// The person a switcher hit refers to, if it is a person or a 1:1 direct chat (eligible to add
/// to a group chat).
pub(crate) fn hit_person(state: &State, hit: &Hit) -> Option<hallway_model::PersonId> {
    match hit {
        Hit::Person(p) => Some(p.clone()),
        Hit::Conversation(id) => {
            let c = state.data.conversation(id)?;
            (matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting)
                .then(|| state.data.other_person(c).map(|p| p.id.clone()))
                .flatten()
        }
    }
}

/// A browser's rows: as [`browse`], with people to start a chat with when searching chats.
pub(crate) fn browse_hits(state: &State, kind: BrowseKind, query: &str) -> Vec<Hit> {
    let ids = browse(state, kind, query);
    if kind == BrowseKind::Chats && grouped(query) && state.data.has(hallway_provider::Capability::StartChats) {
        with_people(state, query, ids)
    } else {
        ids.into_iter().map(Hit::Conversation).collect()
    }
}

/// Where each group starts in `hits` (already in group order), and how many it has.
pub(crate) fn groups(state: &State, hits: &[Hit]) -> Vec<(Group, usize, usize)> {
    let mut out: Vec<(Group, usize, usize)> = Vec::new();
    for (i, hit) in hits.iter().enumerate() {
        let g = match hit {
            Hit::Conversation(id) => state.data.conversation(id).map(Group::of),
            Hit::Person(_) => Some(Group::People),
        };
        let Some(g) = g else { continue };
        match out.last_mut() {
            Some((last, _, n)) if *last == g => *n += 1,
            _ => out.push((g, i, 1)),
        }
    }
    out
}

/// Whether results for `query` come in groups: when something is typed.
pub(crate) fn grouped(query: &str) -> bool {
    !query.trim().is_empty()
}

/// The conversations that match `query`, best first.
pub(crate) fn rank(state: &State, query: &str) -> Vec<ConversationId> {
    let q = query.trim().to_lowercase();
    let data = &state.data;
    let current = current_chats(state);
    let mut scored: Vec<(i64, bool, usize, usize, i64, ConversationId)> = Vec::new();
    for c in &data.conversations {
        let score = if q.is_empty() { 0 } else { score_conversation(state, c, &q, false) };
        if !q.is_empty() && score == 0 {
            continue;
        }
        let (unread, mentions) = data.unread(c);
        let recent = data.last_activity(&c.id).map_or(i64::MIN, |t| t.timestamp());
        // What the person keeps in the sidebar comes before the rest of the organisation.
        scored.push((score, shown_in_sidebar(state, c, &current), mentions, unread, recent, c.id.clone()));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)).then(b.3.cmp(&a.3)).then(b.4.cmp(&a.4)).then(a.5.cmp(&b.5)));
    // Keep up to MAX_RESULTS strong matches (prefix/word/substring/multi-token), and only pad
    // with fuzzy subsequence matches (score < 100) while fewer than 10 results matched.
    let strong = scored.iter().take_while(|s| s.0 >= 100).count();
    let keep = if !q.is_empty() && strong >= 10 { strong.min(MAX_RESULTS) } else { MAX_RESULTS.min(scored.len()) };
    let mut best: Vec<ConversationId> = scored.into_iter().take(keep).map(|s| s.5).collect();
    // The best matches, people first, then channels, group chats and meetings (each in order).
    if grouped(query) {
        best.sort_by_key(|id| data.conversation(id).map(Group::of));
    }
    best
}

/// What a browser lists for `query` (everything when empty): channels by best match, then by
/// name; chats by best match (names of the people in them too), then newest first.
pub(crate) fn browse(state: &State, kind: BrowseKind, query: &str) -> Vec<ConversationId> {
    let q = query.trim().to_lowercase();
    let data = &state.data;
    let mut scored: Vec<(i64, i64, String, String, ConversationId)> = data
        .conversations
        .iter()
        .filter(|c| match kind {
            BrowseKind::Channels => c.is_channel(),
            BrowseKind::Chats => !c.is_channel(),
            BrowseKind::Meetings => c.meeting,
            BrowseKind::Threads => false,
        })
        .filter_map(|c| {
            let (_, label, detail) = conversation_label_for(state, c);
            let label = label.to_lowercase();
            let detail = detail.unwrap_or_default().to_lowercase();
            let score = if q.is_empty() { 1 } else { score_conversation(state, c, &q, kind.chat_like()) };
            let newest = if kind.chat_like() { data.last_activity(&c.id).map_or(i64::MIN, |t| t.timestamp()) } else { 0 };
            (score > 0).then(|| (score, newest, label, detail, c.id.clone()))
        })
        .collect();
    if kind == BrowseKind::Meetings {
        scored.sort_by(|a, b| {
            let ka = data.conversation(&a.4).map(|c| crate::view::meeting_sort_key(state, c));
            let kb = data.conversation(&b.4).map(|c| crate::view::meeting_sort_key(state, c));
            b.0.cmp(&a.0).then_with(|| ka.cmp(&kb)).then_with(|| a.4.cmp(&b.4))
        });
    } else if kind == BrowseKind::Chats && grouped(query) {
        // Searching: people, then group chats, then meetings; in each the best match (a name
        // before someone in it), then the newest.
        let group = |id: &ConversationId| data.conversation(id).map(Group::of);
        scored.sort_by(|a, b| {
            group(&a.4).cmp(&group(&b.4)).then(b.0.cmp(&a.0)).then(b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)).then_with(|| a.4.cmp(&b.4))
        });
    } else if kind.chat_like() {
        // The history reads newest first.
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)).then_with(|| a.4.cmp(&b.4)));
    } else {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)).then_with(|| a.3.cmp(&b.3)).then_with(|| a.4.cmp(&b.4)));
    }
    scored.into_iter().map(|s| s.4).collect()
}

/// A thread the person is in: its channel, its first message, and when its newest reply came.
#[derive(Clone, Debug)]
pub(crate) struct ThreadRef {
    pub(crate) conversation: ConversationId,
    pub(crate) root: MessageId,
    pub(crate) last: DateTime<Utc>,
    /// A reply came from someone else since the person last looked.
    pub(crate) new: bool,
}

/// The channel threads the person started, replied to or was mentioned in, among the channels
/// loaded here (Microsoft Graph has no list of them), newest reply first; `query` matches the
/// channel or the first message.
pub(crate) fn threads(state: &State, query: &str) -> Vec<ThreadRef> {
    let q = query.trim().to_lowercase();
    let data = &state.data;
    let Some(me) = data.me.as_ref() else { return Vec::new() };
    let mut out = Vec::new();
    for c in data.conversations.iter().filter(|c| c.is_channel() && data.loaded.contains(&c.id)) {
        let msgs = data.messages(&c.id);
        let label = conversation_label_for(state, c).1.to_lowercase();
        let raw = conversation_label(data, c, false).1.to_lowercase();
        for root in msgs.iter().filter(|m| m.reply_to.is_none() && !m.deleted) {
            let replies: Vec<_> = msgs.iter().filter(|r| r.reply_to.as_ref() == Some(&root.id)).collect();
            let Some(last) = replies.iter().map(|r| r.sent).max() else { continue };
            let involved = &root.author == me || root.mentions.contains(me) || replies.iter().any(|r| &r.author == me || r.mentions.contains(me));
            if !involved || !(q.is_empty() || label.contains(&q) || raw.contains(&q) || root.body.to_lowercase().contains(&q)) {
                continue;
            }
            // New: from someone else since the person last looked at the thread, or since they
            // last wrote in it (the channel's read marker moves with the channel, not the thread).
            let mine = std::iter::once(root).chain(replies.iter().copied()).filter(|m| &m.author == me).map(|m| m.sent).max();
            let seen = thread_seen(state, &root.id, mine);
            let new = replies.iter().any(|r| &r.author != me && seen.is_none_or(|s| r.sent > s));
            out.push(ThreadRef { conversation: c.id.clone(), root: root.id.clone(), last, new });
        }
    }
    out.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.root.cmp(&b.root)));
    out
}

/// Replies after this are new in the thread starting at `root`: when the person last looked at
/// it, or last wrote in it (`mine`), and never before threads were followed here.
pub(crate) fn thread_seen(state: &State, root: &MessageId, mine: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    state.ui.threads_seen.get(root).copied().max(mine).max(state.ui.threads_from)
}

/// Score a conversation against a lowercased query: checks the displayed label (including any
/// local rename), original Teams name, disambiguated `team:channel-name`, full `"Team › Channel"`,
/// detail/members, and multi-token queries spanning team and channel words.
fn score_conversation(state: &State, c: &hallway_model::Conversation, q: &str, include_members: bool) -> i64 {
    let q = q.trim_start_matches('#');
    if q.is_empty() {
        return 1;
    }
    let data = &state.data;
    let (_, label, detail) = conversation_label_for(state, c);
    let (_, raw, _) = conversation_label(data, c, false);
    let label = label.to_lowercase();
    let raw = raw.to_lowercase();
    let mut detail = detail.unwrap_or_default().to_lowercase();
    if include_members {
        for p in &c.members {
            detail.push(' ');
            detail.push_str(&data.person_name(p).to_lowercase());
        }
    }
    let mut best = score(q, &label, &detail).max(score(q, &raw, &detail));
    let full = full_name(data, c).to_lowercase();
    let disambig = if c.is_channel() { disambiguated_channel_label(data, c, true) } else { String::new() };
    if !disambig.is_empty() {
        if disambig.starts_with(q) {
            best = best.max(250);
        } else if disambig.contains(q) {
            best = best.max(140);
        }
    }
    if full.contains(q) {
        best = best.max(140);
    }
    // Multi-word / punctuation-separated queries like "application support - critical incidents"
    // or "app crit" match when every alphanumeric token appears across team + channel + detail.
    let tokens: Vec<&str> = q.split(|ch: char| !ch.is_alphanumeric()).filter(|t| !t.is_empty()).collect();
    if tokens.len() >= 2 {
        let combined = format!("{label} {raw} {full} {disambig} {detail}");
        let words: Vec<&str> = combined.split(|ch: char| !ch.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        if tokens.iter().all(|t| words.iter().any(|w| w.starts_with(t))) {
            best = best.max(180);
        } else if tokens.iter().all(|t| combined.contains(t)) {
            best = best.max(120);
        }
    }
    best
}

fn score(q: &str, label: &str, detail: &str) -> i64 {
    if label.starts_with(q) {
        300
    } else if label.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(q)) {
        200
    } else if label.contains(q) {
        150
    } else if detail.contains(q) {
        100
    } else if subsequence(q, label) {
        50
    } else {
        0
    }
}

fn subsequence(q: &str, s: &str) -> bool {
    let mut it = s.chars();
    q.chars().all(|c| it.any(|x| x == c))
}

#[cfg(test)]
mod tests {
    use super::subsequence;

    #[test]
    fn subsequence_skips_letters() {
        assert!(subsequence("gnrl", "general"));
        assert!(!subsequence("lrg", "general"));
    }
}
