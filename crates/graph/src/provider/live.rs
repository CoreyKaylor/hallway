//! Keeping conversations current via event-driven checks (`watchConversations`): debounced
//! on-open refreshes when no live relay covers a conversation, plus one-shot catch-up checks
//! after relay reconnects, resyncs, or wake-from-sleep. No periodic background polling timers
//! run against Teams APIs (complying with Microsoft Graph's Teams API polling requirements).

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hallway_http::Request;
use hallway_model::{ConversationId, Message};
use hallway_provider::{Activity, ProviderEvent};

use super::{
    ChatList, GraphProvider, Job, PRESENCE_FOCUS_STALE_FALLBACK_SECONDS, PRESENCE_FOCUS_STALE_LIVE_SECONDS, PRESENCE_OPEN_STALE_FALLBACK_SECONDS,
    PRESENCE_OPEN_STALE_LIVE_SECONDS, Target, seg,
};
use crate::{map, wire};

/// Loaded channels retained for one-shot resync catch-up.
const MAX_CHANNELS: usize = 20;
/// Minimum seconds between automatic on-open refreshes of the same conversation when no live
/// relay covers it (prevents repeated GETs while switching back and forth).
pub(super) const OPEN_DEBOUNCE_SECONDS: i64 = 15;
/// Messages per check: changes since the last one (chats), or the threads that moved last
/// (channels list theirs by their newest reply).
const CHANGES_PAGE: u32 = 50;
const CHANNEL_PAGE: u32 = 10;
const NEWEST_PAGE: u32 = 20;
/// Most consecutive `@odata.nextLink` pages followed during a single check round (caps runaway
/// catch-up bursts at ~500 messages for chats / ~100 threads for channels).
const MAX_CHECK_PAGES: usize = 10;
/// After Graph asks to slow down, debounces are this much further apart, for this long.
const SLOWER: i32 = 2;
const SLOW_MINUTES: i64 = 10;

fn presence_rank(a: Activity) -> u8 {
    match a {
        Activity::Active => 0,
        Activity::Idle => 1,
        Activity::Away => 2,
    }
}

/// What is open and loaded, plus one-shot event-driven refresh flags.
#[derive(Default)]
pub(super) struct Live {
    /// Told what to watch: no checks before the first `watchConversations`.
    pub(super) watching: bool,
    pub(super) open: Option<ConversationId>,
    pub(super) activity: Activity,
    /// One-shot check queued for `open` (debounced on-open switch or relay resync).
    pub(super) open_pending: bool,
    /// One-shot chat-list catch-up queued by a relay `Ready`/reconnect/`Resync`/wake event.
    pub(super) resync_chats: bool,
    /// One-shot catch-up pass across loaded channels after a relay `Ready`/reconnect/`Resync`/wake.
    pub(super) resync_channels: bool,
    /// When each conversation was last loaded or checked (drives debounced on-open refresh).
    pub(super) checked_at: HashMap<ConversationId, DateTime<Utc>>,
    /// Conversations whose newest messages were loaded: a check reports only what is new.
    pub(super) loaded: HashSet<ConversationId>,
    /// Per chat, the newest change seen (`lastModifiedDateTime`): the next check asks after it.
    pub(super) since: HashMap<ConversationId, DateTime<Utc>>,
    /// Loaded channels, in most-recently-loaded order (for one-shot resync catch-up).
    pub(super) channels: VecDeque<ConversationId>,
    /// Graph asked to slow down: debounces widen and non-essential pokes pause until then.
    pub(super) slow_until: Option<DateTime<Utc>>,
    /// A check failed and none has worked since (said once).
    failing: bool,
    /// Graph refused the filter on when messages changed: chats are checked by their newest page.
    no_filter: bool,
}

impl Live {
    /// Backoff multiplier during Graph throttle slowdown (`SLOWER` while throttled, else `1`).
    pub(super) fn slow_multiplier(&self, now: DateTime<Utc>) -> i64 {
        if self.slow_until.is_some_and(|t| t > now) { i64::from(SLOWER) } else { 1 }
    }
}

/// The newest change among a page's messages and their replies.
fn newest_change(page: &[wire::ChatMessage]) -> Option<DateTime<Utc>> {
    page.iter().flat_map(|m| std::iter::once(m).chain(m.replies.iter())).filter_map(|m| m.last_modified_date_time.or(m.created_date_time)).max()
}

