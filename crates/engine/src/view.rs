//! The view: everything on screen, with its final wording and order (`ui.inspect` serves it).
//! Front-ends draw it and decide nothing; agents read it to judge what a person would see.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use hallway_model::{Conversation, ConversationId, ConversationKind, ImageId, Message, MessageId, PersonId, Presence};
use hallway_provider::Capability;
use serde::Serialize;
use serde_json::json;

use crate::data::Data;
use crate::ui::{Focus, Ui};
use crate::{State, switcher, time};

/// Messages by one person this close together read as one block.
const GROUP_WITHIN_MINUTES: i64 = 5;
/// Characters of a quoted message shown.
const QUOTE_CHARS: usize = 80;
/// Chats with a message this recent can show in the sidebar without being kept there…
const RECENT_CHAT_DAYS: i64 = 14;
/// …this many of them at most, newest first. Older chats are in the chat history
/// (`browse.open` with kind "chats").
const RECENT_CHATS: usize = 15;
/// Meeting chats from this many days back show under Meetings; older ones are in the history.
const MEETING_DAYS: i64 = 14;
/// Sections that start collapsed; `sidebar.toggleSection` opens them (kept like any other).
pub(crate) const COLLAPSED_AT_FIRST: [&str; 1] = ["meetings"];

/// Whether a sidebar section is collapsed: the person's choice, against how it starts.
pub(crate) fn is_collapsed(ui: &Ui, section: &str) -> bool {
    ui.collapsed.contains(section) != COLLAPSED_AT_FIRST.contains(&section)
}
/// Characters of a last message shown in the chat history.
const PREVIEW_CHARS: usize = 120;
/// Rows of the channel browser in the view at once: the list can be thousands long.
pub(crate) const BROWSER_WINDOW: usize = 50;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    /// The workspace name in the top bar.
    pub workspace: String,
    pub me: Option<String>,
    /// How I show to others: "Available", "Busy"…
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_presence: Option<String>,
    /// Machine-readable availability for painting the presence dot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_presence_kind: Option<Presence>,
    /// Supplemental activity from Teams ("In a meeting", "Presenting"…), when more specific.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_status: Option<String>,
    /// Leading emoji parsed out of `my_status`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_status_emoji: Option<String>,
    /// Human-readable status expiration ("until 3:30 PM"), when set and not yet expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_status_until: Option<String>,
    /// Whether the active provider supports setting status and availability.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_set_status: bool,
    pub focus: Focus,
    pub sidebar: SidebarView,
    pub timeline: Option<TimelineView>,
    pub thread: Option<ThreadView>,
    pub composer: Option<ComposerView>,
    pub quick_switcher: Option<QuickSwitcherView>,
    pub search: Option<SearchView>,
    /// Browsing every channel, to open one or add it to the sidebar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserView>,
    /// The main pane reading unread messages or threads instead of a conversation
    /// (`reader.open`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reader: Option<ReaderView>,
    /// A picture shown big, over everything (`image.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<ImageView>,
    /// A formatted Markdown document shown in the viewer (`document.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<DocumentView>,
    /// Choosing an emoji to react with (`react.pick`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picker: Option<PickerView>,
    /// A person's profile card (`profile.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileView>,
    /// A chat's pinned messages (`pinned.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<PinnedView>,
    /// The status editor modal (`status.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_editor: Option<StatusEditorView>,
    /// The local channel rename modal (`channel.renameOpen`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_rename: Option<ChannelRenameView>,
    /// Channel description, members and files (`channel.details`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_details: Option<ChannelDetailsView>,
    /// One line for the person: what just happened or went wrong.
    pub notice: Option<String>,
    /// Features no provider offers, shown disabled with this reason.
    pub unavailable: Vec<Unavailable>,
    /// How times read: the zone, clock and date order in use, and which of them follow the
    /// system ("auto").
    pub time: TimeView,
    /// Set while the screen shows the copy saved on this computer, before the provider answers:
    /// "Saved copy from 14:02 · connecting…".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    /// The colour theme chosen (`None`: ours, light or dark as the system is), and every theme.
    pub appearance: AppearanceView,
    /// A question waiting for an answer: "Delete this message?" (Enter answers yes, Esc no).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<ConfirmView>,
    /// What notifies, how this front-end shows it, and what it showed lately.
    pub notifications: NotificationsView,
    /// What waits for the person: unread one-to-one messages and mentions elsewhere (the
    /// window title and desktop app icon show it).
    pub badge: usize,
    /// Whether any non-muted sidebar conversation has unread messages (the desktop app icon
    /// shows a subtle dot when this is true and `badge` is 0).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_unread: bool,
    /// Multi-account & authentication state (used by the Sign-In screen, sidebar, and Settings).
    pub account: crate::account::AccountView,
    /// The open Settings modal (`settings.open`; Esc closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<crate::account::SettingsView>,
    /// Calls and meetings preferences and OS launcher status.
    pub calls: CallsView,
    /// Calm floating call/meeting alerts (at most 2 visible, newest/highest-priority first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_alerts: Vec<CallAlertView>,
    /// Additional active call alerts beyond the 2 shown in `call_alerts`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub call_alerts_more: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallsView {
    #[serde(flatten)]
    pub prefs: crate::calls::CallPrefs,
    /// Whether the host OS reported a registered `msteams://` protocol handler.
    pub has_teams_app: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallAlertView {
    pub id: String,
    pub kind: crate::calls::CallAlertKind,
    pub conversation: ConversationId,
    pub title: String,
    pub detail: String,
    pub can_join: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveCallView {
    pub label: String,
    pub can_join: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_meeting: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingCardView {
    pub subject: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallEventView {
    /// `"started"`, `"ended"`, `"recording"`, or `"transcript"`.
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmView {
    pub question: String,
    /// What the message says, so the person knows which one.
    pub detail: String,
    /// The command Enter runs, and the one Esc runs.
    pub yes: String,
    pub no: String,
    pub message: MessageId,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsView {
    #[serde(flatten)]
    pub prefs: crate::notify::NotifyPrefs,
    /// How they are shown here ("desktop notifications", "terminal"); `None` until the front-end says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// Why they can't be shown here, when they can't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// The latest shown, newest last.
    pub recent: Vec<crate::notify::Notification>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceView {
    pub theme: Option<String>,
    pub themes: Vec<ThemeChoice>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeChoice {
    pub id: &'static str,
    pub label: &'static str,
    pub dark: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeView {
    pub zone: String,
    pub hours: time::Hours,
    pub dates: time::Dates,
    /// The settings as chosen; `None` is "auto" (the system's).
    pub chosen: time::TimeChoices,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarView {
    /// Views above the sections ("Threads"), each with what is new in it.
    pub shortcuts: Vec<SidebarShortcut>,
    pub sections: Vec<SidebarSection>,
    /// While the provider is still listing conversations: "Finding channels…".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// A view the sidebar leads with: "Threads", and how many have something new.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarShortcut {
    pub label: String,
    pub new: usize,
    pub command: String,
    pub params: serde_json::Value,
    /// It is open in the main pane.
    pub selected: bool,
}

/// A command a section offers beside its title ("Browse channels").
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionAction {
    pub command: String,
    pub params: serde_json::Value,
    pub label: String,
}

/// A browser (every channel, or every chat): a window of the matching rows around the cursor.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserView {
    pub kind: crate::ui::BrowseKind,
    /// "Browse channels", "Direct messages".
    pub title: String,
    pub query: String,
    pub placeholder: String,
    /// Channels matching the query.
    pub total: usize,
    /// The index (in the whole list) of the first row here.
    pub start: usize,
    pub rows: Vec<BrowserRow>,
    /// "51–100 of 1,234".
    pub position: String,
    pub empty: Option<String>,
    /// While channels are still being listed.
    pub note: Option<String>,
    /// Searching: the results in groups (people, group chats, meetings), each where it starts in
    /// the whole list; Tab and Shift+Tab (`browse.group`) jump between them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ResultGroup>,
    /// The chat history goes back further than listed: what to say, under the list
    /// (`browse.older`, or moving on past the end, lists the next page).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<String>,
}

/// Unread messages by conversation, or the threads the person is in, read where they are.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderView {
    pub kind: crate::ui::ReaderKind,
    /// "Unreads", "Threads".
    pub title: String,
    pub blocks: Vec<ReaderBlock>,
    /// Shown when there is nothing to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One conversation's unread messages, or one thread: what's new in it, marked read or opened
/// from here (`reader.markRead`, `reader.go`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderBlock {
    pub conversation: ConversationId,
    /// The thread's first message, for a thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<MessageId>,
    /// "#general", "Fernando Ojeda".
    pub title: String,
    /// "3 new · 1 mention", "2 new replies", "Draft".
    pub detail: String,
    pub rows: Vec<TimelineRow>,
    /// Unsent draft text, when the reader is listing drafts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// The messages are on their way.
    pub loading: bool,
    pub selected: bool,
}

/// A group of search results.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultGroup {
    /// "People", "Channels", "Group chats", "Meetings".
    pub label: String,
    /// Where it starts in the whole list, and how many it has.
    pub start: usize,
    pub count: usize,
    /// The cursor is in it.
    pub current: bool,
}

/// `groups` as the view shows them, the cursor at `selected`.
fn result_groups(groups: &[(switcher::Group, usize, usize)], selected: usize) -> Vec<ResultGroup> {
    groups
        .iter()
        .map(|(g, start, count)| ResultGroup {
            label: g.label().into(),
            start: *start,
            count: *count,
            current: (*start..start + count).contains(&selected),
        })
        .collect()
}

/// The group a row at `index` starts, if it starts one.
fn starts_group(groups: &[(switcher::Group, usize, usize)], index: usize) -> Option<String> {
    groups.iter().find(|(_, start, _)| *start == index).map(|(g, _, _)| g.label().to_string())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRow {
    /// The group this row starts, when results are grouped: a heading goes above it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Someone to start a chat with (no conversation yet): accepting the row starts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonId>,
    pub conversation: ConversationId,
    /// "#" for channels; for chats, as in the sidebar.
    pub prefix: String,
    pub label: String,
    /// A channel's team; a group chat's people.
    pub detail: Option<String>,
    /// Chats: the newest message, "You: see you then".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Chats: when the newest message came, "Yesterday", "3 Nov".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Avatar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    pub unread: bool,
    pub in_sidebar: bool,
    pub selected: bool,
    /// Threads: the thread's first message, which Enter opens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<MessageId>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarSection {
    pub id: String,
    pub title: String,
    pub collapsed: bool,
    pub rows: Vec<SidebarRow>,
    /// Rows hidden by collapsing.
    pub hidden: usize,
    /// Conversations with unread messages in this section.
    pub unread: usize,
    /// Shown when the section has no conversations.
    pub empty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<SectionAction>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarRow {
    pub conversation: ConversationId,
    /// "#" for channels, a presence dot for people, "+" for group chats.
    pub prefix: String,
    pub label: String,
    pub detail: Option<String>,
    pub unread: usize,
    pub mentions: usize,
    /// False when `unread` is only a guess of 0: the provider gave no summary and the messages
    /// have not been loaded (channels until opened, with Microsoft Graph).
    pub unread_known: bool,
    pub selected: bool,
    pub muted: bool,
    /// True when the conversation (or one of its threads) has an unsent draft.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_draft: bool,
    /// True when this channel has a local custom display name set by the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom_name: bool,
    /// The whole name, for hover and screen readers: "Leadership › General".
    pub full_name: String,
    /// The other person in a one-to-one chat: their picture (or initials) and availability.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Avatar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    /// Semantic icon id for desktop vector rendering ("presenting", "call", "meeting", …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_icon: Option<String>,
    /// Leading emoji from the person's active status (direct chats), for a compact badge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_emoji: Option<String>,
    /// Full active status text (with expiry when set) for hover tooltip and screen readers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    /// True when this row represents a Teams meeting chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meeting: bool,
    /// True when an active call is observed in this conversation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active_call: bool,
    /// True when the active call or meeting has a join link that can be launched directly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active_call_can_join: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineView {
    pub conversation: ConversationId,
    pub title: String,
    pub subtitle: Option<String>,
    /// For one-to-one direct chats: structured person info so front-ends can draw crisp presence
    /// badges and status icons matching the sidebar instead of text glyphs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_avatar: Option<Avatar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_presence: Option<Presence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_emoji: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    /// The other person's custom status message (if set), separate from live Teams activity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_status: Option<String>,
    pub rows: Vec<TimelineRow>,
    /// Nothing to show yet: the messages are on their way (kept ones show meanwhile).
    pub loading: bool,
    /// Earlier messages exist that haven't loaded (scrolling to the top loads them).
    pub more: bool,
    /// Earlier messages are on their way.
    pub loading_older: bool,
    /// For a meeting's chat: the link that joins the meeting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting: Option<String>,
    /// Live call currently observed in this conversation (when `callStarted` arrived without `callEnded`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_call: Option<ActiveCallView>,
    /// Whether the header offers a Call action (rings DM/group in Teams, or starts & joins a channel meeting).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_call: bool,
    /// Whether the header offers a Meet action (posts a Join Meeting card without auto-joining).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_meet: bool,
    /// Label for the header call button (`"Call"` for chats, `"Meet now"` for channels).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub call_label: String,
    /// Whether this conversation is muted (no notifications, not bold).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// True for a direct, group, or meeting chat (false for a team channel).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_chat: bool,
    /// Number of pinned messages in this chat (shown as a button in the header when > 0).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pinned_count: usize,
    /// Shown when there are no messages.
    pub empty: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A person's profile card (`profile.open`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileView {
    pub person: PersonId,
    pub name: String,
    pub avatar: Avatar,
    pub presence: Presence,
    pub presence_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub office_location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub loading: bool,
    pub is_me: bool,
    pub can_message: bool,
    pub can_call: bool,
}

/// One member shown inside [`ChannelDetailsView`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMemberRow {
    pub id: PersonId,
    pub name: String,
    pub presence: Presence,
    pub presence_dot: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_emoji: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_text: Option<String>,
}

/// Channel description, members and files (`channel.details`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDetailsView {
    pub conversation: ConversationId,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub membership: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    pub loading: bool,
    pub members: Vec<ChannelMemberRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members_note: Option<String>,
    pub files: Vec<hallway_model::ChannelFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_note: Option<String>,
}

/// A chat's pinned messages (`pinned.open`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedView {
    pub conversation: ConversationId,
    pub title: String,
    pub items: Vec<MessageRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty: Option<String>,
}

/// The open status modal (`status.open`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRenameView {
    pub conversation: ConversationId,
    /// Original Teams name (`"Team › Channel"`).
    pub original: String,
    /// Draft custom name currently in the input box.
    pub text: String,
    /// Whether this channel currently has a custom local name saved.
    pub has_custom: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusEditorView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    pub text: String,
    pub chars: usize,
    pub max_chars: usize,
    pub expiry: String,
    pub expiries: Vec<StatusExpiryChoice>,
    pub availability: String,
    pub availabilities: Vec<StatusPresenceChoice>,
    pub presets: Vec<StatusPresetRow>,
    pub has_active_status: bool,
    pub can_save_preset: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusExpiryChoice {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusPresenceChoice {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusPresetRow {
    pub id: String,
    pub group: String,
    pub emoji: String,
    pub text: String,
    pub expiry_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    pub custom: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TimelineRow {
    /// The start of a day; `new` when the "new" line falls here too (one rule, not two).
    Day {
        label: String,
        new: bool,
    },
    New {
        label: String,
    },
    Message(Box<MessageRow>),
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageRow {
    pub id: MessageId,
    pub author: String,
    /// Semantic icon id for desktop vector rendering of the author's active status/activity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_status_icon: Option<String>,
    /// Leading emoji of the author's active status (if any), for a compact inline badge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_status_emoji: Option<String>,
    /// Full active status text (and expiry) of the author for hover tooltips.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_status: Option<String>,
    pub time: String,
    /// Full date and time for tooltips (e.g. "Saturday, November 28, 2026 at 3:04 PM").
    pub full_time: String,
    pub body: String,
    /// Same author shortly after their previous message: drawn without the author line.
    pub continuation: bool,
    pub edited: bool,
    pub pending: bool,
    pub failed: Option<String>,
    /// I sent it: I can edit it (`chat.edit`) and delete it (`chat.delete`).
    pub mine: bool,
    /// "Saving…" while an edit is on its way, "Deleting…" while a deletion is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    pub mentions_me: bool,
    /// The names of the people mentioned, so a front-end can mark `@Name` in the body exactly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
    pub reactions: Vec<ReactionView>,
    /// Who wrote it, as a picture: their photo once ready, else their initials.
    pub avatar: Avatar,
    /// A link in the text that joins a meeting (`meeting.join`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting: Option<String>,
    /// Structured meeting card when the message carries a Teams meeting link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_card: Option<MeetingCardView>,
    /// Structured inline system call event (started / ended / recording / transcript).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_event: Option<CallEventView>,
    /// Files and cards, after the pictures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<hallway_model::Attachment>,
    /// Formatted Markdown previews for attached `.md` files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<DocumentPreviewView>,
    /// Rich previews resolved for Microsoft links in the body (SharePoint/OneDrive docs, linked Teams messages).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<LinkPreviewView>,
    /// Pictures, shown after the body (docs/images.md).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageView>,
    pub thread: Option<ThreadSummary>,
    pub quote: Option<String>,
    pub selected: bool,
    /// What can be done with it, as buttons on the message (on hover, or once selected): add a
    /// reaction, reply, edit, mark unread, delete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<MessageAction>,
}

/// Something to do with a message: its label, the command and its parameters, and its key.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageAction {
    pub label: String,
    pub command: String,
    pub params: serde_json::Value,
    /// The key that does it once the message is selected, for the button's hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// The emoji picker: what is typed, and the emoji found, `columns` to a row.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerView {
    pub query: String,
    pub items: Vec<PickerItem>,
    /// Emoji to a row: Up and Down move this many.
    pub columns: usize,
    /// How many of the first items are the recent ones (none while searching).
    pub recent: usize,
    pub empty: Option<String>,
    /// The skin tone chosen (`emoji.skinTone`), an index into `tones`.
    pub tone: u8,
    /// A hand in each skin tone, the default first, to choose one by.
    pub tones: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerItem {
    pub emoji: String,
    /// What it is called, for screen readers and hover.
    pub name: String,
    /// The name typed for it: `:thumbsup:`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The group it shows in: "Recent", "Frequently used", "Smileys & Emotion"…
    pub group: String,
    pub selected: bool,
}

/// Emoji to a row in the picker.
pub const PICKER_COLUMNS: usize = 8;

/// The emoji the picker offers, each with the group it shows in: the recent ones, then the
/// popular ones and the rest, or those the query finds.
pub(crate) fn picker_items(state: &State) -> Vec<(&'static crate::emoji::Emoji, &'static str)> {
    let query = state.ui.picker.as_ref().map(|p| p.query.as_str()).unwrap_or_default();
    if !query.trim().is_empty() {
        return crate::emoji::find(query).into_iter().map(|e| (e, "Found")).collect();
    }
    let mut recent: Vec<&'static crate::emoji::Emoji> = Vec::new();
    for e in state.ui.recent_emoji.iter().filter_map(|e| crate::emoji::lookup(e)) {
        // The same emoji used in two tones is one recent emoji.
        if !recent.iter().any(|r| std::ptr::eq(*r, e)) {
            recent.push(e);
        }
    }
    let heading = |e: &'static crate::emoji::Emoji| if crate::emoji::popular(e) { crate::emoji::POPULAR_HEADING } else { e.category() };
    let rest = crate::emoji::all().filter(|e| !recent.iter().any(|r| std::ptr::eq(*r, *e))).map(|e| (e, heading(e)));
    recent.iter().map(|e| (*e, "Recent")).chain(rest).collect()
}

fn picker(state: &State) -> Option<PickerView> {
    let p = state.ui.picker.as_ref()?;
    let items = picker_items(state);
    let selected = p.selected.min(items.len().saturating_sub(1));
    let recent = items.iter().take_while(|(_, h)| *h == "Recent").count();
    Some(PickerView {
        query: p.query.clone(),
        empty: items.is_empty().then(|| format!("No emoji found for \"{}\".", p.query)),
        items: items
            .into_iter()
            .enumerate()
            .map(|(i, (e, group))| PickerItem {
                emoji: e.toned(state.ui.skin_tone),
                name: e.description.to_string(),
                code: crate::emoji::code(e),
                group: group.to_string(),
                selected: i == selected,
            })
            .collect(),
        columns: PICKER_COLUMNS,
        recent,
        tone: state.ui.skin_tone,
        tones: crate::emoji::tone_samples(),
    })
}

/// Availability in words.
pub(crate) fn presence_word(p: Presence) -> &'static str {
    match p {
        Presence::Available => "Available",
        Presence::Away => "Away",
        Presence::BeRightBack => "Be right back",
        Presence::Busy => "Busy",
        Presence::DoNotDisturb => "Do not disturb",
        Presence::Offline => "Offline",
        Presence::Unknown => "Availability unknown",
    }
}

/// Active (non-expired) status of `person`: `(leading_emoji, full_text, until_label)`.
fn active_status(person: &hallway_model::Person, now: DateTime<Utc>, local: &time::Local) -> Option<(Option<String>, String, Option<String>)> {
    if person.status_expires_at.is_some_and(|t| t <= now) {
        return None;
    }
    let raw = person.status_text.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let (emoji, _) = crate::status::split(raw);
    let until = person.status_expires_at.and_then(|u| crate::status::format_until(u, now, local));
    Some((emoji, raw.to_string(), until))
}

fn format_status_tooltip(full: &str, until: Option<&str>) -> String {
    match until {
        Some(u) => format!("{full} · {u}"),
        None => full.to_string(),
    }
}

/// Semantic icon id + emoji fallback for a live Teams presence activity.
fn activity_icon(activity: &str) -> Option<(&'static str, &'static str)> {
    match activity {
        "Presenting" => Some(("presenting", "💻")),
        "In a call" => Some(("call", "📞")),
        "In a meeting" => Some(("meeting", "📅")),
        "Focusing" => Some(("focus", "🎧")),
        "Urgent interruptions only" => Some(("urgent", "🔔")),
        "Out of office" => Some(("ooo", "🌴")),
        _ => None,
    }
}

/// Infer a semantic icon id + emoji fallback when someone wrote a plain-text custom status.
fn inferred_status_icon(text: &str) -> (&'static str, &'static str) {
    let lower = text.to_ascii_lowercase();
    if lower.contains("present") || lower.contains("screen shar") || lower.contains("demo") {
        ("presenting", "💻")
    } else if lower.contains("on a call") || lower.contains("in a call") || lower.contains("phone") || lower.contains("calling") {
        ("call", "📞")
    } else if lower.contains("meeting") || lower.contains("standup") || lower.contains("sync") {
        ("meeting", "📅")
    } else if lower.contains("focus") || lower.contains("heads down") || lower.contains("deep work") || lower.contains("coding") {
        ("focus", "🎧")
    } else if lower.contains("lunch") || lower.contains("dinner") || lower.contains("eating") || lower.contains("breakfast") {
        ("lunch", "🍲")
    } else if lower.contains("coffee") || lower.contains("tea") || lower.contains("break") {
        ("coffee", "☕")
    } else if lower.contains("out of office")
        || lower.contains("ooo")
        || lower.contains("vacation")
        || lower.contains("pto")
        || lower.contains("holiday")
    {
        ("ooo", "🌴")
    } else if lower.contains("remote") || lower.contains("from home") || lower.contains("wfh") {
        ("remote", "🏡")
    } else if lower.contains("sick") || lower.contains("doctor") || lower.contains("dentist") {
        ("sick", "🤒")
    } else if lower.contains("commut") || lower.contains("driving") || lower.contains("transit") || lower.contains("travel") {
        ("commuting", "🚗")
    } else if lower.contains("right back") || lower.contains("brb") {
        ("brb", "⏳")
    } else {
        ("note", "💬")
    }
}

struct StatusBadge {
    icon: Option<String>,
    emoji: String,
    text: String,
}

/// Icon and tooltip shown to the right of `person`'s name: prefers their active custom status
/// (using their chosen emoji, or a crisp semantic vector icon when plain text), falling back to
/// their live Teams activity ("Presenting", "In a call", "In a meeting", "Focusing", "Out of office", …).
fn status_badge(person: &hallway_model::Person, now: DateTime<Utc>, local: &time::Local) -> Option<StatusBadge> {
    if let Some((emoji, full, until)) = active_status(person, now, local) {
        let tip = format_status_tooltip(&full, until.as_deref());
        return Some(match emoji {
            Some(e) => StatusBadge { icon: None, emoji: e, text: tip },
            None => {
                let (id, fallback) = inferred_status_icon(&full);
                StatusBadge { icon: Some(id.to_string()), emoji: fallback.to_string(), text: tip }
            }
        });
    }
    let act = person.activity.as_deref()?;
    let (id, fallback) = activity_icon(act)?;
    Some(StatusBadge { icon: Some(id.to_string()), emoji: fallback.to_string(), text: act.to_string() })
}

/// A person shown as a picture.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Avatar {
    /// One or two letters from their name, for when there is no photo.
    pub initials: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo: Option<ImageId>,
}

fn initials(name: &str) -> String {
    let mut words = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let first = words.next();
    let last = words.next_back();
    first.into_iter().chain(last).flat_map(char::to_uppercase).collect()
}

/// A picture as a person meets it: what it shows, and whether it can be seen yet.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageView {
    pub id: ImageId,
    /// The sender's description, or "Image".
    pub alt: String,
    /// Whether `alt` is the sender's own words.
    pub described: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Where its file is, when it was attached as a file: right-click (or Shift+O) opens it there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// A picture of the file at `link` (its first page), shown with the file; `alt` is the
    /// file's name.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
    #[serde(flatten)]
    pub state: ImageState,
}

/// A resolved link preview card shown under a message.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkPreviewView {
    pub url: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
}

/// Inline formatted Markdown preview for an attached `.md` file.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPreviewView {
    pub url: String,
    pub title: String,
    pub markdown: String,
}

/// A full Markdown document shown in the viewer modal (`document.open`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentView {
    pub url: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    pub loading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether a picture can be drawn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum ImageState {
    /// Asked for; not here yet.
    Loading,
    /// Ready to draw (`Session::image`), at this size in pixels.
    Ready { pixels: [u32; 2] },
    /// The provider or the decoder refused it, and why.
    Failed { reason: String },
    /// No provider can fetch it, and why.
    Unavailable { reason: String },
}

impl ImageView {
    /// What a screen reader says, and what text-only front-ends draw: "Image: build graph (not shown: …)".
    pub fn label(&self) -> String {
        let what = if self.preview {
            format!("Preview of {}", self.alt)
        } else if self.described {
            format!("Image: {}", self.alt)
        } else {
            self.alt.clone()
        };
        match &self.state {
            ImageState::Ready { .. } => what,
            ImageState::Loading => format!("{what} (loading)"),
            ImageState::Failed { reason } => format!("{what} (couldn't load: {reason})"),
            ImageState::Unavailable { reason } => format!("{what} ({reason})"),
        }
    }
}

/// Why pictures can't be shown when the provider can't fetch them.
const IMAGES_UNSUPPORTED: &str = "this account's provider can't fetch pictures";

/// A picture as the view shows it.
/// Group standard reactions that share a base emoji (differing only by skin tone) into a single
/// pill showing every distinct tone and their combined count; custom reactions stay distinct.
fn reactions_view(data: &crate::data::Data, list: &[hallway_model::Reaction]) -> Vec<ReactionView> {
    let me = data.me.as_ref();
    let mut keys: Vec<String> = Vec::new();
    let mut out: Vec<ReactionView> = Vec::new();
    for r in list {
        let is_mine = me.is_some_and(|me| r.by.contains(me));
        if r.custom {
            out.push(ReactionView {
                emoji: r.emoji.clone(),
                variants: Vec::new(),
                count: r.by.len(),
                mine: is_mine,
                custom: true,
                picture: r.image.clone().filter(|i| matches!(data.images.get(i), Some(crate::data::Pic::Ready(_)))),
            });
            keys.push(String::new());
            continue;
        }
        let key = crate::emoji::bare(&r.emoji);
        match keys.iter().position(|k| !k.is_empty() && *k == key) {
            Some(i) => {
                let rv = &mut out[i];
                rv.count += r.by.len();
                if rv.variants.is_empty() {
                    rv.variants.push(rv.emoji.clone());
                }
                if !rv.variants.contains(&r.emoji) {
                    rv.variants.push(r.emoji.clone());
                }
                if is_mine {
                    rv.mine = true;
                    rv.emoji.clone_from(&r.emoji);
                }
            }
            None => {
                keys.push(key);
                out.push(ReactionView {
                    emoji: r.emoji.clone(),
                    variants: Vec::new(),
                    count: r.by.len(),
                    mine: is_mine,
                    custom: false,
                    picture: None,
                });
            }
        }
    }
    for rv in &mut out {
        if rv.variants.len() > 1 {
            rv.variants.sort_by_key(|e| crate::emoji::tone_rank(e));
        } else {
            rv.variants.clear();
        }
    }
    out
}

/// Fill in missing file sizes on `Attachment::File` from resolved SharePoint/OneDrive previews.
fn enrich_attachments(data: &crate::data::Data, list: &[hallway_model::Attachment]) -> Vec<hallway_model::Attachment> {
    list.iter()
        .map(|a| match a {
            hallway_model::Attachment::File { name, url, size: None } => {
                let resolved = match data.previews.get(url) {
                    Some(crate::data::PreviewState::Ready(p)) => p.size,
                    _ => None,
                };
                hallway_model::Attachment::File { name: name.clone(), url: url.clone(), size: resolved }
            }
            other => other.clone(),
        })
        .collect()
}

/// Resolved link previews for links pasted in `m.body` (excluding URLs already shown as file
/// attachments, and external links when external previews are turned off).
fn link_previews(state: &State, m: &Message) -> Vec<LinkPreviewView> {
    let data = &state.data;
    let external = !state.ui.external_previews_off;
    let mut seen: Vec<String> = m
        .attachments
        .iter()
        .filter_map(|a| match a {
            hallway_model::Attachment::File { url, .. } => Some(url.clone()),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for url in crate::markup::links(&m.body) {
        if out.len() >= 3 || seen.contains(&url) || crate::data::is_channel_link(&url) {
            continue;
        }
        if !external && !crate::data::is_microsoft_preview_url(&url) {
            continue;
        }
        if let Some(crate::data::PreviewState::Ready(p)) = data.previews.get(&url) {
            seen.push(url);
            let image = p
                .image
                .as_ref()
                .map(|i| image_view(data, i))
                .filter(|i| !matches!(i.state, ImageState::Failed { .. } | ImageState::Unavailable { .. }));
            out.push(LinkPreviewView {
                url: p.url.clone(),
                title: p.title.clone(),
                subtitle: p.subtitle.clone(),
                site: p.site.clone(),
                image,
                markdown: p.markdown.clone(),
            });
        }
    }
    out
}

/// Resolved Markdown previews for attached `.md` files on `m`.
fn attachment_documents(data: &Data, m: &Message) -> Vec<DocumentPreviewView> {
    let mut out = Vec::new();
    for a in &m.attachments {
        let hallway_model::Attachment::File { name, url, .. } = a else { continue };
        if let Some(crate::data::PreviewState::Ready(p)) = data.previews.get(url)
            && let Some(markdown) = &p.markdown
        {
            out.push(DocumentPreviewView { url: url.clone(), title: name.clone(), markdown: markdown.clone() });
        }
    }
    out
}

fn document_view(state: &State) -> Option<DocumentView> {
    let (url, fallback_title, _) = state.ui.document.as_ref()?;
    match state.data.previews.get(url) {
        Some(crate::data::PreviewState::Ready(p)) => Some(DocumentView {
            url: url.clone(),
            title: if p.title.is_empty() { fallback_title.clone() } else { p.title.clone() },
            subtitle: p.subtitle.clone(),
            markdown: p.markdown.clone(),
            loading: false,
            error: p
                .markdown
                .is_none()
                .then(|| p.markdown_error.clone().unwrap_or_else(|| "Markdown preview isn't available for this file.".to_string())),
        }),
        Some(crate::data::PreviewState::Loading) => {
            Some(DocumentView { url: url.clone(), title: fallback_title.clone(), subtitle: None, markdown: None, loading: true, error: None })
        }
        Some(crate::data::PreviewState::Failed) | None => Some(DocumentView {
            url: url.clone(),
            title: fallback_title.clone(),
            subtitle: None,
            markdown: None,
            loading: false,
            error: Some("Couldn't load the Markdown preview for this file.".to_string()),
        }),
    }
}

fn image_view(data: &crate::data::Data, i: &hallway_model::ImageRef) -> ImageView {
    ImageView {
        id: i.id.clone(),
        alt: i.alt.clone().unwrap_or_else(|| "Image".into()),
        described: i.alt.is_some(),
        width: i.width,
        height: i.height,
        link: i.link.clone(),
        preview: i.preview,
        state: image_state(data, &i.id),
    }
}

fn image_state(data: &crate::data::Data, id: &ImageId) -> ImageState {
    use crate::data::Pic;
    match data.images.get(id) {
        Some(Pic::Ready(p)) => ImageState::Ready { pixels: [p.width, p.height] },
        Some(Pic::Failed(reason)) => ImageState::Failed { reason: reason.clone() },
        _ if !data.has(Capability::Images) => ImageState::Unavailable { reason: IMAGES_UNSUPPORTED.into() },
        // Not asked for yet: the next settle asks, when the message is near the bottom.
        _ => ImageState::Loading,
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionView {
    /// The emoji (for a grouped multi-tone pill: your reacted tone if `mine`, else the first).
    /// For one of the organisation's own, its name as `:name:`.
    pub emoji: String,
    /// Distinct skin-tone variants present in this grouped pill (ordered default → darkest), set
    /// only when more than one skin tone was used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
    pub count: usize,
    pub mine: bool,
    /// One of the organisation's own emoji: shown, but not added or taken back from here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
    /// Its picture, once ready to draw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<ImageId>,
}

impl ReactionView {
    /// Emoji text drawn on the reaction pill: every distinct skin tone when grouped (`👍👍🏻👍🏽`),
    /// otherwise `emoji`.
    pub fn display_emoji(&self) -> String {
        if self.variants.is_empty() { self.emoji.clone() } else { self.variants.join("") }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    pub replies: usize,
    /// "3 replies".
    pub label: String,
    pub last_reply: String,
    pub people: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadView {
    pub title: String,
    pub subtitle: String,
    pub root: MessageRow,
    pub replies: Vec<TimelineRow>,
    pub composer: ComposerView,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_meet: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedAttachmentView {
    pub id: String,
    pub name: String,
    pub size: String,
    /// Synthetic image id in `Session::image(...)` when a thumbnail preview is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_image: Option<ImageId>,
    /// True when this image will go inline via Graph `hostedContents`; false for file uploads.
    pub inline_image: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerView {
    /// The placeholder: "Message #general".
    pub target: String,
    pub draft: String,
    /// Cursor position in UTF-8 bytes inside `draft`.
    pub cursor: usize,
    /// Selection anchor in UTF-8 bytes when text is selected (`anchor != cursor`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<usize>,
    /// Whether the formatting toolbar is expanded (true by default when focused unless hidden via `Aa`).
    pub toolbar: bool,
    /// Formatting active at the cursor, for highlighting toolbar controls.
    pub active_formats: crate::composer::ActiveFormats,
    /// Files and images staged to go out with the message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<StagedAttachmentView>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub quoting: Option<String>,
    pub can_send: bool,
    pub reason: Option<String>,
    pub focused: bool,
    /// Editing a message I sent: Enter saves, Esc keeps it as it was.
    pub editing: bool,
    /// For a draft starting with `/`: the matching slash commands, or how to use the one typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Emoji for the `:name` being typed (`composer.complete` puts one in its place).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<EmojiSuggestion>,
    /// People suggested for the `@name` being typed (`composer.complete` puts one in its place).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mention_suggestions: Vec<MentionSuggestion>,
    /// Channels suggested for the `#name` being typed (`composer.complete` puts one in its place).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_suggestions: Vec<ChannelSuggestion>,
    /// Accepted `@mentions` and `#channels` in the draft, for highlighting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
}

/// An emoji suggested while its `:name` is typed.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmojiSuggestion {
    pub emoji: String,
    /// The name that matched, as typed: `:thumbsup:`.
    pub code: String,
    pub selected: bool,
}

/// A person suggested while `@name` is typed.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionSuggestion {
    pub person: PersonId,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub presence: Presence,
    pub selected: bool,
}

/// A channel suggested while `#name` is typed.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSuggestion {
    pub conversation: ConversationId,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// True when targeting the current channel (notifies everyone in it); false links to open it.
    pub notify: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedPerson {
    pub id: PersonId,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickSwitcherView {
    pub query: String,
    pub placeholder: String,
    pub results: Vec<SwitcherResult>,
    pub empty: Option<String>,
    /// While channels are still being listed: results may be missing some.
    pub note: Option<String>,
    /// The results in groups (people, channels, group chats, meetings) once something is typed;
    /// Tab and Shift+Tab (`quickSwitch.group`) jump between them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ResultGroup>,
    /// People picked so far for a new (group) chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picked: Vec<PickedPerson>,
    /// Whether the provider supports starting new (group) chats.
    #[serde(default)]
    pub can_group_chat: bool,
}

/// The search panel.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchView {
    pub query: String,
    pub placeholder: String,
    /// How to narrow a search, shown under the field.
    pub hint: String,
    pub results: Vec<SearchResult>,
    /// Waiting for the provider's results (loaded messages already show).
    pub loading: bool,
    /// What Enter does now: "search" (ask the provider) or "open" (go to the result).
    pub enter: String,
    pub empty: Option<String>,
    /// Said when results come only from loaded messages, or modifiers were not understood.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub conversation: ConversationId,
    pub message: MessageId,
    /// Where: "#general · Platform", or the chat's name.
    pub place: String,
    pub author: String,
    pub when: String,
    pub text: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitcherResult {
    /// The group this result starts, when results are grouped: a heading goes above it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Someone to start a chat with (no conversation yet): accepting the result starts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonId>,
    /// Person id when this row can be added to a new group chat (`quickSwitch.pick`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pickable: Option<PersonId>,
    pub conversation: ConversationId,
    pub prefix: String,
    pub label: String,
    pub detail: Option<String>,
    pub unread: usize,
    pub mentions: usize,
    pub unread_known: bool,
    pub selected: bool,
    /// Opening it adds it to the sidebar when false.
    pub in_sidebar: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unavailable {
    pub capability: String,
    pub feature: String,
    pub reason: String,
}

/// How times read for the person: their choices, "auto" filled from the system.
pub(crate) fn local(ui: &Ui) -> time::Local {
    ui.time.resolve(&ui.system_time)
}

fn presence_dot(p: Presence) -> &'static str {
    match p {
        Presence::Available => "●",
        Presence::DoNotDisturb | Presence::Busy => "⊘",
        Presence::Away | Presence::BeRightBack => "◐",
        Presence::Offline | Presence::Unknown => "○",
    }
}

fn first_name(full: &str) -> &str {
    full.split_whitespace().next().unwrap_or(full)
}

/// Normalize a channel or team name into lowercase `#channel-name-convention`:
/// e.g. `"Technology - Leadership"` -> `"technology-leadership"`.
/// Falls back to the trimmed original when no alphanumeric characters exist (e.g. emoji-only).
pub(crate) fn channel_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut dash = false;
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2019}') {
            continue;
        }
        if ch.is_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            dash = true;
        }
    }
    if out.is_empty() { raw.trim().to_string() } else { out }
}

/// A channel's whole name, "Leadership › General"; other conversations' label.
pub(crate) fn full_name(data: &Data, c: &Conversation) -> String {
    match &c.kind {
        ConversationKind::Channel { team } => {
            let name = c.name.clone().unwrap_or_else(|| "channel".into());
            data.teams.get(team).map_or(name.clone(), |t| format!("{} › {name}", t.name))
        }
        _ => conversation_label(data, c, false).1,
    }
}

/// Disambiguated channel name used whenever two channels share the same base name:
/// lowercase `team:channel-name` when channel slugs are on, or `Team › Channel` when off.
pub(crate) fn disambiguated_channel_label(data: &Data, c: &Conversation, slug: bool) -> String {
    let full = full_name(data, c);
    if let ConversationKind::Channel { team } = &c.kind {
        if slug {
            let ch = c.name.as_deref().unwrap_or("channel");
            data.teams.get(team).map_or_else(|| channel_slug(&full), |t| format!("{}:{}", channel_slug(&t.name), channel_slug(ch)))
        } else {
            full
        }
    } else {
        full
    }
}

/// (prefix, label, detail) of a conversation, respecting local channel renames and channel slug
/// preferences.
pub(crate) fn conversation_label_for(state: &State, c: &Conversation) -> (String, String, Option<String>) {
    if c.is_channel()
        && let Some(custom) = state.ui.channel_names.get(&c.id)
    {
        return ("#".into(), custom.clone(), Some(full_name(&state.data, c)));
    }
    conversation_label(&state.data, c, !state.ui.channel_slugs_off)
}

/// (prefix, label, detail) of a conversation, as the sidebar and the switcher show it.
pub(crate) fn conversation_label(data: &Data, c: &Conversation, slug_channels: bool) -> (String, String, Option<String>) {
    let others: Vec<_> = c.members.iter().filter(|m| data.me.as_ref() != Some(*m)).collect();
    match &c.kind {
        ConversationKind::Channel { team } => {
            let team = data.teams.get(team).map(|t| t.name.clone());
            let name = c.name.clone().unwrap_or_else(|| "channel".into());
            let fmt = |s: &str| if slug_channels { channel_slug(s) } else { s.to_string() };
            // A team's main channel goes by the team's name; the detail says where it is.
            match team {
                Some(team) if c.primary => ("#".into(), fmt(&team), Some(format!("{team} › {name}"))),
                team => ("#".into(), fmt(&name), team),
            }
        }
        ConversationKind::Direct => {
            let other = others.first().and_then(|p| data.people.get(*p));
            match other {
                Some(p) => (presence_dot(p.presence).into(), p.display_name.clone(), p.status_text.clone()),
                None => {
                    let fallback = c.name.clone().or_else(|| {
                        data.messages(&c.id)
                            .iter()
                            .rev()
                            .find(|m| data.me.as_ref() != Some(&m.author))
                            .and_then(|m| data.people.get(&m.author))
                            .map(|p| p.display_name.clone())
                    });
                    ("○".into(), fallback.unwrap_or_else(|| "Just you".into()), None)
                }
            }
        }
        ConversationKind::Group => {
            let label = c.name.clone().unwrap_or_else(|| {
                let names: Vec<String> = others.iter().take(3).map(|p| first_name(&data.person_name(p)).to_string()).collect();
                let extra = others.len().saturating_sub(3);
                if extra > 0 { format!("{} +{extra}", names.join(", ")) } else { names.join(", ") }
            });
            ("+".into(), label, Some(if c.members.len() == 1 { "just you".to_string() } else { format!("{} people", c.members.len()) }))
        }
    }
}

struct Sections {
    starred: Vec<ConversationId>,
    custom: Vec<(String, String, Vec<ConversationId>)>,
    channels: Vec<ConversationId>,
    direct: Vec<ConversationId>,
    meetings: Vec<ConversationId>,
}

/// Whether the person put `id` in the sidebar themselves: starred, in a section of their own,
/// or a channel they added (by opening it). A chat opened isn't kept: it counts as recent
/// activity (`Ui::touched`) and ages out with the other chats, unless starred.
pub(crate) fn kept(state: &State, id: &ConversationId) -> bool {
    let ui = &state.ui;
    let added = ui.sidebar.contains(id) && state.data.conversation(id).is_none_or(Conversation::is_channel);
    ui.starred.contains(id) || added || ui.sections.iter().any(|s| s.members.contains(id))
}

/// When a chat was last active: its newest message, or the person opening it, whichever is later.
fn chat_activity(state: &State, id: &ConversationId) -> Option<DateTime<Utc>> {
    state.data.last_activity(id).max(state.ui.touched.get(id).copied())
}

/// The chats the sidebar shows without the person keeping them there: unread ones, and the
/// newest few from the last week, unless taken out since their last message.
pub(crate) fn current_chats(state: &State) -> HashSet<ConversationId> {
    let data = &state.data;
    let ui = &state.ui;
    let mut chats: Vec<(&Conversation, Option<DateTime<Utc>>)> = data
        .conversations
        .iter()
        .filter(|c| !c.is_channel() && !c.meeting)
        .map(|c| (c, chat_activity(state, &c.id)))
        .filter(|(c, activity)| ui.hidden.get(&c.id).is_none_or(|at| activity.is_some_and(|a| a > *at)))
        .collect();
    chats.sort_by_key(|(c, activity)| (std::cmp::Reverse(*activity), c.id.clone()));
    let mut out = HashSet::new();
    let mut recent = 0;
    for (c, activity) in chats {
        if data.seems_unread(c, state.now) {
            out.insert(c.id.clone());
        } else if recent < RECENT_CHATS && activity.is_some_and(|a| state.now - a < Duration::days(RECENT_CHAT_DAYS)) {
            recent += 1;
            out.insert(c.id.clone());
        }
    }
    out
}

/// How early before scheduled start an empty upcoming meeting appears in the sidebar.
const IMMINENT_MEETING_AHEAD_MINUTES: i64 = 15;
/// Brief grace window past scheduled start so an empty meeting doesn't vanish at `:00` before
/// its `callStarted` event or first comment arrives.
const IMMINENT_MEETING_GRACE_MINUTES: i64 = 10;

/// The single soonest empty scheduled meeting within `[now - 10m, now + 15m]` that hasn't been
/// hidden, so the sidebar shows at most one empty upcoming meeting ahead of time.
fn next_imminent_empty_meeting(state: &State) -> Option<ConversationId> {
    let earliest = state.now - Duration::minutes(IMMINENT_MEETING_GRACE_MINUTES);
    let latest = state.now + Duration::minutes(IMMINENT_MEETING_AHEAD_MINUTES);
    state
        .data
        .conversations
        .iter()
        .filter(|c| c.meeting && !state.data.transient.contains(&c.id))
        .filter(|c| !state.ui.calls.active.contains_key(&c.id))
        .filter(|c| state.data.last_message_activity(&c.id).is_none() && !state.ui.touched.contains_key(&c.id))
        .filter(|c| !state.ui.hidden.contains_key(&c.id))
        .filter_map(|c| c.meeting_at.filter(|t| *t >= earliest && *t <= latest).map(|t| (t, &c.id)))
        .min_by(|(ta, ida), (tb, idb)| ta.cmp(tb).then_with(|| ida.cmp(idb)))
        .map(|(_, id)| id.clone())
}

/// Whether a conversation shows in the sidebar: kept there, open, or one of the current chats
/// (`current_chats`, worked out once by the caller).
pub(crate) fn shown_in_sidebar(state: &State, c: &Conversation, current: &HashSet<ConversationId>) -> bool {
    let next_empty = c.meeting.then(|| next_imminent_empty_meeting(state)).flatten();
    shown_in_sidebar_with(state, c, current, next_empty.as_ref())
}

fn shown_in_sidebar_with(state: &State, c: &Conversation, current: &HashSet<ConversationId>, next_empty: Option<&ConversationId>) -> bool {
    if state.data.transient.contains(&c.id) {
        return false;
    }
    kept(state, &c.id) || state.ui.selected.as_ref() == Some(&c.id) || current.contains(&c.id) || current_meeting(state, c, next_empty)
}

/// A meeting chat the Meetings section shows by itself (unless removed since its last message):
/// - live right now (`active_call`),
/// - unread,
/// - has recent chat/comment activity (or was recently opened) in the last two weeks, or
/// - is the single next empty upcoming meeting within 15 minutes of starting.
fn current_meeting(state: &State, c: &Conversation, next_empty: Option<&ConversationId>) -> bool {
    if !c.meeting {
        return false;
    }
    // A future scheduled time (`meeting_at`) must not override `ui.hidden`: only a newer message
    // (or reopening the meeting) brings a hidden meeting back.
    let message_activity = state.data.last_message_activity(&c.id).max(state.ui.touched.get(&c.id).copied());
    if state.ui.hidden.get(&c.id).is_some_and(|at| message_activity.is_none_or(|a| a <= *at)) {
        return false;
    }
    if state.ui.calls.active.contains_key(&c.id) || state.data.seems_unread(c, state.now) {
        return true;
    }
    if message_activity.is_some_and(|a| state.now - a < Duration::days(MEETING_DAYS)) {
        return true;
    }
    next_empty == Some(&c.id)
}

/// `shown_in_sidebar` for one conversation.
pub(crate) fn in_sidebar(state: &State, c: &Conversation) -> bool {
    if state.data.transient.contains(&c.id) {
        return false;
    }
    let next_empty = c.meeting.then(|| next_imminent_empty_meeting(state)).flatten();
    kept(state, &c.id)
        || state.ui.selected.as_ref() == Some(&c.id)
        || current_meeting(state, c, next_empty.as_ref())
        || (!c.is_channel() && current_chats(state).contains(&c.id))
}

/// Sort key for meetings in the sidebar and Meetings browser:
/// 1. Live meetings with an active call right now (soonest scheduled first).
/// 2. Unread, unmuted meeting chats with active comments (most recent message first).
/// 3. Starting-now / imminent meetings (`[now - 10m, now + 15m]`), soonest first.
/// 4. Meetings with chat/comment activity, most recent message first (never buried behind empty
///    future calendar entries).
/// 5. Empty future scheduled meetings (`meeting_at > now + 15m`), soonest first (Meetings browser).
/// 6. Empty past meetings, most recent first (Meetings browser).
pub(crate) fn meeting_sort_key(state: &State, c: &Conversation) -> (u8, i64, std::cmp::Reverse<i64>, String) {
    let slug = !state.ui.channel_slugs_off;
    let label = conversation_label(&state.data, c, slug).1.to_lowercase();
    let active = state.ui.calls.active.contains_key(&c.id);
    let unread = !state.is_muted(c) && state.data.seems_unread(c, state.now);
    let msg_at = state.data.last_message_activity(&c.id);
    let earliest = state.now - Duration::minutes(IMMINENT_MEETING_GRACE_MINUTES);
    let latest = state.now + Duration::minutes(IMMINENT_MEETING_AHEAD_MINUTES);
    let imminent = c.meeting_at.filter(|t| *t >= earliest && *t <= latest);
    let future = c.meeting_at.filter(|t| *t > latest);
    let recent_msg = msg_at.map_or(i64::MIN, |t| t.timestamp());
    let recent_any = state.data.last_activity(&c.id).map_or(i64::MIN, |t| t.timestamp());
    if active {
        let at = c.meeting_at.map_or(i64::MAX, |t| t.timestamp());
        (0, at, std::cmp::Reverse(recent_msg), label)
    } else if unread {
        (1, 0, std::cmp::Reverse(recent_msg), label)
    } else if let Some(at) = imminent {
        (2, at.timestamp(), std::cmp::Reverse(recent_msg), label)
    } else if msg_at.is_some() {
        (3, 0, std::cmp::Reverse(recent_msg), label)
    } else if let Some(at) = future {
        (4, at.timestamp(), std::cmp::Reverse(recent_any), label)
    } else {
        (5, 0, std::cmp::Reverse(recent_any), label)
    }
}

fn sections(state: &State) -> Sections {
    let data = &state.data;
    let exists = |id: &ConversationId| data.conversation(id).is_some();
    let starred: Vec<ConversationId> = state.ui.starred.iter().filter(|c| exists(c)).cloned().collect();
    let custom: Vec<(String, String, Vec<ConversationId>)> = state
        .ui
        .sections
        .iter()
        .map(|s| (s.id.clone(), s.name.clone(), s.members.iter().filter(|c| exists(c) && !starred.contains(c)).cloned().collect()))
        .collect();
    let placed = |id: &ConversationId| starred.contains(id) || custom.iter().any(|s| s.2.contains(id));
    let current = current_chats(state);
    let next_empty = next_imminent_empty_meeting(state);
    let shown: Vec<&Conversation> =
        data.conversations.iter().filter(|c| !placed(&c.id) && shown_in_sidebar_with(state, c, &current, next_empty.as_ref())).collect();
    let mut channels: Vec<&Conversation> = shown.iter().copied().filter(|c| c.is_channel()).collect();
    let slug = !state.ui.channel_slugs_off;
    channels.sort_by_cached_key(|c| {
        let (_, label, detail) = conversation_label_for(state, c);
        (label.to_lowercase(), detail.unwrap_or_default().to_lowercase())
    });
    let newest_first = |c: &&Conversation| (std::cmp::Reverse(data.last_activity(&c.id)), conversation_label(data, c, slug).1.to_lowercase());
    let (mut meetings, mut direct): (Vec<&Conversation>, Vec<&Conversation>) = shown.into_iter().filter(|c| !c.is_channel()).partition(|c| c.meeting);
    direct.sort_by_cached_key(newest_first);
    meetings.sort_by_cached_key(|c| meeting_sort_key(state, c));
    let ids = |v: Vec<&Conversation>| v.into_iter().map(|c| c.id.clone()).collect();
    Sections { starred, custom, channels: ids(channels), direct: ids(direct), meetings: ids(meetings) }
}

/// Every conversation in sidebar order, collapsed sections included.
pub(crate) fn sidebar_order(state: &State) -> Vec<ConversationId> {
    let s = sections(state);
    let mut out = s.starred;
    for (_, _, members) in s.custom {
        out.extend(members);
    }
    out.extend(s.channels);
    out.extend(s.direct);
    out.extend(s.meetings);
    out
}

fn sidebar(state: &State) -> SidebarView {
    let s = sections(state);
    let mut list: Vec<(String, String, Vec<ConversationId>)> = Vec::new();
    if !s.starred.is_empty() {
        list.push(("starred".into(), "Starred".into(), s.starred));
    }
    list.extend(s.custom);
    list.push(("channels".into(), "Channels".into(), s.channels));
    list.push(("direct".into(), "Direct messages".into(), s.direct));
    if !s.meetings.is_empty() {
        list.push(("meetings".into(), "Meetings".into(), s.meetings));
    }
    let data = &state.data;
    let slug = !state.ui.channel_slugs_off;
    // Channels go by their own name (a team's main channel by the team's); two that read the
    // same anywhere in the sidebar go by `#team:channel-name` lowercase instead.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (_, _, members) in &list {
        for c in members.iter().filter_map(|id| data.conversation(id)).filter(|c| c.is_channel()) {
            *seen.entry(conversation_label_for(state, c).1.to_lowercase()).or_default() += 1;
        }
    }
    let sections = list
        .into_iter()
        .map(|(id, title, members)| {
            let collapsed = is_collapsed(&state.ui, &id);
            let rows: Vec<SidebarRow> = members
                .iter()
                .filter_map(|cid| data.conversation(cid))
                .map(|c| {
                    let (prefix, label, detail) = conversation_label_for(state, c);
                    let full_name = full_name(data, c);
                    let custom_name = c.is_channel() && state.ui.channel_names.contains_key(&c.id);
                    let (label, detail) = if c.is_channel() {
                        let clash = seen.get(&label.to_lowercase()).is_some_and(|n| *n > 1);
                        let shown = if clash && !custom_name { disambiguated_channel_label(data, c, slug) } else { label };
                        (shown, None)
                    } else {
                        (label, detail)
                    };
                    let (unread, mentions) = data.unread(c);
                    let other = data.other_person(c);
                    let has_draft = left_drafts(state).iter().any(|(cid, _, _)| cid == &c.id);
                    let loc = local(&state.ui);
                    let other_badge = other.and_then(|p| status_badge(p, state.now, &loc));
                    SidebarRow {
                        conversation: c.id.clone(),
                        prefix,
                        label,
                        detail,
                        unread,
                        mentions,
                        unread_known: data.unread_known(c),
                        // While a reader has the main pane, no conversation is the one shown.
                        selected: state.ui.reader.is_none() && state.ui.selected.as_ref() == Some(&c.id),
                        muted: state.is_muted(c),
                        has_draft,
                        custom_name,
                        full_name,
                        avatar: other.map(|p| Avatar { initials: initials(&p.display_name), photo: data.ready_photo(&p.id) }),
                        presence: other.map(|p| p.presence),
                        status_icon: other_badge.as_ref().and_then(|b| b.icon.clone()),
                        status_emoji: other_badge.as_ref().map(|b| b.emoji.clone()),
                        status_text: other_badge.map(|b| b.text),
                        meeting: c.meeting,
                        active_call: state.ui.calls.active.contains_key(&c.id),
                        active_call_can_join: state.ui.calls.active.get(&c.id).is_some_and(|a| a.join_url.is_some() || c.meeting_url.is_some()),
                    }
                })
                .collect();
            let unread = rows.iter().filter(|r| r.unread > 0 && !r.muted).count();
            let total = rows.len();
            // Collapsed, a section still shows what is open, live, or asks for attention.
            let rows: Vec<SidebarRow> = if collapsed {
                rows.into_iter().filter(|r| r.selected || r.active_call || r.mentions > 0 || (r.unread > 0 && !r.muted)).collect()
            } else {
                rows
            };
            let empty = (total == 0).then(|| match id.as_str() {
                "direct" => "No recent direct messages.".to_string(),
                "starred" => "Nothing starred.".to_string(),
                "channels" => "No channels yet: browse them to add some.".to_string(),
                _ => "Empty. Move conversations here with sidebar.moveTo.".to_string(),
            });
            let action = match id.as_str() {
                "channels" => {
                    Some(SectionAction { command: "browse.open".into(), params: json!({"kind": "channels"}), label: "Browse channels".into() })
                }
                "direct" => {
                    Some(SectionAction { command: "browse.open".into(), params: json!({"kind": "chats"}), label: "All direct messages".into() })
                }
                "meetings" => {
                    Some(SectionAction { command: "browse.open".into(), params: json!({"kind": "meetings"}), label: "All meetings".into() })
                }
                _ => None,
            };
            SidebarSection { id, title, collapsed, hidden: total - rows.len(), unread, rows, empty, action }
        })
        .collect();
    let threads = crate::switcher::threads(state, "");
    let reading = state.ui.reader.as_ref().map(|r| r.kind);
    let draft_count = left_drafts(state).len();
    let mut shortcuts = vec![
        SidebarShortcut {
            label: "Unreads".into(),
            new: data.conversations.iter().filter(|c| state.wants_attention(c)).count(),
            command: "reader.open".into(),
            params: json!({"kind": "unreads"}),
            selected: reading == Some(crate::ui::ReaderKind::Unreads),
        },
        SidebarShortcut {
            label: "Threads".into(),
            new: threads.iter().filter(|t| t.new).count(),
            command: "reader.open".into(),
            params: json!({"kind": "threads"}),
            selected: reading == Some(crate::ui::ReaderKind::Threads),
        },
    ];
    if draft_count > 0 || reading == Some(crate::ui::ReaderKind::Drafts) {
        shortcuts.push(SidebarShortcut {
            label: "Drafts".into(),
            new: draft_count,
            command: "reader.open".into(),
            params: json!({"kind": "drafts"}),
            selected: reading == Some(crate::ui::ReaderKind::Drafts),
        });
    }
    SidebarView { shortcuts, sections, status: listing_note(state) }
}

/// The threads the person is in, newest reply first: the channel, how the thread started, the
/// newest reply, and whether something came since they last looked.
fn threads_browser(state: &State, now: DateTime<Utc>) -> BrowserView {
    let data = &state.data;
    let Some(b) = state.ui.browser.as_ref() else { return empty_browser() };
    let all = crate::switcher::threads(state, &b.query);
    let l = local(&state.ui);
    let total = all.len();
    let selected = b.selected.min(total.saturating_sub(1));
    let start = selected.saturating_sub(BROWSER_WINDOW / 2).min(total.saturating_sub(BROWSER_WINDOW));
    let brief = |text: &str| {
        let line = crate::markup::plain(text).split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = line.chars().take(PREVIEW_CHARS).collect();
        if line.chars().count() > PREVIEW_CHARS { format!("{cut}…") } else { cut }
    };
    let rows = all
        .iter()
        .enumerate()
        .skip(start)
        .take(BROWSER_WINDOW)
        .filter_map(|(i, t)| {
            let c = data.conversation(&t.conversation)?;
            let root = data.message(&c.id, &t.root)?;
            let last = data.messages(&c.id).iter().filter(|r| r.reply_to.as_ref() == Some(&t.root)).max_by_key(|r| r.sent)?;
            Some(BrowserRow {
                group: None,
                person: None,
                conversation: c.id.clone(),
                prefix: "#".into(),
                label: format!("{}: {}", data.person_name(&root.author), brief(&root.body)),
                detail: Some(conversation_label_for(state, c).1),
                preview: Some(format!("{}: {}", first_name(&data.person_name(&last.author)), brief(&last.body))),
                when: Some(l.short(t.last, now)),
                avatar: None,
                presence: None,
                unread: t.new,
                in_sidebar: true,
                selected: i == selected,
                thread: Some(t.root.clone()),
            })
        })
        .collect::<Vec<_>>();
    let position = if total == 0 { String::new() } else { format!("{}–{} of {}", start + 1, start + rows.len(), thousands(total)) };
    BrowserView {
        kind: b.kind,
        title: "Threads".into(),
        query: b.query.clone(),
        placeholder: "Find a thread".into(),
        total,
        start,
        rows,
        position,
        empty: (total == 0)
            .then(|| "No threads yet: threads you start, reply to or are mentioned in show here, from the channels opened here.".to_string()),
        note: Some("From the channels opened here: Microsoft Graph has no list of your threads.".into()),
        groups: Vec::new(),
        older: None,
    }
}

fn empty_browser() -> BrowserView {
    BrowserView {
        kind: crate::ui::BrowseKind::Threads,
        title: String::new(),
        query: String::new(),
        placeholder: String::new(),
        total: 0,
        start: 0,
        rows: Vec::new(),
        position: String::new(),
        empty: None,
        note: None,
        groups: Vec::new(),
        older: None,
    }
}

/// Said while the provider is still listing conversations.
fn listing_note(state: &State) -> Option<String> {
    let listing = state.data.listing;
    (state.data.me.is_some() && listing.asked && !listing.done).then(|| "Finding channels…".to_string())
}

fn browser(state: &State, now: DateTime<Utc>) -> Option<BrowserView> {
    use crate::ui::BrowseKind;
    let b = state.ui.browser.as_ref()?;
    if b.kind == BrowseKind::Threads {
        return Some(threads_browser(state, now));
    }
    let data = &state.data;
    let chats = b.kind.chat_like();
    let all = crate::switcher::browse_hits(state, b.kind, &b.query);
    let groups = if b.kind == BrowseKind::Chats && switcher::grouped(&b.query) { switcher::groups(state, &all) } else { Vec::new() };
    let current = current_chats(state);
    let next_empty = next_imminent_empty_meeting(state);
    let l = local(&state.ui);
    let total = all.len();
    let selected = b.selected.min(total.saturating_sub(1));
    let start = selected.saturating_sub(BROWSER_WINDOW / 2).min(total.saturating_sub(BROWSER_WINDOW));
    let slug = !state.ui.channel_slugs_off;
    let mut seen: HashMap<String, usize> = HashMap::new();
    if b.kind == BrowseKind::Channels {
        for hit in &all {
            if let switcher::Hit::Conversation(id) = hit
                && let Some(c) = data.conversation(id)
                && c.is_channel()
            {
                *seen.entry(conversation_label_for(state, c).1.to_lowercase()).or_default() += 1;
            }
        }
    }
    let rows: Vec<BrowserRow> = all
        .iter()
        .enumerate()
        .skip(start)
        .take(BROWSER_WINDOW)
        .filter_map(|(i, hit)| {
            let id = match hit {
                switcher::Hit::Conversation(id) => id,
                switcher::Hit::Person(p) => return person_row(data, p, starts_group(&groups, i), i == selected),
            };
            let c = data.conversation(id)?;
            let (prefix, label, detail) = conversation_label_for(state, c);
            let label = if c.is_channel() && !state.ui.channel_names.contains_key(&c.id) && seen.get(&label.to_lowercase()).is_some_and(|n| *n > 1) {
                disambiguated_channel_label(data, c, slug)
            } else {
                label
            };
            let other = data.other_person(c);
            let detail = match &c.kind {
                ConversationKind::Group => {
                    let names: Vec<String> =
                        c.members.iter().filter(|m| data.me.as_ref() != Some(*m)).map(|m| first_name(&data.person_name(m)).to_string()).collect();
                    Some(names.join(", "))
                }
                ConversationKind::Direct => None,
                ConversationKind::Channel { .. } => detail,
            };
            Some(BrowserRow {
                group: starts_group(&groups, i),
                person: None,
                conversation: id.clone(),
                prefix,
                label,
                detail,
                preview: chats.then(|| last_message_text(data, c)).flatten(),
                when: chats.then(|| data.last_activity(&c.id).map(|t| l.short(t, now))).flatten(),
                avatar: other.map(|p| Avatar { initials: initials(&p.display_name), photo: data.ready_photo(&p.id) }),
                presence: other.map(|p| p.presence),
                unread: chats && data.seems_unread(c, state.now),
                in_sidebar: shown_in_sidebar_with(state, c, &current, next_empty.as_ref()),
                selected: i == selected,
                thread: None,
            })
        })
        .collect();
    let position = if total == 0 { String::new() } else { format!("{}–{} of {}", start + 1, start + rows.len(), thousands(total)) };
    let (things, thing) = match b.kind {
        BrowseKind::Meetings => ("meetings", "meeting"),
        BrowseKind::Chats => ("chats", "chat"),
        _ => ("channels", "channel"),
    };
    let empty = (total == 0).then(|| match (b.kind, b.query.trim().is_empty()) {
        (BrowseKind::Channels, true) => "No channels found.".to_string(),
        (_, true) => format!("No {things} yet."),
        (_, false) => format!("No {thing} matches \"{}\".", b.query),
    });
    let (title, placeholder) = match b.kind {
        BrowseKind::Meetings => ("Meetings", "Find a meeting by its name or who was in it"),
        BrowseKind::Chats => ("Direct messages", "Find a person or chat"),
        _ => ("Browse channels", "Find a channel"),
    };
    Some(BrowserView {
        kind: b.kind,
        title: title.into(),
        query: b.query.clone(),
        placeholder: placeholder.into(),
        total,
        start,
        rows,
        position,
        empty,
        note: listing_note(state).map(|_| {
            if chats { format!("Still finding older {things}; more may appear.") } else { "Still finding channels; more may appear.".to_string() }
        }),
        groups: result_groups(&groups, selected),
        older: (chats && state.data.listing.more).then(|| {
            if state.data.listing.fetching {
                "Looking further back…".to_string()
            } else {
                format!("Older {things}: ↓ at the end, or click here, to look further back")
            }
        }),
    })
}

/// Most messages a reader block shows (the newest).
const READER_ROWS: usize = 20;
/// Replies a thread block shows when none are new.
const READER_REPLIES: usize = 3;
/// People a thread block names before "and N more".
const THREAD_NAMES: usize = 3;

/// Whether `(cid, root)` is the composer the user is actively viewing right now (not left behind).
fn is_active_draft(state: &State, cid: &ConversationId, root: Option<&MessageId>) -> bool {
    if state.ui.reader.is_some() || state.ui.selected.as_ref() != Some(cid) {
        return false;
    }
    match root {
        None => true,
        Some(r) => state.ui.thread.as_ref() == Some(r),
    }
}

/// Unsent drafts left behind in other conversations or closed threads.
fn left_drafts(state: &State) -> Vec<(ConversationId, Option<MessageId>, String)> {
    unsent_drafts(state).into_iter().filter(|(cid, root, _)| !is_active_draft(state, cid, root.as_ref())).collect()
}

/// Every non-empty unsent draft (excluding an active message edit buffer, using its stashed draft
/// instead), sorted deterministically by conversation label and thread id.
pub(crate) fn unsent_drafts(state: &State) -> Vec<(ConversationId, Option<MessageId>, String)> {
    let editing = state.ui.editing.as_ref();
    let mut out: Vec<(ConversationId, Option<MessageId>, String)> = Vec::new();
    for ((cid, root), text) in &state.ui.drafts {
        if state.data.conversation(cid).is_none() {
            continue;
        }
        let effective = match editing {
            Some(e) if &e.key.0 == cid && &e.key.1 == root => e.stashed.as_str(),
            _ => text.as_str(),
        };
        if !effective.trim().is_empty() {
            out.push((cid.clone(), root.clone(), effective.to_string()));
        }
    }
    out.sort_by(|a, b| {
        let label = |id: &ConversationId| state.data.conversation(id).map_or_else(String::new, |c| conversation_label_for(state, c).1.to_lowercase());
        label(&a.0).cmp(&label(&b.0)).then_with(|| a.0.cmp(&b.0)).then_with(|| a.1.cmp(&b.1))
    });
    out
}

/// What a reader lists, in order: conversations with something unread (mentions first, then
/// the newest), the threads the person is in (those with new replies first), or unsent drafts.
pub(crate) fn reader_items(state: &State, kind: crate::ui::ReaderKind) -> Vec<(ConversationId, Option<MessageId>)> {
    let data = &state.data;
    match kind {
        crate::ui::ReaderKind::Unreads => {
            let mut convs: Vec<&Conversation> = data.conversations.iter().filter(|c| state.wants_attention(c)).collect();
            convs.sort_by_key(|c| (data.unread(c).1 == 0, std::cmp::Reverse(data.last_activity(&c.id))));
            convs.into_iter().map(|c| (c.id.clone(), None)).collect()
        }
        crate::ui::ReaderKind::Threads => {
            let mut threads = switcher::threads(state, "");
            threads.sort_by_key(|t| (!t.new, std::cmp::Reverse(t.last)));
            threads.into_iter().map(|t| (t.conversation, Some(t.root))).collect()
        }
        crate::ui::ReaderKind::Drafts => unsent_drafts(state).into_iter().map(|(c, r, _)| (c, r)).collect(),
    }
}

fn reader(ctx: &Ctx<'_>, r: &crate::ui::Reader) -> ReaderView {
    use crate::ui::ReaderKind;
    let state = ctx.state;
    let items = reader_items(state, r.kind);
    let cursor = r.cursor.min(items.len().saturating_sub(1));
    let blocks = items
        .iter()
        .enumerate()
        .filter_map(|(i, (id, root))| {
            if r.kind == ReaderKind::Drafts {
                draft_block(state, id, root.as_ref(), i == cursor)
            } else {
                reader_block(ctx, id, root.as_ref(), i == cursor)
            }
        })
        .collect();
    let (title, empty, note) = match r.kind {
        ReaderKind::Unreads => ("Unreads", "You're all caught up: nothing unread.", None),
        ReaderKind::Threads => (
            "Threads",
            "No threads yet: threads you start, reply to or are mentioned in show here, from the channels opened here.",
            Some("From the channels opened here: Microsoft Graph has no list of your threads."),
        ),
        ReaderKind::Drafts => ("Drafts", "No unsent drafts.", None),
    };
    ReaderView { kind: r.kind, title: title.into(), empty: items.is_empty().then(|| empty.to_string()), note: note.map(str::to_string), blocks }
}

fn draft_block(state: &State, id: &ConversationId, root: Option<&MessageId>, selected: bool) -> Option<ReaderBlock> {
    let c = state.data.conversation(id)?;
    let (_, label, _) = conversation_label_for(state, c);
    let title = if c.is_channel() { format!("#{label}") } else { label };
    let text = unsent_drafts(state).into_iter().find(|(cid, r, _)| cid == id && r.as_ref() == root).map(|(_, _, text)| text)?;
    let detail = if root.is_some() { "Thread reply draft".to_string() } else { "Draft".to_string() };
    Some(ReaderBlock {
        conversation: id.clone(),
        thread: root.cloned(),
        title,
        detail,
        rows: Vec::new(),
        draft: Some(text),
        loading: false,
        selected,
    })
}

fn reader_block(ctx: &Ctx<'_>, id: &ConversationId, root: Option<&MessageId>, selected: bool) -> Option<ReaderBlock> {
    let data = &ctx.state.data;
    let c = data.conversation(id)?;
    let (_, label, _) = conversation_label_for(ctx.state, c);
    let title = if c.is_channel() { format!("#{label}") } else { label };
    let msgs = data.messages(id);
    let (shown, detail): (Vec<&Message>, String) = match root {
        None => {
            let start = crate::data::read_start(c, msgs);
            let mut new: Vec<&Message> =
                msgs.iter().skip(start).filter(|m| !m.deleted && !m.is_call_event() && (m.reply_to.is_none() || !c.is_channel())).collect();
            new = new.split_off(new.len().saturating_sub(READER_ROWS));
            let (unread, mentions) = data.unread(c);
            let detail = match (unread, mentions) {
                (n, 0) => format!("{n} new"),
                (n, m) => format!("{n} new · {m} mention{}", if m == 1 { "" } else { "s" }),
            };
            (new, detail)
        }
        Some(root) => {
            let first = msgs.iter().find(|m| &m.id == root)?;
            let replies: Vec<&Message> = msgs.iter().filter(|m| m.reply_to.as_ref() == Some(root) && !m.deleted).collect();
            let me = data.me.as_ref();
            let mine = std::iter::once(first).chain(replies.iter().copied()).filter(|m| Some(&m.author) == me).map(|m| m.sent).max();
            let seen = switcher::thread_seen(ctx.state, root, mine);
            let new: Vec<&Message> = replies.iter().copied().filter(|r| Some(&r.author) != me && seen.is_none_or(|s| r.sent > s)).collect();
            let count = match (new.len(), replies.len()) {
                (0, 1) => "1 reply".to_string(),
                (0, n) => format!("{n} replies"),
                (1, _) => "1 new reply".to_string(),
                (n, _) => format!("{n} new replies"),
            };
            // Who is in it, the one who started it first.
            let mut who: Vec<&PersonId> = Vec::new();
            for m in std::iter::once(first).chain(replies.iter().copied()) {
                if !who.contains(&&m.author) {
                    who.push(&m.author);
                }
            }
            let names: Vec<String> =
                who.iter().take(THREAD_NAMES).map(|p| if Some(*p) == me { "you".to_string() } else { data.person_name(p) }).collect();
            let more = who.len().saturating_sub(THREAD_NAMES);
            let with = if more > 0 { format!("{} and {more} more", names.join(", ")) } else { names.join(", ") };
            let detail = format!("{count} · {with}");
            let later = if new.is_empty() { replies.iter().copied().rev().take(READER_REPLIES).rev().collect() } else { new };
            (std::iter::once(first).chain(later).collect(), detail)
        }
    };
    let pairs: Vec<(&Message, Option<&Option<String>>)> = shown.into_iter().map(|m| (m, None)).collect();
    let mut rows = ctx.rows(c, &pairs);
    // A thread's first message doesn't need its summary here: the replies follow it.
    if root.is_some()
        && let Some(TimelineRow::Message(m)) = rows.iter_mut().find(|r| matches!(r, TimelineRow::Message(_)))
    {
        m.thread = None;
    }
    Some(ReaderBlock {
        conversation: id.clone(),
        thread: root.cloned(),
        title,
        detail,
        loading: !data.loaded.contains(id),
        rows,
        draft: None,
        selected,
    })
}

/// What a row for someone with no chat yet says.
const START_CHAT: &str = "Start a chat";

/// A browser row for someone to start a chat with.
fn person_row(data: &Data, p: &PersonId, group: Option<String>, selected: bool) -> Option<BrowserRow> {
    let person = data.people.get(p)?;
    Some(BrowserRow {
        group,
        person: Some(p.clone()),
        conversation: ConversationId::new(""),
        prefix: presence_dot(person.presence).into(),
        label: person.display_name.clone(),
        detail: None,
        preview: Some(START_CHAT.into()),
        when: None,
        avatar: Some(Avatar { initials: initials(&person.display_name), photo: data.ready_photo(p) }),
        presence: Some(person.presence),
        unread: false,
        in_sidebar: false,
        selected,
        thread: None,
    })
}

/// A chat's newest message in brief, "You: see you then": from its messages when they have
/// loaded, else from the provider's summary.
fn last_message_text(data: &Data, c: &Conversation) -> Option<String> {
    let (author, text) = match data.messages(&c.id).iter().rev().find(|m| !m.deleted && !m.is_call_event() && m.reply_to.is_none()) {
        Some(m) => (Some(m.author.clone()), crate::markup::plain(&m.body)),
        None => {
            let last = c.last_message.as_ref()?;
            (last.author.clone(), last.text.clone())
        }
    };
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = text.chars().take(PREVIEW_CHARS).collect();
    let cut = if text.chars().count() > PREVIEW_CHARS { format!("{cut}…") } else { cut };
    let who = match &author {
        Some(a) if data.me.as_ref() == Some(a) => Some("You".to_string()),
        // Someone the app has no name for goes unnamed rather than by an id.
        Some(a) if matches!(c.kind, ConversationKind::Group) && data.people.contains_key(a) => Some(first_name(&data.person_name(a)).to_string()),
        _ => None,
    };
    Some(match who {
        Some(w) => format!("{w}: {cut}"),
        None => cut,
    })
}

/// 1234567 as "1,234,567".
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

struct Ctx<'a> {
    state: &'a State,
    now: DateTime<Utc>,
    local: time::Local,
}

/// Precompute channel replies grouped by root message id in one O(N) pass so rendering a
/// channel timeline does not scan all messages for every root row.
fn replies_map<'a>(data: &'a Data, conv: &Conversation) -> HashMap<&'a MessageId, Vec<&'a Message>> {
    let mut map: HashMap<&'a MessageId, Vec<&'a Message>> = HashMap::new();
    if conv.is_channel() {
        for r in data.messages(&conv.id) {
            if let Some(root_id) = &r.reply_to {
                map.entry(root_id).or_default().push(r);
            }
        }
    }
    map
}

impl Ctx<'_> {
    fn row(&self, conv: &Conversation, m: &Message, pending: Option<&Option<String>>, replies: &[&Message]) -> MessageRow {
        let data = &self.state.data;
        let me = data.me.as_ref();
        let thread = replies.last().map(|last| {
            let mut people: Vec<String> = Vec::new();
            for r in replies {
                let n = first_name(&data.person_name(&r.author)).to_string();
                if !people.contains(&n) && people.len() < 3 {
                    people.push(n);
                }
            }
            ThreadSummary {
                replies: replies.len(),
                label: if replies.len() == 1 { "1 reply".into() } else { format!("{} replies", replies.len()) },
                last_reply: self.local.short(last.sent, self.now),
                people,
            }
        });
        let quote = m.quotes.as_ref().and_then(|q| data.message(&conv.id, q)).map(|q| {
            let body = crate::markup::plain(&q.body);
            let text: String = body.chars().take(QUOTE_CHARS).collect();
            let more = if body.chars().count() > QUOTE_CHARS { "…" } else { "" };
            format!("{}: {text}{more}", data.person_name(&q.author))
        });
        let (body, mentions) = if m.deleted { ("This message was deleted.".into(), Vec::new()) } else { format_message_mentions(self.state, m) };
        let author_badge = data.people.get(&m.author).and_then(|p| status_badge(p, self.now, &self.local));
        MessageRow {
            id: m.id.clone(),
            author: data.person_name(&m.author),
            author_status_icon: author_badge.as_ref().and_then(|b| b.icon.clone()),
            author_status_emoji: author_badge.as_ref().map(|b| b.emoji.clone()),
            author_status: author_badge.map(|b| b.text),
            time: self.local.clock(m.sent),
            full_time: self.local.full(m.sent),
            body,
            continuation: false,
            edited: m.edited,
            pending: pending.is_some(),
            failed: pending.cloned().flatten(),
            mine: me == Some(&m.author) && !m.deleted && pending.is_none(),
            change: self.state.ui.changing.get(&m.id).map(|c| if c.text.is_some() { "Saving…" } else { "Deleting…" }.to_string()),
            mentions_me: me.is_some_and(|me| m.mentions.contains(me)),
            mentions,
            reactions: reactions_view(data, &m.reactions),
            avatar: Avatar { initials: initials(&data.person_name(&m.author)), photo: data.ready_photo(&m.author) },
            attachments: if m.deleted { Vec::new() } else { enrich_attachments(data, &m.attachments) },
            documents: if m.deleted { Vec::new() } else { attachment_documents(data, m) },
            previews: if m.deleted { Vec::new() } else { link_previews(self.state, m) },
            meeting: if m.deleted { None } else { crate::commands::meeting_link(&m.body) },
            meeting_card: if m.deleted {
                None
            } else {
                crate::calls::parse_meeting_card(&m.body).map(|(subject, url)| MeetingCardView { subject, url })
            },
            call_event: if m.deleted { None } else { m.call_event.as_ref().map(|ev| call_event_view(data, ev)) },
            images: if m.deleted {
                Vec::new()
            } else {
                // A file's preview that can't be had is left out: the file still shows by name.
                m.images
                    .iter()
                    .map(|i| image_view(data, i))
                    .filter(|i| !(i.preview && matches!(i.state, ImageState::Failed { .. } | ImageState::Unavailable { .. })))
                    .collect()
            },
            thread,
            quote,
            selected: self.state.ui.cursor.as_ref() == Some(&m.id),
            actions: self.actions(conv, m, pending.is_some()),
        }
    }

    /// The buttons a message gets in the open conversation: none for one still sending, deleted,
    /// or shown elsewhere (the reader).
    fn actions(&self, conv: &Conversation, m: &Message, pending: bool) -> Vec<MessageAction> {
        let state = self.state;
        let data = &state.data;
        if pending || m.deleted || m.is_call_event() || state.ui.reader.is_some() || state.ui.selected.as_ref() != Some(&conv.id) {
            return Vec::new();
        }
        let params = json!({"conversation": conv.id, "message": m.id});
        let action = |label: &str, command: &str, key: Option<&str>| MessageAction {
            label: label.into(),
            command: command.into(),
            params: params.clone(),
            key: key.map(str::to_string),
        };
        let mine = data.me.as_ref() == Some(&m.author);
        let mut out = Vec::new();
        if data.has(Capability::React) {
            out.push(action("Add reaction", "react.pick", Some("+")));
        }
        if m.reply_to.is_none() && data.has(Capability::Send) {
            out.push(action(if conv.is_channel() { "Reply in thread" } else { "Reply" }, "thread.open", Some("T")));
        }
        if mine && data.has(Capability::Edit) {
            out.push(action("Edit", "chat.edit", Some("E")));
        }
        if message_link(conv, m).is_some() {
            out.push(action("Copy link", "chat.copyLink", Some("L")));
        }
        if data.has(Capability::Reminders) {
            out.push(action("Remind me", "chat.remind", None));
        }
        out.push(action("Mark unread", "chat.markUnread", Some("U")));
        if mine && data.has(Capability::Delete) {
            out.push(action("Delete", "chat.delete", Some("Delete")));
        }
        out
    }

    /// Rows for `messages` with day dividers, the "new" line and author grouping.
    fn rows(&self, conv: &Conversation, messages: &[(&Message, Option<&Option<String>>)]) -> Vec<TimelineRow> {
        let today = self.local.date(self.now);
        let reply_index = replies_map(&self.state.data, conv);
        let mut rows = Vec::new();
        let mut last: Option<(&Message, bool)> = None;
        for (m, pending) in messages {
            let day = self.local.date(m.sent);
            let mut divided = false;
            if last.is_none_or(|(l, _)| self.local.date(l.sent) != day) {
                rows.push(TimelineRow::Day { label: self.local.day(day, today), new: false });
                divided = true;
            }
            if self.state.ui.new_marker.as_ref().is_some_and(|(c, id)| c == &conv.id && id == &m.id) {
                match rows.last_mut() {
                    Some(TimelineRow::Day { label, new }) if divided => {
                        label.push_str(" · New");
                        *new = true;
                    }
                    _ => rows.push(TimelineRow::New { label: "New".into() }),
                }
                divided = true;
            }
            let replies = reply_index.get(&m.id).map_or(&[][..], Vec::as_slice);
            let mut row = self.row(conv, m, *pending, replies);
            row.continuation = !divided
                && last.is_some_and(|(l, had_thread)| {
                    l.author == m.author && !had_thread && m.sent - l.sent <= Duration::minutes(GROUP_WITHIN_MINUTES) && m.quotes.is_none()
                });
            last = Some((m, row.thread.is_some()));
            rows.push(TimelineRow::Message(Box::new(row)));
        }
        rows
    }
}

fn pending_for<'a>(data: &'a Data, conv: &ConversationId, thread: Option<&MessageId>) -> Vec<(&'a Message, Option<&'a Option<String>>)> {
    data.pending
        .iter()
        .filter(|p| &p.message.conversation == conv && p.message.reply_to.as_ref() == thread)
        .map(|p| (&p.message, Some(&p.failed)))
        .collect()
}

fn mention_names(data: &Data, ids: &[PersonId]) -> Vec<String> {
    let mut names = Vec::new();
    for id in ids {
        let full = data.person_name(id);
        names.push(full.clone());
        let mut s = full.as_str();
        while let Some(cut) = s.rfind(char::is_whitespace) {
            s = s[..cut].trim_end();
            if !s.is_empty() {
                names.push(s.to_string());
            }
        }
    }
    names
}

/// Percent-decode a URL path segment (e.g. `19%3Aabc%40thread.tacv2` -> `19:abc@thread.tacv2`).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// If `url` is a Teams channel deep link (`https://teams.microsoft.com/l/channel/{id}/...`),
/// return the matching local `ConversationId` when known.
pub(crate) fn channel_from_teams_url(state: &State, url: &str) -> Option<ConversationId> {
    let rest = url.strip_prefix("https://teams.microsoft.com/l/channel/").or_else(|| url.strip_prefix("https://teams.cloud.microsoft/l/channel/"))?;
    let raw_id = rest.split(['/', '?', '#']).next().filter(|s| !s.is_empty())?;
    let decoded = percent_decode(raw_id);
    state
        .data
        .conversations
        .iter()
        .find(|c| c.is_channel() && (c.id.as_str() == decoded || c.id.as_str().ends_with(&format!("/{decoded}"))))
        .map(|c| c.id.clone())
}

/// Resolve a `ChannelMention` to a known local conversation when possible.
fn resolve_channel_mention<'a>(state: &'a State, cm: &hallway_model::ChannelMention) -> Option<&'a Conversation> {
    let id = cm.id.as_deref()?;
    if cm.kind.as_deref() == Some("team") {
        return state.data.conversations.iter().find(|c| matches!(&c.kind, ConversationKind::Channel { team } if team.as_str() == id && c.primary));
    }
    state.data.conversations.iter().find(|c| c.is_channel() && (c.id.as_str() == id || c.id.as_str().ends_with(&format!("/{id}"))))
}

