//! The provider contract (`docs/provider-protocol.md`).
//!
//! A provider is anything that can answer for a person's conversations: the built-in Microsoft
//! Graph provider, a plug-in in another process, or the fixtures behaviour tests run on. The
//! engine never calls a service itself; it queues [`ProviderRequest`]s and reads the
//! [`ProviderEvent`]s they produce. Requests and events are plain serializable data, so the same
//! shapes go over the plug-in channel unchanged.
//!
//! Capabilities are described by what a person can do, never by how a service does it. A
//! request whose capability no provider offers is answered with [`ProviderEvent::Unsupported`],
//! and the engine shows the feature as unavailable with that reason.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeSet;

use hallway_model::{
    ChannelDetails, Conversation, ConversationId, ImageId, LinkPreview, Message, MessageId, OutgoingChannelMention, OutgoingMention, Person,
    PersonId, PersonProfile, Team,
};
use serde::{Deserialize, Serialize};

/// The contract version this crate speaks. A plug-in announces the versions it speaks.
pub const PROTOCOL_VERSION: u32 = 0;

/// Something a person can do or see, which a provider may or may not offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    /// List people, teams, channels and chats.
    Conversations,
    /// Read messages and threads.
    Messages,
    /// Post messages and replies.
    Send,
    /// Add and remove reactions.
    React,
    /// Record what the person has read, so other devices agree.
    MarkRead,
    /// See other people's availability and status.
    Presence,
    /// Hear about changes as they happen, without asking.
    Realtime,
    /// See and show that someone is typing.
    Typing,
    /// See who has read a message.
    Receipts,
    /// A feed of mentions, reactions and replies addressed to the person.
    ActivityFeed,
    /// Keep messages to come back to later, on every device.
    SavedItems,
    /// The organisation's own emoji.
    CustomEmoji,
    /// Voice and video calls and meetings inside the app.
    Calls,
    /// Fetch the pictures in messages.
    Images,
    /// Share files in conversations.
    Files,
    /// Search messages the provider holds, not only those loaded.
    Search,
    /// Set the signed-in person's availability and status message.
    SetStatus,
    /// Reminders, kept where the person's tasks are.
    Reminders,
    /// Keep the app's own settings (sidebar sections, starred) with the account, for every device.
    Settings,
    /// Create a meeting link to share (joining opens the official client or a browser).
    Meetings,
    /// Without live updates, check for new messages now and then: often in the conversation
    /// the person has open, rarely elsewhere (`watchConversations`).
    Checks,
    /// Change the words of a message the person sent.
    Edit,
    /// Delete a message the person sent.
    Delete,
    /// Find people in the organisation by name, and start a chat with them.
    StartChats,
}

impl Capability {
    pub const ALL: [Capability; 24] = [
        Capability::Conversations,
        Capability::Messages,
        Capability::Send,
        Capability::React,
        Capability::MarkRead,
        Capability::Presence,
        Capability::Realtime,
        Capability::Typing,
        Capability::Receipts,
        Capability::ActivityFeed,
        Capability::SavedItems,
        Capability::CustomEmoji,
        Capability::Calls,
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
    ];

    /// The id used in messages and on the wire (`"calls"`).
    pub fn id(self) -> &'static str {
        match self {
            Capability::Conversations => "conversations",
            Capability::Messages => "messages",
            Capability::Send => "send",
            Capability::React => "react",
            Capability::MarkRead => "markRead",
            Capability::Presence => "presence",
            Capability::Realtime => "realtime",
            Capability::Typing => "typing",
            Capability::Receipts => "receipts",
            Capability::ActivityFeed => "activityFeed",
            Capability::SavedItems => "savedItems",
            Capability::CustomEmoji => "customEmoji",
            Capability::Calls => "calls",
            Capability::Images => "images",
            Capability::Files => "files",
            Capability::Search => "search",
            Capability::SetStatus => "setStatus",
            Capability::Reminders => "reminders",
            Capability::Settings => "settings",
            Capability::Meetings => "meetings",
            Capability::Checks => "checks",
            Capability::Edit => "edit",
            Capability::Delete => "delete",
            Capability::StartChats => "startChats",
        }
    }
}

/// The capabilities one provider offers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilitySet(pub BTreeSet<Capability>);

impl CapabilitySet {
    pub fn of(caps: &[Capability]) -> Self {
        Self(caps.iter().copied().collect())
    }
    pub fn has(&self, cap: Capability) -> bool {
        self.0.contains(&cap)
    }
}

