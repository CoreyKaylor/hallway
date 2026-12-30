//! [`GraphProvider`]: the provider contract answered through Microsoft Graph v1.0.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use chrono::{DateTime, Duration, Utc};
use hallway_auth::{AuthError, Config, Tokens, parse_tokens, refresh_request};
use hallway_http::{Request, Response, Ticket, Transport};
use hallway_model::{Clock, Conversation, ConversationId, ConversationKind, ImageId, Message, MessageId, Person, PersonId, Presence, Team, TeamId};
use hallway_provider::{Capability, CapabilitySet, Network, PROTOCOL_VERSION, Provider, ProviderEvent, ProviderInfo, ProviderRequest};
use hallway_relay_protocol::SigningKeys;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::{body, map, wire};

mod changes;
mod live;
mod relay;
use changes::Reads;
use live::Live;
pub use relay::{RelayFeed, RelayInput, RelayStatus};
use relay::{RelayState, SubTarget};

/// Graph v1.0.
pub const GRAPH: &str = "https://graph.microsoft.com/v1.0";

/// Where the app keeps its settings: its own folder in the person's OneDrive.
const SETTINGS_PATH: &str = "/me/drive/special/approot:/settings.json:/content";

/// Most messages Graph returns per page (chat and channel message lists).
const MAX_PAGE: u32 = 50;
/// Most pages followed for teams, channels, or chat-list pagination (bounds runaway nextLinks).
const MAX_LIST_PAGES: usize = 50;
/// Most ids per presence request.
const PRESENCE_BATCH: usize = 650;
/// Minimum staleness (seconds) before regaining window focus triggers a one-shot presence batch
/// when a live presence webhook subscription is active.
pub(super) const PRESENCE_FOCUS_STALE_LIVE_SECONDS: i64 = 120;
/// Minimum staleness (seconds) before regaining window focus triggers a one-shot presence batch
/// when no live presence webhook subscription is active.
pub(super) const PRESENCE_FOCUS_STALE_FALLBACK_SECONDS: i64 = 60;
/// Minimum staleness (seconds) before switching conversations triggers a one-shot presence batch
/// when a live presence webhook subscription is active.
pub(super) const PRESENCE_OPEN_STALE_LIVE_SECONDS: i64 = 120;
/// Minimum staleness (seconds) before switching conversations triggers a one-shot presence batch
/// when no live presence webhook subscription is active.
pub(super) const PRESENCE_OPEN_STALE_FALLBACK_SECONDS: i64 = 30;
/// Minimum staleness (seconds) before opening a person's profile refreshes their presence.
const PRESENCE_PROFILE_STALE_SECONDS: i64 = 30;
/// Tries per request when Graph asks to wait or the network fails.
const MAX_ATTEMPTS: u32 = 4;
/// Rounds of answers one poll takes in.
const MAX_PUMP: usize = 64;
/// Longest wait Graph may ask for before a retry, in seconds (5 minutes).
const MAX_RETRY_AFTER: i64 = 300;
/// Gentle periodic Outlook calendar refresh while the user is Active (15 minutes).
const CALENDAR_EVERY_SECONDS: i64 = 900;
/// Wall-clock gap between consecutive `poll()` calls that indicates the host slept (3 minutes).
const SLEEP_JUMP_SECONDS: i64 = 180;

/// Teams whose channels are listed at once while the person works: few, so what they ask for
/// (opening a conversation, sending) never waits long behind the listing.
const LISTING_CALLS: usize = 2;

/// A channel's conversation id: its team and its own id, so it can be opened before (or
/// without) listing the team's channels.
pub fn channel_id(team: &str, channel: &str) -> ConversationId {
    ConversationId::new(format!("{team}/{channel}"))
}

/// What the provider offers through Graph.
pub fn capabilities() -> CapabilitySet {
    CapabilitySet::of(&[
        Capability::Conversations,
        Capability::Messages,
        Capability::Send,
        Capability::React,
        Capability::MarkRead,
        Capability::Presence,
        Capability::Images,
        Capability::Files,
        Capability::Search,
        Capability::SetStatus,
        Capability::Reminders,
        Capability::Settings,
        Capability::Meetings,
        Capability::Checks,
        Capability::Edit,
        Capability::Delete,
        Capability::StartChats,
    ])
}

/// Called with new tokens after a renewal, or `None` when they stopped working.
pub type TokenSink = Box<dyn FnMut(Option<&Tokens>) + Send>;

/// Cached channel display name and deep-link URL, for outgoing `#channel` mentions and links.
#[derive(Clone, Debug, Default)]
pub(super) struct ChannelMeta {
    pub(super) display_name: Option<String>,
    pub(super) web_url: Option<String>,
}

/// Where a conversation lives in Graph.
#[derive(Clone, Debug)]
enum Target {
    Chat(String),
    Channel { team: String, channel: String },
}

/// How chats are listed: with their members and last message in one list, newest first, or,
/// where Graph refuses that, as two lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatList {
    Both,
    Members,
    Previews,
}

impl ChatList {
    fn path(self) -> &'static str {
        match self {
            ChatList::Both => "/me/chats?$expand=members,lastMessagePreview&$orderby=lastMessagePreview/createdDateTime%20desc&$top=50",
            ChatList::Members => "/me/chats?$expand=members&$top=50",
            ChatList::Previews => "/me/chats?$expand=lastMessagePreview&$orderby=lastMessagePreview/createdDateTime%20desc&$top=50",
        }
    }
}

/// What a request in flight is for.
#[derive(Clone, Debug)]
enum Job {
    Refresh,
    Me,
    Org,
    Teams {
        pages: usize,
        last_next: Option<String>,
    },
    /// Teams the person is associated with via shared channels (best-effort alongside `Teams`).
    AssociatedTeams {
        pages: usize,
        last_next: Option<String>,
    },
    /// Profile photos, together in one `$batch` call.
    Photos {
        ids: Vec<ImageId>,
    },
    /// Resolve missing member display names (Graph `$expand=members` sometimes returns `null`),
    /// together in one `$batch` call (`GET /users/{id}`).
    ResolveUsers {
        ids: Vec<PersonId>,
    },
    /// People in the directory matching a name.
    FindPeople,
    /// A chat made (or found) with these people.
    StartChat {
        people: Vec<PersonId>,
        client_ref: String,
    },
    /// The first page of chats, for the snapshot.
    Chats {
        list: ChatList,
    },
    /// Listing (`listConversations`): a team's channels, the chat lists' later pages. `round`
    /// tells answers to an older listing apart. `all` asks `/allChannels` (standard, private and
    /// incoming shared channels) and falls back to `/channels` if refused.
    Channels {
        team: TeamId,
        round: u64,
        all: bool,
        pages: usize,
        last_next: Option<String>,
    },
    MoreChats {
        list: ChatList,
        round: u64,
        pages: usize,
        last_next: Option<String>,
    },
    /// Calendar events from `/me/calendarView` (best-effort during listing) so Teams meetings
    /// whose chat hasn't been listed or never had a message still appear under Meetings.
    CalendarView {
        round: u64,
    },
    /// A page of older chats (`moreChats`); keeps `url` so a failed fetch can be retried.
    OlderChats {
        list: ChatList,
        url: String,
    },
    Presence,
    Messages {
        conversation: ConversationId,
        before: Option<MessageId>,
    },
    Send {
        conversation: ConversationId,
        client_ref: String,
    },
    React {
        conversation: ConversationId,
        message: MessageId,
        emoji: String,
        on: bool,
    },
    MarkRead {
        conversation: ConversationId,
        message: MessageId,
        seq: u64,
    },
    MarkUnread {
        conversation: ConversationId,
    },
    Image {
        id: ImageId,
    },
    LinkPreview {
        url: String,
    },
    MarkdownContent {
        preview: Box<hallway_model::LinkPreview>,
    },
    MessagePreview {
        url: String,
    },
    /// Where a channel keeps its files, before uploading there.
    FilesFolder {
        share: Share,
    },
    /// The upload itself.
    Upload {
        share: Share,
    },
    /// Fetching a chat's members before sharing an uploaded OneDrive file when not cached yet.
    ChatMembersForShare {
        share: Share,
        item: Uploaded,
    },
    /// Letting a chat's members read a file uploaded to the sender's OneDrive.
    Invite {
        share: Share,
        item: Uploaded,
    },
    Search {
        id: u64,
    },
    SetPresence {
        presence: Presence,
    },
    SetStatus {
        text: Option<String>,
        until: Option<DateTime<Utc>>,
    },
    /// Finding the person's default task list, for a reminder.
    TaskLists {
        text: String,
        at: DateTime<Utc>,
    },
    Task {
        text: String,
        at: DateTime<Utc>,
    },
    LoadSettings,
    SaveSettings,
    Meeting {
        conversation: ConversationId,
        subject: String,
        reply_to: Option<MessageId>,
        auto_join: bool,
    },
    /// Editing one of the person's messages (`text`: its new words, in the shared markup).
    Edit {
        conversation: ConversationId,
        message: MessageId,
        root: Option<MessageId>,
        text: String,
        channel_mentions: Vec<hallway_model::ChannelMention>,
    },
    Delete {
        conversation: ConversationId,
        message: MessageId,
        root: Option<MessageId>,
    },
    HideChat {
        chat_id: String,
    },
    Profile {
        person: PersonId,
    },
    Pinned {
        conversation: ConversationId,
    },
    ChannelInfo {
        conversation: ConversationId,
    },
    ChannelMembers {
        conversation: ConversationId,
    },
    ChannelFilesFolder {
        conversation: ConversationId,
    },
    ChannelFiles {
        conversation: ConversationId,
    },
    /// Reading a message back after Graph took a change to it (`request`: which change).
    Reread {
        conversation: ConversationId,
        root: Option<MessageId>,
        request: &'static str,
    },
    /// What changed in a loaded conversation (`watchConversations`); `filtered` when it asks
    /// only for messages changed since the last check.
    Check {
        conversation: ConversationId,
        filtered: bool,
        pages: usize,
        high_water: Option<DateTime<Utc>>,
        last_next: Option<String>,
    },
    /// The chat list's first page, for chats whose newest message moved.
    CheckChats {
        list: ChatList,
    },
    /// Standalone team-channel discovery triggered by a relay poke for an unknown channel in a
    /// known team (never touches `self.listing.channel_calls`).
    RefreshTeamChannels {
        team: TeamId,
        all: bool,
        pages: usize,
        last_next: Option<String>,
    },
    /// Fetch metadata (type, topic, members, read state) for a chat opened from search or cache
    /// that wasn't in the initial `/me/chats` listing.
    Chat {
        id: String,
    },
    /// Create a Microsoft Graph change-notification subscription pointing at the relay.
    Subscribe {
        target: SubTarget,
        client_state: String,
    },
    /// Extend an active Microsoft Graph subscription before expiry.
    RenewSubscription {
        id: String,
    },
    /// Best-effort deletion of a Graph subscription on replacement, orphan cleanup, or graceful exit.
    DeleteSubscription {
        target: Option<SubTarget>,
    },
    /// List active Graph subscriptions to clean up orphaned presence subscriptions on conflict.
    ListSubscriptionsForPresence,
    /// Microsoft's public signing keys, to check that relayed notifications come from Graph.
    SigningKeys,
}

impl Job {
    /// True when the request is safe to retry after an ambiguous failure (transport error,
    /// 503, or 504) where Microsoft may already have processed it. Non-idempotent creates
    /// (`Send`, `Upload`, `StartChat`, `Task`, `Meeting`, `Subscribe`) are only retried on
    /// explicit 429 throttling, where the server refused the request before acting on it.
    fn retriable_on_ambiguous_failure(&self) -> bool {
        !matches!(
            self,
            Self::Refresh
                | Self::Send { .. }
                | Self::Upload { .. }
                | Self::StartChat { .. }
                | Self::Task { .. }
                | Self::Meeting { .. }
                | Self::Subscribe { .. }
        )
    }
}

/// A file on its way into a conversation.
#[derive(Clone, Debug)]
struct Share {
    conversation: ConversationId,
    client_ref: String,
    name: String,
    text: String,
    reply_to: Option<MessageId>,
    bytes: std::sync::Arc<Vec<u8>>,
}

/// A file uploaded, as Graph describes it.
#[derive(Clone, Debug)]
struct Uploaded {
    id: String,
    name: String,
    web_url: String,
    /// The GUID a message's attachment uses for the file, from the item's eTag.
    guid: String,
}

impl Job {
    /// The client reference of the send a job is part of, if any.
    fn client_ref(&self) -> Option<String> {
        match self {
            Job::Send { client_ref, .. } | Job::StartChat { client_ref, .. } => Some(client_ref.clone()),
            Job::FilesFolder { share } | Job::Upload { share } | Job::ChatMembersForShare { share, .. } | Job::Invite { share, .. } => {
                Some(share.client_ref.clone())
            }
            _ => None,
        }
    }

    fn snapshot_part(&self) -> bool {
        matches!(self, Job::Me | Job::Org | Job::Teams { .. } | Job::AssociatedTeams { .. } | Job::Chats { .. })
    }
}

#[derive(Clone, Debug)]
struct Call {
    job: Job,
    request: Request,
    attempts: u32,
    /// Already retried once after new tokens.
    reauthed: bool,
    /// Redirects followed to get here: a request after one goes to a file host, without the token.
    redirects: u8,
}

/// A snapshot being put together from several answers: who is signed in, their teams and the
/// first page of chats. Channels and older chats come after it (`listConversations`).
#[derive(Default)]
struct Build {
    parts: usize,
    me: Option<wire::User>,
    teams: Vec<Team>,
    failed: Option<String>,
    /// The chat lists' next pages, for the listing.
    next: Vec<(ChatList, String)>,
    /// Each team's own thread id (its main channel's id), by team id.
    primary: HashMap<String, String>,
}

