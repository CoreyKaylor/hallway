//! Domain types shared by every layer: the people, teams, channels, chats and messages a
//! provider reports, in the shape the engine keeps them. Pure data, no I/O, wasm-safe.
//!
//! Identifiers are opaque strings chosen by the provider. Nothing here knows how any service
//! stores them.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod markup;
pub mod search;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

macro_rules! id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(s: impl Into<String>) -> Self {
                Self(s.into())
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id!(
    /// A person (user account).
    PersonId
);
id!(
    /// A team: a group of channels with shared membership.
    TeamId
);
id!(
    /// A conversation: a channel or a chat (one-to-one or group).
    ConversationId
);
id!(
    /// A message in a conversation.
    MessageId
);
id!(
    /// A picture a provider can fetch (docs/images.md). Only the provider that named it knows
    /// where it lives.
    ImageId
);

/// Someone who can post.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub id: PersonId,
    pub display_name: String,
    #[serde(default)]
    pub presence: Presence,
    /// Supplemental activity from the service ("In a meeting", "In a call", "Presenting"…),
    /// when more specific than `presence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// Free-text status the person set (may start with an emoji).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    /// When `status_text` expires, if the person set an expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_expires_at: Option<DateTime<Utc>>,
    /// Their profile photo, if the provider can fetch one (a `loadImage` id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<ImageId>,
    /// Email / Microsoft Entra UserPrincipalName when known (used for direct call handoff).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl Person {
    /// Whether `name` is a missing/fallback placeholder (`""`, `"Unknown"`, or the raw user id)
    /// rather than a resolved human display name.
    pub fn is_placeholder_name(name: &str, id: &PersonId) -> bool {
        let trimmed = name.trim();
        trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") || trimmed == id.as_str()
    }

    /// Whether `candidate` should replace `existing` as the display name for `id`:
    /// never downgrades a resolved name to a placeholder (`"Unknown"`, empty, or raw id)
    /// and never downgrades a full multi-word name to a shortened word-prefix (such as a
    /// first-name-only `@mention`).
    pub fn prefer_name(existing: &str, candidate: &str, id: &PersonId) -> bool {
        if Self::is_placeholder_name(candidate, id) {
            return false;
        }
        if Self::is_placeholder_name(existing, id) {
            return true;
        }
        let ex: Vec<&str> = existing.split_whitespace().collect();
        let ca: Vec<&str> = candidate.split_whitespace().collect();
        !(ca.len() < ex.len() && ca.iter().zip(ex.iter()).all(|(a, b)| a.eq_ignore_ascii_case(b)))
    }
}

/// Extended directory details for a person, fetched on demand for the profile card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonProfile {
    pub id: PersonId,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub office_location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_principal_name: Option<String>,
}

/// Availability as other people see it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Presence {
    Available,
    Away,
    BeRightBack,
    Busy,
    DoNotDisturb,
    Offline,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub id: TeamId,
    pub name: String,
}

/// What kind of conversation this is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ConversationKind {
    /// A channel of a team. Root posts can have replies (threads).
    Channel { team: TeamId },
    /// A one-to-one chat.
    Direct,
    /// A chat with several people, optionally named.
    Group,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub id: ConversationId,
    #[serde(flatten)]
    pub kind: ConversationKind,
    /// The channel name, or the chat's topic if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub members: Vec<PersonId>,
    /// The newest message the signed-in person has read, if the provider knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read: Option<MessageId>,
    #[serde(default)]
    pub muted: bool,
    /// When the newest message arrived, if the provider knows without loading messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<DateTime<Utc>>,
    /// When the signed-in person last read the conversation, if the provider keeps time
    /// rather than (or as well as) a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read_at: Option<DateTime<Utc>>,
    /// The link that joins this conversation's meeting, for a meeting's chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_url: Option<String>,
    /// When the meeting starts on the calendar, if known from the user's calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_at: Option<DateTime<Utc>>,
    /// A team's main channel (the one every member is in): shown under the team's own name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary: bool,
    /// A meeting's chat (a group chat the service made for a meeting): kept apart from the
    /// people the person talks to, and quieter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meeting: bool,
    /// The newest message as the provider summarises it, without loading the messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<LastMessage>,
}