/// Replace `<at>` channel/team mentions in `m.body` with `#slug` (or `#Original Name` when slug
/// mode is off), returning the rewritten body and the highlight names to pass to `markup::inline`.
fn apply_channel_mention_labels(state: &State, m: &Message) -> (String, Vec<String>) {
    let mut body = m.body.clone();
    let mut names = mention_names(&state.data, &m.mentions);
    let slug = !state.ui.channel_slugs_off;
    for cm in &m.channel_mentions {
        if cm.kind.as_deref() == Some("tag") {
            names.push(cm.text.clone());
            continue;
        }
        let shown = match resolve_channel_mention(state, cm) {
            Some(c) => conversation_label_for(state, c).1,
            None => {
                if slug {
                    channel_slug(&cm.text)
                } else {
                    cm.text.clone()
                }
            }
        };
        let replacement = format!("#{shown}");
        let raw_hash = format!("#{}", cm.text);
        let raw_at = format!("@{}", cm.text);
        if body.contains(&raw_hash) {
            body = body.replace(&raw_hash, &replacement);
        } else if body.contains(&raw_at) {
            body = body.replace(&raw_at, &replacement);
        }
        names.push(replacement);
    }
    (body, names)
}

/// Rewrite Teams channel links (`<https://teams.../l/channel/...|Teams Name>` or bare known
/// channel URLs) outside of fenced and inline code:
/// - `for_edit == false`: rewrites to `<url|#slug>` (or `<url|#Original Name>` when slug mode is
///   off) so `hallway` draws `#channel` pills while Teams itself keeps native names.
/// - `for_edit == true`: turns known channel links back into `#slug` tokens with matching
///   `DraftChannelMention` spans so editing preserves them.
fn rewrite_channel_links(state: &State, body: &str, for_edit: bool) -> (String, Vec<crate::ui::DraftChannelMention>) {
    let mut out = String::with_capacity(body.len());
    let mut draft_mentions = Vec::new();
    let slug = !state.ui.channel_slugs_off;
    let mut in_fence = false;
    for (line_idx, line) in body.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let mut i = 0;
        let mut next_gt: Option<Option<usize>> = None;
        while i < line.len() {
            let rest = &line[i..];
            if rest.starts_with('`')
                && let Some(close) = rest[1..].find('`')
            {
                let end = close + 2;
                out.push_str(&rest[..end]);
                i += end;
                continue;
            }
            if rest.starts_with("<https://") {
                let gt_abs = match next_gt {
                    Some(Some(g)) if g > i => Some(g),
                    Some(None) => None,
                    _ => {
                        let found = rest.find('>').map(|p| i + p);
                        next_gt = Some(found);
                        found
                    }
                };
                if let Some(gt_abs) = gt_abs {
                    let close = gt_abs - i;
                    let url_rel_end = rest[1..close].find(|c: char| matches!(c, '|' | '<') || c.is_whitespace() || c.is_control());
                    let valid_url_span = match url_rel_end {
                        None => Some((&rest[1..close], &rest[1..close])),
                        Some(off) if rest.as_bytes()[1 + off] == b'|' => Some((&rest[1..1 + off], &rest[2 + off..close])),
                        Some(_) => None,
                    };
                    if let Some((url, link_text)) = valid_url_span
                        && crate::data::is_channel_link(url)
                    {
                        let conv = channel_from_teams_url(state, url);
                        let known = conv.as_ref().and_then(|id| state.data.conversation(id)).map(|c| conversation_label_for(state, c).1);
                        if for_edit {
                            if let (Some(conv_id), Some(shown)) = (conv, known) {
                                let start = out.len();
                                let token = format!("#{shown}");
                                out.push_str(&token);
                                draft_mentions.push(crate::ui::DraftChannelMention { start, len: token.len(), conversation: conv_id });
                                i += close + 1;
                                continue;
                            }
                        } else {
                            let shown = known.or_else(|| {
                                let raw = link_text.strip_prefix('#').unwrap_or(link_text).trim();
                                if raw.is_empty() || raw.starts_with("https://") || raw.starts_with("http://") {
                                    None
                                } else if slug {
                                    Some(channel_slug(raw))
                                } else {
                                    Some(raw.to_string())
                                }
                            });
                            if let Some(shown) = shown {
                                out.push_str(&format!("<{url}|#{shown}>"));
                                i += close + 1;
                                continue;
                            }
                        }
                    }
                }
            }
            let boundary = i == 0 || !line[..i].chars().next_back().is_some_and(char::is_alphanumeric);
            if boundary
                && (rest.starts_with("https://teams.microsoft.com/l/channel/") || rest.starts_with("https://teams.cloud.microsoft/l/channel/"))
            {
                let raw_end = rest.find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"')).unwrap_or(rest.len());
                let first_open = rest[..raw_end].find('(');
                let mut end = raw_end;
                while end > 0 {
                    let last = rest[..end].chars().next_back();
                    match last {
                        Some('.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~') => end -= 1,
                        Some(')') if first_open.is_none_or(|p| p >= end) => end -= 1,
                        _ => break,
                    }
                }
                let url = &rest[..end];
                if let Some(conv_id) = channel_from_teams_url(state, url)
                    && let Some(c) = state.data.conversation(&conv_id)
                {
                    let shown = conversation_label_for(state, c).1;
                    if for_edit {
                        let start = out.len();
                        let token = format!("#{shown}");
                        out.push_str(&token);
                        draft_mentions.push(crate::ui::DraftChannelMention { start, len: token.len(), conversation: conv_id });
                    } else {
                        out.push_str(&format!("<{url}|#{shown}>"));
                    }
                    i += end;
                    continue;
                }
            }
            let Some(ch) = rest.chars().next() else { break };
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    (out, draft_mentions)
}

/// Format a message's body and highlight names: turns channel/team mentions and Teams channel
/// links into `#channel-slug` (or `#Original Name` when slug mode is off) with full highlighting,
/// and keeps multi-word `@tag` mentions highlighted.
fn format_message_mentions(state: &State, m: &Message) -> (String, Vec<String>) {
    let (body, names) = apply_channel_mention_labels(state, m);
    let (body, _) = rewrite_channel_links(state, &body, false);
    (body, names)
}

/// Prepare a message's body and channel mention metadata when opening it in the composer for edit.
pub(crate) fn prepare_edit_channels(state: &State, m: &Message) -> (String, Vec<crate::ui::DraftChannelMention>) {
    let (body, _) = apply_channel_mention_labels(state, m);
    let (body, mut out) = rewrite_channel_links(state, &body, true);
    for cm in &m.channel_mentions {
        if cm.kind.as_deref() == Some("tag") {
            continue;
        }
        let conv = resolve_channel_mention(state, cm).map_or_else(|| m.conversation.clone(), |c| c.id.clone());
        let shown = match state.data.conversation(&conv) {
            Some(c) => conversation_label_for(state, c).1,
            None => {
                if !state.ui.channel_slugs_off {
                    channel_slug(&cm.text)
                } else {
                    cm.text.clone()
                }
            }
        };
        let token = format!("#{shown}");
        if let Some(start) = body.find(&token)
            && !out.iter().any(|d: &crate::ui::DraftChannelMention| d.start == start)
        {
            out.push(crate::ui::DraftChannelMention { start, len: token.len(), conversation: conv });
        }
    }
    (body, out)
}

fn composer(state: &State, conv: &Conversation, thread: bool) -> ComposerView {
    let data = &state.data;
    let (_, label, _) = conversation_label_for(state, conv);
    let target = if thread {
        "Reply…".to_string()
    } else if conv.is_channel() {
        format!("Message #{label}")
    } else {
        format!("Message {label}")
    };
    let key = (conv.id.clone(), if thread { state.ui.thread.clone() } else { None });
    let can_send = data.has(Capability::Send);
    let quoting = if thread {
        None
    } else {
        state.ui.quoting.as_ref().and_then(|q| data.message(&conv.id, q)).map(|q| {
            let text: String = crate::markup::plain(&q.body).chars().take(QUOTE_CHARS).collect();
            format!("Replying to {}: {text}", data.person_name(&q.author))
        })
    };
    let draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let mut mentions = state.ui.draft_mentions.get(&key).map(|ms| crate::mentions::shown_names(&draft, ms)).unwrap_or_default();
    if let Some(cs) = state.ui.draft_channel_mentions.get(&key) {
        mentions.extend(crate::mentions::shown_channel_names(&draft, cs));
    }
    let editing = state.ui.editing.as_ref().is_some_and(|e| e.key == key);
    let target = if editing { "Editing message · Enter saves · Esc cancels".to_string() } else { target };
    let focused = state.ui.focus == if thread { Focus::Thread } else { Focus::Composer };
    let (suggestions, mention_suggestions, channel_suggestions) = if focused {
        match crate::commands::active_completion(state) {
            Some(crate::commands::ActiveCompletion::Emoji(_, items)) => {
                let chosen = state.ui.suggestion.min(items.len().saturating_sub(1));
                let list = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, (emoji, name))| EmojiSuggestion { emoji, code: format!(":{name}:"), selected: i == chosen })
                    .collect();
                (list, Vec::new(), Vec::new())
            }
            Some(crate::commands::ActiveCompletion::Mention(_, items)) => {
                let chosen = state.ui.suggestion.min(items.len().saturating_sub(1));
                let list = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, m)| MentionSuggestion { person: m.person, name: m.name, detail: m.detail, presence: m.presence, selected: i == chosen })
                    .collect();
                (Vec::new(), list, Vec::new())
            }
            Some(crate::commands::ActiveCompletion::Channel(_, items)) => {
                let chosen = state.ui.suggestion.min(items.len().saturating_sub(1));
                let list = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| ChannelSuggestion {
                        conversation: c.conversation,
                        name: c.name,
                        detail: c.detail,
                        notify: c.notify,
                        selected: i == chosen,
                    })
                    .collect();
                (Vec::new(), Vec::new(), list)
            }
            None => (Vec::new(), Vec::new(), Vec::new()),
        }
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    let sel = state.ui.draft_cursors.get(&key).copied().map_or_else(|| crate::composer::DraftSelection::collapsed(draft.len()), |s| s.clamp(&draft));
    let active_formats = crate::composer::active_formats(&draft, sel);
    let attachments: Vec<StagedAttachmentView> = state
        .ui
        .draft_attachments
        .get(&key)
        .map(|list| {
            list.iter()
                .map(|a| StagedAttachmentView {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    size: hallway_model::format_bytes(u64::try_from(a.bytes.len()).unwrap_or(0)),
                    preview_image: a.preview_image.clone(),
                    inline_image: a.inline_image,
                })
                .collect()
        })
        .unwrap_or_default();
    let toolbar = !state.ui.toolbar_hidden && (focused || !draft.is_empty() || !attachments.is_empty() || editing);
    let (can_undo, can_redo) = state.ui.draft_history.get(&key).map_or((false, false), |h| (!h.undo.is_empty(), !h.redo.is_empty()));
    ComposerView {
        suggestions,
        mention_suggestions,
        channel_suggestions,
        mentions,
        editing,
        hint: if editing { None } else { crate::slash::hint(&draft) },
        target,
        cursor: sel.cursor,
        anchor: sel.anchor,
        toolbar,
        active_formats,
        attachments,
        can_undo,
        can_redo,
        draft,
        quoting,
        can_send,
        reason: (!can_send).then(|| "Sending isn't available: no provider offers it.".to_string()),
        focused,
    }
}

