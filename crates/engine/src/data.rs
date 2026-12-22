//! What the provider reported, and how events change it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use std::sync::Arc;

use hallway_model::{
    Conversation, ConversationId, ImageId, LinkPreview, Message, MessageId, OutgoingChannelMention, OutgoingMention, Person, PersonId, Presence,
    Team, TeamId,
};
use hallway_provider::{Activity, Capability, ProviderEvent, ProviderInfo, ProviderRequest};

use crate::State;
use crate::images::{Picture, decode};

/// Pictures asked for from the newest messages of the open conversation (and thread).
const IMAGE_WINDOW: usize = PAGE as usize;

/// Ask for the kept settings once the account is known, and save them after a change, but
/// only once they have arrived: saving first would replace them with this device's defaults.
pub(crate) fn sync_settings(state: &mut State) {
    if state.data.me.is_none() || !state.data.has(Capability::Settings) {
        return;
    }
    if !state.ui.settings_asked {
        state.ui.settings_asked = true;
        state.queue.push_back(ProviderRequest::LoadSettings);
    } else if state.ui.settings_loaded && state.ui.settings_dirty {
        state.ui.settings_dirty = false;
        state.queue.push_back(ProviderRequest::SaveSettings { settings: crate::settings::to_json(&state.ui) });
    }
}

/// Ask the provider to list every conversation once the snapshot is in and the kept settings
/// have arrived (or can't), naming first the sidebar's conversations whose details are missing.
pub(crate) fn request_listing(state: &mut State) {
    if state.data.me.is_none() || state.data.listing.asked || !settings_settled(state) || !state.data.has(Capability::Conversations) {
        return;
    }
    state.data.listing.asked = true;
    let ui = &state.ui;
    let mut first: Vec<ConversationId> = Vec::new();
    for id in ui.starred.iter().chain(ui.sections.iter().flat_map(|s| s.members.iter())).chain(ui.sidebar.iter()) {
        if state.data.conversation(id).is_none() && !first.contains(id) {
            first.push(id.clone());
        }
    }
    // Back to just before the saved copy (what came since), at most `LIST_CHAT_DAYS`.
    let floor = state.now.checked_sub_signed(chrono::Duration::days(LIST_CHAT_DAYS)).unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
    let since = state.ui.copied_at.map_or(floor, |t| t.checked_sub_signed(chrono::Duration::hours(1)).unwrap_or(floor).max(floor));
    state.data.listing.since = Some(since);
    state.queue.push_back(ProviderRequest::ListConversations { first, since: Some(since) });
}

/// Ask for a page of older chats, unless there are none or one is on its way.
pub(crate) fn request_older_chats(state: &mut State) -> bool {
    let l = &mut state.data.listing;
    if !l.more || l.fetching {
        return false;
    }
    l.fetching = true;
    state.queue.push_back(ProviderRequest::MoreChats);
    true
}

/// Ask the directory for the people a search or `@mention` names (two letters or more), once per query.
pub(crate) fn request_people(state: &mut State) {
    if !state.data.has(Capability::StartChats) {
        return;
    }
    let mention_query = matches!(state.ui.focus, crate::ui::Focus::Composer | crate::ui::Focus::Thread)
        .then(|| {
            let key = state.ui.draft_key()?;
            let draft = state.ui.drafts.get(&key).map(String::as_str).unwrap_or_default();
            let cursor = state.ui.draft_cursors.get(&key).map_or(draft.len(), |s| s.clamp(draft).cursor);
            let existing = state.ui.draft_mentions.get(&key).map(Vec::as_slice).unwrap_or(&[]);
            crate::mentions::completing(&draft[..cursor], existing).map(|(_, q)| q.to_string())
        })
        .flatten();
    let query = state
        .ui
        .switcher
        .as_ref()
        .map(|s| s.query.clone())
        .or_else(|| state.ui.browser.as_ref().filter(|b| b.kind == crate::ui::BrowseKind::Chats).map(|b| b.query.clone()))
        .or(mention_query);
    let Some(q) = query.map(|q| q.trim().to_string()) else { return };
    if q.chars().count() < 2 || q == state.ui.people_asked {
        return;
    }
    state.ui.people_asked.clone_from(&q);
    state.queue.push_back(ProviderRequest::FindPeople { query: q });
}

/// Most people watched at once: the sidebar's and the open conversation's come first.
const MAX_WATCHED: usize = 300;

/// Tell the provider whose availability is on screen (me, the sidebar's chats, the open
/// conversation, the history rows shown) whenever that changes.
pub(crate) fn watch_presence(state: &mut State) {
    if state.data.me.is_none() || !state.data.has(Capability::Presence) {
        return;
    }
    let data = &state.data;
    let mut people: Vec<PersonId> = data.me.iter().cloned().collect();
    let add = |c: &Conversation, people: &mut Vec<PersonId>| {
        for m in &c.members {
            if !people.contains(m) {
                people.push(m.clone());
            }
        }
    };
    for id in crate::view::sidebar_order(state) {
        if let Some(c) = data.conversation(&id).filter(|c| !c.is_channel()) {
            add(c, &mut people);
        }
    }
    if let Some(c) = state.ui.selected.as_ref().and_then(|s| data.conversation(s)) {
        add(c, &mut people);
        // Channels don't list members on Graph; watch authors of messages loaded in the open
        // conversation (newest first) so their status badges appear without polling closed channels.
        for m in data.messages(&c.id).iter().rev() {
            if !m.author.as_str().contains(':') && !people.contains(&m.author) {
                people.push(m.author.clone());
            }
        }
    }
    if let Some(b) = &state.ui.browser
        && b.kind == crate::ui::BrowseKind::Chats
    {
        let all = crate::switcher::browse(state, b.kind, &b.query);
        let start = b.selected.saturating_sub(crate::view::BROWSER_WINDOW / 2);
        for id in all.iter().skip(start).take(crate::view::BROWSER_WINDOW) {
            if let Some(c) = data.conversation(id) {
                add(c, &mut people);
            }
        }
    }
    people.truncate(MAX_WATCHED);
    people.sort();
    if people != state.data.watched {
        state.data.watched.clone_from(&people);
        state.queue.push_back(ProviderRequest::WatchPresence { people });
    }
}

/// With no command for this long, the person counts as idle.
const IDLE_AFTER_MINUTES: i64 = 5;

/// How present the person is: away while the window is hidden, idle while it is behind
/// another or nothing was pressed for a few minutes, active otherwise.
pub(crate) fn activity(state: &State) -> Activity {
    let w = state.ui.window;
    if w.hidden {
        Activity::Away
    } else if w.unfocused || state.now - state.ui.last_input >= chrono::Duration::minutes(IDLE_AFTER_MINUTES) {
        Activity::Idle
    } else {
        Activity::Active
    }
}

/// Tell the provider which conversation is open and how present the person is, whenever
/// either changes, so it can keep them current (`watchConversations`).
pub(crate) fn watch_conversations(state: &mut State) {
    if state.data.me.is_none() || !state.data.has(Capability::Checks) {
        return;
    }
    let now = (state.ui.selected.clone(), activity(state));
    if state.data.watching.as_ref() != Some(&now) {
        state.data.watching = Some(now.clone());
        let (open, activity) = now;
        state.queue.push_back(ProviderRequest::WatchConversations { open, activity });
    }
}

/// Most link previews requested per message.
const MAX_PREVIEWS_PER_MESSAGE: usize = 3;

/// Whether a URL is one Microsoft Graph itself can resolve into a preview (OneDrive/SharePoint
/// documents/folders, or Teams message deep links).
pub(crate) fn is_microsoft_preview_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    if host.ends_with(".sharepoint.com") || host.ends_with(".sharepoint.us") || host == "1drv.ms" || host == "onedrive.live.com" {
        return true;
    }
    (host == "teams.microsoft.com" || host == "teams.cloud.microsoft") && rest[host.len()..].starts_with("/l/message/")
}