/// Listing every conversation in the background (`listConversations`).
#[derive(Default)]
struct Listing {
    /// Which listing: answers to an earlier one are dropped.
    round: u64,
    /// Asked for before the snapshot was in: start when it is.
    wanted: bool,
    running: bool,
    /// Conversations to report first.
    first: Vec<ConversationId>,
    teams: VecDeque<TeamId>,
    /// Teams being listed now.
    channel_calls: usize,
    /// Chat list pages being read now.
    chat_calls: usize,
    /// Calendar view pages being read now (best-effort, never fails listing).
    calendar_calls: usize,
    /// Calendar view pages read so far in this listing round.
    calendar_pages: usize,
    /// What could not be listed and why, if something couldn't.
    missing: Option<(&'static str, String)>,
    /// The chat lists' next pages, from the snapshot.
    next: Vec<(ChatList, String)>,
    /// How far back chats are listed (their last message); older ones wait for `moreChats`.
    since: Option<DateTime<Utc>>,
    /// Where each chat list stopped at `since`: the next page of older chats.
    older: Vec<(ChatList, String)>,
    /// Older pages asked for (`moreChats`) and not answered yet.
    older_calls: usize,
}

/// The provider. Construct it signed in ([`GraphProvider::new`] with tokens), hand it a
/// transport, and settle a session against it like any other provider.
pub struct GraphProvider {
    config: Config,
    tokens: Option<Tokens>,
    on_tokens: TokenSink,
    transport: Box<dyn Transport>,
    network: Box<dyn Network + Send>,
    clock: Box<dyn Clock + Send>,
    base: String,
    next_ticket: Ticket,
    inflight: HashMap<Ticket, Call>,
    /// Waiting for renewed tokens.
    parked: Vec<Call>,
    refreshing: bool,
    /// Waiting until Graph's `Retry-After` has passed.
    delayed: Vec<(DateTime<Utc>, Call)>,
    out: Vec<ProviderEvent>,
    build: Option<Build>,
    listing: Listing,
    /// Each team's main channel id, where Graph said (`internalId`).
    primary: HashMap<String, String>,
    /// The people whose availability is watched (`watchPresence`), whether a one-shot presence
    /// fetch is queued, and freshness timestamps for user-triggered debounced refreshes.
    watched: Vec<String>,
    presence_resync: bool,
    /// Extra user IDs (e.g. an opened profile card) queued for a one-shot presence fetch.
    presence_extra: Vec<String>,
    /// When each user's availability was last requested or pushed by Graph.
    presence_asked_at: HashMap<String, DateTime<Utc>>,
    /// When the watched presence batch was last requested from Graph.
    presence_batch_at: Option<DateTime<Utc>>,
    /// Graph refused one chat list with both members and last messages.
    two_lists: bool,
    teams: Vec<Team>,
    /// Chats as the two chat lists describe them: with members, and with the last message.
    chats: HashMap<String, wire::Chat>,
    previews: HashMap<String, wire::Chat>,
    /// Teams meetings found on the user's calendar (`/me/calendarView`), keyed by chat id.
    calendar: HashMap<String, CalendarMeeting>,
    calendar_at: Option<DateTime<Utc>>,
    calendar_denied: bool,
    last_poll_at: Option<DateTime<Utc>>,
    me: Option<PersonId>,
    tenant: Option<String>,
    targets: HashMap<ConversationId, Target>,
    channel_meta: HashMap<ConversationId, ChannelMeta>,
    people: BTreeMap<PersonId, Person>,
    /// Per conversation: the oldest root message returned and the link to the page before it.
    older: HashMap<ConversationId, (MessageId, String)>,
    /// Messages reported, for reactions and quotes.
    cache: HashMap<(ConversationId, MessageId), Message>,
    /// Raw Graph attachments captured per message so PATCH edits preserve existing attachments.
    raw_attachments: HashMap<(ConversationId, MessageId), Vec<wire::ChatAttachment>>,
    /// The user ids of each chat's members, for sharing files with them.
    members: HashMap<ConversationId, Vec<String>>,
    /// What is kept current without live updates, and when it was last checked.
    live: Live,
    /// Live Graph webhook subscriptions delivered through the self-hosted relay.
    relay: RelayState,
    /// Reads waiting to be reported to Microsoft.
    reads: Reads,
    /// Profile photos asked for and not sent yet: they go together, up to [`PHOTO_BATCH`] a call.
    photos: Vec<ImageId>,
    /// User ids whose `displayName` came back missing/placeholder from Graph, waiting for a
    /// best-effort `$batch` lookup against `/users/{id}`.
    pending_users: Vec<PersonId>,
    /// User ids already queued for a `/users/{id}` lookup this session (so 404/external users
    /// are never requested twice).
    user_lookups: HashSet<PersonId>,
    /// In-flight channel details fetches (`loadChannelDetails`), waiting on info, members and files.
    channel_details: HashMap<ConversationId, ChannelDetailsFetch>,
    /// Last known OneDrive `ETag` for `settings.json`, sent as `If-Match` on `SaveSettings` to
    /// avoid blindly clobbering concurrent edits from another device.
    settings_etag: Option<String>,
}

struct ChannelDetailsFetch {
    details: hallway_model::ChannelDetails,
    pending: usize,
}

/// One Teams meeting discovered from `/me/calendarView`, collapsed across recurring occurrences
/// to the soonest upcoming (or most recent past) instance.
#[derive(Clone, Debug)]
struct CalendarMeeting {
    subject: Option<String>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    join_url: String,
    attendees: Vec<String>,
}

/// How far back and ahead `/me/calendarView` looks for Teams meetings.
const CALENDAR_PAST_DAYS: i64 = 30;
const CALENDAR_AHEAD_DAYS: i64 = 14;
/// Most `/me/calendarView` pages followed per listing so very busy calendars stay bounded.
const CALENDAR_MAX_PAGES: usize = 10;

/// Most people a directory search answers with.
const FIND_PEOPLE: u32 = 10;

/// Most redirects followed for one download.
const MAX_REDIRECTS: u8 = 2;

/// Whether a request's answer may be a redirect to a file host: downloads only.
fn follows_redirect(job: &Job) -> bool {
    matches!(job, Job::LoadSettings | Job::Image { .. } | Job::MarkdownContent { .. })
}

/// Where a redirect sends a download, when that is an https address on a Microsoft file host.
fn file_location(response: &Response) -> Option<String> {
    let location = response.header("Location")?.trim();
    let rest = location.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    crate::file_host(host).then(|| location.to_string())
}

/// The most requests Graph takes in one `$batch` call.
const PHOTO_BATCH: usize = 20;

impl GraphProvider {
    pub fn new(
        config: Config,
        tokens: Option<Tokens>,
        on_tokens: TokenSink,
        transport: Box<dyn Transport>,
        network: Box<dyn Network + Send>,
        clock: Box<dyn Clock + Send>,
    ) -> Self {
        Self {
            config,
            tokens,
            on_tokens,
            transport,
            network,
            clock,
            base: GRAPH.into(),
            next_ticket: 0,
            inflight: HashMap::new(),
            parked: Vec::new(),
            refreshing: false,
            delayed: Vec::new(),
            out: Vec::new(),
            build: None,
            listing: Listing::default(),
            primary: HashMap::new(),
            watched: Vec::new(),
            presence_resync: false,
            presence_extra: Vec::new(),
            presence_asked_at: HashMap::new(),
            presence_batch_at: None,
            two_lists: false,
            teams: Vec::new(),
            chats: HashMap::new(),
            previews: HashMap::new(),
            calendar: HashMap::new(),
            calendar_at: None,
            calendar_denied: false,
            last_poll_at: None,
            me: None,
            tenant: None,
            targets: HashMap::new(),
            channel_meta: HashMap::new(),
            people: BTreeMap::new(),
            older: HashMap::new(),
            cache: HashMap::new(),
            raw_attachments: HashMap::new(),
            members: HashMap::new(),
            live: Live::default(),
            relay: RelayState::default(),
            reads: Reads::default(),
            photos: Vec::new(),
            pending_users: Vec::new(),
            user_lookups: HashSet::new(),
            channel_details: HashMap::new(),
            settings_etag: None,
        }
    }

    /// Requests in flight, waiting for tokens or waiting to retry.
    pub fn busy(&self) -> usize {
        self.inflight.len() + self.parked.len() + self.delayed.len()
    }