fn timeline(ctx: &Ctx<'_>, conv: &Conversation) -> TimelineView {
    let data = &ctx.state.data;
    let (prefix, label, detail) = conversation_label_for(ctx.state, conv);
    let roots: Vec<(&Message, Option<&Option<String>>)> =
        data.messages(&conv.id).iter().filter(|m| m.reply_to.is_none() || !conv.is_channel()).map(|m| (m, None)).collect();
    let mut all = roots;
    all.extend(pending_for(data, &conv.id, None));
    let rows = ctx.rows(conv, &all);
    let unreadable = data.unreadable.get(&conv.id);
    // Messages kept from before (the saved copy) show while the newest are fetched.
    let loading = !data.loaded.contains(&conv.id) && unreadable.is_none() && rows.is_empty();
    let (title, subtitle) = match &conv.kind {
        // The header gives the whole name the sidebar may shorten: "Leadership › General".
        ConversationKind::Channel { .. } => {
            let members = channel_member_ids(data, conv).len();
            let sub = if members == 0 {
                full_name(data, conv)
            } else if members == 1 {
                format!("{} · 1 member", full_name(data, conv))
            } else {
                format!("{} · {members} members", full_name(data, conv))
            };
            (format!("#{label}"), Some(sub))
        }
        ConversationKind::Direct => {
            let sub = data.other_person(conv).and_then(|p| {
                let mut parts = Vec::new();
                if let Some(act) = &p.activity {
                    parts.push(act.clone());
                }
                if let Some((_, full, until)) = active_status(p, ctx.now, &ctx.local) {
                    parts.push(format_status_tooltip(&full, until.as_deref()));
                }
                (!parts.is_empty()).then(|| parts.join(" · "))
            });
            (format!("{prefix} {label}"), sub)
        }
        ConversationKind::Group => (label.clone(), detail),
    };
    let other = matches!(conv.kind, ConversationKind::Direct).then(|| data.other_person(conv)).flatten();
    let other_badge = other.and_then(|p| status_badge(p, ctx.now, &ctx.local));
    let custom_status = other.and_then(|p| active_status(p, ctx.now, &ctx.local)).and_then(|(emoji, full, until)| {
        let stripped = match emoji.as_deref() {
            Some(e) => full.strip_prefix(e).map_or(full.as_str(), str::trim_start),
            None => full.as_str(),
        };
        if stripped.is_empty() { until } else { Some(format_status_tooltip(stripped, until.as_deref())) }
    });
    let empty = (!loading && rows.is_empty()).then(|| match &conv.kind {
        _ if let Some(why) = unreadable => format!("Couldn't load these messages: {why}. F5 tries again."),
        ConversationKind::Channel { .. } => format!("This is the very beginning of #{label}."),
        _ => format!("This is the start of your conversation with {label}."),
    });
    let more = !loading && !data.complete.contains(&conv.id) && data.older_from.contains_key(&conv.id);
    let loading_older = data.loading_older.contains(&conv.id);
    let has_meetings = data.has(Capability::Meetings);
    let active_call = ctx.state.ui.calls.active.get(&conv.id).map(|a| {
        let noun = if conv.meeting { "Meeting" } else { "Call" };
        let label = match &a.initiator {
            Some(who) => format!("{noun} in progress · started by {}", data.person_name(who)),
            None => format!("{noun} in progress"),
        };
        ActiveCallView { label, can_join: a.join_url.is_some() || conv.meeting_url.is_some(), is_meeting: conv.meeting }
    });
    let can_call = has_meetings && (conv.is_channel() || conv.meeting_url.is_some() || conv.members.iter().any(|m| !data.is_me(m)));
    let can_meet = has_meetings && !conv.meeting;
    let call_label = if conv.meeting {
        String::new()
    } else if conv.is_channel() {
        "Meet now".into()
    } else {
        "Call".into()
    };
    TimelineView {
        conversation: conv.id.clone(),
        title,
        subtitle,
        person_name: other.map(|p| p.display_name.clone()),
        person_avatar: other.map(|p| Avatar { initials: initials(&p.display_name), photo: data.ready_photo(&p.id) }),
        person_presence: other.map(|p| p.presence),
        status_icon: other_badge.as_ref().and_then(|b| b.icon.clone()),
        status_emoji: other_badge.as_ref().map(|b| b.emoji.clone()),
        status_text: other_badge.map(|b| b.text),
        custom_status,
        rows,
        loading,
        more,
        loading_older,
        meeting: conv.meeting_url.clone(),
        active_call,
        can_call,
        can_meet,
        call_label,
        muted: ctx.state.is_muted(conv),
        is_chat: !conv.is_channel(),
        pinned_count: ctx.state.data.pinned.get(&conv.id).map_or(0, Vec::len),
        empty,
    }
}

