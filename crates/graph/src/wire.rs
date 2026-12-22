//! The parts of Graph v1.0's JSON the provider reads, as Microsoft documents them
//! (learn.microsoft.com/graph/api/resources/chat, chatmessage, channel, team, presence).
//! Every field is optional or defaulted: an answer missing one still reads.

use chrono::{DateTime, Utc};
use serde::Deserialize;

/// Treat explicit JSON `null` the same as a missing field (returning `T::default()`), because
/// Microsoft Graph occasionally returns `null` for empty collections or omitted booleans.
pub(crate) fn null_to_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A collection page.
/// The answers to a `$batch` call, each under the id of its request.
#[derive(Debug, Deserialize)]
pub struct BatchAnswer {
    #[serde(default, deserialize_with = "null_to_default")]
    pub responses: Vec<BatchResponse>,
}

#[derive(Debug, Deserialize)]
pub struct BatchResponse {
    pub id: String,
    pub status: u16,
    #[serde(default, deserialize_with = "null_to_default")]
    pub headers: std::collections::HashMap<String, String>,
    /// JSON, or base64 for a picture.
    pub body: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub struct Page<T> {
    #[serde(default = "Vec::new", deserialize_with = "null_to_default")]
    pub value: Vec<T>,
    #[serde(rename = "@odata.nextLink", default)]
    pub next_link: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub mail: Option<String>,
    #[serde(default)]
    pub user_principal_name: Option<String>,
}

/// Directory profile returned by `GET /users/{id}?$select=…`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub job_title: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub office_location: Option<String>,
    #[serde(default)]
    pub mail: Option<String>,
    #[serde(default)]
    pub user_principal_name: Option<String>,
}