    fn retry_delay(&self, header: Option<&str>, fallback_secs: i64) -> Duration {
        let secs = parse_retry_after(header, self.clock.now(), fallback_secs);
        // Deterministic sub-second spread (0..750ms) to avoid lock-step retries without exceeding
        // the next whole second when callers wait for Retry-After.
        let jitter_ms = i64::try_from(self.next_ticket.wrapping_mul(2_654_435_761) % 750).unwrap_or(0);
        Duration::seconds(secs) + Duration::milliseconds(jitter_ms)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn start(&mut self, job: Job, request: Request) {
        self.dispatch(Call { job, request, attempts: 0, reauthed: false, redirects: 0 });
    }

    fn dispatch(&mut self, call: Call) {
        if matches!(call.job, Job::Refresh | Job::SigningKeys) || call.redirects > 0 {
            self.transmit(call, None);
            return;
        }
        let now = self.clock.now();
        match &self.tokens {
            None => self.fail(call, "not signed in: run `hallway-cli login`".into()),
            Some(t) if t.fresh(now) => {
                let bearer = format!("Bearer {}", t.access_token);
                self.transmit(call, Some(bearer));
            }
            Some(_) => {
                self.parked.push(call);
                self.renew();
            }
        }
    }

    fn transmit(&mut self, call: Call, bearer: Option<String>) {
        if let Err(e) = self.network.allow(call.request.host()) {
            if matches!(call.job, Job::Refresh) {
                self.refreshing = false;
                self.fail_parked(&e.to_string());
            } else {
                self.fail(call, e.to_string());
            }
            return;
        }
        self.next_ticket += 1;
        let mut request = call.request.clone();
        // The token goes to Graph and sign-in only, never to a file host.
        if let Some(b) = bearer.filter(|_| crate::ALLOWED_HOSTS.contains(&request.host())) {
            request = request.header("Authorization", b);
        }
        self.transport.send(self.next_ticket, request);
        self.inflight.insert(self.next_ticket, call);
    }

    /// Ask for new tokens, once at a time.
    fn renew(&mut self) {
        if self.refreshing {
            return;
        }
        match self.tokens.as_ref().and_then(|t| t.refresh_token.clone()) {
            Some(refresh) => {
                self.refreshing = true;
                let granted = self.tokens.as_ref().map(|t| t.scope.clone()).unwrap_or_default();
                let request = refresh_request(&self.config, &refresh, &granted);
                self.start(Job::Refresh, request);
            }
            None => {
                self.tokens = None;
                (self.on_tokens)(None);
                self.fail_parked("sign in again: the session expired");
            }
        }
    }

    fn fail_parked(&mut self, error: &str) {
        for call in std::mem::take(&mut self.parked) {
            self.fail(call, error.to_string());
        }
    }

    fn on_transport_error(&mut self, mut call: Call, e: String) {
        // Non-idempotent creates that got no answer may have succeeded: retrying can duplicate them.
        if matches!(call.job, Job::Send { .. }) {
            self.fail(call, format!("no answer from Microsoft, so it may have arrived after all; refresh before sending it again ({e})"));
        } else if call.attempts + 1 < MAX_ATTEMPTS && call.job.retriable_on_ambiguous_failure() {
            call.attempts += 1;
            let wait = Duration::seconds(1 << call.attempts);
            self.delayed.push((self.clock.now() + wait, call));
        } else {
            self.fail_transport(call, format!("can't reach Microsoft: {e}"));
        }
    }

    fn on_answer(&mut self, ticket: Ticket, answer: Result<Response, String>) {
        let Some(mut call) = self.inflight.remove(&ticket) else { return };
        let response = match answer {
            Ok(r) => r,
            Err(e) => {
                self.on_transport_error(call, e);
                return;
            }
        };
        if matches!(call.job, Job::Refresh) {
            self.on_refresh(&response);
            return;
        }
        match response.status {
            401 if !call.reauthed && !matches!(call.job, Job::SigningKeys) => {
                call.reauthed = true;
                if let Some(t) = &mut self.tokens {
                    t.expires_at = self.clock.now();
                }
                self.parked.push(call);
                self.renew();
            }
            // 429 means it was not taken; after a 503 or 504 a non-idempotent create may have
            // succeeded, so only idempotent requests try again then.
            429 | 503 | 504 if call.attempts + 1 < MAX_ATTEMPTS && (response.status == 429 || call.job.retriable_on_ambiguous_failure()) => {
                call.attempts += 1;
                self.slow_down();
                let delay = self.retry_delay(response.header("Retry-After"), 1 << call.attempts);
                self.delayed.push((self.clock.now().checked_add_signed(delay).unwrap_or(DateTime::<Utc>::MAX_UTC), call));
            }
            // Graph wouldn't give members and last messages in one list: ask for two.
            400 if matches!(call.job, Job::Chats { list: ChatList::Both }) && self.build.is_some() => {
                self.two_lists = true;
                self.with_build(|b| b.parts += 1);
                for list in [ChatList::Members, ChatList::Previews] {
                    let url = self.url(list.path());
                    self.start(Job::Chats { list }, Request::get(url));
                }
            }
            // Graph wouldn't filter a chat's messages by when they changed: check without.
            400 if matches!(call.job, Job::Check { filtered: true, .. }) => {
                if let Job::Check { conversation, .. } = &call.job {
                    let conversation = conversation.clone();
                    self.unfiltered(&conversation);
                }
            }
            // This one conversation can't be read (no longer a member, closed to this account):
            // stop checking it, and say so there; the others go on.
            403 | 404 if matches!(call.job, Job::Check { .. }) => {
                if let Job::Check { conversation, .. } = call.job {
                    let error = graph_error(&response);
                    self.check_refused(&conversation, error);
                }
            }
            // A download Graph hands to a file host (the settings file, a picture's preview).
            301 | 302 | 303 | 307 | 308 if follows_redirect(&call.job) && call.redirects < MAX_REDIRECTS => match file_location(&response) {
                Some(location) => {
                    let next = Call { job: call.job, request: Request::get(location), attempts: 0, reauthed: true, redirects: call.redirects + 1 };
                    self.dispatch(next);
                }
                None => {
                    let error = format!("Microsoft Graph sent the download somewhere that isn't a Microsoft file host (HTTP {})", response.status);
                    self.fail(call, error);
                }
            },
            // Graph wouldn't give allChannels (standard, private and incoming shared channels):
            // fall back to /channels for this team.
            400 | 404 | 501 if matches!(call.job, Job::Channels { all: true, .. } | Job::RefreshTeamChannels { all: true, .. }) => {
                self.fallback_all_channels(call.job);
            }
            // No settings kept yet: start from this device's.
            404 if matches!(call.job, Job::LoadSettings) => {
                self.settings_etag = None;
                self.out.push(ProviderEvent::Settings { settings: None });
            }
            // Another device updated settings.json since our last load: refresh instead of clobbering.
            412 if matches!(call.job, Job::SaveSettings) => {
                self.settings_etag = None;
                let request = Request::get(self.url(SETTINGS_PATH));
                self.start(Job::LoadSettings, request);
            }
            s if (200..300).contains(&s) => self.complete(call.job, &response),
            s => {
                if matches!(call.job, Job::CalendarView { .. }) && matches!(s, 401 | 403) {
                    self.calendar_denied = true;
                }
                let error = graph_error(&response);
                self.fail_with_status(call, Some(s), error);
            }
        }
    }

    fn fallback_all_channels(&mut self, job: Job) {
        match job {
            Job::Channels { team, round, .. } if round == self.listing.round => {
                let url = self.url(&format!("/teams/{}/channels?$select=id,displayName,webUrl", seg(team.as_str())));
                self.start(Job::Channels { team, round, all: false, pages: 0, last_next: None }, Request::get(url));
            }
            Job::RefreshTeamChannels { team, .. } => {
                let url = self.url(&format!("/teams/{}/channels?$select=id,displayName,webUrl", seg(team.as_str())));
                self.start(Job::RefreshTeamChannels { team, all: false, pages: 0, last_next: None }, Request::get(url));
            }
            _ => {}
        }
    }

    fn fail_transport(&mut self, call: Call, error: String) {
        if matches!(call.job, Job::Refresh) {
            self.refreshing = false;
            self.fail_parked(&error);
        } else {
            self.fail(call, error);
        }
    }

    fn on_refresh(&mut self, response: &Response) {
        self.refreshing = false;
        let previous = self.tokens.as_ref().and_then(|t| t.refresh_token.clone());
        match parse_tokens(response, self.clock.now(), previous.as_deref()) {
            Ok(t) => {
                (self.on_tokens)(Some(&t));
                self.tokens = Some(t);
                self.sync_relay_identity_token();
                for call in std::mem::take(&mut self.parked) {
                    self.dispatch(call);
                }
            }
            Err(e) => {
                if matches!(e, AuthError::InvalidGrant(_)) {
                    self.tokens = None;
                    (self.on_tokens)(None);
                }
                self.fail_parked(&format!("sign in again: {e}"));
            }
        }
    }

    fn fail(&mut self, call: Call, error: String) {
        self.fail_with_status(call, None, error);
    }

    fn fail_with_status(&mut self, call: Call, status: Option<u16>, error: String) {
        let part = call.job.snapshot_part();
        match call.job {
            Job::Refresh => self.fail_parked(&error),
            // Without presence everyone shows as unknown.
            Job::Presence => {}
            // One team's channels failing (a team just left, or closed to this account) costs
            // that team's channels, not the whole account: said once the listing ends.
            Job::Channels { round, .. } => {
                if round == self.listing.round {
                    self.listing.missing.get_or_insert(("list some teams' channels", error));
                    self.listing.channel_calls = self.listing.channel_calls.saturating_sub(1);
                    self.pump_listing();
                }
            }
            Job::OlderChats { list, url } => {
                self.listing.older.push((list, url));
                self.listing.older_calls = self.listing.older_calls.saturating_sub(1);
                self.out.push(ProviderEvent::Failed { request: "moreChats".into(), client_ref: None, error });
            }
            Job::MoreChats { round, .. } => {
                if round == self.listing.round {
                    self.listing.missing.get_or_insert(("list older chats", error));
                    self.listing.chat_calls = self.listing.chat_calls.saturating_sub(1);
                    self.pump_listing();
                }
            }
            // Calendar enrichment is best-effort: tenants or existing tokens without
            // `Calendars.Read` set `calendar_denied` on 401/403 (in `on_answer`), while transient
            // errors leave `calendar_denied` false so later refreshes can recover.
            Job::CalendarView { round } => {
                self.finish_calendar(round);
            }
            // Associated teams (via shared channels) are best-effort: never fail the snapshot if
            // a tenant restricts or lacks the endpoint.
            Job::AssociatedTeams { .. } => {
                self.part_done();
            }
            _ if part => {
                self.with_build(|b| {
                    b.failed.get_or_insert(error);
                });
                self.part_done();
            }
            Job::Image { id } => self.out.push(ProviderEvent::ImageFailed { id, error }),
            Job::LinkPreview { url } | Job::MessagePreview { url } => self.out.push(ProviderEvent::LinkPreviewFailed { url }),
            Job::MarkdownContent { preview } => {
                let mut preview = *preview;
                preview.markdown_error = Some(format!("Couldn't load Markdown content ({error})."));
                self.out.push(ProviderEvent::LinkPreview { preview });
            }
            Job::Profile { person } => {
                let display_name = self.people.get(&person).map_or_else(|| person.to_string(), |p| p.display_name.clone());
                self.out.push(ProviderEvent::Profile {
                    profile: hallway_model::PersonProfile {
                        id: person,
                        display_name,
                        job_title: None,
                        department: None,
                        office_location: None,
                        mail: None,
                        user_principal_name: None,
                    },
                });
            }
            Job::Pinned { conversation } => {
                self.out.push(ProviderEvent::Pinned { conversation, messages: Vec::new() });
            }
            Job::ChannelInfo { conversation } => {
                self.finish_channel_detail(&conversation, |_| {});
            }
            Job::ChannelMembers { conversation } => {
                self.finish_channel_detail(&conversation, |d| {
                    d.members_note =
                        Some("Full member list isn't permitted for this sign-in (needs ChannelMember.Read.All); showing recent participants.".into());
                });
            }
            Job::ChannelFilesFolder { conversation } | Job::ChannelFiles { conversation } => {
                self.finish_channel_detail(&conversation, |d| {
                    d.files_note = Some(format!("Couldn't list channel files ({error})."));
                });
            }
            Job::Photos { ids } => {
                for id in ids {
                    self.out.push(ProviderEvent::ImageFailed { id, error: error.clone() });
                }
            }
            // Best-effort name resolution for members Graph returned without `displayName`.
            Job::ResolveUsers { .. } => {}
            Job::Check { .. } | Job::CheckChats { .. } => self.check_failed(error),
            Job::RefreshTeamChannels { team, .. } => {
                self.relay.pending_team_pokes.remove(&team);
            }
            Job::Chat { .. } => {}
            Job::Subscribe { target, .. } => self.on_subscription_failed(target, status, error),
            Job::RenewSubscription { id } => self.on_subscription_renew_failed(&id),
            Job::DeleteSubscription { target } => self.on_subscription_deleted(target),
            Job::ListSubscriptionsForPresence => self.on_subscriptions_list_failed_for_presence(),
            // Without keys, pushed content is fetched from Graph instead; asked again later.
            Job::SigningKeys => {}
            Job::Edit { message, .. } => {
                self.out.push(ProviderEvent::Failed { request: "editMessage".into(), client_ref: Some(message.to_string()), error })
            }
            Job::Delete { message, .. } => {
                self.out.push(ProviderEvent::Failed { request: "deleteMessage".into(), client_ref: Some(message.to_string()), error })
            }
            Job::Reread { request, .. } => self.reread_failed(request),
            // Said once; the next read tries again.
            Job::MarkRead { conversation, .. } => {
                if !std::mem::replace(&mut self.reads.failing, true) {
                    self.out.push(ProviderEvent::Failed { request: "markRead".into(), client_ref: None, error });
                }
                self.after_read_settled(&conversation);
            }
            Job::MarkUnread { conversation } => {
                self.out.push(ProviderEvent::Failed { request: "markUnread".into(), client_ref: None, error });
                self.after_unread_settled(&conversation);
            }
            Job::Messages { conversation, .. } => self.out.push(ProviderEvent::MessagesFailed { conversation, error }),
            job => {
                let client_ref = job.client_ref();
                self.out.push(ProviderEvent::Failed { request: request_name(&job).into(), client_ref, error });
            }
        }
    }

    fn complete(&mut self, job: Job, response: &Response) {
        let text = &*String::from_utf8_lossy(&response.body);
        let part = job.snapshot_part();
        let name = request_name(&job);
        let client_ref = job.client_ref();
        let failed_conversation = match &job {
            Job::Messages { conversation, .. } => Some(conversation.clone()),
            _ => None,
        };
        let reread = matches!(job, Job::Reread { .. });
        let associated_teams = matches!(job, Job::AssociatedTeams { .. });
        let signing_keys = matches!(job, Job::SigningKeys);
        let calendar_round = match job {
            Job::CalendarView { round } => Some(round),
            _ => None,
        };
        let result = match job {
            Job::Refresh => Ok(()),
            Job::Me => parse::<wire::User>(text).map(|u| self.with_build(|b| b.me = Some(u))),
            Job::Org => parse::<wire::Page<wire::Organization>>(text).map(|p| self.tenant = p.value.into_iter().next().map(|o| o.id)),
            Job::Teams { pages, last_next } => parse::<wire::Page<wire::Team>>(text).map(|p| self.on_teams(p, pages, last_next.as_deref())),
            Job::AssociatedTeams { pages, last_next } => {
                parse::<wire::Page<wire::Team>>(text).map(|p| self.on_associated_teams(p, pages, last_next.as_deref()))
            }
            Job::Channels { team, round, all, pages, last_next } => {
                parse::<wire::Page<wire::Channel>>(text).map(|p| self.on_channels(&team, round, all, pages, last_next.as_deref(), p))
            }
            Job::Chats { list } => parse::<wire::Page<wire::Chat>>(text).map(|p| self.on_chats(p, list, None, 0, None)),
            Job::MoreChats { list, round, pages, last_next } => {
                parse::<wire::Page<wire::Chat>>(text).map(|p| self.on_chats(p, list, Some(round), pages, last_next.as_deref()))
            }
            Job::CalendarView { round } => parse::<wire::Page<wire::CalendarEvent>>(text).map(|p| self.on_calendar_view(p, round)),
            Job::OlderChats { list, .. } => parse::<wire::Page<wire::Chat>>(text).map(|p| self.on_older_chats(p, list)),
            Job::Presence => parse::<wire::Page<wire::Presence>>(text).map(|p| self.on_presence(p)),
            Job::Messages { conversation, before } => {
                parse::<wire::Page<wire::ChatMessage>>(text).map(|p| self.on_messages(&conversation, before.is_some(), p))
            }
            Job::Check { conversation, filtered, pages, high_water, last_next } => {
                parse::<wire::Page<wire::ChatMessage>>(text).map(|p| self.on_check(&conversation, filtered, pages, high_water, last_next.as_deref(), &p))
            }
            Job::CheckChats { list } => parse::<wire::Page<wire::Chat>>(text).map(|p| self.on_check_chats(p, list)),
            Job::RefreshTeamChannels { team, all, pages, last_next } => {
                parse::<wire::Page<wire::Channel>>(text).map(|p| self.on_refresh_team_channels(&team, all, pages, last_next.as_deref(), p))
            }
            Job::Send { conversation, client_ref } => parse::<wire::ChatMessage>(text).map(|m| self.on_sent(&conversation, client_ref, &m)),
            Job::React { conversation, message, emoji, on } => {
                self.on_reacted(&conversation, &message, &emoji, on);
                Ok(())
            }
            Job::MarkRead { conversation, message, seq } => {
                self.on_read_marked(conversation, message, seq);
                Ok(())
            }
            Job::MarkUnread { conversation } => {
                self.after_unread_settled(&conversation);
                Ok(())
            }
            Job::Edit { conversation, message, root, text, channel_mentions } => {
                self.changed(&conversation, &message, root.as_ref(), Some((&text, &channel_mentions)));
                Ok(())
            }
            Job::Delete { conversation, message, root } => {
                self.changed(&conversation, &message, root.as_ref(), None);
                Ok(())
            }
            Job::HideChat { chat_id } => {
                for map in [&mut self.chats, &mut self.previews] {
                    if let Some(chat) = map.get_mut(&chat_id) {
                        chat.viewpoint
                            .get_or_insert(wire::Viewpoint { is_hidden: false, last_message_read_date_time: None })
                            .is_hidden = true;
                    }
                }
                self.out.push(ProviderEvent::Confirmed { request: "hideChat".into(), detail: "Chat hidden in Teams.".into() });
                Ok(())
            }
            Job::Profile { person } => parse::<wire::UserProfile>(text).map(|u| self.on_profile(person, u)),
            Job::Pinned { conversation } => parse::<wire::Page<wire::PinnedChatMessage>>(text).map(|p| self.on_pinned(&conversation, p)),
            Job::ChannelInfo { conversation } => parse::<wire::Channel>(text).map(|ch| self.on_channel_info(&conversation, ch)),
            Job::ChannelMembers { conversation } => parse::<wire::Page<wire::Member>>(text).map(|p| self.on_channel_members(&conversation, p)),
            Job::ChannelFilesFolder { conversation } => parse::<wire::DriveItem>(text).map(|f| self.on_channel_files_folder(&conversation, f)),
            Job::ChannelFiles { conversation } => parse::<wire::Page<wire::DriveItem>>(text).map(|p| self.on_channel_files(&conversation, p)),
            Job::Reread { conversation, root, .. } => parse::<wire::ChatMessage>(text).map(|m| self.on_reread(&conversation, root.as_ref(), &m)),
            Job::Photos { ids } => parse::<wire::BatchAnswer>(text).map(|a| self.on_photos(&ids, a)),
            Job::ResolveUsers { ids } => parse::<wire::BatchAnswer>(text).map(|a| self.on_resolved_users(&ids, a)),
            Job::FindPeople => parse::<wire::Page<wire::User>>(text).map(|p| self.on_found(p)),
            Job::StartChat { people, client_ref } => parse::<wire::Chat>(text).map(|c| self.on_chat_started(c, people, client_ref)),
            Job::Image { id } => {
                let media_type = response.header("Content-Type").map(str::to_string);
                self.out.push(ProviderEvent::Image { id, media_type, bytes: response.body.clone() });
                Ok(())
            }
            Job::LinkPreview { url } => parse::<wire::DriveItem>(text).map(|item| {
                let mut preview = crate::previews::from_drive_item(&url, &item);
                if crate::previews::is_markdown_file(&url, &item) {
                    if let Some(why) = crate::previews::markdown_size_error(&item) {
                        preview.markdown_error = Some(why);
                        self.out.push(ProviderEvent::LinkPreview { preview });
                    } else if let Some(path) = crate::previews::item_content_path(&url, &item) {
                        self.start(Job::MarkdownContent { preview: Box::new(preview) }, Request::get(self.url(&path)));
                    } else {
                        self.out.push(ProviderEvent::LinkPreview { preview });
                    }
                } else {
                    self.out.push(ProviderEvent::LinkPreview { preview });
                }
            }),
            Job::MarkdownContent { preview } => {
                let mut preview = *preview;
                match crate::previews::decode_markdown(&response.body) {
                    Ok(md) => {
                        preview.markdown = Some(md);
                        preview.markdown_error = None;
                    }
                    Err(why) => {
                        preview.markdown_error = Some(why);
                    }
                }
                self.out.push(ProviderEvent::LinkPreview { preview });
                Ok(())
            }
            Job::MessagePreview { url } => parse::<wire::ChatMessage>(text).map(|m| match crate::previews::from_message(&url, &m) {
                Some(preview) => self.out.push(ProviderEvent::LinkPreview { preview }),
                None => self.out.push(ProviderEvent::LinkPreviewFailed { url }),
            }),
            Job::FilesFolder { share } => parse::<wire::DriveItem>(text).map(|folder| {
                let drive = folder.parent_reference.and_then(|p| p.drive_id).unwrap_or_default();
                let url = self.url(&format!(
                    "/drives/{}/items/{}:/{}:/content?@microsoft.graph.conflictBehavior=rename",
                    seg(&drive),
                    seg(&folder.id),
                    seg(&share.name)
                ));
                self.upload(share, url);
            }),
            Job::Upload { share } => parse::<wire::DriveItem>(text).map(|item| self.on_uploaded(share, item)),
            Job::ChatMembersForShare { share, item } => parse::<wire::Page<wire::Member>>(text).map(|page| {
                let ids: Vec<String> = page.value.into_iter().filter_map(|m| m.user_id).collect();
                self.members.insert(share.conversation.clone(), ids);
                self.invite_and_post_file(share, item);
            }),
            Job::Invite { share, item } => {
                self.post_file(share, &item);
                Ok(())
            }
            Job::SetPresence { presence } => {
                // Automatic: what Graph reports next; until then, available.
                let shown = if presence == Presence::Unknown { Presence::Available } else { presence };
                self.update_me(|p| {
                    p.presence = shown;
                    p.activity = None;
                });
                Ok(())
            }
            Job::SetStatus { text, until } => {
                self.update_me(|p| {
                    p.status_text = text;
                    p.status_expires_at = until;
                });
                Ok(())
            }
            Job::TaskLists { text: what, at } => parse::<wire::Page<wire::TodoList>>(text).and_then(|p| {
                let list = p.value.iter().find(|l| l.wellknown_list_name.as_deref() == Some("defaultList")).or(p.value.first()).ok_or("no task list")?;
                let stamp = at.format("%Y-%m-%dT%H:%M:%S").to_string();
                let body = json!({"title": what, "isReminderOn": true, "reminderDateTime": {"dateTime": stamp, "timeZone": "UTC"}, "dueDateTime": {"dateTime": stamp, "timeZone": "UTC"}});
                let request = Request::post_json(self.url(&format!("/me/todo/lists/{}/tasks", seg(&list.id))), &body);
                self.start(Job::Task { text: what, at }, request);
                Ok(())
            }),
            Job::LoadSettings => serde_json::from_str::<serde_json::Value>(text).map_err(|e| e.to_string()).map(|v| {
                if let Some(etag) = response.header("ETag") {
                    self.settings_etag = Some(etag.to_string());
                }
                self.out.push(ProviderEvent::Settings { settings: Some(v) });
            }),
            Job::SaveSettings => {
                if let Some(etag) = response.header("ETag").map(str::to_string).or_else(|| parse::<wire::DriveItem>(text).ok().and_then(|d| d.e_tag)) {
                    self.settings_etag = Some(etag);
                }
                Ok(())
            }
            Job::Meeting { conversation, subject, reply_to, auto_join } => parse::<wire::OnlineMeeting>(text).and_then(|m| {
                let url = m.join_web_url.filter(|u| u.starts_with("https://")).ok_or("the meeting came back without a join link")?;
                self.out.push(ProviderEvent::MeetingCreated { conversation, subject, url, reply_to, auto_join });
                Ok(())
            }),
            Job::Task { text: what, at } => {
                self.out.push(ProviderEvent::Confirmed {
                    request: "createReminder".into(),
                    detail: format!("Reminder set in your tasks: {what} ({} UTC)", at.format("%Y-%m-%d %H:%M")),
                });
                Ok(())
            }
            Job::Search { id } => parse::<crate::search::Answer>(text).map(|a| {
                let (messages, people) = crate::search::hits(a);
                if !people.is_empty() {
                    self.out.push(ProviderEvent::People { people });
                }
                self.out.push(ProviderEvent::SearchResults { id, messages });
            }),
            Job::Chat { .. } => parse::<wire::Chat>(text).map(|chat| {
                let id = chat.id.clone();
                self.store_chat(chat.clone());
                self.previews.entry(id.clone()).or_insert(chat);
                if let Some((c, people)) = self.chat_conversation(&id) {
                    self.learn(people);
                    self.out.push(ProviderEvent::Conversations { conversations: vec![c], last: false, missing: false });
                }
            }),
            Job::Subscribe { target, client_state } => {
                parse::<wire::Subscription>(text).map(|sub| self.on_subscription_created(target, client_state, sub))
            }
            Job::RenewSubscription { id } => parse::<wire::Subscription>(text).map(|sub| self.on_subscription_renewed(&id, sub)),
            Job::DeleteSubscription { target } => {
                self.on_subscription_deleted(target);
                Ok(())
            }
            Job::ListSubscriptionsForPresence => {
                parse::<wire::Page<wire::Subscription>>(text).map(|page| self.on_subscriptions_listed_for_presence(page))
            }
            Job::SigningKeys => SigningKeys::parse(text).map(|keys| self.on_signing_keys(keys)).map_err(|e| e.to_string()),
        };
        if let Err(e) = result {
            let error = format!("unexpected answer from Microsoft Graph: {e}");
            if let Some(round) = calendar_round {
                self.finish_calendar(round);
            } else if associated_teams {
                // Best-effort snapshot enrichment.
            } else if signing_keys {
                // Best-effort public key fetch; pushed content falls back to Graph GETs.
            } else if part {
                self.with_build(|b| {
                    b.failed.get_or_insert(error);
                });
            } else if reread {
                self.reread_failed(name);
            } else if let Some(conversation) = failed_conversation {
                self.out.push(ProviderEvent::MessagesFailed { conversation, error });
            } else {
                self.out.push(ProviderEvent::Failed { request: name.into(), client_ref, error });
            }
        }
        if part {
            self.part_done();
        }
    }

    fn with_build(&mut self, f: impl FnOnce(&mut Build)) {
        if let Some(b) = &mut self.build {
            f(b);
        }
    }

    /// Start more parts of the snapshot (more pages, channels of each team).
    fn more_parts(&mut self, parts: Vec<(Job, Request)>) {
        self.with_build(|b| b.parts += parts.len());
        for (job, request) in parts {
            self.start(job, request);
        }
    }

    fn on_teams(&mut self, page: wire::Page<wire::Team>, pages: usize, last_next: Option<&str>) {
        self.with_build(|b| {
            for t in page.value {
                if let Some(thread) = t.internal_id {
                    b.primary.insert(t.id.clone(), thread);
                }
                let id = TeamId::new(t.id);
                let name = t.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| "Team".into());
                if let Some(existing) = b.teams.iter_mut().find(|e| e.id == id) {
                    if existing.name == "Team" && name != "Team" {
                        existing.name = name;
                    }
                } else {
                    b.teams.push(Team { id, name });
                }
            }
        });
        if let Some(next) = page.next_link
            && pages + 1 < MAX_LIST_PAGES
            && last_next != Some(next.as_str())
        {
            self.more_parts(vec![(Job::Teams { pages: pages + 1, last_next: Some(next.clone()) }, Request::get(next))]);
        }
    }