/// A Teams web link for `m` when one is known (from Graph's `webUrl`, or constructed for a
/// channel message from its team and channel ids).
pub(crate) fn message_link(conv: &Conversation, m: &Message) -> Option<String> {
    if let Some(url) = m.web_url.as_deref().filter(|u| u.starts_with("https://")) {
        return Some(url.to_string());
    }
    if let ConversationKind::Channel { team } = &conv.kind {
        let ch_id = conv.id.as_str().split_once('/').map_or(conv.id.as_str(), |(_, ch)| ch);
        let pct_ch = ch_id.replace(':', "%3A").replace('@', "%40");
        let target_id = m.reply_to.as_ref().unwrap_or(&m.id);
        let base = format!("https://teams.microsoft.com/l/message/{pct_ch}/{}?groupId={team}", m.id);
        if m.reply_to.is_some() {
            return Some(format!("{base}&parentMessageId={target_id}"));
        }
        return Some(base);
    }
    None
}

fn thread(ctx: &Ctx<'_>, conv: &Conversation, root_id: &MessageId) -> Option<ThreadView> {
    let data = &ctx.state.data;
    let root = data.message(&conv.id, root_id)?;
    let stored_replies: Vec<&Message> = data.messages(&conv.id).iter().filter(|m| m.reply_to.as_ref() == Some(root_id)).collect();
    let mut replies: Vec<(&Message, Option<&Option<String>>)> = stored_replies.iter().map(|&m| (m, None)).collect();
    replies.extend(pending_for(data, &conv.id, Some(root_id)));
    let (_, label, _) = conversation_label_for(ctx.state, conv);
    let root_replies: &[&Message] = if conv.is_channel() { &stored_replies } else { &[] };
    Some(ThreadView {
        title: "Thread".into(),
        subtitle: format!("#{label}"),
        root: ctx.row(conv, root, None, root_replies),
        replies: ctx.rows(conv, &replies),
        composer: composer(ctx.state, conv, true),
        can_meet: data.has(Capability::Meetings),
    })
}