/// Who a provider is and what it offers, as announced when it starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Stable id (`"graph"`, `"fixtures"`, a plug-in's id).
    pub id: String,
    /// Name shown to the person.
    pub name: String,
    pub protocol_version: u32,
    pub capabilities: CapabilitySet,
}

/// What the engine asks a provider to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "camelCase")]
pub enum ProviderRequest {
    /// Who is signed in, the teams they are in, and the conversations to show first. A provider
    /// may leave out conversations that are slow to list (a large organisation's channels,
    /// older chats): `listConversations` reports the rest.
    Snapshot,
    /// The conversations the snapshot left out, reported in parts as `conversations` events while
    /// the person works, the last with `last`. Asked for after each snapshot; it should not hold
    /// up other requests. `first` names conversations the person keeps in view whose details
    /// are missing: report those first. Every channel; chats back to `since` (their last
    /// message), when given: older ones come a page at a time with `moreChats`. After the last
    /// part, `chatHistory` says whether older chats remain.
    ListConversations {
        first: Vec<ConversationId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<chrono::DateTime<chrono::Utc>>,
    },
    /// The next page of older chats, after `listConversations` stopped at `since` (the person
    /// went looking further back). Answered by `conversations` and `chatHistory`.
    MoreChats,
    /// Messages of a conversation, newest last; `before` pages back from that message.
    #[serde(rename_all = "camelCase")]
    LoadMessages { conversation: ConversationId, before: Option<MessageId>, limit: u32 },
    /// Post a message, a reply (`reply_to`) or a quoting message (`quotes`), optionally with
    /// inline images (`images`, sent as Graph `hostedContents`).
    /// `client_ref` comes back with the posted message, so a pending message can be matched.
    #[serde(rename_all = "camelCase")]
    Send {
        conversation: ConversationId,
        body: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<OutgoingMention>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        channel_mentions: Vec<OutgoingChannelMention>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<hallway_model::OutgoingImage>,
        reply_to: Option<MessageId>,
        quotes: Option<MessageId>,
        client_ref: String,
    },
    /// Add (`on`) or remove a reaction of the signed-in person.
    React { conversation: ConversationId, message: MessageId, emoji: String, on: bool },
    /// Everything up to `message` has been read.
    #[serde(rename_all = "camelCase")]
    MarkRead { conversation: ConversationId, message: MessageId },
    /// Unread from the message sent at `from` on: what came before it stays read.
    #[serde(rename_all = "camelCase")]
    MarkUnread { conversation: ConversationId, from: chrono::DateTime<chrono::Utc> },
    /// The bytes of a picture a message named (`ImageRef::id`).
    LoadImage { id: ImageId },
    /// Preview metadata for a link in a message (e.g. a OneDrive/SharePoint document or a Teams
    /// message deep link). Answered by `linkPreview` or `linkPreviewFailed`.
    LoadPreview { url: String },
    /// Share a file in a conversation, with `text` as the message it comes with. Answered like
    /// `send`: `messagePosted` or `failed` with `client_ref`. Over a plug-in channel the bytes
    /// travel as a bulk frame.
    #[serde(rename_all = "camelCase")]
    SendFile { conversation: ConversationId, name: String, bytes: Vec<u8>, text: String, reply_to: Option<MessageId>, client_ref: String },
    /// Messages matching `query` (as typed: `hallway_model::search`), newest first.
    /// `id` comes back with the results, so late answers to older queries are told apart.
    Search { query: String, id: u64 },
    /// Show the signed-in person as `presence` (`unknown`: back to automatic), for `minutes`
    /// or until changed. Answered by `people` with the person as they now show.
    SetPresence { presence: hallway_model::Presence, minutes: Option<u32> },
    /// Set (or, with no text, clear) the signed-in person's status message, until `until`.
    SetStatus { text: Option<String>, until: Option<chrono::DateTime<chrono::Utc>> },
    /// A reminder of `text` at `at`. Answered by `confirmed`.
    CreateReminder { text: String, at: chrono::DateTime<chrono::Utc> },
    /// The app's settings kept with the account. Answered by `settings`.
    LoadSettings,
    /// Keep these settings with the account (replacing what was kept).
    SaveSettings { settings: serde_json::Value },
    /// Keep these people's availability current, reporting changes as `people` events, until
    /// the next `watchPresence` replaces the list. A provider with live updates subscribes; one
    /// without checks now and then.
    WatchPresence { people: Vec<PersonId> },
    /// A meeting starting now, to share in `conversation` (optionally in thread `reply_to`).
    /// When `auto_join` is true, the initiator also launches the meeting immediately.
    /// Answered by `meetingCreated`.
    #[serde(rename_all = "camelCase")]
    CreateMeeting {
        conversation: ConversationId,
        subject: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<MessageId>,
        #[serde(default)]
        auto_join: bool,
    },
    /// Keep what the person sees current: `open` (the conversation on screen) above all, the
    /// rest of their conversations less often, more slowly the less present they are
    /// (`activity`). New and changed messages come as `messagePosted` and `messageChanged`,
    /// conversations that moved as `conversations`, until the next `watchConversations`. A
    /// provider with live updates subscribes; one without checks now and then (`checks`).
    WatchConversations { open: Option<ConversationId>, activity: Activity },
    /// Replace the words of `message`, one the person sent, with `body` (the shared markup).
    /// Answered by `messageChanged` with it edited, or `failed` with the message id as
    /// `clientRef`.
    /// `root`: the thread's first message, for a reply.
    #[serde(rename_all = "camelCase")]
    EditMessage {
        conversation: ConversationId,
        message: MessageId,
        root: Option<MessageId>,
        body: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<OutgoingMention>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        channel_mentions: Vec<OutgoingChannelMention>,
    },
    /// Delete `message`, one the person sent. Answered by `messageChanged` with it deleted, or
    /// `failed` with the message id as `clientRef`.
    DeleteMessage { conversation: ConversationId, message: MessageId, root: Option<MessageId> },
    /// People in the organisation whose name matches `query` (as typed), whether or not the
    /// person has talked to them. Answered by `people` (none is an answer too).
    FindPeople { query: String },
    /// Open a chat with `people` (the signed-in person is in it too): the one-to-one chat with
    /// one person, made if there is none yet. Answered by `conversations` with the chat and
    /// `chatStarted` naming it, or `failed` with `client_ref`.
    #[serde(rename_all = "camelCase")]
    StartChat { people: Vec<PersonId>, client_ref: String },
    /// Hide a chat for the signed-in person in Teams (`hideForUser`). Answered by `confirmed`.
    HideChat { conversation: ConversationId },
    /// Directory profile details for `person` (title, department, office, email). Answered by `profile`.
    LoadProfile { person: PersonId },
    /// Pinned messages in a chat (`pinnedMessages`). Answered by `pinned`.
    LoadPinned { conversation: ConversationId },
    /// Description, members (when permitted), and files for a channel. Answered by `channelDetails`.
    LoadChannelDetails { conversation: ConversationId },
}