    fn on_associated_teams(&mut self, page: wire::Page<wire::Team>, pages: usize, last_next: Option<&str>) {
        self.with_build(|b| {
            for t in page.value {
                let id = TeamId::new(t.id);
                if !b.teams.iter().any(|e| e.id == id) {
                    let name = t.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| "Team".into());
                    b.teams.push(Team { id, name });
                }
            }
        });
        if let Some(next) = page.next_link
            && pages + 1 < MAX_LIST_PAGES
            && last_next != Some(next.as_str())
        {
            self.more_parts(vec![(Job::AssociatedTeams { pages: pages + 1, last_next: Some(next.clone()) }, Request::get(next))]);
        }
    }

    fn ingest_team_channels(&mut self, team: &TeamId, channels: Vec<wire::Channel>) {
        let mut conversations = Vec::new();
        let main = self.primary.get(team.as_str()).cloned();
        for c in channels {
            let display_name = c.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty());
            // The main channel shares the team's thread id; where Graph didn't say, it is the one
            // called General.
            let primary = match &main {
                Some(thread) => *thread == c.id,
                None => display_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case("general")),
            };
            let id = channel_id(team.as_str(), &c.id);
            // Incoming shared channels returned by `/allChannels` live on a host team named in
            // `webUrl`'s `groupId`; route Graph message calls there so reading and posting work.
            let target_team = host_team_from_web_url(c.web_url.as_deref()).unwrap_or_else(|| team.to_string());
            self.targets.insert(id.clone(), Target::Channel { team: target_team, channel: c.id });
            self.channel_meta.insert(id.clone(), ChannelMeta { display_name: display_name.clone(), web_url: c.web_url });
            conversations.push(Conversation {
                id,
                kind: ConversationKind::Channel { team: team.clone() },
                name: display_name,
                members: Vec::new(),
                last_read: None,
                muted: false,
                last_activity: None,
                last_read_at: None,
                meeting_url: None,
                meeting_at: None,
                primary,
                meeting: false,
                last_message: None,
            });
        }
        if !conversations.is_empty() {
            self.out.push(ProviderEvent::Conversations { conversations, last: false, missing: false });
        }
    }

    fn on_channels(&mut self, team: &TeamId, round: u64, all: bool, pages: usize, last_next: Option<&str>, page: wire::Page<wire::Channel>) {
        if round != self.listing.round {
            return;
        }
        self.ingest_team_channels(team, page.value);
        match page.next_link {
            Some(next) if pages + 1 < MAX_LIST_PAGES && last_next != Some(next.as_str()) => {
                self.start(Job::Channels { team: team.clone(), round, all, pages: pages + 1, last_next: Some(next.clone()) }, Request::get(next));
            }
            _ => {
                self.listing.channel_calls = self.listing.channel_calls.saturating_sub(1);
                self.pump_listing();
            }
        }
    }

    fn on_refresh_team_channels(&mut self, team: &TeamId, all: bool, pages: usize, last_next: Option<&str>, page: wire::Page<wire::Channel>) {
        self.ingest_team_channels(team, page.value);
        if let Some(next) = page.next_link
            && pages + 1 < MAX_LIST_PAGES
            && last_next != Some(next.as_str())
        {
            self.start(Job::RefreshTeamChannels { team: team.clone(), all, pages: pages + 1, last_next: Some(next.clone()) }, Request::get(next));
            return;
        }
        if let Some(poked) = self.relay.pending_team_pokes.remove(team) {
            for conv in poked {
                if self.targets.contains_key(&conv)
                    && !self.pending(|j| matches!(j, Job::Messages { conversation, before: None } if *conversation == conv))
                {
                    self.load(&conv, None, MAX_PAGE);
                }
            }
        }
    }

    /// A page of a chat list: for the snapshot (`round` none), or the listing after it.
    fn on_chats(&mut self, page: wire::Page<wire::Chat>, list: ChatList, round: Option<u64>, pages: usize, last_next: Option<&str>) {
        if round.is_some_and(|r| r != self.listing.round) {
            return;
        }
        // The oldest last message on the page (the list is newest first).
        let oldest = page.value.iter().filter_map(|c| c.last_message_preview.as_ref()?.created_date_time).min();
        let ids: Vec<String> = page.value.iter().map(|c| c.id.clone()).collect();
        for c in page.value {
            if list != ChatList::Previews {
                self.store_chat(c.clone());
            }
            if list != ChatList::Members {
                self.previews.insert(c.id.clone(), c);
            }
        }
        let Some(round) = round else {
            if let Some(next) = page.next_link {
                self.with_build(|b| b.next.push((list, next)));
            }
            return;
        };
        // Chats now known with their members, newly or with their last message.
        let mut people = Vec::new();
        let mut conversations = Vec::new();
        for id in ids {
            if let Some((c, who)) = self.chat_conversation(&id) {
                conversations.push(c);
                people.extend(who);
            }
        }
        self.learn(people);
        if !conversations.is_empty() {
            self.out.push(ProviderEvent::Conversations { conversations, last: false, missing: false });
        }
        match page.next_link {
            Some(next) if self.further(list, oldest) && pages + 1 < MAX_LIST_PAGES && last_next != Some(next.as_str()) => {
                self.start(Job::MoreChats { list, round, pages: pages + 1, last_next: Some(next.clone()) }, Request::get(next));
            }
            next => {
                // Older chats wait until the person goes looking (`moreChats`).
                if next.as_deref() != last_next {
                    self.listing.older.extend(next.map(|n| (list, n)));
                }
                self.listing.chat_calls = self.listing.chat_calls.saturating_sub(1);
                self.pump_listing();
            }
        }
    }

    /// Whether to read the next page of a chat list while listing: the list with last messages
    /// (newest first) until a page goes back past `since`; the members list (in no order) while
    /// a chat from the other is missing its members.
    fn further(&self, list: ChatList, oldest: Option<DateTime<Utc>>) -> bool {
        match list {
            ChatList::Members => self.previews.keys().any(|id| !self.chats.contains_key(id)),
            ChatList::Both | ChatList::Previews => self.listing.since.is_none_or(|since| oldest.is_none_or(|o| o >= since)),
        }
    }

    /// Read the next page of older chats (each list where it stopped).
    fn more_chats(&mut self) {
        if self.listing.older_calls > 0 {
            return;
        }
        let pages = std::mem::take(&mut self.listing.older);
        if pages.is_empty() {
            self.out.push(ProviderEvent::ChatHistory { more: false });
            return;
        }
        self.listing.older_calls = pages.len();
        for (list, url) in pages {
            self.start(Job::OlderChats { list, url: url.clone() }, Request::get(url));
        }
    }

    /// A page of older chats: report them, and remember where the list goes on.
    fn on_older_chats(&mut self, page: wire::Page<wire::Chat>, list: ChatList) {
        let ids: Vec<String> = page.value.iter().map(|c| c.id.clone()).collect();
        for c in page.value {
            if list != ChatList::Previews {
                self.store_chat(c.clone());
            }
            if list != ChatList::Members {
                self.previews.insert(c.id.clone(), c);
            }
        }
        let mut people = Vec::new();
        let mut conversations = Vec::new();
        for id in ids {
            if let Some((c, who)) = self.chat_conversation(&id) {
                conversations.push(c);
                people.extend(who);
            }
        }
        self.learn(people);
        if !conversations.is_empty() {
            self.out.push(ProviderEvent::Conversations { conversations, last: false, missing: false });
        }
        self.listing.older.extend(page.next_link.map(|n| (list, n)));
        self.listing.older_calls = self.listing.older_calls.saturating_sub(1);
        if self.listing.older_calls == 0 {
            self.out.push(ProviderEvent::ChatHistory { more: !self.listing.older.is_empty() });
        }
    }

    /// Store a chat with members in `self.chats`, preserving any previously known members,
    /// member display names/emails, topic, or meeting URL when Graph omits them on a later refresh.
    pub(super) fn store_chat(&mut self, mut incoming: wire::Chat) {
        if let Some(old) = self.chats.get(&incoming.id) {
            if incoming.members.is_empty() && !old.members.is_empty() {
                incoming.members = old.members.clone();
            } else {
                for m in &mut incoming.members {
                    let Some(uid) = m.user_id.as_deref() else { continue };
                    if let Some(prev) = old.members.iter().find(|o| o.user_id.as_deref() == Some(uid)) {
                        if m.display_name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                            m.display_name.clone_from(&prev.display_name);
                        }
                        if m.email.as_deref().is_none_or(|s| s.trim().is_empty()) {
                            m.email.clone_from(&prev.email);
                        }
                    }
                }
            }
            if incoming.topic.as_deref().is_none_or(|s| s.trim().is_empty()) {
                incoming.topic.clone_from(&old.topic);
            }
            if incoming.chat_type.is_none() {
                incoming.chat_type.clone_from(&old.chat_type);
            }
            if incoming.online_meeting_info.as_ref().and_then(|i| i.join_web_url.as_deref()).is_none() {
                incoming.online_meeting_info.clone_from(&old.online_meeting_info);
            }
        }
        self.chats.insert(incoming.id.clone(), incoming);
    }

    /// Fetch `GET /chats/{id}?$expand=members` unless already in flight.
    pub(super) fn fetch_chat(&mut self, id: &str) {
        if self.pending(|j| matches!(j, Job::Chat { id: pending } if pending == id)) {
            return;
        }
        let info = Request::get(self.url(&format!("/chats/{}?$expand=members", seg(id))));
        self.start(Job::Chat { id: id.to_string() }, info);
    }

    /// Queue a best-effort `/users/{id}` lookup for a Graph user id whose `displayName` came back
    /// missing or as a placeholder, at most once per user per session.
    fn queue_user_lookup(&mut self, id: &PersonId) {
        let raw = id.as_str();
        if raw.is_empty() || raw.contains(':') || self.me.as_ref() == Some(id) {
            return;
        }
        if self.user_lookups.insert(id.clone()) {
            self.pending_users.push(id.clone());
        }
    }

    /// A chat as a conversation, once its members are known, with the people in it. `None`
    /// for a chat the person hid, or one known only from the list with last messages so far.
    fn chat_conversation(&mut self, id: &str) -> Option<(Conversation, Vec<Person>)> {
        let chat = self.chats.get(id)?.clone();
        let preview = self.previews.get(id).cloned();
        let viewpoint = preview.as_ref().and_then(|p| p.viewpoint.clone()).or(chat.viewpoint.clone());
        if viewpoint.as_ref().is_some_and(|v| v.is_hidden) {
            return None;
        }
        let preview_author = preview
            .as_ref()
            .and_then(|p| p.last_message_preview.as_ref())
            .and_then(|p| p.from.as_ref())
            .and_then(|f| f.user.as_ref())
            .and_then(|u| Some((u.id.clone()?, u.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty())?)));
        let mut members = Vec::new();
        let mut people = Vec::new();
        let mut unresolved = Vec::new();
        for m in &chat.members {
            let Some(uid) = m.user_id.clone() else { continue };
            let pid = PersonId::new(uid.clone());
            let prev = self.people.get(&pid);
            let raw_name = m.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty());
            let name = raw_name
                .clone()
                .or_else(|| preview_author.as_ref().filter(|(auid, _)| auid == &uid).map(|(_, n)| n.clone()))
                .or_else(|| prev.map(|p| p.display_name.clone()).filter(|n| !Person::is_placeholder_name(n, &pid)))
                .unwrap_or_else(|| "Unknown".into());
            if raw_name.is_none() && Person::is_placeholder_name(&name, &pid) {
                unresolved.push(pid.clone());
            }
            let email = m.email.as_deref().map(hallway_model::clean_inline).filter(|e| !e.is_empty()).or_else(|| prev.and_then(|p| p.email.clone()));
            people.push(Person {
                id: pid.clone(),
                display_name: name,
                presence: prev.map(|p| p.presence).unwrap_or_default(),
                activity: prev.and_then(|p| p.activity.clone()),
                status_text: prev.and_then(|p| p.status_text.clone()),
                status_expires_at: prev.and_then(|p| p.status_expires_at),
                photo: body::profile_photo(&uid),
                email,
            });
            members.push(pid);
        }
        for pid in unresolved {
            self.queue_user_lookup(&pid);
        }
        let kind = match chat.chat_type.as_deref() {
            Some("oneOnOne") => ConversationKind::Direct,
            _ => ConversationKind::Group,
        };
        let cal = self.calendar.get(id);
        let meeting = chat.chat_type.as_deref() == Some("meeting") || cal.is_some() || chat.id.starts_with("19:meeting_");
        let conversation = Conversation {
            id: ConversationId::new(chat.id.clone()),
            kind,
            name: chat.topic.as_deref().map(hallway_model::clean_inline).filter(|t| !t.is_empty()).or_else(|| cal.and_then(|m| m.subject.clone())),
            members,
            last_read: None,
            muted: false,
            last_activity: preview.as_ref().and_then(|p| p.last_message_preview.as_ref()).and_then(|p| activity_of(p, meeting)),
            last_read_at: viewpoint.and_then(|v| v.last_message_read_date_time),
            meeting_url: chat
                .online_meeting_info
                .clone()
                .and_then(|m| m.join_web_url)
                .filter(|u| u.starts_with("https://"))
                .or_else(|| cal.map(|m| m.join_url.clone())),
            meeting_at: cal.map(|m| m.start),
            primary: false,
            meeting,
            last_message: preview.as_ref().and_then(|p| p.last_message_preview.as_ref()).filter(|p| is_message(p)).and_then(last_message),
        };
        // Whoever wrote the last message, by name (a guest or someone since gone isn't a member,
        // or a member whose `displayName` came back missing in `$expand=members`).
        if let Some((uid, name)) = preview_author {
            if let Some(existing) = people.iter_mut().find(|p: &&mut Person| p.id.as_str() == uid) {
                if Person::prefer_name(&existing.display_name, &name, &existing.id) {
                    existing.display_name = name;
                }
            } else {
                let pid = PersonId::new(uid.clone());
                let prev = self.people.get(&pid);
                people.push(Person {
                    id: pid,
                    display_name: name,
                    presence: prev.map(|p| p.presence).unwrap_or_default(),
                    activity: prev.and_then(|p| p.activity.clone()),
                    status_text: prev.and_then(|p| p.status_text.clone()),
                    status_expires_at: prev.and_then(|p| p.status_expires_at),
                    photo: body::profile_photo(&uid),
                    email: prev.and_then(|p| p.email.clone()),
                });
            }
        }
        let member_ids = chat.members.iter().filter_map(|m| m.user_id.clone()).collect();
        self.targets.insert(conversation.id.clone(), Target::Chat(chat.id.clone()));
        self.members.insert(conversation.id.clone(), member_ids);
        Some((conversation, people))
    }

    fn part_done(&mut self) {
        let Some(b) = &mut self.build else { return };
        b.parts = b.parts.saturating_sub(1);
        if b.parts == 0 {
            self.finish();
        }
    }

    fn finish(&mut self) {
        let Some(b) = self.build.take() else { return };
        if let Some(error) = b.failed {
            self.out.push(ProviderEvent::Failed { request: "snapshot".into(), client_ref: None, error });
            return;
        }
        let Some(me) = b.me else {
            self.out.push(ProviderEvent::Failed {
                request: "snapshot".into(),
                client_ref: None,
                error: "Microsoft Graph did not say who is signed in".into(),
            });
            return;
        };
        let me_id = PersonId::new(me.id.clone());
        self.me = Some(me_id.clone());
        let mut people: BTreeMap<PersonId, Person> = BTreeMap::new();
        let prev_me = self.people.get(&me_id);
        let me_email = me
            .user_principal_name
            .as_deref()
            .or(me.mail.as_deref())
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .or_else(|| prev_me.and_then(|p| p.email.clone()));
        people.insert(
            me_id.clone(),
            Person {
                id: me_id.clone(),
                display_name: me.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| "Me".into()),
                presence: prev_me.map(|p| p.presence).unwrap_or_default(),
                activity: prev_me.and_then(|p| p.activity.clone()),
                status_text: prev_me.and_then(|p| p.status_text.clone()),
                status_expires_at: prev_me.and_then(|p| p.status_expires_at),
                photo: body::profile_photo(&me.id),
                email: me_email,
            },
        );
        let mut conversations = Vec::new();
        let mut ids: Vec<String> = self.chats.keys().cloned().collect();
        ids.sort();
        for id in ids {
            if let Some((c, who)) = self.chat_conversation(&id) {
                conversations.push(c);
                for p in who {
                    merge_person_map(&mut people, p);
                }
            }
        }
        for p in people.values() {
            merge_person_map(&mut self.people, p.clone());
        }
        let snapshot_people: Vec<Person> = people.keys().filter_map(|id| self.people.get(id).cloned()).collect();
        self.teams.clone_from(&b.teams);
        self.primary = b.primary;
        self.listing.next = b.next;
        let presence_of: Vec<String> = people.keys().map(|p| p.as_str().to_string()).collect();
        self.out.push(ProviderEvent::Snapshot { me: me_id, people: snapshot_people, teams: b.teams, conversations });
        // Availability follows on its own; it holds nothing up.
        let now = self.clock.now();
        let base = self.base.clone();
        self.presence_asked_at.clear();
        self.presence_batch_at = Some(now);
        for id in &presence_of {
            self.presence_asked_at.insert(id.clone(), now);
        }
        self.presence_resync = self.watched.iter().any(|id| !self.presence_asked_at.contains_key(id));
        for chunk in presence_of.chunks(PRESENCE_BATCH) {
            self.start(Job::Presence, Request::post_json(format!("{base}/communications/getPresencesByUserId"), &json!({ "ids": chunk })));
        }
        if std::mem::take(&mut self.listing.wanted) {
            self.start_listing();
        }
    }

    /// Ask for watched people's availability on demand (when newly watched people appear,
    /// on debounced user-triggered focus/open/profile actions, or a one-shot relay resync).
    /// No periodic timer polls presence.
    pub(super) fn check_presence(&mut self) {
        if self.pending(|j| matches!(j, Job::Presence)) || self.tokens.is_none() || self.build.is_some() {
            return;
        }
        let ids: Vec<String> = if self.presence_resync && !self.watched.is_empty() {
            self.presence_resync = false;
            let mut batch = self.watched.clone();
            for extra in std::mem::take(&mut self.presence_extra) {
                if !batch.contains(&extra) {
                    batch.push(extra);
                }
            }
            self.presence_batch_at = Some(self.clock.now());
            batch
        } else if !self.presence_extra.is_empty() {
            let mut batch = std::mem::take(&mut self.presence_extra);
            batch.sort();
            batch.dedup();
            batch
        } else {
            return;
        };
        let now = self.clock.now();
        for id in &ids {
            self.presence_asked_at.insert(id.clone(), now);
        }
        let base = self.base.clone();
        for chunk in ids.chunks(PRESENCE_BATCH) {
            self.start(Job::Presence, Request::post_json(format!("{base}/communications/getPresencesByUserId"), &json!({ "ids": chunk })));
        }
    }

    /// Gently refresh `/me/calendarView` while the user is Active or Idle so newly scheduled,
    /// accepted, or moved meetings and 2-minute reminders appear without a manual refresh.
    fn check_calendar(&mut self) {
        if self.calendar_denied
            || !self.live.watching
            || self.live.activity == hallway_provider::Activity::Away
            || self.listing.running
            || self.listing.calendar_calls > 0
            || self.tokens.is_none()
            || self.build.is_some()
        {
            return;
        }
        let Some(last) = self.calendar_at else { return };
        if self.clock.now() - last >= Duration::seconds(CALENDAR_EVERY_SECONDS) {
            self.start_calendar(self.listing.round);
        }
    }

    fn on_presence(&mut self, page: wire::Page<wire::Presence>) {
        self.on_presence_items(page.value, false);
    }

    pub(super) fn on_presence_items(&mut self, items: Vec<wire::Presence>, from_webhook: bool) {
        let now = self.clock.now();
        let mut changed = Vec::new();
        for x in items {
            let Some(p) = self.people.get_mut(&PersonId::new(x.id.clone())) else { continue };
            self.presence_asked_at.insert(x.id, now);
            let presence = match x.availability.as_deref() {
                Some(_) => map::presence(x.availability.as_deref()),
                None if from_webhook && p.presence != Presence::Unknown => p.presence,
                None => Presence::Unknown,
            };
            let activity = match (&x.activity, &x.availability) {
                (None, None) if from_webhook => p.activity.clone(),
                _ => map::activity(x.activity.as_deref()),
            };
            // Rich Graph presence webhooks often omit `statusMessage`; keep an unexpired cached
            // status message rather than wiping it whenever availability toggles.
            let (status_text, status_expires_at) = if from_webhook && x.status_message.is_none() {
                if p.status_expires_at.is_some_and(|exp| exp <= now) { (None, None) } else { (p.status_text.clone(), p.status_expires_at) }
            } else {
                map::status_message(x.status_message.as_ref())
            };
            if p.presence != presence || p.activity != activity || p.status_text != status_text || p.status_expires_at != status_expires_at {
                p.presence = presence;
                p.activity = activity;
                p.status_text = status_text;
                p.status_expires_at = status_expires_at;
                changed.push(p.clone());
            }
        }
        if !changed.is_empty() {
            self.out.push(ProviderEvent::People { people: changed });
        }
    }

    /// Start listing every conversation: the teams of `first` before the others, a few at a
    /// time, and the chat lists' later pages.
    fn start_listing(&mut self) {
        let wanted: HashSet<String> =
            self.listing.first.iter().filter_map(|c| c.as_str().split_once('/')).map(|(team, _)| team.to_string()).collect();
        let (mut teams, rest): (Vec<TeamId>, Vec<TeamId>) = self.teams.iter().map(|t| t.id.clone()).partition(|t| wanted.contains(t.as_str()));
        teams.extend(rest);
        self.listing.round += 1;
        self.listing.running = true;
        self.listing.older.clear();
        self.listing.missing = None;
        self.listing.teams = teams.into();
        self.listing.channel_calls = 0;
        let round = self.listing.round;
        let next = std::mem::take(&mut self.listing.next);
        self.listing.chat_calls = next.len();
        for (list, url) in next {
            self.start(Job::MoreChats { list, round, pages: 0, last_next: Some(url.clone()) }, Request::get(url));
        }
        self.calendar_denied = false;
        self.start_calendar(round);
        self.pump_listing();
    }

    /// Ask `/me/calendarView` for Teams meetings from the past month through the next two weeks,
    /// best-effort alongside channel and chat listing.
    fn start_calendar(&mut self, round: u64) {
        self.calendar.clear();
        self.listing.calendar_pages = 0;
        self.listing.calendar_calls = 1;
        let now = self.clock.now();
        self.calendar_at = Some(now);
        let start = (now - Duration::days(CALENDAR_PAST_DAYS)).min(self.listing.since.unwrap_or(now));
        let end = now + Duration::days(CALENDAR_AHEAD_DAYS);
        let fmt = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let path = format!(
            "/me/calendarView?startDateTime={}&endDateTime={}&$select=id,subject,start,end,isOnlineMeeting,isCancelled,onlineMeetingProvider,onlineMeeting,organizer,attendees&$top=50",
            fmt(start),
            fmt(end)
        );
        let req = Request::get(self.url(&path)).header("Prefer", "outlook.timezone=\"UTC\"");
        self.start(Job::CalendarView { round }, req);
    }

    fn on_calendar_view(&mut self, page: wire::Page<wire::CalendarEvent>, round: u64) {
        if round != self.listing.round {
            return;
        }
        let now = self.clock.now();
        self.listing.calendar_pages += 1;
        for ev in page.value {
            if ev.is_cancelled || !ev.is_online_meeting {
                continue;
            }
            let Some(join_url) = ev.online_meeting.and_then(|m| m.join_url).filter(|u| u.starts_with("https://")) else {
                continue;
            };
            let Some(chat_id) = self.chat_id_for_join_url(&join_url).or_else(|| crate::previews::meeting_chat_id(&join_url)) else {
                continue;
            };
            let Some(start) = ev.start.as_ref().and_then(map::parse_utc_date_time) else {
                continue;
            };
            let end = ev.end.as_ref().and_then(map::parse_utc_date_time).unwrap_or(start);
            let subject = ev.subject.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty());
            let mut attendees = Vec::new();
            if let Some(name) =
                ev.organizer.and_then(|r| r.email_address).and_then(|e| e.name).map(|s| hallway_model::clean_inline(&s)).filter(|s| !s.is_empty())
            {
                attendees.push(name);
            }
            for a in ev.attendees {
                if let Some(name) = a.email_address.and_then(|e| e.name).map(|s| hallway_model::clean_inline(&s)).filter(|s| !s.is_empty())
                    && !attendees.iter().any(|n| n.eq_ignore_ascii_case(&name))
                {
                    attendees.push(name);
                }
            }
            let candidate = CalendarMeeting { subject, start, end, join_url, attendees };
            match self.calendar.get(&chat_id) {
                Some(existing) if !prefer_occurrence(&candidate, existing, now) => {}
                _ => {
                    self.calendar.insert(chat_id, candidate);
                }
            }
        }
        match page.next_link {
            Some(next) if self.listing.calendar_pages < CALENDAR_MAX_PAGES => {
                let req = Request::get(next).header("Prefer", "outlook.timezone=\"UTC\"");
                self.start(Job::CalendarView { round }, req);
            }
            _ => self.finish_calendar(round),
        }
    }

    fn finish_calendar(&mut self, round: u64) {
        if round != self.listing.round {
            return;
        }
        let mut ids: Vec<String> = self.calendar.keys().cloned().collect();
        ids.sort();
        let mut conversations = Vec::new();
        let mut people = Vec::new();
        for chat_id in ids {
            if self.chats.contains_key(&chat_id) {
                if let Some((c, who)) = self.chat_conversation(&chat_id) {
                    conversations.push(c);
                    people.extend(who);
                }
            } else if let Some(m) = self.calendar.get(&chat_id).cloned() {
                conversations.push(self.calendar_conversation(&chat_id, &m));
            }
        }
        self.learn(people);
        if !conversations.is_empty() {
            self.out.push(ProviderEvent::Conversations { conversations, last: false, missing: false });
        }
        self.listing.calendar_calls = self.listing.calendar_calls.saturating_sub(1);
        self.pump_listing();
    }

    fn chat_id_for_join_url(&self, join_url: &str) -> Option<String> {
        let needle = join_url.trim_end_matches('/');
        self.chats.values().find_map(|c| {
            let url = c.online_meeting_info.as_ref()?.join_web_url.as_deref()?.trim_end_matches('/');
            (url == needle).then(|| c.id.clone())
        })
    }

    fn calendar_conversation(&mut self, chat_id: &str, m: &CalendarMeeting) -> Conversation {
        let id = ConversationId::new(chat_id.to_string());
        self.targets.insert(id.clone(), Target::Chat(chat_id.to_string()));
        let mut members: Vec<PersonId> = Vec::new();
        if let Some(me) = &self.me {
            members.push(me.clone());
        }
        for name in &m.attendees {
            if let Some(p) = self.people.values().find(|p| p.display_name.eq_ignore_ascii_case(name))
                && !members.contains(&p.id)
            {
                members.push(p.id.clone());
            }
        }
        Conversation {
            id,
            kind: ConversationKind::Group,
            name: m.subject.clone(),
            members,
            last_read: None,
            muted: false,
            last_activity: None,
            last_read_at: None,
            meeting_url: Some(m.join_url.clone()),
            meeting_at: Some(m.start),
            primary: false,
            meeting: true,
            last_message: None,
        }
    }

    /// Keep the listing going a few teams at a time; report the end.
    fn pump_listing(&mut self) {
        if !self.listing.running {
            return;
        }
        while self.listing.channel_calls < LISTING_CALLS
            && let Some(team) = self.listing.teams.pop_front()
        {
            self.listing.channel_calls += 1;
            let url = self.url(&format!("/teams/{}/allChannels?$select=id,displayName,webUrl", seg(team.as_str())));
            let round = self.listing.round;
            self.start(Job::Channels { team, round, all: true, pages: 0, last_next: None }, Request::get(url));
        }
        if self.listing.channel_calls == 0 && self.listing.chat_calls == 0 && self.listing.calendar_calls == 0 && self.listing.teams.is_empty() {
            self.listing.running = false;
            let missing = self.listing.missing.take();
            if let Some((what, error)) = &missing {
                self.out.push(ProviderEvent::Failed { request: (*what).into(), client_ref: None, error: error.clone() });
            }
            self.out.push(ProviderEvent::Conversations { conversations: Vec::new(), last: true, missing: missing.is_some() });
            self.out.push(ProviderEvent::ChatHistory { more: !self.listing.older.is_empty() });
        }
    }

    /// Remember people; report the new ones, improved names, and newly learned emails without
    /// ever downgrading a resolved name to `"Unknown"` or a shortened first-name prefix.
    pub(super) fn learn(&mut self, people: Vec<Person>) {
        // Deduplicate within the incoming batch first so a better name later in the batch beats
        // an earlier `"Unknown"` or shortened entry for the same person.
        let mut batch: BTreeMap<PersonId, Person> = BTreeMap::new();
        for p in people {
            merge_person_map(&mut batch, p);
        }
        let mut changed: Vec<Person> = Vec::new();
        for (id, mut p) in batch {
            if let Some(old) = self.people.get(&id) {
                let take_name = Person::prefer_name(&old.display_name, &p.display_name, &id) && p.display_name != old.display_name;
                let take_email = p.email.is_some() && p.email != old.email;
                if !take_name && !take_email {
                    continue;
                }
                if !take_name {
                    p.display_name.clone_from(&old.display_name);
                }
                p.presence = old.presence;
                if p.activity.is_none() {
                    p.activity.clone_from(&old.activity);
                }
                if p.status_text.is_none() {
                    p.status_text.clone_from(&old.status_text);
                    p.status_expires_at = old.status_expires_at;
                }
                if p.email.is_none() {
                    p.email.clone_from(&old.email);
                }
                if p.photo.is_none() {
                    p.photo.clone_from(&old.photo);
                }
            }
            if Person::is_placeholder_name(&p.display_name, &id) {
                self.queue_user_lookup(&id);
            }
            self.people.insert(id, p.clone());
            changed.push(p);
        }
        if !changed.is_empty() {
            self.out.push(ProviderEvent::People { people: changed });
        }
    }

    /// Remember lower-priority fallback people (e.g. `@mentions`, where Teams often puts only a
    /// shortened first name): only inserts if we have no resolved name for that person yet.
    pub(super) fn learn_fallback(&mut self, people: Vec<Person>) {
        let mut usable = Vec::new();
        for p in people {
            if Person::is_placeholder_name(&p.display_name, &p.id) {
                continue;
            }
            let already_named = self.people.get(&p.id).is_some_and(|old| !Person::is_placeholder_name(&old.display_name, &p.id));
            if !already_named {
                usable.push(p);
            }
        }
        if !usable.is_empty() {
            self.learn(usable);
        }
    }

    fn on_messages(&mut self, conversation: &ConversationId, older: bool, page: wire::Page<wire::ChatMessage>) {
        if !older {
            self.note_loaded(conversation, &page.value);
        }
        let mut messages = Vec::new();
        let mut people = Vec::new();
        let mut mention_people = Vec::new();
        for m in &page.value {
            self.remember_attachments(conversation, m);
            if let Some((msg, who, mentions)) = map::message_with_hints(conversation, m, None) {
                messages.push(msg);
                people.extend(who);
                mention_people.extend(mentions);
            }
            for r in &m.replies {
                self.remember_attachments(conversation, r);
                if let Some((msg, who, mentions)) = map::message_with_hints(conversation, r, Some(&m.id)) {
                    messages.push(msg);
                    people.extend(who);
                    mention_people.extend(mentions);
                }
            }
        }
        messages.sort_by(|a, b| a.sent.cmp(&b.sent).then_with(|| a.id.cmp(&b.id)));
        let oldest_root = messages.iter().find(|m| m.reply_to.is_none()).map(|m| m.id.clone());
        let complete = page.next_link.is_none();
        match (page.next_link, oldest_root) {
            (Some(link), Some(root)) => {
                self.older.insert(conversation.clone(), (root, link));
            }
            // A page of only system events moves no anchor, but the history goes on.
            (Some(link), None) => {
                if let Some(entry) = self.older.get_mut(conversation) {
                    entry.1 = link;
                }
            }
            (None, _) => {
                self.older.remove(conversation);
            }
        }
        self.learn(people);
        self.learn_fallback(mention_people);
        for m in &messages {
            self.cache.insert((conversation.clone(), m.id.clone()), m.clone());
        }
        self.out.push(ProviderEvent::Messages { conversation: conversation.clone(), messages, complete });
    }

    fn on_sent(&mut self, conversation: &ConversationId, client_ref: String, m: &wire::ChatMessage) {
        self.remember_attachments(conversation, m);
        match map::message_with_hints(conversation, m, None) {
            Some((message, people, mention_people)) => {
                self.learn(people);
                self.learn_fallback(mention_people);
                self.cache.insert((conversation.clone(), message.id.clone()), message.clone());
                self.out.push(ProviderEvent::MessagePosted { message, client_ref: Some(client_ref) });
            }
            None => self.out.push(ProviderEvent::Failed {
                request: "send".into(),
                client_ref: Some(client_ref),
                error: "Microsoft Graph took the message but its answer could not be read; refresh to see it".into(),
            }),
        }
    }

    fn on_reacted(&mut self, conversation: &ConversationId, message: &MessageId, emoji: &str, on: bool) {
        let Some(me) = self.me.clone() else { return };
        let Some(m) = self.cache.get_mut(&(conversation.clone(), message.clone())) else { return };
        match (m.reactions.iter_mut().find(|r| r.emoji == emoji), on) {
            (Some(r), true) if !r.by.contains(&me) => r.by.push(me),
            (Some(r), false) => r.by.retain(|p| p != &me),
            (None, true) => m.reactions.push(hallway_model::Reaction::new(emoji, vec![me])),
            _ => {}
        }
        m.reactions.retain(|r| !r.by.is_empty());
        let changed = m.clone();
        self.out.push(ProviderEvent::MessageChanged { message: changed });
    }

    fn target(&mut self, conversation: &ConversationId, request: &str, client_ref: Option<&String>) -> Option<Target> {
        // A channel's id names its team, and a chat's is the chat's own: either opens before the
        // lists have come (the conversation open last time, from the saved copy).
        let t = self.targets.get(conversation).cloned().or_else(|| match conversation.as_str().split_once('/') {
            Some((team, channel)) => Some(Target::Channel { team: team.into(), channel: channel.into() }),
            None if !conversation.as_str().is_empty() => Some(Target::Chat(conversation.to_string())),
            None => None,
        });
        if t.is_none() {
            self.out.push(ProviderEvent::Failed {
                request: request.into(),
                client_ref: client_ref.cloned(),
                error: format!("no conversation {conversation}; refresh the list"),
            });
        }
        t
    }

    pub(super) fn load(&mut self, conversation: &ConversationId, before: Option<&MessageId>, limit: u32) {
        let Some(target) = self.target(conversation, "loadMessages", None) else { return };
        if before.is_none()
            && let Target::Chat(id) = &target
            && !self.chats.contains_key(id)
        {
            self.fetch_chat(id);
        }
        let top = limit.clamp(1, MAX_PAGE);
        let request = match before {
            None => Request::get(match &target {
                Target::Chat(id) => self.url(&format!("/chats/{}/messages?$top={top}&$orderby=createdDateTime%20desc", seg(id))),
                Target::Channel { team, channel } => {
                    self.url(&format!("/teams/{}/channels/{}/messages?$top={top}&$expand=replies", seg(team), seg(channel)))
                }
            }),
            Some(b) => match self.older.get(conversation) {
                Some((oldest, link)) if oldest == b => Request::get(link.clone()),
                None => {
                    self.out.push(ProviderEvent::Messages { conversation: conversation.clone(), messages: Vec::new(), complete: true });
                    return;
                }
                Some(_) => {
                    self.out.push(ProviderEvent::MessagesFailed {
                        conversation: conversation.clone(),
                        error: format!("older messages load from the oldest one shown; {b} is not it"),
                    });
                    return;
                }
            },
        };
        self.start(Job::Messages { conversation: conversation.clone(), before: before.cloned() }, request);
    }

    fn send(
        &mut self,
        conversation: &ConversationId,
        text: &str,
        extras: (&[hallway_model::OutgoingMention], &[hallway_model::OutgoingChannelMention], &[hallway_model::OutgoingImage]),
        reply_to: Option<&MessageId>,
        quotes: Option<&MessageId>,
        client_ref: &str,
    ) {
        let client = client_ref.to_string();
        let Some(target) = self.target(conversation, "send", Some(&client)) else { return };
        let mut typed = text.to_string();
        // Graph documents no way to point at a quoted chat message: quote its words instead.
        let quoted = match (&target, reply_to, quotes) {
            (Target::Chat(_), Some(q), _) | (_, _, Some(q)) => self.cache.get(&(conversation.clone(), q.clone())).cloned(),
            _ => None,
        };
        if let Some(q) = quoted {
            let who = self.people.get(&q.author).map_or_else(|| q.author.to_string(), |p| p.display_name.clone());
            let mut lines = vec![format!("> *{who}*")];
            lines.extend(q.body.lines().map(|l| format!("> {l}")));
            typed = format!("{}\n{typed}", lines.join("\n"));
        }
        let url = match (&target, reply_to) {
            (Target::Chat(id), _) => self.url(&format!("/chats/{}/messages", seg(id))),
            (Target::Channel { team, channel }, Some(root)) => {
                self.url(&format!("/teams/{}/channels/{}/messages/{}/replies", seg(team), seg(channel), seg(root.as_str())))
            }
            (Target::Channel { team, channel }, None) => self.url(&format!("/teams/{}/channels/{}/messages", seg(team), seg(channel))),
        };
        let body = self.message_body(&typed, extras.0, extras.1, extras.2);
        self.start(Job::Send { conversation: conversation.clone(), client_ref: client }, Request::post_json(url, &body));
    }

    fn react(&mut self, conversation: &ConversationId, message: &MessageId, emoji: &str, on: bool) {
        let Some(target) = self.target(conversation, "react", None) else { return };
        let action = if on { "setReaction" } else { "unsetReaction" };
        let root = self.cache.get(&(conversation.clone(), message.clone())).and_then(|m| m.reply_to.clone());
        let path = match (&target, root) {
            (Target::Chat(id), _) => format!("/chats/{}/messages/{}/{action}", seg(id), seg(message.as_str())),
            (Target::Channel { team, channel }, Some(root)) => {
                format!("/teams/{}/channels/{}/messages/{}/replies/{}/{action}", seg(team), seg(channel), seg(root.as_str()), seg(message.as_str()))
            }
            (Target::Channel { team, channel }, None) => {
                format!("/teams/{}/channels/{}/messages/{}/{action}", seg(team), seg(channel), seg(message.as_str()))
            }
        };
        let request = Request::post_json(self.url(&path), &json!({ "reactionType": emoji }));
        self.start(Job::React { conversation: conversation.clone(), message: message.clone(), emoji: emoji.into(), on }, request);
    }

    fn mark_read(&mut self, conversation: &ConversationId, message: &MessageId, seq: u64) {
        let Some(target) = self.target(conversation, "markRead", None) else { return };
        // Graph documents read state for chats only: a channel's stays on this device.
        let Target::Chat(id) = target else { return };
        let (Some(me), Some(tenant)) = (self.me.clone(), self.tenant.clone()) else {
            self.out.push(ProviderEvent::Failed {
                request: "markRead".into(),
                client_ref: None,
                error: "Microsoft Graph did not say which organisation you are in, so read state stays on this device".into(),
            });
            return;
        };
        let body = json!({ "user": { "id": me.as_str(), "tenantId": tenant } });
        let request = Request::post_json(self.url(&format!("/chats/{}/markChatReadForUser", seg(&id))), &body);
        self.start(Job::MarkRead { conversation: conversation.clone(), message: message.clone(), seq }, request);
    }

    /// `markUnread`: the chat is unread from the message sent at `from` on (Graph:
    /// `markChatUnreadForUser`, read up to just before it). Channels keep no read state there.
    fn mark_unread(&mut self, conversation: &ConversationId, from: chrono::DateTime<chrono::Utc>) {
        let Some(target) = self.target(conversation, "markUnread", None) else { return };
        let Target::Chat(id) = target else { return };
        let (Some(me), Some(tenant)) = (self.me.clone(), self.tenant.clone()) else {
            self.out.push(ProviderEvent::Failed {
                request: "markUnread".into(),
                client_ref: None,
                error: "Microsoft Graph did not say which organisation you are in, so it stays unread on this device only".into(),
            });
            return;
        };
        let read_until = from.checked_sub_signed(Duration::milliseconds(1)).unwrap_or(from).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let body = json!({ "user": { "id": me.as_str(), "tenantId": tenant }, "lastMessageReadDateTime": read_until });
        let request = Request::post_json(self.url(&format!("/chats/{}/markChatUnreadForUser", seg(&id))), &body);
        self.start(Job::MarkUnread { conversation: conversation.clone() }, request);
    }
}