fn search_view(state: &State, now: chrono::DateTime<chrono::Utc>) -> Option<SearchView> {
    let search = state.ui.search.as_ref()?;
    let data = &state.data;
    let parsed = hallway_model::search::parse(&search.query);
    let results: Vec<SearchResult> = crate::search::results(state)
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let place = data.conversation(&m.conversation).map_or_else(
                || m.conversation.to_string(),
                |c| {
                    let (prefix, label, detail) = conversation_label_for(state, c);
                    let prefix = if prefix == "#" { "#" } else { "" };
                    match detail {
                        Some(d) => format!("{prefix}{label} · {d}"),
                        None => format!("{prefix}{label}"),
                    }
                },
            );
            SearchResult {
                conversation: m.conversation.clone(),
                message: m.id.clone(),
                place,
                author: data.person_name(&m.author),
                when: local(&state.ui).short(m.sent, now),
                text: crate::markup::plain(&m.body)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
                    .chars()
                    .take(200)
                    .collect(),
                selected: i == search.selected,
            }
        })
        .collect();
    let ran_this = search.ran.as_ref().is_some_and(|(q, _)| *q == search.query);
    let empty = (!parsed.is_empty() && results.is_empty() && ran_this && !search.loading).then(|| format!("Nothing matches \"{}\".", search.query));
    let mut notes = Vec::new();
    if !data.has(Capability::Search) {
        notes.push("Searching only the messages loaded so far: this account's provider can't search.".to_string());
    }
    if !parsed.ignored.is_empty() {
        notes.push(format!("Not understood: {}", parsed.ignored.join(", ")));
    }
    Some(SearchView {
        query: search.query.clone(),
        placeholder: "Search messages".into(),
        hint: "from:@name  in:#channel  before:/after:/on:2026-11-25  has:file|link|image|reaction  \"exact phrase\"".into(),
        results,
        loading: search.loading,
        enter: if ran_this || parsed.is_empty() { "open".into() } else { "search".into() },
        empty,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    })
}