/// Whether `url` is a Teams channel deep link (`/l/channel/…`), which opens in-app and should
/// never fetch or show a web link preview.
pub(crate) fn is_channel_link(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    (host == "teams.microsoft.com" || host == "teams.cloud.microsoft") && rest[host.len()..].starts_with("/l/channel/")
}

/// Whether `url` is a public external `https://` web link eligible for OpenGraph previews.
fn is_external_preview_url(url: &str) -> bool {
    if is_microsoft_preview_url(url) || is_channel_link(url) || crate::commands::meeting_link(url).is_some() {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    host.contains('.')
        && host != "localhost"
        && !host.ends_with(".localhost")
        && !host.ends_with(".local")
        && !host.ends_with(".internal")
        && host.parse::<std::net::IpAddr>().is_err()
}

/// Collect visible messages across the open conversation, open thread, and active reader.
fn visible_messages(state: &State) -> Vec<&Message> {
    let mut out: Vec<&Message> = Vec::new();
    if let Some(conv) = &state.ui.selected {
        let msgs = state.data.messages(conv);
        let thread = state.ui.thread.as_ref();
        out.extend(
            msgs.iter()
                .rev()
                .take(IMAGE_WINDOW)
                .chain(msgs.iter().filter(|m| thread.is_some() && (m.reply_to.as_ref() == thread || Some(&m.id) == thread)))
                .filter(|m| !m.deleted),
        );
    }
    if let Some(r) = &state.ui.reader {
        for (conv, root) in crate::view::reader_items(state, r.kind).into_iter().take(15) {
            let msgs = state.data.messages(&conv);
            match &root {
                None => out.extend(msgs.iter().rev().filter(|m| !m.deleted).take(IMAGE_WINDOW)),
                Some(root) => out.extend(msgs.iter().filter(|m| !m.deleted && (&m.id == root || m.reply_to.as_ref() == Some(root)))),
            }
        }
    }
    out
}

/// Ask for link and document metadata previews for URLs in visible messages.
pub(crate) fn request_previews(state: &mut State) {
    if !state.data.has(Capability::Images) {
        return;
    }
    let external = !state.ui.external_previews_off;
    let mut urls: Vec<String> = Vec::new();
    for m in visible_messages(state) {
        let mut per_msg = 0usize;
        for a in &m.attachments {
            if let hallway_model::Attachment::File { name, url, size } = a
                && (size.is_none() || hallway_model::is_markdown_name(name))
                && is_microsoft_preview_url(url)
                && !m.images.iter().any(|i| !i.preview && i.link.as_ref() == Some(url))
                && per_msg < MAX_PREVIEWS_PER_MESSAGE
            {
                urls.push(url.clone());
                per_msg += 1;
            }
        }
        for url in crate::markup::links(&m.body) {
            if per_msg >= MAX_PREVIEWS_PER_MESSAGE {
                break;
            }
            let allowed = is_microsoft_preview_url(&url) || (external && is_external_preview_url(&url));
            if allowed && !urls.contains(&url) {
                urls.push(url);
                per_msg += 1;
            }
        }
    }
    for url in urls {
        let missing = !state.data.previews.contains_key(&url);
        if missing {
            state.data.previews.insert(url.clone(), PreviewState::Loading);
            state.queue.push_back(ProviderRequest::LoadPreview { url });
            continue;
        }
        let needs_markdown = matches!(
            state.data.previews.get(&url),
            Some(PreviewState::Ready(p))
                if p.markdown.is_none()
                    && p.markdown_error.is_none()
                    && (hallway_model::is_markdown_name(&p.title) || hallway_model::is_markdown_name(&url))
        );
        if needs_markdown && state.data.markdown_tried.insert(url.clone()) {
            // Cached preview from an earlier saved copy before Markdown content was fetched.
            state.queue.push_back(ProviderRequest::LoadPreview { url });
        }
    }
}

/// Record an image load failure without wiping a photo kept from the saved copy.
fn image_failed(state: &mut State, id: ImageId, error: String) {
    if !(state.data.encoded.contains_key(&id) && matches!(state.data.images.get(&id), Some(Pic::Ready(_)))) {
        state.data.images.insert(id, Pic::Failed(error));
    }
}

/// Record a link preview failure without wiping a ready preview.
fn preview_failed(state: &mut State, url: String) {
    if !matches!(state.data.previews.get(&url), Some(PreviewState::Ready(_))) {
        state.data.previews.insert(url, PreviewState::Failed);
    }
}

/// Ask for the pictures the person is about to see: those in the newest messages of the open
/// conversation, open thread, and active reader that have not been asked for yet.
pub(crate) fn request_images(state: &mut State) {
    if !state.data.has(Capability::Images) {
        return;
    }
    // Photos of the people in the sidebar's one-to-one chats.
    let mut wanted: Vec<ImageId> = crate::view::sidebar_order(state)
        .iter()
        .filter_map(|id| state.data.conversation(id))
        .filter_map(|c| state.data.other_person(c))
        .filter_map(|p| p.photo.clone())
        .collect();
    for m in visible_messages(state) {
        wanted.extend(m.images.iter().map(|i| i.id.clone()));
        wanted.extend(m.reactions.iter().filter_map(|r| r.image.clone()));
        wanted.extend(state.data.people.get(&m.author).and_then(|p| p.photo.clone()));
        for url in crate::markup::links(&m.body) {
            if let Some(PreviewState::Ready(p)) = state.data.previews.get(&url)
                && let Some(img) = &p.image
            {
                wanted.push(img.id.clone());
            }
        }
    }
    // The picture shown big.
    wanted.extend(state.ui.viewer.as_ref().map(|(i, _)| i.id.clone()));
    state.data.image_tick += 1;
    let tick = state.data.image_tick;
    for id in &wanted {
        state.data.image_used.insert(id.clone(), tick);
    }
    forget_pictures(&mut state.data, &wanted);
    for id in wanted {
        // A photo from the saved copy stays on screen while it is asked for again.
        if state.data.stale.remove(&id) {
            state.queue.push_back(ProviderRequest::LoadImage { id });
        } else if !state.data.images.contains_key(&id) {
            // Re-decode from compressed bytes kept in memory rather than hitting the network again.
            if let Some(bytes) = state.data.encoded.get(&id).cloned() {
                match decode(&bytes) {
                    Ok(p) => {
                        state.data.images.insert(id, Pic::Ready(Arc::new(p)));
                        continue;
                    }
                    Err(_) => {
                        state.data.encoded.remove(&id);
                    }
                }
            }
            state.data.images.insert(id.clone(), Pic::Loading);
            state.queue.push_back(ProviderRequest::LoadImage { id });
        }
    }
}

/// Decode any visible pictures whose compressed bytes were already restored into `data.encoded`,
/// so they show on frame 0 before any network answer without decoding off-screen pictures.
pub(crate) fn decode_cached_visible(state: &mut State) {
    let mut wanted: Vec<ImageId> = Vec::new();
    for m in visible_messages(state) {
        wanted.extend(m.images.iter().map(|i| i.id.clone()));
        wanted.extend(m.reactions.iter().filter_map(|r| r.image.clone()));
        for url in crate::markup::links(&m.body) {
            if let Some(PreviewState::Ready(p)) = state.data.previews.get(&url)
                && let Some(img) = &p.image
            {
                wanted.push(img.id.clone());
            }
        }
    }
    for id in wanted {
        if state.data.images.contains_key(&id) {
            continue;
        }
        if let Some(bytes) = state.data.encoded.get(&id).cloned() {
            match decode(&bytes) {
                Ok(p) => {
                    state.data.images.insert(id, Pic::Ready(Arc::new(p)));
                }
                Err(_) => {
                    state.data.encoded.remove(&id);
                }
            }
        }
    }
}

/// What decoded pictures may take together before those longest off screen let go of their
/// pixels (keeping their much smaller compressed bytes so reopening decodes locally).
pub(crate) const PICTURE_MEMORY: usize = 48 << 20;
/// What compressed picture bytes may take together before the oldest off-screen ones are dropped.
pub(crate) const ENCODED_MEMORY: usize = 64 << 20;

/// The memory a picture takes: its pixels and the bytes it came as.
pub(crate) fn picture_bytes(data: &Data, id: &ImageId) -> usize {
    let pixels = match data.images.get(id) {
        Some(Pic::Ready(p)) => p.rgba.len(),
        _ => 0,
    };
    pixels + data.encoded.get(id).map_or(0, |b| b.len())
}

/// Let go of decoded pixels off screen longest until the rest fit [`PICTURE_MEMORY`] (keeping
/// their compressed bytes up to [`ENCODED_MEMORY`] so revisiting a conversation decodes locally
/// instead of re-downloading). Pictures `wanted` now always stay.
fn forget_pictures(data: &mut Data, wanted: &[ImageId]) {
    let decoded_budget = data.picture_memory.unwrap_or(PICTURE_MEMORY);
    let mut decoded_total: usize = data.images.values().map(|p| if let Pic::Ready(pic) = p { pic.rgba.len() } else { 0 }).sum();
    if decoded_total > decoded_budget {
        let mut old: Vec<(u64, ImageId)> = data
            .images
            .iter()
            .filter(|(id, p)| matches!(p, Pic::Ready(_)) && !wanted.contains(id) && !id.as_str().starts_with("draft-attachment:"))
            .map(|(id, _)| (data.image_used.get(id).copied().unwrap_or(0), id.clone()))
            .collect();
        old.sort();
        for (_, id) in old {
            if decoded_total <= decoded_budget {
                break;
            }
            if let Some(Pic::Ready(pic)) = data.images.remove(&id) {
                decoded_total -= pic.rgba.len();
            }
        }
    }

    let encoded_budget = data.picture_memory.unwrap_or(ENCODED_MEMORY);
    let mut encoded_total: usize = data.encoded.values().map(|b| b.len()).sum();
    if encoded_total > encoded_budget {
        let mut old: Vec<(u64, ImageId)> = data
            .encoded
            .keys()
            .filter(|id| !wanted.contains(id) && !matches!(data.images.get(*id), Some(Pic::Ready(_))))
            .map(|id| (data.image_used.get(id).copied().unwrap_or(0), id.clone()))
            .collect();
        old.sort();
        for (_, id) in old {
            if encoded_total <= encoded_budget {
                break;
            }
            if let Some(bytes) = data.encoded.remove(&id) {
                encoded_total -= bytes.len();
            }
            data.image_used.remove(&id);
        }
    }
}

/// Merge a newly reported person with what is already known: keep resolved display names (never
/// regressing to `"Unknown"` or a shortened first-name prefix), and keep availability, status,
/// photo, and email when the new report omits them (a chat list names people, not whether they're
/// around or what their status is), so nothing flickers away until the next presence poll.
fn merge_person(known: Option<&Person>, mut p: Person) -> Person {
    if let Some(k) = known {
        if !Person::prefer_name(&k.display_name, &p.display_name, &p.id) {
            p.display_name.clone_from(&k.display_name);
        }
        if p.presence == Presence::Unknown {
            p.presence = k.presence;
            if p.activity.is_none() {
                p.activity.clone_from(&k.activity);
            }
            if p.status_text.is_none() {
                p.status_text.clone_from(&k.status_text);
                p.status_expires_at = k.status_expires_at;
            }
        }
        if p.photo.is_none() {
            p.photo.clone_from(&k.photo);
        }
        if p.email.is_none() {
            p.email.clone_from(&k.email);
        }
    }
    p
}

/// How old a message can be for the provider's summary alone to put a chat in the sidebar as
/// unread (before its messages are here to say).
const SUMMARY_UNREAD_DAYS: i64 = 30;

/// How many messages are asked for per conversation.
pub(crate) const PAGE: u32 = 50;

/// A message this client sent that the provider has not confirmed yet.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    pub(crate) client_ref: String,
    pub(crate) message: Message,
    pub(crate) mentions: Vec<OutgoingMention>,
    pub(crate) channel_mentions: Vec<OutgoingChannelMention>,
    pub(crate) images: Vec<hallway_model::OutgoingImage>,
    pub(crate) failed: Option<String>,
    /// The file it shares, if it shares one: its name and bytes, kept to send again.
    pub(crate) file: Option<(String, Arc<Vec<u8>>)>,
}

