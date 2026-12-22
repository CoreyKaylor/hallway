//! Keeping conversations current without live updates (`watchConversations`): checking the
//! open conversation often, the chat list now and then and loaded channels rarely, each more
//! slowly the less present the person is. Graph sends changes only to a public webhook; the
//! relay (phase 4) will receive them, and these checks remain the fallback.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hallway_http::Request;
use hallway_model::{ConversationId, Message};
use hallway_provider::{Activity, ProviderEvent};

use super::relay::{relay_chats_safety_seconds, relay_conversation_safety_seconds, relay_org_fanout_chats_seconds};
use super::{ChatList, GraphProvider, Job, Target, seg};
use crate::{map, wire};

/// Loaded channels checked in turns, and how many per round.
const MAX_CHANNELS: usize = 20;
const CHANNELS_PER_ROUND: usize = 3;
/// Messages per check: changes since the last one (chats), or the threads that moved last
/// (channels list theirs by their newest reply).
const CHANGES_PAGE: u32 = 50;
const CHANNEL_PAGE: u32 = 10;
const NEWEST_PAGE: u32 = 20;
/// Most consecutive `@odata.nextLink` pages followed during a single check round (caps runaway
/// catch-up bursts at ~500 messages for chats / ~100 threads for channels).
const MAX_CHECK_PAGES: usize = 10;
/// After Graph asks to slow down, checks are this much further apart, for this long.
const SLOWER: i32 = 2;
const SLOW_MINUTES: i64 = 10;
/// While checks fail (no network), at most one a minute.
const FAILING_SECONDS: i64 = 60;

/// Seconds between checks of the open conversation: moderately paced while the person is here and
/// the conversation is lively, backing off sharply when quiet, idle, or hidden.
pub(super) fn open_every(activity: Activity, quiet: Option<Duration>) -> i64 {
    let quiet = quiet.unwrap_or(Duration::MAX);
    match activity {
        Activity::Active if quiet < Duration::minutes(2) => 10,
        Activity::Active if quiet < Duration::minutes(10) => 20,
        Activity::Active => 45,
        Activity::Idle if quiet < Duration::minutes(10) => 60,
        Activity::Idle => 120,
        Activity::Away => 300,
    }
}

/// Seconds between checks of the chat list (every other chat's newest message).
pub(super) fn chats_every(activity: Activity) -> i64 {
    match activity {
        Activity::Active => 40,
        Activity::Idle => 120,
        Activity::Away => 300,
    }
}

/// Seconds between rounds of loaded channels (Graph keeps no summary of them).
pub(super) fn channels_every(activity: Activity) -> i64 {
    match activity {
        Activity::Active => 180,
        Activity::Idle => 600,
        Activity::Away => 1200,
    }
}

fn presence_rank(a: Activity) -> u8 {
    match a {
        Activity::Active => 0,
        Activity::Idle => 1,
        Activity::Away => 2,
    }
}

/// What is kept current, and when each part was last checked.
#[derive(Default)]
pub(super) struct Live {
    /// Told what to keep current: no checks before the first `watchConversations`.
    pub(super) watching: bool,
    pub(super) open: Option<ConversationId>,
    pub(super) activity: Activity,
    pub(super) open_at: Option<DateTime<Utc>>,
    /// When a message last arrived in the open conversation (or was sent there).
    pub(super) lively_at: Option<DateTime<Utc>>,
    pub(super) chats_at: Option<DateTime<Utc>>,
    pub(super) channels_at: Option<DateTime<Utc>>,
    /// One-shot catch-up pass across loaded channels after a relay disconnect/resync/wake.
    pub(super) resync_channels: bool,
    /// Conversations whose newest messages were loaded: a check reports only what is new.
    pub(super) loaded: HashSet<ConversationId>,
    /// Per chat, the newest change seen (`lastModifiedDateTime`): the next check asks after it.
    pub(super) since: HashMap<ConversationId, DateTime<Utc>>,
    /// Loaded channels, in the order they are checked.
    pub(super) channels: VecDeque<ConversationId>,
    /// Graph asked to slow down: checks are further apart until then.
    pub(super) slow_until: Option<DateTime<Utc>>,
    /// A check failed and none has worked since (said once).
    failing: bool,
    /// Graph refused the filter on when messages changed: chats are checked by their newest page.
    no_filter: bool,
}