fn quick_switcher(state: &State) -> Option<QuickSwitcherView> {
    let sw = state.ui.switcher.as_ref()?;
    let data = &state.data;
    let can_group_chat = data.has(Capability::StartChats);
    let picking = !sw.picked.is_empty();
    let ranked = switcher::switcher_hits_for(state, sw);
    let groups = if !picking && switcher::grouped(&sw.query) { switcher::groups(state, &ranked) } else { Vec::new() };
    let slug = !state.ui.channel_slugs_off;
    let mut seen: HashMap<String, usize> = HashMap::new();
    for hit in &ranked {
        if let switcher::Hit::Conversation(id) = hit
            && let Some(c) = data.conversation(id)
            && c.is_channel()
        {
            *seen.entry(conversation_label_for(state, c).1.to_lowercase()).or_default() += 1;
        }
    }
    let results: Vec<SwitcherResult> = ranked
        .iter()
        .enumerate()
        .filter_map(|(i, hit)| {
            let pickable = can_group_chat.then(|| switcher::hit_person(state, hit)).flatten();
            let id = match hit {
                switcher::Hit::Conversation(id) => id,
                switcher::Hit::Person(p) => {
                    let person = data.people.get(p)?;
                    return Some(SwitcherResult {
                        group: starts_group(&groups, i),
                        person: Some(p.clone()),
                        pickable,
                        conversation: ConversationId::new(""),
                        prefix: presence_dot(person.presence).into(),
                        label: person.display_name.clone(),
                        detail: Some(if picking { "Add to chat".into() } else { START_CHAT.into() }),
                        unread: 0,
                        mentions: 0,
                        unread_known: true,
                        selected: i == sw.selected,
                        in_sidebar: false,
                    });
                }
            };
            let c = data.conversation(id)?;
            let (prefix, label, detail) = conversation_label_for(state, c);
            let label = if c.is_channel() && !state.ui.channel_names.contains_key(&c.id) && seen.get(&label.to_lowercase()).is_some_and(|n| *n > 1) {
                disambiguated_channel_label(data, c, slug)
            } else {
                label
            };
            let (unread, mentions) = data.unread(c);
            Some(SwitcherResult {
                group: starts_group(&groups, i),
                person: None,
                pickable,
                conversation: id.clone(),
                prefix,
                label,
                detail,
                unread,
                mentions,
                unread_known: data.unread_known(c),
                selected: i == sw.selected,
                in_sidebar: in_sidebar(state, c),
            })
        })
        .collect();
    let empty = results.is_empty().then(|| {
        if picking {
            if sw.query.trim().is_empty() { "No other people to add.".into() } else { format!("No other people match \"{}\".", sw.query) }
        } else {
            format!("Nothing matches \"{}\".", sw.query)
        }
    });
    let note = listing_note(state).map(|_| "Still finding channels; more may appear.".to_string());
    let groups = result_groups(&groups, sw.selected);
    let picked = sw.picked.iter().map(|id| PickedPerson { id: id.clone(), name: data.person_name(id) }).collect();
    let placeholder = if picking { "Add another person, or Enter to start…".into() } else { "Jump to…".into() };
    Some(QuickSwitcherView { query: sw.query.clone(), placeholder, results, empty, note, groups, picked, can_group_chat })
}