impl GraphProvider {
    /// `watchConversations`: what is open and how present the person is.
    pub(super) fn watch(&mut self, open: Option<&ConversationId>, activity: Activity) {
        let now = self.clock.now();
        let open_covered = open.is_some_and(|o| self.relay.covers_conversation(o));
        let presence_live = self.relay.covers_presence();
        let prev_activity = self.live.activity;
        let switched = self.live.open.as_ref() != open;
        let slow = self.live.slow_multiplier(now);
        let live = &mut self.live;
        live.watching = true;
        // Leaving the chat or the window: what was read there is reported at once.
        let left = switched || presence_rank(activity) > presence_rank(prev_activity);
        if switched {
            live.open = open.cloned();
            live.open_pending = false;
            // Without live relay coverage, refresh a newly selected loaded conversation once
            // (debounced per conversation); with a healthy relay covering it, skip the extra GET.
            if !open_covered
                && let Some(o) = open
                && live.loaded.contains(o)
            {
                let gap = Duration::seconds(OPEN_DEBOUNCE_SECONDS * slow);
                if live.checked_at.get(o).is_none_or(|t| now - *t >= gap) {
                    live.open_pending = true;
                }
            }
        }
        live.activity = activity;

        // User-triggered debounced presence refresh (zero background timers):
        // - Returning focus to the window (Idle/Away -> Active) snaps watched statuses to reality.
        // - Switching conversations gently reconciles stale status (faster when push is unavailable).
        if !self.watched.is_empty() {
            let returned_active = prev_activity != Activity::Active && activity == Activity::Active;
            if returned_active {
                let stale = if presence_live { PRESENCE_FOCUS_STALE_LIVE_SECONDS } else { PRESENCE_FOCUS_STALE_FALLBACK_SECONDS };
                let gap = Duration::seconds(stale * slow);
                if self.presence_batch_at.is_none_or(|t| now - t >= gap) {
                    self.presence_resync = true;
                }
            } else if switched && open.is_some() {
                let stale = if presence_live { PRESENCE_OPEN_STALE_LIVE_SECONDS } else { PRESENCE_OPEN_STALE_FALLBACK_SECONDS };
                let gap = Duration::seconds(stale * slow);
                if self.presence_batch_at.is_none_or(|t| now - t >= gap) {
                    self.presence_resync = true;
                }
            }
        }

        if left {
            self.flush_reads(true);
        }
        self.check_presence();
        self.check_live();
    }

    /// A conversation's newest messages arrived: from now on a check reports only what changed.
    pub(super) fn note_loaded(&mut self, conversation: &ConversationId, page: &[wire::ChatMessage]) {
        let now = self.clock.now();
        let live = &mut self.live;
        live.loaded.insert(conversation.clone());
        live.checked_at.insert(conversation.clone(), now);
        if let Some(at) = newest_change(page) {
            let since = live.since.entry(conversation.clone()).or_insert(at);
            *since = (*since).max(at);
        }
        if matches!(self.targets.get(conversation), Some(Target::Channel { .. })) || conversation.as_str().contains('/') {
            live.channels.retain(|c| c != conversation);
            live.channels.push_front(conversation.clone());
            live.channels.truncate(MAX_CHANNELS);
        }
    }

    /// Graph asked to wait (429, 503, 504): widen debounces and pause bursts for a while.
    pub(super) fn slow_down(&mut self) {
        self.live.slow_until = Some(self.clock.now() + Duration::minutes(SLOW_MINUTES));
    }

    /// Dispatch any pending one-shot event-driven checks (debounced on-open refresh or relay resync).
    pub(super) fn check_live(&mut self) {
        if !self.live.watching || self.tokens.is_none() || self.build.is_some() || self.me.is_none() {
            return;
        }
        if std::mem::take(&mut self.live.open_pending)
            && let Some(open) = self.live.open.clone()
            && self.live.loaded.contains(&open)
            && !self.checking(&open)
        {
            self.check(&open);
        }
        if std::mem::take(&mut self.live.resync_chats) && !self.pending(|j| matches!(j, Job::CheckChats { .. })) {
            let list = if self.two_lists { ChatList::Previews } else { ChatList::Both };
            let url = self.url(list.path());
            self.start(Job::CheckChats { list }, Request::get(url));
        }
        if std::mem::take(&mut self.live.resync_channels) {
            let channels: Vec<ConversationId> = self.live.channels.iter().cloned().collect();
            for c in channels {
                if self.live.open.as_ref() != Some(&c) && !self.checking(&c) {
                    self.check(&c);
                }
            }
        }
    }

    /// Whether a request for `job` is in flight, waiting for tokens or waiting to retry.
    pub(super) fn pending(&self, job: impl Fn(&Job) -> bool) -> bool {
        self.inflight.values().map(|c| &c.job).chain(self.parked.iter().map(|c| &c.job)).chain(self.delayed.iter().map(|(_, c)| &c.job)).any(job)
    }