/// Where a picture is.
#[derive(Clone, Debug)]
pub(crate) enum Pic {
    Loading,
    Ready(Arc<Picture>),
    Failed(String),
}

/// Where a link preview is.
#[derive(Clone, Debug)]
pub(crate) enum PreviewState {
    Loading,
    Ready(Box<LinkPreview>),
    Failed,
}

/// Listing every conversation after a snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Listing {
    pub(crate) asked: bool,
    pub(crate) done: bool,
    /// How far back chats were listed (their last message); older ones come on demand.
    pub(crate) since: Option<chrono::DateTime<chrono::Utc>>,
    /// Older chats remain to be listed (`moreChats`).
    pub(crate) more: bool,
    /// A page of older chats is on its way.
    pub(crate) fetching: bool,
}

/// How far back chats are listed at the start without a saved copy (and at most with one).
const LIST_CHAT_DAYS: i64 = 30;

/// Copy-on-write wrapper around [`Data`]: cloning [`State`] before every command (`Session::execute`)
/// is an O(1) atomic refcount bump when a command only touches `ui` (every keystroke, cursor move,
/// switcher query), and clones `Data` only if the command mutates it.
#[derive(Clone, Default)]
pub(crate) struct CowData(Arc<Data>);

impl CowData {
    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for CowData {
    type Target = Data;
    fn deref(&self) -> &Data {
        &self.0
    }
}

impl std::ops::DerefMut for CowData {
    fn deref_mut(&mut self) -> &mut Data {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Data {
    /// Pictures asked for, by id.
    pub(crate) images: HashMap<ImageId, Pic>,
    /// Link previews asked for, by URL.
    pub(crate) previews: HashMap<String, PreviewState>,
    /// When each picture was last wanted on screen (a count of `request_images` calls), so the
    /// longest unwanted go first when pictures take more than their share.
    pub(crate) image_used: HashMap<ImageId, u64>,
    pub(crate) image_tick: u64,
    /// The most memory pictures not on screen may keep, when not [`PICTURE_MEMORY`].
    pub(crate) picture_memory: Option<usize>,
    /// Pictures as they came (encoded), to keep with the saved copy.
    pub(crate) encoded: HashMap<ImageId, Arc<Vec<u8>>>,
    /// Photos shown from the saved copy, asked for again in the background in case they changed.
    pub(crate) stale: HashSet<ImageId>,
    /// Markdown preview URLs already fetched (or retried after a stale saved copy) this session.
    pub(crate) markdown_tried: HashSet<String>,
    /// The provider's answer to the latest search: its id and messages.
    pub(crate) search_hits: (u64, Vec<Message>),
    pub(crate) provider: Option<ProviderInfo>,
    pub(crate) me: Option<PersonId>,
    pub(crate) people: BTreeMap<PersonId, Person>,
    /// Extended directory profiles fetched on demand for the profile card.
    pub(crate) profiles: HashMap<PersonId, hallway_model::PersonProfile>,
    pub(crate) loading_profile: HashSet<PersonId>,
    /// Pinned messages per chat, fetched on demand.
    pub(crate) pinned: HashMap<ConversationId, Vec<Message>>,
    pub(crate) pinned_asked: HashSet<ConversationId>,
    /// Channel metadata, members and files fetched on demand.
    pub(crate) channel_details: HashMap<ConversationId, hallway_model::ChannelDetails>,
    pub(crate) loading_channel_details: HashSet<ConversationId>,
    pub(crate) teams: BTreeMap<TeamId, Team>,
    pub(crate) conversations: Vec<Conversation>,
    /// Where each conversation is in `conversations` (a large organisation has thousands).
    pub(crate) index: HashMap<ConversationId, usize>,
    /// Conversations kept from before the last snapshot that the listing hasn't reported again
    /// yet: gone if it ends without them.
    pub(crate) unconfirmed: HashSet<ConversationId>,
    /// Temporary conversation placeholders created for search hits not yet in the chat/channel
    /// list: kept out of the sidebar, Unreads, and saved copies until Graph returns real metadata.
    pub(crate) transient: HashSet<ConversationId>,
    pub(crate) listing: Listing,
    /// Whose availability the provider was asked to keep current.
    pub(crate) watched: Vec<PersonId>,
    /// The open conversation and activity the provider was last told (`watchConversations`).
    pub(crate) watching: Option<(Option<ConversationId>, Activity)>,
    /// Per conversation, oldest first.
    pub(crate) messages: HashMap<ConversationId, Vec<Message>>,
    pub(crate) loaded: HashSet<ConversationId>,
    /// Conversations whose oldest message has arrived: nothing earlier to load.
    pub(crate) complete: HashSet<ConversationId>,
    /// Where the next page of earlier messages starts: the oldest top-level message of the
    /// pages loaded since the conversation was last (re)loaded.
    pub(crate) older_from: HashMap<ConversationId, MessageId>,
    /// Earlier pages asked for and not answered yet.
    pub(crate) loading_older: HashSet<ConversationId>,
    /// Loads sent to the provider and not answered yet.
    pub(crate) loading: HashSet<ConversationId>,
    /// Conversations whose messages could not be read, and why: not asked for again in the
    /// background until they are opened or everything is refreshed.
    pub(crate) unreadable: HashMap<ConversationId, String>,
    pub(crate) pending: Vec<Pending>,
    /// Capabilities a request needed that no provider offered.
    pub(crate) unsupported: BTreeSet<Capability>,
}

impl Data {
    pub(crate) fn conversation(&self, id: &ConversationId) -> Option<&Conversation> {
        self.index.get(id).and_then(|i| self.conversations.get(*i))
    }

    pub(crate) fn conversation_mut(&mut self, id: &ConversationId) -> Option<&mut Conversation> {
        self.index.get(id).and_then(|i| self.conversations.get_mut(*i))
    }

    pub(crate) fn find_conversation(&self, id: &str) -> Option<&Conversation> {
        self.conversation(&ConversationId::new(id))
    }

    /// Replace the conversations (after a snapshot, a saved copy, a listing).
    pub(crate) fn set_conversations(&mut self, conversations: Vec<Conversation>) {
        self.conversations = conversations;
        self.index = self.conversations.iter().enumerate().map(|(i, c)| (c.id.clone(), i)).collect();
    }

    /// Add a conversation, or replace the one with its id, keeping a read marker only this app
    /// keeps (a channel's) when the provider's has none.
    pub(crate) fn upsert(&mut self, mut c: Conversation) {
        match self.index.get(&c.id).copied() {
            Some(i) => {
                if let Some(old) = self.conversations.get(i) {
                    // The provider's read marker can lag behind this app's (a message read as it
                    // arrived): the later one stands, and an equal timestamp keeps our message id.
                    let behind = old.last_read_at.is_some_and(|o| c.last_read_at.is_none_or(|n| n <= o));
                    if behind || (c.last_read.is_none() && c.last_read_at.is_none()) {
                        c.last_read.clone_from(&old.last_read);
                        c.last_read_at = old.last_read_at;
                    }
                    // A summary the listing doesn't give (a channel's last activity, or a messageless
                    // calendar refresh for an existing meeting chat) stays.
                    if c.is_channel() || (c.meeting && c.last_activity.is_none() && c.last_message.is_none()) {
                        c.last_activity = c.last_activity.or(old.last_activity);
                        if c.last_message.is_none() {
                            c.last_message.clone_from(&old.last_message);
                        }
                    }
                    // Keep previously resolved members if a partial update (e.g. calendar or
                    // memberless chat refresh) omits them.
                    if c.members.is_empty() || (c.meeting && c.last_activity.is_none() && old.members.len() > c.members.len()) {
                        c.members.clone_from(&old.members);
                    }
                    // Calendar metadata (scheduled start, join link, subject) survives chat updates.
                    c.meeting |= old.meeting;
                    c.meeting_at = c.meeting_at.or(old.meeting_at);
                    c.meeting_url = c.meeting_url.or_else(|| old.meeting_url.clone());
                    if c.meeting && c.name.is_none() {
                        c.name.clone_from(&old.name);
                    }
                }
                if let Some(slot) = self.conversations.get_mut(i) {
                    *slot = c;
                }
            }
            None => {
                self.index.insert(c.id.clone(), self.conversations.len());
                self.conversations.push(c);
            }
        }
    }

    pub(crate) fn messages(&self, id: &ConversationId) -> &[Message] {
        self.messages.get(id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn message(&self, conv: &ConversationId, id: &MessageId) -> Option<&Message> {
        self.messages(conv).iter().find(|m| &m.id == id)
    }

    /// The other person in a one-to-one chat.
    pub(crate) fn other_person(&self, conv: &Conversation) -> Option<&Person> {
        if !matches!(conv.kind, hallway_model::ConversationKind::Direct) {
            return None;
        }
        conv.members.iter().find(|m| !self.is_me(m)).and_then(|m| self.people.get(m))
    }

    /// A person's photo id, once the picture is ready to draw.
    pub(crate) fn ready_photo(&self, person: &PersonId) -> Option<ImageId> {
        let photo = self.people.get(person)?.photo.clone()?;
        matches!(self.images.get(&photo), Some(Pic::Ready(_))).then_some(photo)
    }

    pub(crate) fn has(&self, cap: Capability) -> bool {
        // Before a provider has answered, assume it can: the request is refused later if not.
        self.provider.as_ref().is_none_or(|p| p.capabilities.has(cap))
    }

    pub(crate) fn person_name(&self, id: &PersonId) -> String {
        self.people.get(id).map_or_else(|| id.to_string(), |p| p.display_name.clone())
    }

    pub(crate) fn is_me(&self, id: &PersonId) -> bool {
        self.me.as_ref() == Some(id)
    }

    /// Messages after the read marker that count as unread, and how many mention me.
    pub(crate) fn unread(&self, conv: &Conversation) -> (usize, usize) {
        let msgs = self.messages(&conv.id);
        let start = read_start(conv, msgs);
        let mut unread = 0;
        let mut mentions = 0;
        for m in msgs.iter().skip(start) {
            if m.deleted || m.is_call_event() || self.is_me(&m.author) {
                continue;
            }
            if m.reply_to.is_none() || !conv.is_channel() {
                unread += 1;
            }
            if self.me.as_ref().is_some_and(|me| m.mentions.contains(me)) {
                mentions += 1;
            }
        }
        (unread, mentions)
    }

    /// Whether a chat has something unread for the person: what its messages say once they are
    /// here (a chat whose history is gone, or whose last message is the person's own, has
    /// nothing), else the provider's summary, unless the last message is the person's own.
    ///
    /// The summary counts only for a message from the last `SUMMARY_UNREAD_DAYS`, and not for a chat
    /// whose messages the provider refused (nothing there could be read).
    pub(crate) fn seems_unread(&self, conv: &Conversation, now: chrono::DateTime<chrono::Utc>) -> bool {
        if self.loaded.contains(&conv.id) {
            return self.unread(conv).0 > 0;
        }
        let mine = conv.last_message.as_ref().and_then(|l| l.author.as_ref()).is_some_and(|a| self.is_me(a));
        let lately = conv.last_activity.is_some_and(|a| now - a < chrono::Duration::days(SUMMARY_UNREAD_DAYS));
        let summary = conv.looks_unread() && !mine && lately && !self.unreadable.contains_key(&conv.id);
        summary || self.unread(conv).0 > 0
    }

    /// Whether [`Data::unread`] can be trusted: the messages are here, or the provider's summary
    /// says when the conversation last moved.
    pub(crate) fn unread_known(&self, conv: &Conversation) -> bool {
        self.loaded.contains(&conv.id) || conv.last_activity.is_some() || conv.meeting_at.is_some()
    }

    /// When the conversation last saw a message (loaded or provider summary), without scheduled
    /// meeting times.
    pub(crate) fn last_message_activity(&self, id: &ConversationId) -> Option<chrono::DateTime<chrono::Utc>> {
        let loaded = self.messages(id).iter().rev().find(|m| !m.is_call_event()).map(|m| m.sent);
        let summary = self.conversation(id).and_then(|c| c.last_activity);
        loaded.max(summary)
    }

    /// When the conversation last saw a message, or when its meeting is scheduled (for ordering chats).
    pub(crate) fn last_activity(&self, id: &ConversationId) -> Option<chrono::DateTime<chrono::Utc>> {
        let meeting_at = self.conversation(id).and_then(|c| c.meeting_at);
        self.last_message_activity(id).max(meeting_at)
    }

    pub(crate) fn insert(&mut self, message: Message) {
        let list = self.messages.entry(message.conversation.clone()).or_default();
        match list.iter_mut().find(|m| m.id == message.id) {
            Some(m) => *m = message,
            None => {
                list.push(message);
                list.sort_by(|a, b| a.sent.cmp(&b.sent).then_with(|| a.id.cmp(&b.id)));
            }
        }
    }

    /// Insert or update a batch of messages in `conversation` with a single sort pass instead of
    /// sorting after every individual message.
    pub(crate) fn insert_batch(&mut self, conversation: &ConversationId, incoming: Vec<Message>) {
        if incoming.is_empty() {
            return;
        }
        if incoming.len() == 1 {
            if let Some(m) = incoming.into_iter().next() {
                self.insert(m);
            }
            return;
        }
        let list = self.messages.entry(conversation.clone()).or_default();
        let mut by_id: HashMap<MessageId, usize> = list.iter().enumerate().map(|(i, m)| (m.id.clone(), i)).collect();
        let mut appended = false;
        for m in incoming {
            if let Some(&idx) = by_id.get(&m.id) {
                list[idx] = m;
            } else {
                let idx = list.len();
                by_id.insert(m.id.clone(), idx);
                list.push(m);
                appended = true;
            }
        }
        if appended {
            list.sort_by(|a, b| a.sent.cmp(&b.sent).then_with(|| a.id.cmp(&b.id)));
        }
    }

    /// Whether `m` is a search-summary stub returned by Microsoft Search (`mail:` author id)
    /// rather than a full message loaded from the conversation endpoint.
    pub(crate) fn is_search_stub(m: &Message) -> bool {
        m.author.as_str().starts_with("mail:")
    }

    /// Whether a search-summary stub `stub` and a real loaded message `real` refer to the same
    /// message (same id, or Microsoft Search's Exchange id for a message sent at the same moment
    /// by the same person / with overlapping words).
    pub(crate) fn same_message(&self, stub: &Message, real: &Message) -> bool {
        if stub.conversation != real.conversation {
            return false;
        }
        if stub.id == real.id {
            return true;
        }
        if (stub.sent - real.sent).num_seconds().abs() > 5 {
            return false;
        }
        let stub_author = self.person_name(&stub.author).to_lowercase();
        let real_author = self.person_name(&real.author).to_lowercase();
        if !stub_author.is_empty() && !stub_author.starts_with("mail:") && stub_author == real_author {
            return true;
        }
        let real_plain = crate::markup::plain(&real.body).to_lowercase();
        crate::markup::plain(&stub.body)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 4)
            .any(|w| real_plain.contains(&w.to_lowercase()))
    }

    /// Find an already-loaded real message matching search hit `hit` (exact id first, then
    /// timestamp + author/word fallback when Microsoft Search uses an Exchange item id).
    pub(crate) fn find_matching_message(&self, hit: &Message) -> Option<&Message> {
        let msgs = self.messages(&hit.conversation);
        msgs.iter()
            .find(|m| m.id == hit.id && !Self::is_search_stub(m))
            .or_else(|| msgs.iter().find(|m| !Self::is_search_stub(m) && self.same_message(hit, m)))
            .or_else(|| msgs.iter().find(|m| m.id == hit.id))
    }

    /// Resolve a search hit's conversation id against known conversations: exact match first,
    /// then case-insensitive exact match, then a channel whose `<team>/<channel>` id ends with
    /// `/<id>` (when Microsoft Search omits `teamId` and returns only the channel thread id).
    pub(crate) fn resolve_conversation_id(&self, conv: &ConversationId) -> ConversationId {
        if self.conversation(conv).is_some() {
            return conv.clone();
        }
        let target = conv.as_str();
        if let Some(c) = self.conversations.iter().find(|c| c.id.as_str().eq_ignore_ascii_case(target)) {
            return c.id.clone();
        }
        let suffix = format!("/{target}");
        self.conversations
            .iter()
            .find(|c| {
                let bytes = c.id.as_str().as_bytes();
                c.is_channel() && bytes.len() > suffix.len() && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
            })
            .map_or_else(|| conv.clone(), |c| c.id.clone())
    }

    /// Ensure `conv` exists in `self.conversations` (and `self.index`) as a transient placeholder
    /// so opening a search hit from an older conversation not yet in the initial list still opens
    /// a timeline and fetches real chat metadata (`GET /chats/{id}?$expand=members`) without
    /// spawning a fake DM in the sidebar or flooding Unreads.
    pub(crate) fn ensure_conversation(&mut self, conv: &ConversationId, hint_sent: chrono::DateTime<chrono::Utc>) {
        if self.conversation(conv).is_some() {
            return;
        }
        let raw = conv.as_str();
        let (kind, name, meeting) = match raw.split_once('/') {
            Some((team, _)) => (hallway_model::ConversationKind::Channel { team: hallway_model::TeamId::new(team) }, None, false),
            None if raw.contains("meeting_") => (hallway_model::ConversationKind::Group, Some("Meeting".into()), true),
            None if raw.ends_with("@thread.v2") => (hallway_model::ConversationKind::Group, None, false),
            None => (hallway_model::ConversationKind::Direct, None, false),
        };
        self.transient.insert(conv.clone());
        self.upsert(Conversation {
            id: conv.clone(),
            kind,
            name,
            primary: false,
            members: Vec::new(),
            meeting,
            meeting_url: None,
            meeting_at: None,
            muted: false,
            last_read: None,
            last_read_at: Some(hint_sent),
            last_activity: Some(hint_sent),
            last_message: None,
        });
    }
}

/// The index of the first message after the read marker: after the marker message when the
/// provider names one, else after the read time.
pub(crate) fn read_start(conv: &Conversation, msgs: &[Message]) -> usize {
    if let Some(i) = conv.last_read.as_ref().and_then(|r| msgs.iter().position(|m| &m.id == r)) {
        return i + 1;
    }
    match conv.last_read_at {
        Some(at) => msgs.iter().position(|m| m.sent > at).unwrap_or(msgs.len()),
        None => 0,
    }
}

/// Apply one event to the state. Returns `false` when an image arrived with bytes identical to
/// what is already decoded, so callers skip bumping the view revision and churning textures.
pub(crate) fn apply(state: &mut State, event: ProviderEvent) -> bool {
    match event {
        ProviderEvent::Snapshot { me, people, teams, conversations } => {
            state.ui.saved_at = None;
            // What is there now is backlog: only later arrivals notify.
            state.ui.outbox.since.get_or_insert(state.now);
            let data = &mut state.data;
            // A refresh tries every conversation again.
            data.unreadable.clear();
            data.me = Some(me);
            // Keep previously cached people (from the saved copy or earlier listing) and merge
            // snapshot updates into them so older chats/channels never flash "Unknown" or GUIDs.
            for p in people {
                let merged = merge_person(data.people.get(&p.id), p);
                data.people.insert(merged.id.clone(), merged);
            }
            data.teams = teams.into_iter().map(|t| (t.id.clone(), t)).collect();
            // The snapshot may leave conversations out (channels, older chats): keep the ones
            // known from before until the listing says whether they are still there.
            let fresh: HashSet<ConversationId> = conversations.iter().map(|c| c.id.clone()).collect();
            data.unconfirmed = data.conversations.iter().map(|c| c.id.clone()).filter(|id| !fresh.contains(id)).collect();
            for c in conversations {
                data.upsert(c);
            }
            data.listing = Listing::default();
            // Load what the provider's summary says is unread; the rest loads when it is opened.
            // A provider with no summary leaves unread counts unknown until then, so what was
            // already opened loads again: only its messages can say what is new.
            let shown: HashSet<ConversationId> = crate::view::sidebar_order(state).into_iter().collect();
            let data = &state.data;
            let mut load: Vec<ConversationId> = data
                .conversations
                .iter()
                .filter(|c| shown.contains(&c.id))
                .filter(|c| c.looks_unread() || (c.last_activity.is_none() && data.loaded.contains(&c.id)))
                .map(|c| c.id.clone())
                .collect();
            // What opens first comes from the kept sidebar: wait for it if it is on its way.
            if settings_settled(state) && !first_kept_pending(state) {
                select_first(state);
            }
            if let Some(selected) = state.ui.selected.clone()
                && !load.contains(&selected)
                && !state.data.loaded.contains(&selected)
            {
                load.push(selected);
            }
            for conversation in load {
                request_load(state, conversation);
            }
        }
        ProviderEvent::Conversations { conversations, last, missing } => {
            let data = &mut state.data;
            let ids: Vec<ConversationId> = conversations.iter().map(|c| c.id.clone()).collect();
            for c in conversations {
                data.unconfirmed.remove(&c.id);
                data.transient.remove(&c.id);
                data.upsert(c);
            }
            // A chat whose newest message is newer than any held (never loaded, or loaded before
            // it moved): load it when it is unread and in the sidebar, as at the start. The open
            // one is the provider's to keep current.
            let data = &state.data;
            let unread: Vec<ConversationId> = ids
                .into_iter()
                .filter(|id| state.ui.selected.as_ref() != Some(id) && !data.unreadable.contains_key(id))
                .filter(|id| {
                    data.conversation(id).is_some_and(|c| {
                        let held = data.messages(id).last().map(|m| m.sent);
                        c.looks_unread() && (!data.loaded.contains(id) || held.is_none_or(|h| c.last_activity.is_some_and(|a| a > h)))
                    })
                })
                .collect();
            if !unread.is_empty() {
                let shown: HashSet<ConversationId> = crate::view::sidebar_order(state).into_iter().collect();
                for id in unread.into_iter().filter(|id| shown.contains(id)) {
                    request_load(state, id);
                }
            }
            if last {
                state.data.listing.done = true;
                let data = &mut state.data;
                if !missing && !data.unconfirmed.is_empty() {
                    let gone = std::mem::take(&mut data.unconfirmed);
                    let selected = state.ui.selected.clone();
                    // Only what the listing covered can be gone: channels, and chats active since
                    // it went back to (older chats weren't listed).
                    let since = data.listing.since;
                    let covered = |c: &Conversation| c.is_channel() || since.is_none_or(|s| c.last_activity.is_some_and(|a| a >= s));
                    let kept: Vec<Conversation> =
                        data.conversations.drain(..).filter(|c| !gone.contains(&c.id) || !covered(c) || selected.as_ref() == Some(&c.id)).collect();
                    data.set_conversations(kept);
                }
            }
            open_first(state);
        }
        ProviderEvent::Image { id, bytes, .. } => {
            if matches!(state.data.images.get(&id), Some(Pic::Ready(_)))
                && state.data.encoded.get(&id).is_some_and(|old| old.as_slice() == bytes.as_slice())
            {
                return false;
            }
            let pic = match decode(&bytes) {
                Ok(p) => {
                    state.data.encoded.insert(id.clone(), Arc::new(bytes));
                    Pic::Ready(Arc::new(p))
                }
                Err(e) => Pic::Failed(e),
            };
            state.data.images.insert(id, pic);
        }
        ProviderEvent::SearchResults { id, messages } => {
            if let Some(search) = state.ui.search.as_mut()
                && search.ran.as_ref().is_some_and(|(_, ran)| *ran == id)
            {
                search.loading = false;
                state.data.search_hits = (id, messages);
            }
        }
        ProviderEvent::Confirmed { request, detail } => {
            // A change confirmed without the message itself: it shows changed at the next check.
            if matches!(request.as_str(), "editMessage" | "deleteMessage") {
                state.ui.changing.clear();
            }
            state.ui.notice = Some(detail);
        }
        ProviderEvent::ChatStarted { client_ref, conversation } => chat_started(state, &client_ref, conversation),
        ProviderEvent::ChatHistory { more } => {
            state.data.listing.more = more;
            state.data.listing.fetching = false;
        }
        ProviderEvent::MeetingCreated { conversation, subject, url, reply_to, auto_join } => {
            // Auto-post the meeting card into the conversation (or thread); only launch Teams
            // immediately when `auto_join` is true (e.g. channel `/call`). `/meet` stays explicit.
            let body = format!("{subject}: {url}");
            state.ui.next_ref += 1;
            let client_ref = format!("local-{}", state.ui.next_ref);
            let me = state.data.me.clone().unwrap_or_else(|| PersonId::new("me"));
            let pending = Message {
                id: MessageId::new(format!("pending:{client_ref}")),
                conversation: conversation.clone(),
                author: me,
                sent: state.now,
                body: body.clone(),
                reply_to: reply_to.clone(),
                quotes: None,
                mentions: Vec::new(),
                channel_mentions: Vec::new(),
                reactions: Vec::new(),
                images: Vec::new(),
                attachments: Vec::new(),
                edited: false,
                deleted: false,
                web_url: None,
                call_event: None,
            };
            state.data.pending.push(Pending {
                client_ref: client_ref.clone(),
                message: pending,
                failed: None,
                file: None,
                mentions: Vec::new(),
                channel_mentions: Vec::new(),
                images: Vec::new(),
            });
            state.queue.push_back(ProviderRequest::Send {
                conversation,
                body,
                mentions: Vec::new(),
                channel_mentions: Vec::new(),
                images: Vec::new(),
                reply_to,
                quotes: None,
                client_ref,
            });
            if auto_join {
                let launched = crate::calls::launch_url(&url, state.ui.calls.prefs.launcher, state.ui.calls.has_teams_app);
                state.ui.opened.push(launched);
                state.ui.notice = Some("Meeting started in Teams and posted here.".into());
            } else {
                state.ui.notice = Some("Meeting card posted — click Join when ready.".into());
            }
        }
        ProviderEvent::Settings { settings } => {
            if let Some(v) = settings {
                crate::settings::apply(&mut state.ui, &v);
            }
            // Threads are followed from the first start that keeps settings: replies before
            // it aren't new (Graph has no read state for channels to tell).
            if state.ui.threads_from.is_none() {
                state.ui.threads_from = Some(state.now);
                state.ui.settings_dirty = true;
            }
            state.ui.settings_loaded = true;
            // The kept sidebar may be what first gives something to open.
            open_first(state);
        }
        ProviderEvent::ImageFailed { id, error } => image_failed(state, id, error),
        ProviderEvent::LinkPreview { preview } => {
            state.data.markdown_tried.insert(preview.url.clone());
            state.data.previews.insert(preview.url.clone(), PreviewState::Ready(Box::new(preview)));
        }
        ProviderEvent::LinkPreviewFailed { url } => preview_failed(state, url),
        ProviderEvent::Profile { profile } => {
            let pid = profile.id.clone();
            state.data.loading_profile.remove(&pid);
            if let Some(person) = state.data.people.get_mut(&pid) {
                if Person::prefer_name(&person.display_name, &profile.display_name, &pid) {
                    person.display_name.clone_from(&profile.display_name);
                }
                if let Some(email) = profile.user_principal_name.as_ref().or(profile.mail.as_ref()) {
                    person.email = Some(email.clone());
                }
            }
            state.data.profiles.insert(pid.clone(), profile);
            crate::calls::maybe_finish_pending_call(state, Some(&pid));
        }
        ProviderEvent::Pinned { conversation, messages } => {
            state.data.pinned_asked.insert(conversation.clone());
            state.data.pinned.insert(conversation, messages);
        }
        ProviderEvent::ChannelDetails { details } => {
            state.data.loading_channel_details.remove(&details.conversation);
            for p in &details.members {
                let p = merge_person(state.data.people.get(&p.id), p.clone());
                state.data.people.insert(p.id.clone(), p);
            }
            if !details.members.is_empty()
                && let Some(conv) = state.data.conversations.iter_mut().find(|c| c.id == details.conversation)
            {
                conv.members = details.members.iter().map(|p| p.id.clone()).collect();
            }
            state.data.channel_details.insert(details.conversation.clone(), details);
        }
        ProviderEvent::Messages { conversation, messages, complete } => messages_loaded(state, conversation, messages, complete),
        ProviderEvent::MessagePosted { message, client_ref } => message_posted(state, message, client_ref.as_deref()),
        ProviderEvent::People { people } => {
            for p in people {
                let p = merge_person(state.data.people.get(&p.id), p);
                state.data.people.insert(p.id.clone(), p);
            }
        }
        ProviderEvent::MessageChanged { message } => {
            state.ui.changing.remove(&message.id);
            state.data.insert(message);
        }
        ProviderEvent::ReadMarked { conversation, message } => {
            let at = state.data.message(&conversation, &message).map(|m| m.sent);
            if let Some(c) = state.data.conversation_mut(&conversation) {
                c.last_read = Some(message);
                c.last_read_at = at.or(c.last_read_at);
            }
        }
        ProviderEvent::MessagesFailed { conversation, error } => messages_failed(state, conversation, error),
        ProviderEvent::Failed { request, client_ref: Some(id), error } if matches!(request.as_str(), "editMessage" | "deleteMessage") => {
            change_failed(state, &MessageId::new(id), &error);
        }
        ProviderEvent::Failed { request, client_ref, error } => failed(state, &request, client_ref, &error),
        ProviderEvent::Unsupported { capability: Capability::Images, .. } => {
            // The view says why pictures aren't shown; no notice for each one.
            state.data.images.retain(|_, p| !matches!(p, Pic::Loading));
            state.data.unsupported.insert(Capability::Images);
        }
        ProviderEvent::Unsupported { request, capability } => {
            state.data.loading.clear();
            state.data.unsupported.insert(capability);
            state.ui.notice = Some(format!("Couldn't {request}: no provider offers {}", capability.id()));
        }
    }
    true
}

/// The chat `chat.start` asked for came: open it, ready to write.
fn chat_started(state: &mut State, client_ref: &str, conversation: ConversationId) {
    if state.ui.starting.as_deref() == Some(client_ref) {
        state.ui.starting = None;
        crate::commands::open_in(state, conversation);
        state.ui.focus = crate::ui::Focus::Composer;
    }
}

/// A new message, by anyone (`client_ref`: this client's send it answers). One arriving in the
/// open conversation is read as it arrives, while the person is looking, and the service hears
/// of it so their other clients agree; otherwise it waits, unread, until they come back.
fn message_posted(state: &mut State, message: Message, client_ref: Option<&str>) {
    if let Some(r) = client_ref {
        state.data.pending.retain(|p| p.client_ref != r);
    }
    let conv = message.conversation.clone();
    let mine = state.data.is_me(&message.author);
    let call_event = message.is_call_event();
    if client_ref.is_none() {
        crate::notify::arrived(state, std::slice::from_ref(&message));
    }
    let observed = message.clone();
    state.data.insert(message);
    crate::calls::observe_messages(state, std::slice::from_ref(&observed), client_ref.is_none());
    if !call_event {
        if mine {
            set_read_marker(state, &conv, false);
        } else if reading_conversation(state, &conv) {
            set_read_marker(state, &conv, true);
        }
    }
}

/// Whether the person is actively viewing `conv` right now (open in the main pane, window in
/// front, not covered by a reader, and not deliberately marked unread).
pub(crate) fn reading_conversation(state: &State, conv: &ConversationId) -> bool {
    state.ui.selected.as_ref() == Some(conv) && state.ui.reader.is_none() && state.ui.window.in_front() && state.ui.kept_unread.as_ref() != Some(conv)
}

/// A request failed: a send (by `client_ref`), or anything else, said on the notice line.
fn failed(state: &mut State, request: &str, client_ref: Option<String>, error: &str) {
    match request {
        "startChat" => {
            if state.ui.starting.as_ref() == client_ref.as_ref() {
                state.ui.starting = None;
            }
            state.ui.notice = Some(format!("Couldn't start the chat: {error}"));
            return;
        }
        // A directory search that failed leaves the results as they are.
        "findPeople" => return,
        "loadProfile" => {
            state.data.loading_profile.clear();
            if let Some(pending) = state.ui.calls.pending.take() {
                crate::calls::finish_direct_call(state, &pending.targets, pending.video);
            }
            return;
        }
        _ => {}
    }
    // Which load failed is not said; let any of them be asked for again.
    if client_ref.is_none() {
        state.data.loading.clear();
        state.data.loading_older.clear();
    }
    let send = client_ref.and_then(|r| state.data.pending.iter_mut().find(|p| p.client_ref == r));
    if let Some(p) = send {
        p.failed = Some(error.to_string());
        state.ui.notice = Some(format!("Message not sent: {error}"));
    } else {
        state.ui.notice = Some(format!("Couldn't {request}: {error}"));
    }
    if request == "loadSettings" {
        state.ui.settings_failed = true;
        open_first(state);
    }
    if request == "snapshot" && state.ui.saved_at.is_some() {
        state.ui.saved_offline = true;
    }
}

/// An edit or deletion didn't go through. A deletion leaves the message as it was; an edit's
/// words go back into the box they came from, still editing, so Enter tries again.
fn change_failed(state: &mut State, message: &MessageId, error: &str) {
    let Some(change) = state.ui.changing.remove(message) else {
        state.ui.notice = Some(format!("Couldn't change the message: {error}"));
        return;
    };
    match change.text {
        None => state.ui.notice = Some(format!("Couldn't delete the message: {error}")),
        Some(text) => {
            if let Some(old) = state.ui.editing.take() {
                state.ui.drafts.insert(old.key.clone(), old.stashed);
                state.ui.draft_mentions.insert(old.key.clone(), old.stashed_mentions);
                state.ui.draft_channel_mentions.insert(old.key, old.stashed_channel_mentions);
            }
            let stashed = state.ui.drafts.insert(change.key.clone(), text).unwrap_or_default();
            let stashed_mentions = state.ui.draft_mentions.remove(&change.key).unwrap_or_default();
            let stashed_channel_mentions = state.ui.draft_channel_mentions.remove(&change.key).unwrap_or_default();
            state.ui.editing =
                Some(crate::ui::Editing { key: change.key, message: message.clone(), stashed, stashed_mentions, stashed_channel_mentions });
            state.ui.notice = Some(format!("Your edit wasn't saved: {error}. It's back in the message box; Enter tries again."));
        }
    }
}

/// A conversation's messages couldn't be read. Said where it happened: in that conversation,
/// and on the notice line only when it is the one open (a load the app started by itself
/// interrupts nobody).
fn messages_failed(state: &mut State, conversation: ConversationId, error: String) {
    let data = &mut state.data;
    data.loading.remove(&conversation);
    let older = data.loading_older.remove(&conversation);
    if state.ui.selected.as_ref() == Some(&conversation) {
        let name = state.data.conversation(&conversation).map_or_else(|| conversation.to_string(), |c| crate::view::full_name(&state.data, c));
        state.ui.notice = Some(format!("Couldn't load messages in {name}: {error}"));
    }
    // Earlier messages that didn't come say nothing about the newest: only the notice.
    if !older {
        state.data.unreadable.insert(conversation, error);
    }
}

/// Whether the kept settings have arrived, or won't.
fn settings_settled(state: &State) -> bool {
    state.ui.settings_loaded || state.ui.settings_failed || !state.data.has(Capability::Settings)
}

/// Whether the first conversation the person keeps in the sidebar is still to be listed: what
/// opens first waits for it.
fn first_kept_pending(state: &State) -> bool {
    let ui = &state.ui;
    let first = ui.starred.iter().chain(ui.sections.iter().flat_map(|s| s.members.iter())).chain(ui.sidebar.iter()).next();
    first.is_some_and(|id| state.data.conversation(id).is_none()) && !state.data.listing.done
}

/// After the kept settings (and, while the first kept conversation is still being listed,
/// after each part of the listing): open the sidebar's first conversation if nothing is open.
fn open_first(state: &mut State) {
    if state.data.me.is_some()
        && state.ui.selected.is_none()
        && settings_settled(state)
        && !first_kept_pending(state)
        && select_first(state)
        && let Some(first) = state.ui.selected.clone()
    {
        request_load(state, first);
    }
}

/// With nothing open (or what was open gone), open the sidebar's first conversation. True when
/// it opened one.
fn select_first(state: &mut State) -> bool {
    if state.ui.selected.as_ref().is_some_and(|s| state.data.conversation(s).is_some()) {
        return false;
    }
    state.ui.selected = None;
    // Not something unread: opening it would mark it read without the person seeing it.
    let order = crate::view::sidebar_order(state);
    let quiet = order.iter().find(|id| state.data.conversation(id).is_some_and(|c| !state.wants_attention(c)));
    let Some(first) = quiet.or(order.first()).cloned() else { return false };
    state.ui.selected = Some(first.clone());
    state.ui.read_on_load = Some(first);
    true
}

/// Ask the provider for a conversation's newest messages, unless that is already under way.
pub(crate) fn request_load(state: &mut State, conversation: ConversationId) {
    if state.data.loading.insert(conversation.clone()) {
        state.queue.push_back(ProviderRequest::LoadMessages { conversation, before: None, limit: PAGE });
    }
}

/// Ask for the page of messages before the earliest loaded, unless there is none or it is on its
/// way. True when it asked.
pub(crate) fn request_older(state: &mut State, conversation: &ConversationId) -> bool {
    let data = &mut state.data;
    if !data.loaded.contains(conversation) || data.complete.contains(conversation) || data.loading_older.contains(conversation) {
        return false;
    }
    let Some(before) = data.older_from.get(conversation).cloned() else { return false };
    data.loading_older.insert(conversation.clone());
    state.queue.push_back(ProviderRequest::LoadMessages { conversation: conversation.clone(), before: Some(before), limit: PAGE });
    true
}

/// The person has seen `conv`: place the "new" line before its first unread message, and move
/// the read marker to the newest one.
pub(crate) fn mark_read(state: &mut State, conv: &ConversationId) {
    if state.ui.kept_unread.as_ref() == Some(conv) {
        state.ui.kept_unread = None;
    }
    let Some(c) = state.data.conversation(conv) else { return };
    let msgs = state.data.messages(conv);
    let start = read_start(c, msgs);
    let me = state.data.me.clone();
    let first_new = msgs.iter().skip(start).find(|m| m.reply_to.is_none() && Some(&m.author) != me.as_ref()).map(|m| m.id.clone());
    state.ui.new_marker = first_new.map(|m| (conv.clone(), m));
    set_read_marker(state, conv, true);
}

/// Move the read marker to the newest message, and tell the provider when it can keep it.
fn set_read_marker(state: &mut State, conv: &ConversationId, tell: bool) {
    let Some((newest, sent)) = state.data.messages(conv).last().map(|m| (m.id.clone(), m.sent)) else { return };
    let Some(c) = state.data.conversation_mut(conv) else { return };
    if c.last_read.as_ref() == Some(&newest) {
        return;
    }
    c.last_read = Some(newest.clone());
    c.last_read_at = Some(sent);
    if tell && state.data.has(Capability::MarkRead) {
        state.queue.push_back(ProviderRequest::MarkRead { conversation: conv.clone(), message: newest });
    }
}

/// Apply a page of loaded messages, replacing any matching search-summary stubs and updating
/// paging/read state.
fn messages_loaded(state: &mut State, conversation: ConversationId, messages: Vec<Message>, complete: bool) {
    let data = &mut state.data;
    let oldest_root = messages.iter().filter(|m| m.reply_to.is_none()).min_by_key(|m| m.sent).map(|m| m.id.clone());
    let older_page = data.loading_older.remove(&conversation);
    match oldest_root {
        Some(root) => {
            data.older_from.insert(conversation.clone(), root);
        }
        // A newest page with no messages: nothing to page back from.
        None if !older_page => {
            data.older_from.remove(&conversation);
        }
        None => {}
    }
    if complete {
        data.complete.insert(conversation.clone());
    } else if !older_page {
        data.complete.remove(&conversation);
    }
    crate::notify::arrived(state, &messages);
    let retarget = replace_search_stubs(state, &conversation, &messages);
    let observed = messages.clone();
    state.data.insert_batch(&conversation, messages);
    crate::calls::observe_messages(state, &observed, !older_page);
    if let Some((real_id, reply_to)) = retarget {
        state.ui.cursor = Some(real_id);
        if let Some(root) = reply_to {
            state.ui.thread = Some(root);
            state.ui.focus = crate::Focus::Thread;
        }
    }
    state.data.loaded.insert(conversation.clone());
    state.data.loading.remove(&conversation);
    state.data.unreadable.remove(&conversation);
    let wanted_read = state.ui.read_on_load.as_ref() == Some(&conversation);
    if wanted_read {
        state.ui.read_on_load = None;
    }
    if wanted_read || (!older_page && reading_conversation(state, &conversation)) {
        mark_read(state, &conversation);
    }
}

/// Replace any temporary search-summary stubs in `conversation` that match a newly arrived real
/// message (even when Microsoft Search returned a different item id), returning the real target
/// `(id, reply_to)` when the cursor was pointing at a replaced stub.
fn replace_search_stubs(state: &mut State, conversation: &ConversationId, arrived: &[Message]) -> Option<(MessageId, Option<MessageId>)> {
    let mut retarget = None;
    let mut drop_stubs: Vec<MessageId> = Vec::new();
    for existing in state.data.messages(conversation) {
        if !Data::is_search_stub(existing) {
            continue;
        }
        if let Some(real) = arrived.iter().find(|r| !Data::is_search_stub(r) && state.data.same_message(existing, r)) {
            drop_stubs.push(existing.id.clone());
            if state.ui.cursor.as_ref() == Some(&existing.id) {
                retarget = Some((real.id.clone(), real.reply_to.clone()));
            }
        }
    }
    if !drop_stubs.is_empty()
        && let Some(list) = state.data.messages.get_mut(conversation)
    {
        list.retain(|m| !drop_stubs.contains(&m.id));
    }
    retarget
}

#[cfg(test)]
mod tests {
    use hallway_model::{Conversation, ConversationId, ConversationKind, TeamId};

    use super::Data;

    #[test]
    fn resolve_conversation_id_handles_multibyte_utf8_channel_ids_without_panicking() {
        let mut data = Data::default();
        let full = ConversationId::new("team-éé/19:chan@thread.tacv2");
        data.upsert(Conversation {
            id: full.clone(),
            kind: ConversationKind::Channel { team: TeamId::new("team-éé") },
            name: Some("General".into()),
            primary: true,
            members: Vec::new(),
            meeting: false,
            meeting_url: None,
            meeting_at: None,
            muted: false,
            last_read: None,
            last_read_at: None,
            last_activity: None,
            last_message: None,
        });
        // Suffix length lands inside a multi-byte UTF-8 character of `team-éé`.
        let probe = ConversationId::new("x/19:chan@thread.tacv2");
        assert_eq!(data.resolve_conversation_id(&probe), probe);
        // Valid case-insensitive channel suffix still resolves.
        assert_eq!(data.resolve_conversation_id(&ConversationId::new("19:CHAN@THREAD.TACV2")), full);
    }
}