const OPTIONAL: [(Capability, &str, &str); 7] = [
    (Capability::Realtime, "Live updates", "No provider offers live updates; new messages arrive when you refresh (F5)."),
    (Capability::Typing, "Typing indicators", "No provider offers typing indicators. A provider plug-in can add them."),
    (Capability::Receipts, "Read receipts", "No provider offers read receipts. A provider plug-in can add them."),
    (Capability::ActivityFeed, "Activity", "No provider offers an activity feed. A provider plug-in can add one."),
    (Capability::SavedItems, "Saved for later", "No provider offers saved items. A provider plug-in can add them."),
    (Capability::CustomEmoji, "Organisation emoji", "No provider offers your organisation's emoji. A provider plug-in can add them."),
    (
        Capability::Calls,
        "Calls and meetings",
        "No provider offers calls. Join meetings from their link, or add a provider plug-in that offers calls.",
    ),
];

/// Without live updates, a provider that checks says how often.
const CHECKED: &str = "Changes aren't pushed: new messages are checked for, every few seconds in the conversation you have open and every minute or two elsewhere (less often while the window is in the background). F5 checks everything now.";

fn unavailable(data: &Data) -> Vec<Unavailable> {
    let Some(p) = &data.provider else { return Vec::new() };
    OPTIONAL
        .iter()
        .filter(|(cap, _, _)| !p.capabilities.has(*cap))
        .map(|(cap, feature, reason)| {
            let reason = if *cap == Capability::Realtime && p.capabilities.has(Capability::Checks) { CHECKED } else { reason };
            Unavailable { capability: cap.id().into(), feature: (*feature).into(), reason: reason.into() }
        })
        .collect()
}