/// A pinned chat message returned by `GET /chats/{id}/pinnedMessages?$expand=message`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedChatMessage {
    #[serde(default, deserialize_with = "null_to_default")]
    pub id: String,
    #[serde(default)]
    pub message: Option<ChatMessage>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Organization {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// The team's own thread id, which its main (General) channel shares.
    #[serde(default)]
    pub internal_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub membership_type: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    #[serde(default)]
    pub topic: Option<String>,
    /// `oneOnOne`, `group` or `meeting`.
    #[serde(default)]
    pub chat_type: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub members: Vec<Member>,
    #[serde(default)]
    pub last_message_preview: Option<Preview>,
    #[serde(default)]
    pub viewpoint: Option<Viewpoint>,
    /// For a meeting's chat: how to join the meeting.
    #[serde(default)]
    pub online_meeting_info: Option<OnlineMeetingInfo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineMeetingInfo {
    #[serde(default)]
    pub join_web_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    #[serde(default)]
    pub created_date_time: Option<DateTime<Utc>>,
    /// `message` for what people post; events (a meeting scheduled, someone added, a call) are
    /// otherwise.
    #[serde(default)]
    pub message_type: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub is_deleted: bool,
    #[serde(default)]
    pub body: Option<Body>,
    #[serde(default)]
    pub from: Option<From>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewpoint {
    #[serde(default, deserialize_with = "null_to_default")]
    pub is_hidden: bool,
    #[serde(default)]
    pub last_message_read_date_time: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: String,
    #[serde(default)]
    pub reply_to_id: Option<String>,
    /// Populated on chat messages delivered via rich change notifications.
    #[serde(default)]
    pub chat_id: Option<String>,
    /// Populated on channel messages delivered via rich change notifications.
    #[serde(default)]
    pub channel_identity: Option<ChannelIdentity>,
    /// `message` for what people post; system events and others are skipped.
    #[serde(default)]
    pub message_type: Option<String>,
    #[serde(default)]
    pub created_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_edited_date_time: Option<DateTime<Utc>>,
    /// When anything about it last changed (an edit, a reaction, a deletion).
    #[serde(default)]
    pub last_modified_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub deleted_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub from: Option<From>,
    #[serde(default)]
    pub body: Option<Body>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub mentions: Vec<Mention>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub reactions: Vec<Reaction>,
    /// With `$expand=replies` on a channel's messages.
    #[serde(default, deserialize_with = "null_to_default")]
    pub replies: Vec<ChatMessage>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub attachments: Vec<ChatAttachment>,
    /// Populated on `systemEventMessage` items (call started/ended/recording/transcript, etc.).
    #[serde(default)]
    pub event_detail: Option<EventDetail>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDetail {
    #[serde(rename = "@odata.type", default)]
    pub odata_type: Option<String>,
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub call_event_type: Option<String>,
    #[serde(default)]
    pub call_duration: Option<String>,
    #[serde(default)]
    pub initiator: Option<From>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub call_participants: Vec<CallParticipantInfo>,
    #[serde(default)]
    pub call_recording_display_name: Option<String>,
    #[serde(default)]
    pub call_recording_duration: Option<String>,
    #[serde(default)]
    pub call_recording_url: Option<String>,
    #[serde(default)]
    pub call_recording_status: Option<String>,
    #[serde(default)]
    pub call_transcript_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallParticipantInfo {
    #[serde(default)]
    pub participant: Option<From>,
}

/// Identifies the team and channel of a channel message in rich change notifications.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelIdentity {
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
}

/// Answer to `POST /v1.0/subscriptions` and `PATCH /v1.0/subscriptions/{id}`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub id: String,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub expiration_date_time: Option<DateTime<Utc>>,
}

/// An online meeting just made.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineMeeting {
    #[serde(default)]
    pub join_web_url: Option<String>,
}

/// A calendar event from `/me/calendarView`, used to fill in Teams meetings whose chat hasn't
/// been listed yet or never had a message.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    #[serde(default, deserialize_with = "null_to_default")]
    pub id: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub start: Option<DateTimeZone>,
    #[serde(default)]
    pub end: Option<DateTimeZone>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub is_online_meeting: bool,
    #[serde(default, deserialize_with = "null_to_default")]
    pub is_cancelled: bool,
    #[serde(default)]
    pub online_meeting_provider: Option<String>,
    #[serde(default)]
    pub online_meeting: Option<EventOnlineMeeting>,
    #[serde(default)]
    pub organizer: Option<EventRecipient>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub attendees: Vec<EventAttendee>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventOnlineMeeting {
    #[serde(default)]
    pub join_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRecipient {
    #[serde(default)]
    pub email_address: Option<EventEmailAddress>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventAttendee {
    #[serde(default)]
    pub email_address: Option<EventEmailAddress>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEmailAddress {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
}

/// A To Do task list.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoList {
    pub id: String,
    #[serde(default)]
    pub wellknown_list_name: Option<String>,
}

/// A OneDrive or SharePoint item (a channel's files folder, a file just uploaded, or a shared
/// link resolved for its preview).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveItem {
    #[serde(default, deserialize_with = "null_to_default")]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub e_tag: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub file: Option<DriveFile>,
    #[serde(default)]
    pub folder: Option<DriveFolder>,
    #[serde(default)]
    pub last_modified_by: Option<IdentitySet>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub thumbnails: Vec<ThumbnailSet>,
    #[serde(default)]
    pub parent_reference: Option<ItemReference>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    #[serde(default)]
    pub mime_type: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFolder {
    #[serde(default)]
    pub child_count: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct IdentitySet {
    #[serde(default)]
    pub user: Option<Identity>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ThumbnailSet {
    #[serde(default)]
    pub large: Option<Thumbnail>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Thumbnail {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemReference {
    #[serde(default)]
    pub drive_id: Option<String>,
}

/// A message attachment: a file reference, or a card whose `content` is JSON in a string.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachment {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub content_url: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct From {
    #[serde(default)]
    pub user: Option<Identity>,
    #[serde(default)]
    pub application: Option<Identity>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mention {
    #[serde(default)]
    pub id: Option<u32>,
    #[serde(default)]
    pub mention_text: Option<String>,
    #[serde(default)]
    pub mentioned: Option<Mentioned>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Mentioned {
    #[serde(default)]
    pub user: Option<Identity>,
    #[serde(default)]
    pub conversation: Option<ConversationIdentity>,
    #[serde(default)]
    pub tag: Option<Identity>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationIdentity {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub conversation_identity_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reaction {
    #[serde(default, deserialize_with = "null_to_default")]
    pub reaction_type: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// A custom emoji's picture (`reactionType` "custom").
    #[serde(default)]
    pub reaction_content_url: Option<String>,
    #[serde(default)]
    pub user: Option<ReactionBy>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReactionBy {
    #[serde(default)]
    pub user: Option<Identity>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Presence {
    pub id: String,
    #[serde(default)]
    pub availability: Option<String>,
    #[serde(default)]
    pub activity: Option<String>,
    #[serde(default)]
    pub status_message: Option<PresenceStatusMessage>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceStatusMessage {
    #[serde(default)]
    pub message: Option<Body>,
    #[serde(default)]
    pub expiry_date_time: Option<DateTimeZone>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateTimeZone {
    #[serde(default)]
    pub date_time: Option<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ErrorAnswer {
    pub error: ErrorBody,
}

#[derive(Debug, Deserialize)]
pub struct ErrorBody {
    #[serde(default, deserialize_with = "null_to_default")]
    pub code: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub message: String,
}