impl Live {
    /// Polling interval multiplier during Graph throttle backoff (`SLOWER` while throttled, else `1`).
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
        let open_covered = open.is_some_and(|o| self.relay.covers_conversation(o));
        let live = &mut self.live;
        live.watching = true;
        // Leaving the chat or the window: what was read there is reported at once.
        let left = live.open.as_ref() != open || presence_rank(activity) > presence_rank(live.activity);
        if live.open.as_ref() != open {
            live.open = open.cloned();
            // Without live relay coverage, check a newly opened conversation at once; with a
            // healthy relay covering it, skip the redundant immediate GET.
            if !open_covered {
                live.open_at = None;
            }
            live.lively_at = open.and_then(|o| self.cache.iter().filter(|((c, _), _)| c == o).map(|(_, m)| m.sent).max());
        }
        // Back at the window: refresh the chat list (for cross-device read state) and check the
        // open conversation immediately only if the relay isn't covering it.
        if presence_rank(activity) < presence_rank(live.activity) {
            live.chats_at = None;
            if !open_covered {
                live.open_at = None;
            }
        }
        live.activity = activity;
        if left {
            self.flush_reads(true);
        }
        self.check_live();
    }

    /// A conversation's newest messages arrived: from now on a check reports only what changed.
    pub(super) fn note_loaded(&mut self, conversation: &ConversationId, page: &[wire::ChatMessage]) {
        let now = self.clock.now();
        let live = &mut self.live;
        live.loaded.insert(conversation.clone());
        if let Some(at) = newest_change(page) {
            let since = live.since.entry(conversation.clone()).or_insert(at);
            *since = (*since).max(at);
        }
        if live.open.as_ref() == Some(conversation) {
            live.open_at = Some(now);
        }
        if matches!(self.targets.get(conversation), Some(Target::Channel { .. })) || conversation.as_str().contains('/') {
            live.channels.retain(|c| c != conversation);
            live.channels.push_front(conversation.clone());
            live.channels.truncate(MAX_CHANNELS);
        }
    }

    /// Graph asked to wait (429, 503, 504): check less often for a while.
    pub(super) fn slow_down(&mut self) {
        self.live.slow_until = Some(self.clock.now() + Duration::minutes(SLOW_MINUTES));
    }

    /// The chat list was just read (with the snapshot): its next check can wait its turn.
    pub(super) fn chats_read(&mut self) {
        self.live.chats_at = Some(self.clock.now());
    }

    /// The person sent something in `conversation`: it is lively.
    pub(super) fn note_sent(&mut self, conversation: &ConversationId) {
        if self.live.open.as_ref() == Some(conversation) {
            self.live.lively_at = Some(self.clock.now());
        }
    }

    /// Start whatever checks are due.
    pub(super) fn check_live(&mut self) {
        if !self.live.watching || self.tokens.is_none() || self.build.is_some() || self.me.is_none() {
            return;
        }
        let now = self.clock.now();
        let slow = self.live.slow_multiplier(now);
        let floor = if self.live.failing { FAILING_SECONDS } else { 0 };
        let every = |s: i64| Duration::seconds((s * slow).max(floor));
        let due = |at: Option<DateTime<Utc>>, gap: Duration| at.is_none_or(|t| now - t >= gap);
        let activity = self.live.activity;

        if let Some(open) = self.live.open.clone()
            && self.live.loaded.contains(&open)
            && !self.checking(&open)
        {
            let base = if self.relay.covers_conversation(&open) {
                relay_conversation_safety_seconds(activity)
            } else {
                open_every(activity, self.live.lively_at.map(|t| now - t))
            };
            if due(self.live.open_at, every(base)) {
                self.live.open_at = Some(now);
                self.check(&open);
            }
        }
        let chats_base = if self.relay.covers_all_chats() {
            relay_chats_safety_seconds(activity)
        } else if self.relay.is_org_fanout_live() {
            relay_org_fanout_chats_seconds(activity)
        } else {
            chats_every(activity)
        };
        if due(self.live.chats_at, every(chats_base)) && !self.pending(|j| matches!(j, Job::CheckChats { .. })) {
            self.live.chats_at = Some(now);
            let list = if self.two_lists { ChatList::Previews } else { ChatList::Both };
            let url = self.url(list.path());
            self.start(Job::CheckChats { list }, Request::get(url));
        }
        let resync_channels = std::mem::take(&mut self.live.resync_channels);
        let check_channels = resync_channels || (!self.relay.covers_all_channels() && due(self.live.channels_at, every(channels_every(activity))));
        if check_channels {
            self.live.channels_at = Some(now);
            let mut turn = 0;
            for _ in 0..self.live.channels.len() {
                if !resync_channels && turn == CHANNELS_PER_ROUND {
                    break;
                }
                let Some(c) = self.live.channels.pop_front() else { break };
                self.live.channels.push_back(c.clone());
                let covered = !resync_channels && self.relay.covers_conversation(&c);
                if !covered && self.live.open.as_ref() != Some(&c) && !self.checking(&c) {
                    self.check(&c);
                    turn += 1;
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
        if !posted.is_empty() && self.live.open.as_ref() == Some(conversation) {
            self.live.lively_at = Some(self.clock.now());
        }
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
                self.live.open_at = Some(self.clock.now());
                self.check(&open);
            }
        }
        if std::mem::take(&mut self.relay.recheck_chats) && !self.pending(|j| matches!(j, Job::CheckChats { .. })) {
            self.live.chats_at = Some(self.clock.now());
            let list = if self.two_lists { ChatList::Previews } else { ChatList::Both };
            let url = self.url(list.path());
            self.start(Job::CheckChats { list }, Request::get(url));
        }
    }

    /// A check failed: said once, then checks wait a minute until one works.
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