/// Graph's availability and activity for showing as `p`; `None` for automatic.
fn presence_words(p: Presence) -> Option<(&'static str, &'static str)> {
    match p {
        Presence::Available => Some(("Available", "Available")),
        Presence::Busy => Some(("Busy", "Busy")),
        Presence::DoNotDisturb => Some(("DoNotDisturb", "DoNotDisturb")),
        Presence::BeRightBack => Some(("BeRightBack", "BeRightBack")),
        Presence::Away => Some(("Away", "Away")),
        Presence::Offline => Some(("Offline", "OffWork")),
        Presence::Unknown => None,
    }
}

impl GraphProvider {
    /// Change the signed-in person as the provider knows them, and report it.
    fn update_me(&mut self, change: impl FnOnce(&mut Person)) {
        let Some(me) = self.me.clone() else { return };
        if let Some(p) = self.people.get_mut(&me) {
            change(p);
            let p = p.clone();
            self.out.push(ProviderEvent::People { people: vec![p] });
        }
    }

    /// Share a file: a chat's go to the sender's OneDrive (`Microsoft Teams Chat Files`) and are
    /// shared with the chat's members; a channel's go to the channel's files folder. Then the
    /// message goes out with the file attached.
    fn send_file(&mut self, share: Share) {
        let Some(target) = self.target(&share.conversation, "sendFile", Some(&share.client_ref)) else { return };
        match target {
            Target::Chat(_) => {
                let url = self.url(&format!(
                    "/me/drive/root:/Microsoft%20Teams%20Chat%20Files/{}:/content?@microsoft.graph.conflictBehavior=rename",
                    seg(&share.name)
                ));
                self.upload(share, url);
            }
            Target::Channel { team, channel } => {
                let url = self.url(&format!("/teams/{}/channels/{}/filesFolder", seg(&team), seg(&channel)));
                self.start(Job::FilesFolder { share }, Request::get(url));
            }
        }
    }