    pub(super) fn checking(&self, conversation: &ConversationId) -> bool {
        self.pending(|j| matches!(j, Job::Check { conversation: c, .. } if c == conversation))
    }

    /// Whether this client is sending into `conversation`: its own message comes back with the send.
    pub(super) fn sending(&self, conversation: &ConversationId) -> bool {
        self.pending(|j| match j {
            Job::Send { conversation: c, .. } => c == conversation,
            Job::FilesFolder { share } | Job::Upload { share } | Job::ChatMembersForShare { share, .. } | Job::Invite { share, .. } => {
                &share.conversation == conversation
            }
            _ => false,
        })
    }

    /// Ask what changed in a loaded conversation.
    pub(super) fn check(&mut self, conversation: &ConversationId) {
        let target =
            self.targets.get(conversation).cloned().or_else(|| {
                conversation.as_str().split_once('/').map(|(team, channel)| Target::Channel { team: team.into(), channel: channel.into() })
            });
        let Some(target) = target else { return };
        self.live.checked_at.insert(conversation.clone(), self.clock.now());
        let (path, filtered) = match target {
            Target::Chat(id) => match self.live.since.get(conversation).filter(|_| !self.live.no_filter) {
                // Graph filters on when a message last changed only when it also orders by it.
                Some(since) => (
                    format!(
                        "/chats/{}/messages?$top={CHANGES_PAGE}&$orderby=lastModifiedDateTime%20desc&$filter=lastModifiedDateTime%20gt%20{}",
                        seg(&id),
                        since.to_rfc3339_opts(SecondsFormat::Millis, true)
                    ),
                    true,
                ),
                None => (format!("/chats/{}/messages?$top={NEWEST_PAGE}&$orderby=lastModifiedDateTime%20desc", seg(&id)), false),
            },
            // A channel lists its threads by their newest reply: new posts and replies come first.
            Target::Channel { team, channel } => {
                (format!("/teams/{}/channels/{}/messages?$top={CHANNEL_PAGE}&$expand=replies", seg(&team), seg(&channel)), false)
            }
        };
        let url = self.url(&path);
        self.start(Job::Check { conversation: conversation.clone(), filtered, pages: 0, high_water: None, last_next: None }, Request::get(url));
    }

    /// Graph refused the filter on when messages changed: check by the newest page from now on.
    pub(super) fn unfiltered(&mut self, conversation: &ConversationId) {
        self.live.no_filter = true;
        self.check(conversation);
    }

    /// What a check found: messages not seen before are posted, changed ones changed.
    ///
    /// Follows `@odata.nextLink` (up to [`MAX_CHECK_PAGES`]) when a burst exceeds one page, and
    /// commits `live.since` only once pagination finishes so an interrupted multi-page catch-up
    /// never advances past unfetched messages.
    pub(super) fn on_check(
        &mut self,
        conversation: &ConversationId,
        filtered: bool,
        pages: usize,
        high_water: Option<DateTime<Utc>>,
        last_next: Option<&str>,
        page: &wire::Page<wire::ChatMessage>,
    ) {
        self.recovered();
        let sending = self.sending(conversation);
        let prev_since = self.live.since.get(conversation).copied();
        let mut reached_known = false;
        let mut posted: Vec<Message> = Vec::new();
        let mut changed: Vec<Message> = Vec::new();
        let mut people = Vec::new();
        let mut mention_people = Vec::new();
        for m in &page.value {
            if self.cache.contains_key(&(conversation.clone(), hallway_model::MessageId::new(m.id.clone())))
                || prev_since.is_some_and(|s| m.last_modified_date_time.or(m.created_date_time).is_some_and(|t| t <= s))
            {
                reached_known = true;
            }
            let root = std::iter::once((m, None));
            let replies = m.replies.iter().map(|r| (r, Some(m.id.as_str())));
            for (w, root) in root.chain(replies) {
                let Some((msg, who, mentions)) = map::message_with_hints(conversation, w, root) else { continue };
                self.remember_attachments(conversation, w);
                people.extend(who);
                mention_people.extend(mentions);
                match self.cache.get(&(conversation.clone(), msg.id.clone())) {
                    // The send in flight reports this client's own message.
                    None if sending && self.me.as_ref() == Some(&msg.author) => {}
                    None => posted.push(msg),
                    Some(old) if *old != msg => changed.push(msg),
                    Some(_) => {}
                }
            }
        }
        let page_newest = newest_change(&page.value);
        let next_high_water = match (high_water, page_newest) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.learn(people);
        self.learn_fallback(mention_people);
        posted.sort_by(|a, b| a.sent.cmp(&b.sent).then_with(|| a.id.cmp(&b.id)));
        for message in posted {
            self.cache.insert((conversation.clone(), message.id.clone()), message.clone());
            self.out.push(ProviderEvent::MessagePosted { message, client_ref: None });
        }
        for message in changed {
            self.cache.insert((conversation.clone(), message.id.clone()), message.clone());
            self.out.push(ProviderEvent::MessageChanged { message });
        }

        let should_follow = !page.value.is_empty() && (filtered || !reached_known);
        if should_follow
            && let Some(next) = page.next_link.as_deref()
            && last_next != Some(next)
            && pages + 1 < MAX_CHECK_PAGES
        {
            self.start(
                Job::Check {
                    conversation: conversation.clone(),
                    filtered,
                    pages: pages + 1,
                    high_water: next_high_water,
                    last_next: Some(next.to_string()),
                },
                Request::get(next.to_string()),
            );
            return;
        }

        if let Some(at) = next_high_water {
            let since = self.live.since.entry(conversation.clone()).or_insert(at);
            *since = (*since).max(at);
        }
    }