/// A conversation's newest message, in brief.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PersonId>,
    /// Plain text, as the provider gives it (it may be cut short).
    pub text: String,
}

/// A picture in a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    pub id: ImageId,
    /// What the sender said the picture shows, if anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    /// The size the sender gave, in pixels, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Where the picture's file is, when it was attached as a file (to open it there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// A picture of the file at `link` (a PDF's or a document's first page), not a picture
    /// someone sent: shown with the file, and left out when it can't be had.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}

/// Something attached to a message besides its text and pictures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Attachment {
    /// A shared file, opened at `url` (in a browser, or the app that owns it).
    #[serde(rename_all = "camelCase")]
    File {
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    /// A card: a title, its text flattened to lines, and the links it offers.
    #[serde(rename_all = "camelCase")]
    Card {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<CardAction>,
    },
}

/// A link a card offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAction {
    pub title: String,
    pub url: String,
}

/// Rich preview of a link inside a message (a shared file or folder in OneDrive/SharePoint, or a
/// linked Teams message), fetched from the provider on demand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkPreview {
    /// The link in the message that this preview describes.
    pub url: String,
    /// Human title: the file name, folder name, or quoted author/conversation.
    pub title: String,
    /// Secondary details (e.g. "PDF · 1.4 MB · Updated by Ada", "12 items", or message snippet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Where it lives ("SharePoint", "OneDrive", "Teams message").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Optional thumbnail picture (loaded through `loadImage` like other pictures).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageRef>,
    /// File size in bytes, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Formatted Markdown source fetched for a `.md` / `.markdown` file preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// Why Markdown content couldn't be loaded (transient; never saved to disk).
    #[serde(skip)]
    pub markdown_error: Option<String>,
}

/// Whether `name` (a filename or URL path) looks like a Markdown document.
pub fn is_markdown_name(name: &str) -> bool {
    let clean = name.split(['?', '#']).next().unwrap_or(name);
    let Some((_, ext)) = clean.rsplit_once('.') else { return false };
    matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown" | "mkd")
}

/// Largest image (in raw bytes) sent inline via Microsoft Graph `hostedContents`; larger images
/// fall back to OneDrive/SharePoint file attachments so Graph's ~4 MB payload cap is never hit.
pub const MAX_INLINE_IMAGE_BYTES: usize = 3 << 20;

/// The MIME type of an image format Microsoft Graph `hostedContents` accepts inline (`png`,
/// `jpg`/`jpeg`, `gif`); `None` for other files (which go out as file attachments instead).
pub fn inline_image_mime(name: &str) -> Option<&'static str> {
    let clean = name.split(['?', '#']).next().unwrap_or(name);
    let (_, ext) = clean.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// An inline image sent with a message body (Graph `hostedContents`, rendered inline in Teams).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingImage {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Human-readable byte size ("420 B", "12 KB", "1.4 MB", "2.1 GB").
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{bytes} B")
    }
}

/// One emoji reaction and who left it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    /// The emoji; for a custom one, its name as `:name:`.
    pub emoji: String,
    pub by: Vec<PersonId>,
    /// One of the organisation's own emoji, not a Unicode one: shown, but not something this app
    /// can add or take back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
    /// A custom emoji's picture, when the provider has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageId>,
}

impl Reaction {
    /// A Unicode emoji reaction.
    pub fn new(emoji: impl Into<String>, by: Vec<PersonId>) -> Self {
        Self { emoji: emoji.into(), by, custom: false, image: None }
    }
}

/// A `@mention` embedded in an outgoing message: who is mentioned (`person`), and the exact text
/// shown after `@` in the body (`text`, e.g. `"Sam Rivera"` or a shortened `"Sam"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingMention {
    pub person: PersonId,
    pub text: String,
}

/// A `#channel` reference embedded in an outgoing message: notifies everyone in the current
/// channel (`notify: true`) or links to open a different channel (`notify: false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingChannelMention {
    pub conversation: ConversationId,
    /// Text shown after `#` in the draft (e.g. `"technology-leadership"`).
    pub text: String,
    /// Raw channel display name as known from the provider (e.g. `"Technology - Leadership"`),
    /// used in outgoing Teams HTML so Teams users see native channel names rather than local slugs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub notify: bool,
}