    fn upload(&mut self, share: Share, url: String) {
        let request = Request::put_bytes(url, share.bytes.to_vec(), "application/octet-stream");
        self.start(Job::Upload { share }, request);
    }

    pub(super) fn remember_attachments(&mut self, conversation: &ConversationId, m: &wire::ChatMessage) {
        let key = (conversation.clone(), MessageId::new(m.id.clone()));
        if m.attachments.is_empty() {
            self.raw_attachments.remove(&key);
        } else {
            self.raw_attachments.insert(key, m.attachments.clone());
        }
    }

    fn on_uploaded(&mut self, share: Share, item: wire::DriveItem) {
        // An eTag reads "{GUID},1" (quoted); the message attachment uses the GUID.
        let guid = item.e_tag.as_deref().and_then(|e| e.split('{').nth(1)).and_then(|r| r.split('}').next()).unwrap_or_default().to_string();
        let uploaded = Uploaded {
            id: item.id.clone(),
            name: item.name.clone().unwrap_or_else(|| share.name.clone()),
            web_url: item.web_url.clone().unwrap_or_default(),
            guid,
        };
        let target = self
            .targets
            .get(&share.conversation)
            .cloned()
            .or_else(|| (!share.conversation.as_str().contains('/')).then(|| Target::Chat(share.conversation.to_string())));
        if let Some(Target::Chat(chat_id)) = target
            && !self.members.contains_key(&share.conversation)
        {
            let url = self.url(&format!("/chats/{}/members", seg(&chat_id)));
            self.start(Job::ChatMembersForShare { share, item: uploaded }, Request::get(url));
            return;
        }
        self.invite_and_post_file(share, uploaded);
    }

    fn invite_and_post_file(&mut self, share: Share, uploaded: Uploaded) {
        let others: Vec<String> = self
            .members
            .get(&share.conversation)
            .map(|m| m.iter().filter(|u| self.me.as_ref().is_none_or(|me| me.as_str() != u.as_str())).cloned().collect())
            .unwrap_or_default();
        if others.is_empty() {
            self.post_file(share, &uploaded);
            return;
        }
        let recipients: Vec<serde_json::Value> = others.iter().map(|u| json!({"objectId": u})).collect();
        let body = json!({"recipients": recipients, "roles": ["read"], "requireSignIn": true, "sendInvitation": false});
        let request = Request::post_json(self.url(&format!("/me/drive/items/{}/invite", seg(&uploaded.id))), &body);
        self.start(Job::Invite { share, item: uploaded }, request);
    }

    /// The message that carries the file: its text, and the file as a reference attachment.
    fn post_file(&mut self, share: Share, item: &Uploaded) {
        let Some(target) = self.target(&share.conversation, "sendFile", Some(&share.client_ref)) else { return };
        if item.guid.is_empty() || !item.web_url.starts_with("https://") {
            self.out.push(ProviderEvent::Failed {
                request: "sendFile".into(),
                client_ref: Some(share.client_ref),
                error: "the file was uploaded but Microsoft's answer could not be read; it is in your files".into(),
            });
            return;
        }
        let (mut body, html, _) = self.build_message_body(&share.text, &[], &[]);
        body["body"]["content"] = json!(format!("{html}<attachment id=\"{}\"></attachment>", item.guid));
        body["attachments"] = json!([{"id": item.guid, "contentType": "reference", "contentUrl": item.web_url, "name": item.name}]);
        let url = match (&target, share.reply_to.as_ref()) {
            (Target::Chat(id), _) => self.url(&format!("/chats/{}/messages", seg(id))),
            (Target::Channel { team, channel }, Some(root)) => {
                self.url(&format!("/teams/{}/channels/{}/messages/{}/replies", seg(team), seg(channel), seg(root.as_str())))
            }
            (Target::Channel { team, channel }, None) => self.url(&format!("/teams/{}/channels/{}/messages", seg(team), seg(channel))),
        };
        self.start(Job::Send { conversation: share.conversation, client_ref: share.client_ref }, Request::post_json(url, &body));
    }

    /// Fetch a picture a message named. Only hosted content on Graph: the id is checked again
    /// here, so no other address can be asked for whatever names it.
    fn load_image(&mut self, id: &ImageId) {
        if !body::graph_picture(id) {
            self.out.push(ProviderEvent::ImageFailed { id: id.clone(), error: "not a picture Microsoft Graph keeps".into() });
            return;
        }
        // Photos are many and small, and one call each would queue behind everything else.
        if body::is_profile_photo(id) {
            self.photos.push(id.clone());
            if self.photos.len() >= PHOTO_BATCH {
                self.send_photos();
            }
            return;
        }
        let request = Request::get(format!("{}/{id}", self.base));
        self.start(Job::Image { id: id.clone() }, request);
    }

    /// Resolve preview metadata for a OneDrive/SharePoint link or a Teams message deep link.
    /// Anything outside Graph fails quietly without hitting the network.
    fn load_preview(&mut self, url: &str) {
        if let Some(path) = crate::previews::share_item_path(url) {
            self.start(Job::LinkPreview { url: url.to_string() }, Request::get(self.url(&path)));
            return;
        }
        if let Some(target) = crate::previews::parse_teams_message_link(url) {
            let path = match target {
                crate::previews::TeamsMessageLink::Chat { chat, message } => {
                    format!("/chats/{}/messages/{}", seg(&chat), seg(&message))
                }
                crate::previews::TeamsMessageLink::Channel { team, channel, message, parent: None } => {
                    format!("/teams/{}/channels/{}/messages/{}", seg(&team), seg(&channel), seg(&message))
                }
                crate::previews::TeamsMessageLink::Channel { team, channel, message, parent: Some(parent) } => {
                    format!("/teams/{}/channels/{}/messages/{}/replies/{}", seg(&team), seg(&channel), seg(&parent), seg(&message))
                }
            };
            self.start(Job::MessagePreview { url: url.to_string() }, Request::get(self.url(&path)));
            return;
        }
        self.out.push(ProviderEvent::LinkPreviewFailed { url: url.to_string() });
    }