/// How present the person is, for how often a provider without live updates checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Activity {
    /// The window has focus and the person used it in the last few minutes.
    #[default]
    Active,
    /// The window shows but the person isn't using it (another window has focus, or nothing
    /// was pressed for a while).
    Idle,
    /// The window is hidden or minimised.
    Away,
}

impl ProviderRequest {
    /// The capability a provider needs to answer this.
    pub fn capability(&self) -> Capability {
        match self {
            ProviderRequest::Snapshot
            | ProviderRequest::ListConversations { .. }
            | ProviderRequest::MoreChats
            | ProviderRequest::HideChat { .. }
            | ProviderRequest::LoadProfile { .. } => Capability::Conversations,
            ProviderRequest::LoadMessages { .. } | ProviderRequest::LoadPinned { .. } | ProviderRequest::LoadChannelDetails { .. } => {
                Capability::Messages
            }
            ProviderRequest::Send { .. } => Capability::Send,
            ProviderRequest::React { .. } => Capability::React,
            ProviderRequest::MarkRead { .. } | ProviderRequest::MarkUnread { .. } => Capability::MarkRead,
            ProviderRequest::LoadImage { .. } | ProviderRequest::LoadPreview { .. } => Capability::Images,
            ProviderRequest::SendFile { .. } => Capability::Files,
            ProviderRequest::Search { .. } => Capability::Search,
            ProviderRequest::SetPresence { .. } | ProviderRequest::SetStatus { .. } => Capability::SetStatus,
            ProviderRequest::CreateReminder { .. } => Capability::Reminders,
            ProviderRequest::LoadSettings | ProviderRequest::SaveSettings { .. } => Capability::Settings,
            ProviderRequest::CreateMeeting { .. } => Capability::Meetings,
            ProviderRequest::WatchPresence { .. } => Capability::Presence,
            ProviderRequest::WatchConversations { .. } => Capability::Checks,
            ProviderRequest::EditMessage { .. } => Capability::Edit,
            ProviderRequest::DeleteMessage { .. } => Capability::Delete,
            ProviderRequest::FindPeople { .. } | ProviderRequest::StartChat { .. } => Capability::StartChats,
        }
    }