pub(crate) fn build(state: &State, now: DateTime<Utc>) -> View {
    let data = &state.data;
    let ctx = Ctx { state, now, local: local(&state.ui) };
    let selected = state.ui.selected.as_ref().and_then(|s| data.conversation(s));
    let me_person = data.me.as_ref().and_then(|m| data.people.get(m));
    let me_status = me_person.and_then(|p| active_status(p, now, &ctx.local));
    let me_badge = me_person.and_then(|p| status_badge(p, now, &ctx.local));
    View {
        workspace: data
            .provider
            .as_ref()
            .map_or_else(|| "Hallway".to_string(), |p| if p.id == "graph" { "Hallway".to_string() } else { p.name.clone() }),
        me: data.me.as_ref().map(|m| data.person_name(m)),
        my_presence: me_person.map(|p| presence_word(p.presence).to_string()),
        my_presence_kind: me_person.map(|p| p.presence),
        my_activity: me_person.and_then(|p| p.activity.clone()),
        my_status: me_status.as_ref().map(|(_, full, _)| full.clone()),
        my_status_emoji: me_badge.map(|b| b.emoji),
        my_status_until: me_status.and_then(|(_, _, until)| until),
        can_set_status: data.has(Capability::SetStatus),
        focus: state.ui.focus,
        badge: badge(state),
        has_unread: has_unread(state),
        confirm: state.ui.confirm_delete.as_ref().map(|(conv, id)| ConfirmView {
            question: "Delete this message? Enter deletes it, Esc keeps it.".into(),
            detail: data.message(conv, id).map(|m| crate::markup::plain(&m.body).chars().take(QUOTE_CHARS).collect()).unwrap_or_default(),
            yes: "chat.delete".into(),
            no: "chat.cancelDelete".into(),
            message: id.clone(),
        }),
        notifications: NotificationsView {
            prefs: state.ui.notify.clone(),
            delivery: state.ui.outbox.delivery.as_ref().and_then(|d| d.as_ref().ok().cloned()),
            unavailable: state.ui.outbox.delivery.as_ref().and_then(|d| d.as_ref().err().cloned()),
            recent: state.ui.outbox.recent.iter().cloned().collect(),
        },
        sidebar: sidebar(state),
        timeline: selected.map(|c| timeline(&ctx, c)),
        thread: selected.and_then(|c| state.ui.thread.as_ref().and_then(|t| thread(&ctx, c, t))),
        composer: selected.map(|c| composer(state, c, false)),
        quick_switcher: quick_switcher(state),
        search: search_view(state, now),
        browser: browser(state, now),
        viewer: state.ui.viewer.as_ref().map(|(i, _)| image_view(data, i)),
        document: document_view(state),
        picker: picker(state),
        profile: profile_view(&ctx),
        pinned: pinned_view(&ctx),
        status_editor: status_editor_view(&ctx),
        channel_rename: channel_rename_view(state),
        channel_details: channel_details_view(state),
        reader: state.ui.reader.as_ref().map(|r| reader(&ctx, r)),
        notice: state.ui.notice.clone(),
        unavailable: unavailable(data),
        time: {
            let l = local(&state.ui);
            TimeView { zone: l.zone.name(), hours: l.hours, dates: l.dates, chosen: state.ui.time.clone() }
        },
        saved: state.ui.saved_at.map(|t| {
            let l = local(&state.ui);
            let when = if l.date(t) == l.date(now) { l.clock(t) } else { format!("{}, {}", l.day(l.date(t), l.date(now)), l.clock(t)) };
            if state.ui.saved_offline {
                format!("Saved copy from {when} · offline; F5 tries again")
            } else {
                format!("Saved copy from {when} · connecting…")
            }
        }),
        appearance: AppearanceView {
            theme: state.ui.appearance.theme.clone(),
            themes: crate::appearance::PALETTES.iter().map(|p| ThemeChoice { id: p.id, label: p.label, dark: p.dark }).collect(),
        },
        account: account_view(state),
        settings: settings_view(state),
        calls: CallsView { prefs: state.ui.calls.prefs.clone(), has_teams_app: state.ui.calls.has_teams_app },
        call_alerts: state
            .ui
            .calls
            .alerts
            .iter()
            .take(2)
            .map(|a| CallAlertView {
                id: a.id.clone(),
                kind: a.kind,
                conversation: a.conversation.clone(),
                title: a.title.clone(),
                detail: a.detail.clone(),
                can_join: a.join_url.is_some(),
            })
            .collect(),
        call_alerts_more: state.ui.calls.alerts.len().saturating_sub(2),
    }
}

fn account_view(state: &State) -> crate::account::AccountView {
    let a = &state.ui.account;
    let needs_reauth = a.needs_reauth
        || state.ui.notice.as_deref().is_some_and(|n| {
            let low = n.to_ascii_lowercase();
            low.contains("sign in again") || low.contains("not signed in")
        });
    crate::account::AccountView {
        managed: a.managed,
        mode: a.mode.clone(),
        active_profile: a.active_profile.clone(),
        built_in_client_id: hallway_auth::BUILT_IN_CLIENT_ID.unwrap_or_default().to_string(),
        default_tenant: hallway_auth::DEFAULT_TENANT.to_string(),
        profiles: a.profiles.clone(),
        error: a.error.clone(),
        needs_reauth,
        keep_saved: a.keep_saved,
        cache_dir: a.cache_dir.clone(),
        relay_url: a.relay_url.clone(),
        relay_has_token: a.relay_has_token,
        relay_status: a.relay_status.clone(),
    }
}

fn settings_view(state: &State) -> Option<crate::account::SettingsView> {
    let modal = state.ui.settings_modal.as_ref()?;
    Some(crate::account::SettingsView {
        tab: modal.tab,
        tabs: crate::account::SettingsTab::ALL.iter().map(|t| (t.id(), t.label())).collect(),
        confirm_sign_out: modal.confirm_sign_out.clone(),
        confirm_remove: modal.confirm_remove.clone(),
        show_guide: modal.show_guide,
        add_request: modal.add_request,
        cursor: modal.cursor,
        scopes: crate::account::scope_views(),
        redirect_uri: "http://localhost",
        slug_names: !state.ui.channel_slugs_off,
        emoticons: !state.ui.emoticons_off,
        skin_tone: state.ui.skin_tone,
        external_previews: !state.ui.external_previews_off,
    })
}

fn profile_view(ctx: &Ctx<'_>) -> Option<ProfileView> {
    let state = ctx.state;
    let (id, _) = state.ui.profile.as_ref()?;
    let data = &state.data;
    let person = data.people.get(id);
    let extended = data.profiles.get(id);
    let name = extended.map(|p| p.display_name.clone()).or_else(|| person.map(|p| p.display_name.clone())).unwrap_or_else(|| id.to_string());
    let presence = person.map(|p| p.presence).unwrap_or_default();
    let is_me = data.is_me(id);
    let st = person.and_then(|p| active_status(p, ctx.now, &ctx.local));
    Some(ProfileView {
        person: id.clone(),
        name: name.clone(),
        avatar: Avatar { initials: initials(&name), photo: data.ready_photo(id) },
        presence,
        presence_label: presence_word(presence).to_string(),
        activity: person.and_then(|p| p.activity.clone()),
        status_text: st.as_ref().map(|(_, full, _)| full.clone()),
        status_until: st.and_then(|(_, _, until)| until),
        job_title: extended.and_then(|p| p.job_title.clone()),
        department: extended.and_then(|p| p.department.clone()),
        office_location: extended.and_then(|p| p.office_location.clone()),
        email: extended.and_then(|p| p.mail.clone().or_else(|| p.user_principal_name.clone())),
        loading: data.loading_profile.contains(id),
        is_me,
        can_message: !is_me && !id.as_str().contains(':') && data.has(Capability::StartChats),
        can_call: !is_me && !id.as_str().contains(':') && data.has(Capability::Meetings),
    })
}

fn call_event_view(data: &Data, ev: &hallway_model::CallEvent) -> CallEventView {
    use hallway_model::CallEvent;
    match ev {
        CallEvent::Started { call_type, initiator, .. } => {
            let noun = match call_type.as_deref() {
                Some("meeting") => "a meeting",
                Some("screenShare") => "screen sharing",
                _ => "a call",
            };
            let text = match initiator {
                Some(id) => format!("{} started {noun}", data.person_name(id)),
                None => format!("Started {noun}"),
            };
            CallEventView { kind: "started".into(), text, detail: None, action_label: None, action_url: None }
        }
        CallEvent::Ended { call_type, duration_seconds, participants, .. } => {
            let noun = match call_type.as_deref() {
                Some("meeting") => "Meeting ended",
                Some("screenShare") => "Screen sharing ended",
                _ => "Call ended",
            };
            let mut bits = Vec::new();
            if let Some(secs) = duration_seconds {
                bits.push(crate::calls::format_duration(*secs));
            }
            if !participants.is_empty() {
                let n = participants.len();
                bits.push(if n == 1 { "1 participant".into() } else { format!("{n} participants") });
            }
            let detail = (!bits.is_empty()).then(|| bits.join(" · "));
            CallEventView { kind: "ended".into(), text: noun.into(), detail, action_label: None, action_url: None }
        }
        CallEvent::Recording { name, duration_seconds, url, .. } => {
            let text = match name.as_deref() {
                Some(n) => format!("Recording ready: {n}"),
                None => "Recording ready".into(),
            };
            let detail = duration_seconds.map(crate::calls::format_duration);
            CallEventView {
                kind: "recording".into(),
                text,
                detail,
                action_label: url.as_ref().map(|_| "Open recording".into()),
                action_url: url.clone(),
            }
        }
        CallEvent::Transcript { url, .. } => CallEventView {
            kind: "transcript".into(),
            text: "Transcript ready".into(),
            detail: None,
            action_label: url.as_ref().map(|_| "Open transcript".into()),
            action_url: url.clone(),
        },
    }
}

fn channel_rename_view(state: &State) -> Option<ChannelRenameView> {
    let r = state.ui.channel_rename.as_ref()?;
    let original = state.data.conversation(&r.conversation).map_or_else(|| r.conversation.to_string(), |c| full_name(&state.data, c));
    Some(ChannelRenameView {
        conversation: r.conversation.clone(),
        original,
        text: r.text.clone(),
        has_custom: state.ui.channel_names.contains_key(&r.conversation),
    })
}

fn status_editor_view(ctx: &Ctx<'_>) -> Option<StatusEditorView> {
    let ed = ctx.state.ui.status_editor.as_ref()?;
    let data = &ctx.state.data;
    let has_active_status = data.me.as_ref().and_then(|me| data.people.get(me)).and_then(|p| active_status(p, ctx.now, &ctx.local)).is_some();
    let formatted = ed.format_message();
    let chars = formatted.as_deref().map_or(0, |s| s.chars().count());
    let expiries = crate::status::StatusExpiry::ALL
        .iter()
        .map(|e| StatusExpiryChoice {
            id: e.id().to_string(),
            label: e.label().to_string(),
            short_label: e.short_label().to_string(),
            selected: *e == ed.expiry,
        })
        .collect();
    let choices: [(Option<Presence>, &str); 8] = [
        (None, "Keep"),
        (Some(Presence::Unknown), "Auto"),
        (Some(Presence::Available), "Available"),
        (Some(Presence::Busy), "Busy"),
        (Some(Presence::DoNotDisturb), "DND"),
        (Some(Presence::BeRightBack), "BRB"),
        (Some(Presence::Away), "Away"),
        (Some(Presence::Offline), "Offline"),
    ];
    let availabilities = choices
        .into_iter()
        .map(|(p, label)| StatusPresenceChoice {
            id: crate::status::availability_id(p).to_string(),
            label: label.to_string(),
            presence: p.filter(|x| *x != Presence::Unknown),
            selected: p == ed.presence,
        })
        .collect();
    let raw_presets = crate::commands::status_preset_list(&ctx.state.ui);
    let chosen = ed.selected.min(raw_presets.len().saturating_sub(1));
    let presets = raw_presets
        .into_iter()
        .enumerate()
        .map(|(i, (p, group))| StatusPresetRow {
            id: p.id,
            group: group.to_string(),
            emoji: p.emoji,
            text: p.text,
            expiry_label: p.expiry.label().to_string(),
            presence_label: p.presence.map(|pr| presence_word(pr).to_string()),
            presence: p.presence,
            custom: p.custom,
            selected: i == chosen,
        })
        .collect();
    Some(StatusEditorView {
        emoji: ed.emoji.clone(),
        text: ed.text.clone(),
        chars,
        max_chars: crate::status::MAX_STATUS_CHARS,
        expiry: ed.expiry.id().to_string(),
        expiries,
        availability: crate::status::availability_id(ed.presence).to_string(),
        availabilities,
        presets,
        has_active_status,
        can_save_preset: formatted.is_some(),
    })
}

/// Members shown for a channel in both the timeline header and the channel details sidebar:
/// prefers the authoritative list from `LoadChannelDetails`, then `conv.members` (from fixtures or
/// providers that supply members up front), falling back to unique authors of loaded messages.
fn channel_member_ids(data: &Data, conv: &Conversation) -> Vec<PersonId> {
    if let Some(details) = data.channel_details.get(&conv.id)
        && !details.members.is_empty()
    {
        return details.members.iter().map(|p| p.id.clone()).collect();
    }
    if !conv.members.is_empty() {
        return conv.members.clone();
    }
    let mut ids = Vec::new();
    for m in data.messages(&conv.id).iter().filter(|m| !m.deleted) {
        if !ids.contains(&m.author) {
            ids.push(m.author.clone());
        }
    }
    ids.sort_by_key(|a| data.person_name(a).to_lowercase());
    ids
}

fn channel_details_view(state: &State) -> Option<ChannelDetailsView> {
    let (conv_id, _) = state.ui.channel_details.as_ref()?;
    let data = &state.data;
    let conv = data.conversation(conv_id)?;
    let (prefix, label, _) = conversation_label_for(state, conv);
    let title = format!("{prefix}{label}");
    let team = conv.team().and_then(|t| data.teams.get(t)).map(|t| t.name.clone());
    let loading = data.loading_channel_details.contains(conv_id);
    let details = data.channel_details.get(conv_id);
    let membership = details.and_then(|d| d.membership_type.as_deref()).map(|m| match m {
        "standard" => "Standard channel".to_string(),
        "private" => "Private channel".to_string(),
        "shared" => "Shared channel".to_string(),
        other => other.to_string(),
    });
    let description = details.and_then(|d| d.description.clone());
    let web_url = details.and_then(|d| d.web_url.clone());
    let member_ids = channel_member_ids(data, conv);
    let loc = local(&state.ui);
    let members: Vec<ChannelMemberRow> = member_ids
        .into_iter()
        .map(|id| {
            let person = data.people.get(&id);
            let presence = person.map_or(Presence::Unknown, |p| p.presence);
            let badge = person.and_then(|p| status_badge(p, state.now, &loc));
            ChannelMemberRow {
                name: data.person_name(&id),
                presence,
                presence_dot: presence_dot(presence).into(),
                status_icon: badge.as_ref().and_then(|b| b.icon.clone()),
                status_emoji: badge.as_ref().map(|b| b.emoji.clone()),
                status_text: badge.map(|b| b.text),
                id,
            }
        })
        .collect();
    let members_note = details.and_then(|d| d.members_note.clone());
    let files = details.map(|d| d.files.clone()).unwrap_or_default();
    let files_note = details.and_then(|d| d.files_note.clone());
    Some(ChannelDetailsView {
        conversation: conv_id.clone(),
        title,
        team,
        membership,
        description,
        web_url,
        loading,
        members,
        members_note,
        files,
        files_note,
    })
}

fn pinned_view(ctx: &Ctx<'_>) -> Option<PinnedView> {
    let (conv_id, selected, _) = ctx.state.ui.pinned.as_ref()?;
    let data = &ctx.state.data;
    let conv = data.conversation(conv_id)?;
    let (_, label, _) = conversation_label_for(ctx.state, conv);
    let title = format!("Pinned in {label}");
    let list = data.pinned.get(conv_id).map(Vec::as_slice).unwrap_or(&[]);
    let chosen = (*selected).min(list.len().saturating_sub(1));
    let reply_index = replies_map(data, conv);
    let items: Vec<MessageRow> = list
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let replies = reply_index.get(&m.id).map_or(&[][..], Vec::as_slice);
            let mut row = ctx.row(conv, m, None, replies);
            row.selected = i == chosen;
            row.actions.clear();
            row
        })
        .collect();
    let empty = items.is_empty().then(|| "No pinned messages in this chat.".to_string());
    Some(PinnedView { conversation: conv_id.clone(), title, items, empty })
}

/// Unread one-to-one messages, unread meeting chat messages, and mentions anywhere else, over the
/// sidebar's conversations.
fn badge(state: &State) -> usize {
    let data = &state.data;
    sidebar_order(state)
        .iter()
        .filter_map(|id| data.conversation(id))
        .filter(|c| !state.is_muted(c))
        .map(|c| {
            let (unread, mentions) = data.unread(c);
            if matches!(c.kind, ConversationKind::Direct) || c.meeting { unread } else { mentions }
        })
        .sum()
}

/// Whether any non-muted sidebar conversation has unread messages.
fn has_unread(state: &State) -> bool {
    sidebar_order(state).iter().filter_map(|id| state.data.conversation(id)).any(|c| state.wants_attention(c))
}

pub(crate) fn messages_of(state: &State, now: DateTime<Utc>, conversation: &str, limit: usize) -> Option<Vec<MessageRow>> {
    let conv = state.data.find_conversation(conversation)?;
    let ctx = Ctx { state, now, local: local(&state.ui) };
    let reply_index = replies_map(&state.data, conv);
    let msgs = state.data.messages(&conv.id);
    let start = msgs.len().saturating_sub(limit);
    Some(
        msgs[start..]
            .iter()
            .map(|m| {
                let replies = reply_index.get(&m.id).map_or(&[][..], Vec::as_slice);
                ctx.row(conv, m, None, replies)
            })
            .collect(),
    )
}

/// Update only the active composer (main or thread) on a cached [`View`] without rebuilding the
/// sidebar or timeline. Returns `false` if no conversation is selected.
pub(crate) fn patch_composer(state: &State, view: &mut View) -> bool {
    let Some(conv) = state.ui.selected.as_ref().and_then(|id| state.data.conversation(id)) else {
        return false;
    };
    view.composer = Some(composer(state, conv, false));
    if let Some(t) = view.thread.as_mut() {
        t.composer = composer(state, conv, true);
    }
    true
}