    /// Search the organisation's directory for people whose name matches `query`.
    fn find_people(&mut self, query: &str) {
        // Quotes and backslashes would end the search phrase.
        let q: String = query.chars().filter(|c| !matches!(c, '"' | '\\')).collect::<String>().trim().to_string();
        if q.chars().count() < 2 {
            self.out.push(ProviderEvent::People { people: Vec::new() });
            return;
        }
        let search = hallway_http::percent(&format!("\"displayName:{q}\""));
        let url = self.url(&format!("/users?$search={search}&$select=id,displayName,mail,userPrincipalName&$top={FIND_PEOPLE}"));
        // Graph searches the directory only when told to count eventually.
        self.start(Job::FindPeople, Request::get(url).header("ConsistencyLevel", "eventual"));
    }

    fn on_found(&mut self, page: wire::Page<wire::User>) {
        let people: Vec<Person> = page
            .value
            .into_iter()
            .filter_map(|u| {
                let name = u.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty())?;
                let id = PersonId::new(u.id.clone());
                let prev = self.people.get(&id);
                let email = u
                    .user_principal_name
                    .as_deref()
                    .or(u.mail.as_deref())
                    .map(hallway_model::clean_inline)
                    .filter(|e| !e.is_empty())
                    .or_else(|| prev.and_then(|p| p.email.clone()));
                Some(Person {
                    id,
                    display_name: name,
                    presence: prev.map(|p| p.presence).unwrap_or_default(),
                    activity: prev.and_then(|p| p.activity.clone()),
                    status_text: prev.and_then(|p| p.status_text.clone()),
                    status_expires_at: prev.and_then(|p| p.status_expires_at),
                    photo: body::profile_photo(&u.id),
                    email,
                })
            })
            .collect();
        for p in &people {
            merge_person_map(&mut self.people, p.clone());
        }
        self.out.push(ProviderEvent::People { people });
    }

    fn load_profile(&mut self, person: &PersonId) {
        if person.as_str().contains(':') {
            let display_name = self.people.get(person).map_or_else(|| person.to_string(), |p| p.display_name.clone());
            self.out.push(ProviderEvent::Profile {
                profile: hallway_model::PersonProfile {
                    id: person.clone(),
                    display_name,
                    job_title: None,
                    department: None,
                    office_location: None,
                    mail: None,
                    user_principal_name: None,
                },
            });
            return;
        }
        let url =
            self.url(&format!("/users/{}?$select=id,displayName,jobTitle,department,officeLocation,mail,userPrincipalName", seg(person.as_str())));
        self.start(Job::Profile { person: person.clone() }, Request::get(url));
        let now = self.clock.now();
        let gap = Duration::seconds(PRESENCE_PROFILE_STALE_SECONDS * self.live.slow_multiplier(now));
        let id = person.as_str();
        if self.presence_asked_at.get(id).is_none_or(|t| now - *t >= gap) {
            if !self.presence_extra.iter().any(|existing| existing == id) {
                self.presence_extra.push(id.to_string());
            }
            self.check_presence();
        }
    }

    fn on_profile(&mut self, person: PersonId, u: wire::UserProfile) {
        let non_empty = |s: Option<String>| s.as_deref().map(hallway_model::clean_inline).filter(|v| !v.is_empty());
        let display_name =
            non_empty(u.display_name).or_else(|| self.people.get(&person).map(|p| p.display_name.clone())).unwrap_or_else(|| person.to_string());
        let profile = hallway_model::PersonProfile {
            id: person.clone(),
            display_name,
            job_title: non_empty(u.job_title),
            department: non_empty(u.department),
            office_location: non_empty(u.office_location),
            mail: non_empty(u.mail),
            user_principal_name: non_empty(u.user_principal_name),
        };
        if let Some(p) = self.people.get_mut(&person) {
            let mut updated = false;
            if Person::prefer_name(&p.display_name, &profile.display_name, &person) && p.display_name != profile.display_name {
                p.display_name.clone_from(&profile.display_name);
                updated = true;
            }
            if let Some(email) = profile.user_principal_name.as_ref().or(profile.mail.as_ref())
                && p.email.as_deref() != Some(email.as_str())
            {
                p.email = Some(email.clone());
                updated = true;
            }
            if updated {
                let changed = p.clone();
                self.out.push(ProviderEvent::People { people: vec![changed] });
            }
        }
        self.out.push(ProviderEvent::Profile { profile });
    }

    fn load_pinned(&mut self, conversation: &ConversationId) {
        let Some(Target::Chat(id)) = self.targets.get(conversation).cloned() else {
            self.out.push(ProviderEvent::Pinned { conversation: conversation.clone(), messages: Vec::new() });
            return;
        };
        let url = self.url(&format!("/chats/{}/pinnedMessages?$expand=message", seg(&id)));
        self.start(Job::Pinned { conversation: conversation.clone() }, Request::get(url));
    }

    fn on_pinned(&mut self, conversation: &ConversationId, page: wire::Page<wire::PinnedChatMessage>) {
        let mut messages = Vec::new();
        let mut people = Vec::new();
        let mut mention_people = Vec::new();
        for item in page.value {
            let Some(raw) = item.message else { continue };
            if let Some((m, ps, mentions)) = map::message_with_hints(conversation, &raw, None) {
                if !m.deleted {
                    messages.push(m);
                }
                people.extend(ps);
                mention_people.extend(mentions);
            }
        }
        self.learn(people);
        self.learn_fallback(mention_people);
        self.out.push(ProviderEvent::Pinned { conversation: conversation.clone(), messages });
    }

    fn load_channel_details(&mut self, conversation: &ConversationId) {
        let Some(Target::Channel { team, channel }) = self.target(conversation, "loadChannelDetails", None) else {
            self.out.push(ProviderEvent::ChannelDetails { details: hallway_model::ChannelDetails::empty(conversation.clone()) });
            return;
        };
        let mut details = hallway_model::ChannelDetails::empty(conversation.clone());
        if let Some(meta) = self.channel_meta.get(conversation) {
            details.web_url.clone_from(&meta.web_url);
        }
        self.channel_details.insert(conversation.clone(), ChannelDetailsFetch { details, pending: 3 });
        let info_url =
            self.url(&format!("/teams/{}/channels/{}?$select=id,displayName,description,membershipType,webUrl", seg(&team), seg(&channel)));
        let members_url = self.url(&format!("/teams/{}/channels/{}/members?$top=50", seg(&team), seg(&channel)));
        let files_url = self.url(&format!("/teams/{}/channels/{}/filesFolder", seg(&team), seg(&channel)));
        self.start(Job::ChannelInfo { conversation: conversation.clone() }, Request::get(info_url));
        self.start(Job::ChannelMembers { conversation: conversation.clone() }, Request::get(members_url));
        self.start(Job::ChannelFilesFolder { conversation: conversation.clone() }, Request::get(files_url));
    }

    fn on_channel_info(&mut self, conversation: &ConversationId, ch: wire::Channel) {
        self.finish_channel_detail(conversation, |d| {
            d.description = ch.description.and_then(|s| {
                let clean = hallway_model::strip_controls_multiline(&s);
                let t = clean.trim();
                (!t.is_empty()).then(|| t.to_string())
            });
            d.membership_type = ch.membership_type.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty());
            if let Some(u) = ch.web_url.filter(|u| u.starts_with("https://")) {
                d.web_url = Some(u);
            }
        });
    }

    fn on_channel_members(&mut self, conversation: &ConversationId, page: wire::Page<wire::Member>) {
        let mut people = Vec::new();
        for m in page.value {
            let Some(id) = m.user_id.filter(|s| !s.is_empty()) else { continue };
            let pid = PersonId::new(id.clone());
            let prev = self.people.get(&pid);
            let name = m
                .display_name
                .as_deref()
                .map(hallway_model::clean_inline)
                .filter(|s| !s.is_empty())
                .or_else(|| prev.map(|p| p.display_name.clone()).filter(|n| !Person::is_placeholder_name(n, &pid)))
                .unwrap_or_else(|| "Unknown".into());
            let email = m.email.as_deref().map(hallway_model::clean_inline).filter(|e| !e.is_empty()).or_else(|| prev.and_then(|p| p.email.clone()));
            people.push(Person {
                id: pid,
                display_name: name,
                presence: prev.map_or(Presence::Unknown, |p| p.presence),
                activity: prev.and_then(|p| p.activity.clone()),
                status_text: prev.and_then(|p| p.status_text.clone()),
                status_expires_at: prev.and_then(|p| p.status_expires_at),
                photo: body::profile_photo(&id),
                email,
            });
        }
        people.sort_by_key(|a| a.display_name.to_lowercase());
        self.learn(people.clone());
        self.finish_channel_detail(conversation, |d| {
            d.members = people;
        });
    }

    fn on_channel_files_folder(&mut self, conversation: &ConversationId, folder: wire::DriveItem) {
        let drive = folder.parent_reference.and_then(|p| p.drive_id).unwrap_or_default();
        if !drive.is_empty() && !folder.id.is_empty() {
            if let Some(fetch) = self.channel_details.get_mut(conversation) {
                fetch.pending += 1;
            }
            let url = self.url(&format!(
                "/drives/{}/items/{}/children?$select=id,name,webUrl,size,folder,lastModifiedBy&$top=50",
                seg(&drive),
                seg(&folder.id)
            ));
            self.start(Job::ChannelFiles { conversation: conversation.clone() }, Request::get(url));
        }
        self.finish_channel_detail(conversation, |_| {});
    }

    fn on_channel_files(&mut self, conversation: &ConversationId, page: wire::Page<wire::DriveItem>) {
        let mut files: Vec<hallway_model::ChannelFile> = page
            .value
            .into_iter()
            .filter_map(|item| {
                let name = item.name.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty())?;
                let url = item.web_url.and_then(|u| crate::cards::https(&u))?;
                let modified_by = item
                    .last_modified_by
                    .and_then(|m| m.user)
                    .and_then(|u| u.display_name)
                    .map(|s| hallway_model::clean_inline(&s))
                    .filter(|s| !s.is_empty());
                Some(hallway_model::ChannelFile {
                    name,
                    url,
                    size: item.size.filter(|&s| s > 0 && item.folder.is_none()),
                    folder: item.folder.is_some(),
                    modified_by,
                })
            })
            .collect();
        files.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.finish_channel_detail(conversation, |d| {
            d.files = files;
        });
    }

    fn finish_channel_detail(&mut self, conversation: &ConversationId, update: impl FnOnce(&mut hallway_model::ChannelDetails)) {
        let done = if let Some(fetch) = self.channel_details.get_mut(conversation) {
            update(&mut fetch.details);
            fetch.pending = fetch.pending.saturating_sub(1);
            fetch.pending == 0
        } else {
            false
        };
        if done && let Some(fetch) = self.channel_details.remove(conversation) {
            self.out.push(ProviderEvent::ChannelDetails { details: fetch.details });
        }
    }

    /// Make the chat with `people` (Graph answers with the one-to-one chat if there is one).
    fn start_chat(&mut self, people: &[PersonId], client_ref: &str) {
        let Some(me) = self.me.clone() else {
            self.out.push(ProviderEvent::Failed {
                request: "startChat".into(),
                client_ref: Some(client_ref.into()),
                error: "not signed in yet".into(),
            });
            return;
        };
        let mut members = vec![me.clone()];
        members.extend(people.iter().filter(|p| **p != me).cloned());
        let member = |p: &PersonId| {
            json!({"@odata.type": "#microsoft.graph.aadUserConversationMember", "roles": ["owner"],
                "user@odata.bind": format!("{GRAPH}/users('{}')", seg(p.as_str()))})
        };
        let kind = if members.len() == 2 { "oneOnOne" } else { "group" };
        let body = json!({"chatType": kind, "members": members.iter().map(member).collect::<Vec<_>>()});
        let request = Request::post_json(self.url("/chats"), &body);
        self.start(Job::StartChat { people: members, client_ref: client_ref.into() }, request);
    }

    fn on_chat_started(&mut self, chat: wire::Chat, members: Vec<PersonId>, client_ref: String) {
        let id = ConversationId::new(chat.id.clone());
        self.targets.insert(id.clone(), Target::Chat(chat.id.clone()));
        let kind = if chat.chat_type.as_deref() == Some("oneOnOne") { ConversationKind::Direct } else { ConversationKind::Group };
        let conversation = Conversation {
            id: id.clone(),
            kind,
            name: chat.topic.as_deref().map(hallway_model::clean_inline).filter(|t| !t.is_empty()),
            members,
            last_read: None,
            muted: false,
            last_activity: None,
            last_read_at: None,
            meeting_url: None,
            meeting_at: None,
            primary: false,
            meeting: false,
            last_message: None,
        };
        self.out.push(ProviderEvent::Conversations { conversations: vec![conversation], last: false, missing: false });
        self.out.push(ProviderEvent::ChatStarted { client_ref, conversation: id });
    }

    /// Ask for the photos waiting, up to [`PHOTO_BATCH`] to a call.
    fn send_photos(&mut self) {
        let waiting = std::mem::take(&mut self.photos);
        for ids in waiting.chunks(PHOTO_BATCH) {
            let requests: Vec<serde_json::Value> =
                ids.iter().enumerate().map(|(i, id)| json!({"id": i.to_string(), "method": "GET", "url": format!("/{id}")})).collect();
            let request = Request::post_json(self.url("/$batch"), &json!({ "requests": requests }));
            self.start(Job::Photos { ids: ids.to_vec() }, request);
        }
    }

    /// The answers to a batch of photos: each one's picture, or why there is none. One Graph
    /// turned away for now is asked for again on its own, shortly.
    fn on_photos(&mut self, ids: &[ImageId], answer: wire::BatchAnswer) {
        use base64::Engine;
        let mut answered = HashSet::new();
        for r in answer.responses {
            let Some(id) = r.id.parse::<usize>().ok().and_then(|i| ids.get(i)) else { continue };
            answered.insert(id.clone());
            let media_type = r.headers.get("Content-Type").or_else(|| r.headers.get("content-type")).cloned();
            match r.status {
                200..300 => match r.body.as_ref().and_then(serde_json::Value::as_str).map(|b| base64::engine::general_purpose::STANDARD.decode(b)) {
                    Some(Ok(bytes)) => self.out.push(ProviderEvent::Image { id: id.clone(), media_type, bytes }),
                    _ => self.out.push(ProviderEvent::ImageFailed { id: id.clone(), error: "unexpected answer from Microsoft Graph".into() }),
                },
                429 | 503 | 504 => {
                    self.slow_down();
                    let retry_hdr = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("retry-after")).map(|(_, v)| v.as_str());
                    let delay = self.retry_delay(retry_hdr, 2);
                    let call = Call {
                        job: Job::Image { id: id.clone() },
                        request: Request::get(format!("{}/{id}", self.base)),
                        attempts: 1,
                        reauthed: false,
                        redirects: 0,
                    };
                    self.delayed.push((self.clock.now().checked_add_signed(delay).unwrap_or(DateTime::<Utc>::MAX_UTC), call));
                }
                404 => self.out.push(ProviderEvent::ImageFailed { id: id.clone(), error: "no photo".into() }),
                s => self.out.push(ProviderEvent::ImageFailed { id: id.clone(), error: format!("Microsoft Graph: HTTP {s}") }),
            }
        }
        for id in ids.iter().filter(|id| !answered.contains(*id)) {
            self.out.push(ProviderEvent::ImageFailed { id: id.clone(), error: "Microsoft Graph didn't answer for it".into() });
        }
    }

    /// Resolve missing member `displayName`s in batches of up to [`PHOTO_BATCH`] via `/$batch`
    /// `GET /users/{id}?$select=id,displayName,mail,userPrincipalName`.
    fn send_user_lookups(&mut self) {
        let waiting = std::mem::take(&mut self.pending_users);
        for ids in waiting.chunks(PHOTO_BATCH) {
            let requests: Vec<serde_json::Value> = ids
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    json!({
                        "id": i.to_string(),
                        "method": "GET",
                        "url": format!("/users/{}?$select=id,displayName,mail,userPrincipalName", seg(id.as_str()))
                    })
                })
                .collect();
            let request = Request::post_json(self.url("/$batch"), &json!({ "requests": requests }));
            self.start(Job::ResolveUsers { ids: ids.to_vec() }, request);
        }
    }

    fn on_resolved_users(&mut self, ids: &[PersonId], answer: wire::BatchAnswer) {
        let mut resolved = Vec::new();
        for r in answer.responses {
            if !(200..300).contains(&r.status) {
                continue;
            }
            let Some(expected_id) = r.id.parse::<usize>().ok().and_then(|i| ids.get(i)) else { continue };
            let Some(body) = r.body else { continue };
            let Ok(u) = serde_json::from_value::<wire::User>(body) else { continue };
            let Some(name) = u.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()) else { continue };
            let pid = if u.id.is_empty() { expected_id.clone() } else { PersonId::new(u.id) };
            let prev = self.people.get(&pid);
            let email = u
                .user_principal_name
                .as_deref()
                .or(u.mail.as_deref())
                .map(hallway_model::clean_inline)
                .filter(|e| !e.is_empty())
                .or_else(|| prev.and_then(|p| p.email.clone()));
            resolved.push(Person {
                id: pid.clone(),
                display_name: name,
                presence: prev.map(|p| p.presence).unwrap_or_default(),
                activity: prev.and_then(|p| p.activity.clone()),
                status_text: prev.and_then(|p| p.status_text.clone()),
                status_expires_at: prev.and_then(|p| p.status_expires_at),
                photo: body::profile_photo(pid.as_str()),
                email,
            });
        }
        if !resolved.is_empty() {
            self.learn(resolved);
        }
    }
}