    /// The request's name in messages (`"send"`).
    pub fn name(&self) -> &'static str {
        match self {
            ProviderRequest::Snapshot => "snapshot",
            ProviderRequest::ListConversations { .. } => "listConversations",
            ProviderRequest::MoreChats => "moreChats",
            ProviderRequest::LoadMessages { .. } => "loadMessages",
            ProviderRequest::Send { .. } => "send",
            ProviderRequest::React { .. } => "react",
            ProviderRequest::MarkRead { .. } => "markRead",
            ProviderRequest::MarkUnread { .. } => "markUnread",
            ProviderRequest::LoadImage { .. } => "loadImage",
            ProviderRequest::LoadPreview { .. } => "loadPreview",
            ProviderRequest::SendFile { .. } => "sendFile",
            ProviderRequest::Search { .. } => "search",
            ProviderRequest::SetPresence { .. } => "setPresence",
            ProviderRequest::SetStatus { .. } => "setStatus",
            ProviderRequest::CreateReminder { .. } => "createReminder",
            ProviderRequest::LoadSettings => "loadSettings",
            ProviderRequest::SaveSettings { .. } => "saveSettings",
            ProviderRequest::CreateMeeting { .. } => "createMeeting",
            ProviderRequest::WatchPresence { .. } => "watchPresence",
            ProviderRequest::WatchConversations { .. } => "watchConversations",
            ProviderRequest::EditMessage { .. } => "editMessage",
            ProviderRequest::DeleteMessage { .. } => "deleteMessage",
            ProviderRequest::FindPeople { .. } => "findPeople",
            ProviderRequest::StartChat { .. } => "startChat",
            ProviderRequest::HideChat { .. } => "hideChat",
            ProviderRequest::LoadProfile { .. } => "loadProfile",
            ProviderRequest::LoadPinned { .. } => "loadPinned",
            ProviderRequest::LoadChannelDetails { .. } => "loadChannelDetails",
        }
    }
}

/// What a provider reports: answers to requests, and changes it learned of by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum ProviderEvent {
    #[serde(rename_all = "camelCase")]
    Snapshot { me: PersonId, people: Vec<Person>, teams: Vec<Team>, conversations: Vec<Conversation> },
    /// More conversations (answering `listConversations`), added or replaced by id. `last` on
    /// the final part. When it is also not `missing` (nothing failed to list), every
    /// conversation the person can open has been reported since the snapshot, so one reported
    /// before and not since is gone.
    Conversations { conversations: Vec<Conversation>, last: bool, missing: bool },
    /// People the provider learned of after the snapshot (authors of loaded messages), or new
    /// names and availability for people already known. Replaces each by id.
    People { people: Vec<Person> },
    /// Messages of one conversation; `complete` when there is nothing older.
    #[serde(rename_all = "camelCase")]
    Messages { conversation: ConversationId, messages: Vec<Message>, complete: bool },
    /// A new message, by anyone. `client_ref` is set when it answers this client's `Send`.
    #[serde(rename_all = "camelCase")]
    MessagePosted { message: Message, client_ref: Option<String> },
    /// A message was edited, deleted or reacted to.
    MessageChanged { message: Message },
    /// The signed-in person has read up to `message`.
    ReadMarked { conversation: ConversationId, message: MessageId },
    /// A conversation's messages could not be read: loading them, or keeping them current.
    /// Only that conversation is affected.
    MessagesFailed { conversation: ConversationId, error: String },
    /// A request failed. `client_ref` is set for a failed `Send`.
    #[serde(rename_all = "camelCase")]
    Failed { request: String, client_ref: Option<String>, error: String },
    /// A picture's bytes, as the service sent them; `media_type` when it said (`image/png`).
    /// Over a plug-in channel the bytes travel as a bulk frame, not inside the JSON.
    #[serde(rename_all = "camelCase")]
    Image { id: ImageId, media_type: Option<String>, bytes: Vec<u8> },
    /// Messages matching search `id`; their people come in a `people` event first.
    SearchResults { id: u64, messages: Vec<Message> },
    /// A meeting was made: its join link, to share in `conversation` (optionally in `reply_to`).
    #[serde(rename_all = "camelCase")]
    MeetingCreated {
        conversation: ConversationId,
        subject: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<MessageId>,
        #[serde(default)]
        auto_join: bool,
    },
    /// Whether chats older than those listed remain, for `moreChats`.
    ChatHistory { more: bool },
    /// The chat `startChat` asked for (`client_ref`), already reported in `conversations`.
    #[serde(rename_all = "camelCase")]
    ChatStarted { client_ref: String, conversation: ConversationId },
    /// The settings kept with the account; `None` when none were kept yet.
    Settings { settings: Option<serde_json::Value> },
    /// A request that changes nothing on screen went through; `detail` says so to the person.
    Confirmed { request: String, detail: String },
    /// A picture could not be fetched.
    ImageFailed { id: ImageId, error: String },
    /// Rich preview of a link (`loadPreview`).
    LinkPreview { preview: LinkPreview },
    /// No preview could be resolved for `url`.
    LinkPreviewFailed { url: String },
    /// Extended directory profile for a person (`loadProfile`).
    Profile { profile: PersonProfile },
    /// Pinned messages of a chat (`loadPinned`).
    Pinned { conversation: ConversationId, messages: Vec<Message> },
    /// Description, members and files of a channel (`loadChannelDetails`).
    ChannelDetails { details: ChannelDetails },
    /// No provider offers what this request needs.
    Unsupported { request: String, capability: Capability },
}