    /// The chat list's first page: chats whose newest message or read marker moved are reported
    /// (the engine loads those that are unread), and the open one is checked at once.
    pub(super) fn on_check_chats(&mut self, page: wire::Page<wire::Chat>, list: ChatList) {
        self.recovered();
        let created = |c: &wire::Chat| c.last_message_preview.as_ref().and_then(|p| p.created_date_time);
        let read_at = |c: &wire::Chat| c.viewpoint.as_ref().and_then(|v| v.last_message_read_date_time);
        let mut moved = Vec::new();
        let mut message_moved: HashSet<String> = HashSet::new();
        let mut need_members = Vec::new();
        for c in page.value {
            let before = self.previews.get(&c.id).and_then(created);
            let before_read = self.previews.get(&c.id).and_then(read_at);
            let known = self.chats.contains_key(&c.id);
            let latest = created(&c);
            if !known || latest != before || read_at(&c) != before_read {
                moved.push(c.id.clone());
            }
            if !known || latest != before {
                message_moved.insert(c.id.clone());
            }
            if list != ChatList::Previews {
                self.store_chat(c.clone());
            } else if !known {
                need_members.push(c.id.clone());
            }
            self.previews.insert(c.id.clone(), c);
        }
        for id in need_members {
            self.fetch_chat(&id);
        }
        let mut people = Vec::new();
        let mut conversations = Vec::new();
        for id in &moved {
            if let Some((c, who)) = self.chat_conversation(id) {
                conversations.push(c);
                people.extend(who);
            }
        }
        self.learn(people);
        if !conversations.is_empty() {
            self.out.push(ProviderEvent::Conversations { conversations, last: false, missing: false });
        }
        if let Some(open) = self.live.open.clone()
            && message_moved.contains(open.as_str())
            && self.live.loaded.contains(&open)
            && !self.checking(&open)
        {
            // Only re-check the open chat if its preview timestamp is genuinely newer than what
            // we already loaded/fetched, avoiding redundant GETs after own reads or open polls.
            let preview_at = self.previews.get(open.as_str()).and_then(created);
            let unseen = match (preview_at, self.live.since.get(&open)) {
                (Some(at), Some(&since)) => at > since,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if unseen {
                self.check(&open);
            }
        }
        if std::mem::take(&mut self.relay.recheck_chats) && !self.pending(|j| matches!(j, Job::CheckChats { .. })) {
            let list = if self.two_lists { ChatList::Previews } else { ChatList::Both };
            let url = self.url(list.path());
            self.start(Job::CheckChats { list }, Request::get(url));
        }
    }

    /// A check failed: said once until one works again.
    pub(super) fn check_failed(&mut self, error: String) {
        if !self.live.failing {
            self.live.failing = true;
            self.out.push(ProviderEvent::Failed { request: "check for new messages".into(), client_ref: None, error });
        }
    }

    /// Graph refused one conversation (403, 404): it is no longer checked, and only it says so.
    pub(super) fn check_refused(&mut self, conversation: &ConversationId, error: String) {
        let live = &mut self.live;
        live.loaded.remove(conversation);
        live.since.remove(conversation);
        live.checked_at.remove(conversation);
        live.channels.retain(|c| c != conversation);
        self.out.push(ProviderEvent::MessagesFailed { conversation: conversation.clone(), error });
    }

    fn recovered(&mut self) {
        if std::mem::take(&mut self.live.failing) {
            self.out.push(ProviderEvent::Confirmed {
                request: "check for new messages".into(),
                detail: "Connected again: new messages are arriving.".into(),
            });
        }
    }
}