impl Provider for GraphProvider {
    fn working(&self) -> bool {
        self.busy() > 0
    }

    fn shutdown(&mut self) {
        self.shutdown_subscriptions();
    }

    fn live_status(&self) -> Option<String> {
        self.relay.status_line()
    }

    fn info(&self) -> ProviderInfo {
        let mut caps = capabilities();
        if self.relay.configured() || self.relay.is_live() {
            caps.0.insert(Capability::Realtime);
        }
        ProviderInfo { id: "graph".into(), name: "Microsoft Graph".into(), protocol_version: PROTOCOL_VERSION, capabilities: caps }
    }

    fn handle(&mut self, request: &ProviderRequest) -> Vec<ProviderEvent> {
        match request {
            ProviderRequest::Snapshot => {
                // Pressing F5 (`app.sync`) gives a refused or backed-off presence subscription
                // a fresh attempt alongside the full snapshot refresh.
                self.relay.reset_presence_retry();
                if self.build.is_none() {
                    let lists: &[ChatList] = if self.two_lists { &[ChatList::Members, ChatList::Previews] } else { &[ChatList::Both] };
                    self.build = Some(Build { parts: 4 + lists.len(), ..Build::default() });
                    self.chats.clear();
                    self.previews.clear();
                    self.calendar.clear();
                    // A listing under way belongs to the last snapshot: drop it.
                    self.listing = Listing { round: self.listing.round + 1, ..Listing::default() };
                    let parts = [
                        (Job::Me, "/me?$select=id,displayName,mail,userPrincipalName"),
                        (Job::Org, "/organization?$select=id"),
                        (Job::Teams { pages: 0, last_next: None }, "/me/joinedTeams?$select=id,displayName,internalId"),
                        (Job::AssociatedTeams { pages: 0, last_next: None }, "/me/teamwork/associatedTeams?$select=id,displayName"),
                    ];
                    for (job, path) in parts {
                        let url = self.url(path);
                        self.start(job, Request::get(url));
                    }
                    for list in lists {
                        let url = self.url(list.path());
                        self.start(Job::Chats { list: *list }, Request::get(url));
                    }
                }
            }
            ProviderRequest::WatchPresence { people } => {
                // Graph users only (people known by address, from search, have no presence).
                let ids: Vec<String> = people.iter().map(|p| p.as_str().to_string()).filter(|id| !id.contains(':')).collect();
                // Someone not asked about yet is fetched once; already-asked people are not re-polled.
                let new = ids.iter().any(|id| !self.presence_asked_at.contains_key(id));
                self.watched = ids;
                if new {
                    self.presence_resync = true;
                }
                self.check_presence();
            }
            ProviderRequest::WatchConversations { open, activity } => self.watch(open.as_ref(), *activity),
            ProviderRequest::MoreChats => self.more_chats(),
            ProviderRequest::ListConversations { first, since } => {
                self.listing.first.clone_from(first);
                self.listing.since = *since;
                if self.build.is_some() || self.me.is_none() {
                    self.listing.wanted = true;
                } else if !self.listing.running {
                    self.start_listing();
                }
            }
            ProviderRequest::LoadMessages { conversation, before, limit } => self.load(conversation, before.as_ref(), *limit),
            ProviderRequest::Send { conversation, body, mentions, channel_mentions, images, reply_to, quotes, client_ref } => {
                self.send(conversation, body, (mentions, channel_mentions, images), reply_to.as_ref(), quotes.as_ref(), client_ref);
            }
            ProviderRequest::React { conversation, message, emoji, on } => self.react(conversation, message, emoji, *on),
            ProviderRequest::MarkRead { conversation, message } => self.read(conversation, message),
            ProviderRequest::MarkUnread { conversation, from } => self.unread(conversation, *from),
            ProviderRequest::EditMessage { conversation, message, root, body, mentions, channel_mentions } => {
                self.edit(conversation, message, root.as_ref(), body, mentions, channel_mentions);
            }
            ProviderRequest::DeleteMessage { conversation, message, root } => self.delete(conversation, message, root.as_ref()),
            ProviderRequest::LoadImage { id } => self.load_image(id),
            ProviderRequest::LoadPreview { url } => self.load_preview(url),
            ProviderRequest::SetPresence { presence, minutes } => {
                let request = match presence_words(*presence) {
                    None => Request::post_json(self.url("/me/presence/clearUserPreferredPresence"), &json!({})),
                    Some((availability, activity)) => {
                        let mut body = json!({"availability": availability, "activity": activity});
                        if let Some(m) = minutes {
                            body["expirationDuration"] = json!(format!("PT{m}M"));
                        }
                        Request::post_json(self.url("/me/presence/setUserPreferredPresence"), &body)
                    }
                };
                self.start(Job::SetPresence { presence: *presence }, request);
            }
            ProviderRequest::SetStatus { text, until } => {
                let mut status = json!({"message": {"content": text.clone().unwrap_or_default(), "contentType": "text"}});
                if let Some(u) = until {
                    status["expiryDateTime"] = json!({"dateTime": u.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC"});
                }
                let request = Request::post_json(self.url("/me/presence/setStatusMessage"), &json!({"statusMessage": status}));
                self.start(Job::SetStatus { text: text.clone(), until: *until }, request);
            }
            ProviderRequest::CreateMeeting { conversation, subject, reply_to, auto_join } => {
                let start = self.clock.now();
                let fmt = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
                let body = json!({
                    "startDateTime": fmt(start),
                    "endDateTime": fmt(start.checked_add_signed(Duration::hours(1)).unwrap_or(start)),
                    "subject": subject,
                    "lobbyBypassSettings": {"scope": "organization"}
                });
                let request = Request::post_json(self.url("/me/onlineMeetings"), &body);
                self.start(
                    Job::Meeting { conversation: conversation.clone(), subject: subject.clone(), reply_to: reply_to.clone(), auto_join: *auto_join },
                    request,
                );
            }
            ProviderRequest::FindPeople { query } => self.find_people(query),
            ProviderRequest::StartChat { people, client_ref } => self.start_chat(people, client_ref),
            ProviderRequest::HideChat { conversation } => self.hide_chat(conversation),
            ProviderRequest::LoadProfile { person } => self.load_profile(person),
            ProviderRequest::LoadPinned { conversation } => self.load_pinned(conversation),
            ProviderRequest::LoadChannelDetails { conversation } => self.load_channel_details(conversation),
            ProviderRequest::LoadSettings => {
                let request = Request::get(self.url(SETTINGS_PATH));
                self.start(Job::LoadSettings, request);
            }
            ProviderRequest::SaveSettings { settings } => {
                let mut request = Request::put_bytes(self.url(SETTINGS_PATH), settings.to_string().into_bytes(), "application/json");
                if let Some(etag) = &self.settings_etag {
                    request = request.header("If-Match", etag);
                }
                self.start(Job::SaveSettings, request);
            }
            ProviderRequest::CreateReminder { text, at } => {
                let request = Request::get(self.url("/me/todo/lists?$select=id,wellknownListName"));
                self.start(Job::TaskLists { text: text.clone(), at: *at }, request);
            }
            ProviderRequest::Search { query, id } => {
                let kql = crate::search::kql(&hallway_model::search::parse(query));
                let body = json!({"requests": [{"entityTypes": ["chatMessage"], "query": {"queryString": kql}, "from": 0, "size": 25}]});
                let request = Request::post_json(self.url("/search/query"), &body);
                self.start(Job::Search { id: *id }, request);
            }
            ProviderRequest::SendFile { conversation, name, bytes, text, reply_to, client_ref } => {
                let share = Share {
                    conversation: conversation.clone(),
                    client_ref: client_ref.clone(),
                    name: name.clone(),
                    text: text.clone(),
                    reply_to: reply_to.clone(),
                    bytes: std::sync::Arc::new(bytes.clone()),
                };
                self.send_file(share);
            }
        }
        std::mem::take(&mut self.out)
    }

    fn poll(&mut self) -> Vec<ProviderEvent> {
        let now = self.clock.now();
        if self.relay.configured()
            && let Some(prev) = self.last_poll_at
            && now - prev > Duration::seconds(SLEEP_JUMP_SECONDS)
        {
            self.expire_stale_subscriptions(now);
            self.trigger_resync_check();
        }
        self.last_poll_at = Some(now);
        self.poll_relay();
        if !self.photos.is_empty() {
            self.send_photos();
        }
        if !self.pending_users.is_empty() && self.build.is_none() && self.tokens.is_some() {
            self.send_user_lookups();
        }
        self.check_presence();
        self.check_calendar();
        self.check_live();
        self.flush_reads(false);
        let now = self.clock.now();
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.delayed).into_iter().partition(|(at, _)| *at <= now);
        self.delayed = later;
        for (_, call) in due {
            self.dispatch(call);
        }
        // Answers can start more requests (pages, channels of each team); a transport that answers
        // at once has those answers ready too.
        for _ in 0..MAX_PUMP {
            let answers = self.transport.poll();
            if answers.is_empty() {
                break;
            }
            for (ticket, answer) in answers {
                self.on_answer(ticket, answer);
            }
        }
        std::mem::take(&mut self.out)
    }
}

fn request_name(job: &Job) -> &'static str {
    match job {
        Job::Refresh => "signIn",
        Job::Messages { .. } => "loadMessages",
        Job::Send { .. } => "send",
        Job::React { .. } => "react",
        Job::MarkRead { .. } => "markRead",
        Job::MarkUnread { .. } => "markUnread",
        Job::Image { .. } | Job::Photos { .. } => "loadImage",
        Job::ResolveUsers { .. } => "resolveUsers",
        Job::LinkPreview { .. } | Job::MarkdownContent { .. } | Job::MessagePreview { .. } => "loadPreview",
        Job::FilesFolder { .. } | Job::Upload { .. } | Job::ChatMembersForShare { .. } | Job::Invite { .. } => "sendFile",
        Job::Search { .. } => "search",
        Job::Chat { .. } => "chat",
        Job::SetPresence { .. } => "setPresence",
        Job::SetStatus { .. } => "setStatus",
        Job::TaskLists { .. } | Job::Task { .. } => "createReminder",
        Job::LoadSettings => "loadSettings",
        Job::SaveSettings => "saveSettings",
        Job::Meeting { .. } => "createMeeting",
        Job::FindPeople => "findPeople",
        Job::StartChat { .. } => "startChat",
        Job::Check { .. } | Job::CheckChats { .. } | Job::RefreshTeamChannels { .. } => "check for new messages",
        Job::Subscribe { .. }
        | Job::RenewSubscription { .. }
        | Job::DeleteSubscription { .. }
        | Job::ListSubscriptionsForPresence
        | Job::SigningKeys => "relay",
        Job::Edit { .. } => "editMessage",
        Job::Delete { .. } => "deleteMessage",
        Job::HideChat { .. } => "hideChat",
        Job::Profile { .. } => "loadProfile",
        Job::Pinned { .. } => "loadPinned",
        Job::ChannelInfo { .. } | Job::ChannelMembers { .. } | Job::ChannelFilesFolder { .. } | Job::ChannelFiles { .. } => "loadChannelDetails",
        Job::Reread { request, .. } => request,
        _ => "snapshot",
    }
}

/// Parse an HTTP `Retry-After` header (either delta-seconds or an HTTP-date in RFC 2822 / IMF
/// format), clamped to `1..=MAX_RETRY_AFTER`.
fn parse_retry_after(header: Option<&str>, now: DateTime<Utc>, fallback_secs: i64) -> i64 {
    let parsed = header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i64>().ok().or_else(|| DateTime::parse_from_rfc2822(s).ok().map(|dt| (dt.with_timezone(&Utc) - now).num_seconds())));
    parsed.unwrap_or(fallback_secs).clamp(1, MAX_RETRY_AFTER)
}

/// A path segment: Graph ids carry `:` and `@`, which stay; anything that could end the
/// segment is encoded.
fn seg(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for c in id.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | ':' | '@' | '=' | ',' | '!' | '$' | '\'' | '(' | ')' | '*' | '+' | ';') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Insert `incoming` into `map`, merging with any existing entry so a resolved full name,
/// presence, status, photo, or email is never overwritten by a placeholder (`"Unknown"`) or
/// shortened prefix.
fn merge_person_map(map: &mut BTreeMap<PersonId, Person>, incoming: Person) {
    match map.get_mut(&incoming.id) {
        Some(existing) => {
            if Person::prefer_name(&existing.display_name, &incoming.display_name, &incoming.id) {
                existing.display_name = incoming.display_name;
            }
            if existing.presence == Presence::Unknown && incoming.presence != Presence::Unknown {
                existing.presence = incoming.presence;
            }
            if existing.activity.is_none() {
                existing.activity = incoming.activity;
            }
            if existing.status_text.is_none() {
                existing.status_text = incoming.status_text;
                existing.status_expires_at = incoming.status_expires_at;
            }
            if existing.photo.is_none() {
                existing.photo = incoming.photo;
            }
            if existing.email.is_none() || incoming.email.is_some() {
                existing.email = incoming.email.or_else(|| existing.email.clone());
            }
        }
        None => {
            map.insert(incoming.id.clone(), incoming);
        }
    }
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// A chat's last message as Graph previews it: who and the text, HTML read as text.
/// Whether a chat's last-message preview is something someone posted (not an event, not deleted).
fn is_message(p: &wire::Preview) -> bool {
    p.message_type.as_deref().is_none_or(|t| t == "message") && !p.is_deleted
}

/// When a chat was last active, from its preview: a message someone posted. An event (a meeting
/// scheduled, someone added, a call ended) keeps an old chat with no messages left looking new
/// and unread, so it doesn't count, except in a meeting's chat, where it is the meeting.
fn activity_of(p: &wire::Preview, meeting: bool) -> Option<chrono::DateTime<chrono::Utc>> {
    (meeting || is_message(p)).then_some(p.created_date_time).flatten()
}

fn last_message(p: &wire::Preview) -> Option<hallway_model::LastMessage> {
    let body = p.body.as_ref()?;
    let html = body.content_type.as_deref().is_none_or(|t| t.eq_ignore_ascii_case("html"));
    let (text, _) = body::read(body.content.as_deref().unwrap_or_default(), html);
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    let author = p.from.as_ref().and_then(|f| f.user.as_ref()).and_then(|u| u.id.clone()).map(PersonId::new);
    Some(hallway_model::LastMessage { author, text })
}

/// Whether `candidate` is a better calendar occurrence to represent a recurring meeting chat than
/// `existing`: prefer the soonest active/upcoming occurrence (`end >= now`), otherwise the most
/// recent past occurrence.
fn prefer_occurrence(candidate: &CalendarMeeting, existing: &CalendarMeeting, now: DateTime<Utc>) -> bool {
    match (candidate.end >= now, existing.end >= now) {
        (true, true) => candidate.start < existing.start,
        (true, false) => true,
        (false, true) => false,
        (false, false) => candidate.start > existing.start,
    }
}

/// Extract `groupId` from a Teams channel `webUrl` so incoming shared channels route message
/// calls to their host team.
fn host_team_from_web_url(web_url: Option<&str>) -> Option<String> {
    let query = web_url?.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case("groupId")
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// Graph's own words for a failure, with what to do for the common ones.
fn graph_error(response: &Response) -> String {
    let said = serde_json::from_slice::<wire::ErrorAnswer>(&response.body).ok().map(|e| (e.error.code, e.error.message));
    let detail = said.map_or_else(
        || format!("HTTP {}", response.status),
        |(code, message)| format!("{} ({})", hallway_model::clean_inline(&message), hallway_model::clean_inline(&code)),
    );
    match response.status {
        401 => format!("sign in again: {detail}"),
        403 => format!("Microsoft Graph refused: {detail}. Your organisation may need to consent to this app's permissions (docs/graph.md)"),
        404 => format!("not found: {detail}"),
        429 => format!("Microsoft Graph is busy; try again shortly ({detail})"),
        _ => format!("Microsoft Graph: {detail}"),
    }
}