/// A source of conversations.
///
/// The contract is message-shaped on purpose: [`Provider::handle`] answers a request with the
/// events it produced so far, and [`Provider::poll`] hands over changes that arrived since. A
/// provider that talks to a network answers later through `poll`; a plug-in proxy forwards
/// both over its channel. Neither may block for long: the engine calls them from its loop.
pub trait Provider {
    fn info(&self) -> ProviderInfo;
    /// Start (or do) `request`; return the events available now.
    fn handle(&mut self, request: &ProviderRequest) -> Vec<ProviderEvent>;
    /// Events that arrived since the last call.
    fn poll(&mut self) -> Vec<ProviderEvent> {
        Vec::new()
    }

    /// Whether answers are still to come (requests in flight): a front-end polls often while
    /// this is true and rests otherwise.
    fn working(&self) -> bool {
        false
    }

    /// Best-effort graceful cleanup before exit or account switch (e.g. deleting active Graph
    /// webhook subscriptions so they do not linger as orphans).
    fn shutdown(&mut self) {}

    /// Optional live transport/relay status summary for Settings and diagnostics.
    fn live_status(&self) -> Option<String> {
        None
    }
}

/// The network seam. A provider that reaches a service asks its `Network` first, so behaviour
/// tests can run with [`DenyNetwork`] and fail on any attempt.
pub trait Network {
    /// May this provider contact `host` now?
    ///
    /// # Errors
    /// [`NetworkDenied`] when it may not; the provider reports a [`ProviderEvent::Failed`].
    fn allow(&self, host: &str) -> Result<(), NetworkDenied>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkDenied(pub String);

impl std::fmt::Display for NetworkDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "network access refused: {}", self.0)
    }
}

/// Refuses every host, and remembers who asked.
#[derive(Debug, Default)]
pub struct DenyNetwork {
    pub attempts: std::sync::Mutex<Vec<String>>,
}

impl Network for DenyNetwork {
    fn allow(&self, host: &str) -> Result<(), NetworkDenied> {
        if let Ok(mut a) = self.attempts.lock() {
            a.push(host.to_string());
        }
        Err(NetworkDenied(format!("{host}: this run allows no network (behaviour tests use fixtures)")))
    }
}

#[cfg(test)]
mod tests {
    use super::{Capability, ProviderEvent, ProviderRequest};
    use hallway_model::ConversationId;

    #[test]
    fn requests_and_events_survive_the_wire() {
        let req = ProviderRequest::Send {
            conversation: ConversationId::new("c1"),
            body: "hi".into(),
            mentions: Vec::new(),
            channel_mentions: Vec::new(),
            images: Vec::new(),
            reply_to: None,
            quotes: None,
            client_ref: "r1".into(),
        };
        let text = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<ProviderRequest>(&text).unwrap(), req);
        let ev = ProviderEvent::Unsupported { request: "send".into(), capability: Capability::Calls };
        let text = serde_json::to_string(&ev).unwrap();
        assert!(text.contains("\"calls\""));
        assert_eq!(serde_json::from_str::<ProviderEvent>(&text).unwrap(), ev);
    }

    #[test]
    fn wire_ids_match_serde_names() {
        for cap in Capability::ALL {
            let text = serde_json::to_string(&cap).unwrap();
            assert_eq!(text.trim_matches('"'), cap.id());
        }
    }
}