/// A channel, team, or tag mention recorded on a received message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMention {
    /// Provider channel or team id when the mention targets a channel or team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Literal text inside `<at>…</at>` as reported by the provider (e.g. `"Technology - Leadership"`).
    pub text: String,
    /// `"channel"`, `"team"`, or `"tag"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// A call or meeting lifecycle event posted by the service (e.g. Microsoft Graph
/// `systemEventMessage` with `callStartedEventMessageDetail` / `callEndedEventMessageDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum CallEvent {
    #[serde(rename_all = "camelCase")]
    Started {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        /// `"call"`, `"meeting"`, or `"screenShare"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initiator: Option<PersonId>,
    },
    #[serde(rename_all = "camelCase")]
    Ended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_seconds: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        participants: Vec<PersonId>,
    },
    #[serde(rename_all = "camelCase")]
    Recording {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_seconds: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Transcript {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub conversation: ConversationId,
    pub author: PersonId,
    pub sent: DateTime<Utc>,
    /// Body as rich text in the provider-neutral markup the engine renders (`docs/architecture.md`:
    /// plain text with `*bold*`, `_italic_`, inline code in backticks, `> quote` and `@mentions`).
    pub body: String,
    /// The root message this replies to (channel threads), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<MessageId>,
    /// A message quoted inline (chats, where replies have no thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quotes: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<PersonId>,
    /// Channel, team, or tag mentions in this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_mentions: Vec<ChannelMention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
    /// Pictures in the message, in the order they appear, shown after its text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
    /// Files and cards, shown after the pictures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub deleted: bool,
    /// Deep link to this message in Teams (when reported by the provider, e.g. channel messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    /// When set, this message is a service-emitted call/meeting system event rather than a user post.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_event: Option<CallEvent>,
}

impl Message {
    /// True when this entry is a service-generated call/meeting event (does not count as unread).
    pub fn is_call_event(&self) -> bool {
        self.call_event.is_some()
    }
}

impl Conversation {
    pub fn is_channel(&self) -> bool {
        matches!(self.kind, ConversationKind::Channel { .. })
    }
    /// The provider's summary says something arrived after the person last read it. False when
    /// the provider gave no summary: then only the messages can tell.
    pub fn looks_unread(&self) -> bool {
        match (self.last_activity, self.last_read_at) {
            (Some(activity), Some(read)) => activity > read,
            (Some(_), None) => self.last_read.is_none(),
            _ => false,
        }
    }

    pub fn team(&self) -> Option<&TeamId> {
        match &self.kind {
            ConversationKind::Channel { team } => Some(team),
            _ => None,
        }
    }
}

/// A file or folder inside a channel's SharePoint files folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelFile {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default)]
    pub folder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_by: Option<String>,
}

/// Channel metadata, members (when permitted), and files fetched on demand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDetails {
    pub conversation: ConversationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub membership_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Person>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members_note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ChannelFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_note: Option<String>,
}

impl ChannelDetails {
    pub fn empty(conversation: ConversationId) -> Self {
        Self {
            conversation,
            description: None,
            membership_type: None,
            web_url: None,
            members: Vec::new(),
            members_note: None,
            files: Vec::new(),
            files_note: None,
        }
    }
}

/// Where "now" comes from. Injected, so behaviour tests and fixtures run on a fixed clock and the
/// web build never reads a system clock it does not have.
pub trait Clock {
    fn now(&self) -> DateTime<Utc>;
}

/// A clock that always says the same time.
#[derive(Clone, Copy, Debug)]
pub struct FixedClock(pub DateTime<Utc>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// Remove control characters (C0, DEL, C1) from single-line text and collapse whitespace.
///
/// Prevents remote names, titles, subjects, and link previews from smuggling terminal escape
/// sequences (ESC, BEL, C1 CSI/OSC) or stray control bytes into the model or UI.
#[must_use]
pub fn clean_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if c.is_control() {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    out
}

/// Remove control characters (C0, DEL, C1) from multi-line text while preserving `\n` and `\t`
/// (normalizing `\r\n` and lone `\r` to `\n`).
#[must_use]
pub fn strip_controls_multiline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}
