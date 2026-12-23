//! The command registry. Every action a person or an agent can take is one of these; front-ends,
//! the CLI, the control channel and MCP all run them through `Session::execute`.
//!
//! Ids are `area.verb` in camelCase. Labels are English and go through translation when the UI
//! shows them (AGENTS.md rule 16). Feature names are our own (docs/feature-names.md).

use hallway_model::{ConversationId, MessageId, OutgoingChannelMention, OutgoingMention, PersonId, Presence};
use hallway_provider::{Capability, ProviderRequest};
use serde::Serialize;
use serde_json::{Value, json};

use crate::data::{Pending, mark_read};
use crate::params::{opt_bool, opt_i64, opt_str, str_param};
use crate::ui::{BrowseKind, Browser, CustomSection, Focus, Switcher};
use crate::view::sidebar_order;
use crate::{CommandError, Session, switcher};

/// What a command does to the session, for agents deciding whether to ask first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Effect {
    /// Only looks.
    ReadOnly,
    /// Changes what the person sees or has, and may post or react.
    Edits,
}

type Run = fn(&mut Session, &Value) -> Result<Value, CommandError>;
type Enabled = fn(&Session) -> Result<(), String>;

/// A registered command.
pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub effect: Effect,
    /// The capability a provider must offer for this to run.
    pub needs: Option<Capability>,
    /// Recorded in the journal (replayable).
    pub journal: bool,
    params: fn() -> Value,
    pub(crate) run: Run,
    enabled: Enabled,
}

/// A command as `engine.commands` lists it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub effect: Effect,
    pub enabled: bool,
    /// Why it can't run now.
    pub reason: Option<String>,
    /// JSON Schema of its parameters.
    pub params: Value,
}

impl CommandSpec {
    pub fn params_schema(&self) -> Value {
        (self.params)()
    }

    pub fn info(&self, session: &Session) -> CommandInfo {
        let check = check_enabled(self, session);
        CommandInfo {
            id: self.id,
            label: self.label,
            description: self.description,
            effect: self.effect,
            enabled: check.is_ok(),
            reason: check.err(),
            params: self.params_schema(),
        }
    }
}

pub(crate) fn check_enabled(spec: &CommandSpec, session: &Session) -> Result<(), String> {
    if let Some(cap) = spec.needs
        && !session.state().data.has(cap)
    {
        return Err(format!("no provider offers {}", cap.id()));
    }
    (spec.enabled)(session)
}

/// The command with this id.
pub fn command(id: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.id == id)
}

pub(crate) fn unknown_message(id: &str) -> String {
    let area = id.split('.').next().unwrap_or(id);
    let close: Vec<&str> = COMMANDS.iter().map(|c| c.id).filter(|c| c.starts_with(area) || c.contains(id)).collect();
    if close.is_empty() {
        format!("unknown command `{id}`; list them with engine.commands")
    } else {
        format!("unknown command `{id}`; did you mean {}?", close.join(", "))
    }
}

// ---- schemas ----

fn none() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

fn props(p: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": p, "required": required, "additionalProperties": false})
}

fn conversation_param() -> Value {
    props(json!({"conversation": {"type": "string", "description": "Conversation id (from the sidebar rows)"}}), &["conversation"])
}

fn optional_conversation() -> Value {
    props(json!({"conversation": {"type": "string", "description": "Conversation id; the open one when left out"}}), &[])
}

fn text_param() -> Value {
    props(json!({"text": {"type": "string"}}), &["text"])
}

fn delta_param() -> Value {
    props(json!({"delta": {"type": "integer", "description": "Rows to move; negative moves up"}}), &["delta"])
}

// ---- enabled checks ----

fn always(_: &Session) -> Result<(), String> {
    Ok(())
}

fn has_conversation(s: &Session) -> Result<(), String> {
    if s.state().ui.selected.is_some() { Ok(()) } else { Err("no conversation is open".into()) }
}

fn switcher_open(s: &Session) -> Result<(), String> {
    if s.state().ui.switcher.is_some() { Ok(()) } else { Err("the quick switcher is not open".into()) }
}

fn browser_open(s: &Session) -> Result<(), String> {
    if s.state().ui.browser.is_some() { Ok(()) } else { Err("the channel browser is not open".into()) }
}

fn thread_open(s: &Session) -> Result<(), String> {
    if s.state().ui.thread.is_some() { Ok(()) } else { Err("no thread is open".into()) }
}

// ---- helpers ----

fn conversation_arg(s: &Session, p: &Value) -> Result<ConversationId, CommandError> {
    match opt_str(p, "conversation")? {
        Some(id) => s.state().data.find_conversation(id).map(|c| c.id.clone()).ok_or_else(|| CommandError(format!("no conversation `{id}`"))),
        None => s.state().ui.selected.clone().ok_or_else(|| CommandError("no conversation is open".into())),
    }
}

fn message_arg(s: &Session, conv: &ConversationId, p: &Value) -> Result<MessageId, CommandError> {
    match opt_str(p, "message")? {
        Some(id) => s
            .state()
            .data
            .messages(conv)
            .iter()
            .find(|m| m.id.as_str() == id)
            .map(|m| m.id.clone())
            .ok_or_else(|| CommandError(format!("no message `{id}` in {conv}"))),
        None => s.state().ui.cursor.clone().ok_or_else(|| CommandError("no message is selected; pass `message`".into())),
    }
}

/// Open `conv`: select it, mark it read (or once its messages arrive), reset the thread.
pub(crate) fn open(s: &mut Session, conv: ConversationId) {
    open_in(s.state_mut(), conv);
}

/// [`open`], on the state (as when a chat asked for arrives).
pub(crate) fn open_in(state: &mut crate::State, conv: ConversationId) {
    // A conversation takes the main pane back from a reader.
    state.ui.reader = None;
    if state.ui.selected.as_ref() != Some(&conv) {
        state.ui.thread = None;
        state.ui.cursor = None;
        state.ui.quoting = None;
        // A question about a message there doesn't follow the person here.
        state.ui.confirm_delete = None;
        state.ui.picker = None;
        state.ui.pinned = None;
        state.ui.channel_details = None;
        state.ui.document = None;
    }
    state.ui.profile = None;
    state.ui.selected = Some(conv.clone());
    state.ui.notice = None;
    // Opening a conversation brings it into the sidebar, where it stays until taken out.
    state.ui.hidden.remove(&conv);
    // A channel stays until taken out; a chat counts as active now, and ages out with the rest.
    add_to_sidebar(state, &conv);
    if state.focus_is_overlay() {
        state.ui.focus = Focus::Composer;
    }
    if state.data.has(Capability::Messages)
        && state.data.conversation(&conv).is_some_and(|c| !c.is_channel())
        && state.data.pinned_asked.insert(conv.clone())
    {
        state.queue.push_back(ProviderRequest::LoadPinned { conversation: conv.clone() });
    }
    if state.data.has(Capability::Messages)
        && state.data.conversation(&conv).is_some_and(hallway_model::Conversation::is_channel)
        && !state.data.channel_details.contains_key(&conv)
        && state.data.loading_channel_details.insert(conv.clone())
    {
        state.queue.push_back(ProviderRequest::LoadChannelDetails { conversation: conv.clone() });
    }
    if state.data.loaded.contains(&conv) {
        mark_read(state, &conv);
    } else {
        state.ui.read_on_load = Some(conv.clone());
        crate::data::request_load(state, conv);
    }
}

impl crate::State {
    fn focus_is_overlay(&self) -> bool {
        matches!(
            self.ui.focus,
            Focus::QuickSwitcher
                | Focus::Browser
                | Focus::Picker
                | Focus::Profile
                | Focus::Pinned
                | Focus::ChannelDetails
                | Focus::Document
                | Focus::Settings
        )
    }
}

fn select_relative(s: &mut Session, delta: i64, unread_only: bool) -> Result<Value, CommandError> {
    let order = sidebar_order(s.state());
    if order.is_empty() {
        return Err(CommandError("there are no conversations".into()));
    }
    let data = &s.state().data;
    let current = s.state().ui.selected.as_ref().and_then(|c| order.iter().position(|o| o == c));
    let n = i64::try_from(order.len()).unwrap_or(i64::MAX);
    let mut i = current.map_or(if delta > 0 { -1 } else { n }, |c| i64::try_from(c).unwrap_or(0));
    for _ in 0..order.len() {
        i = (i + delta.signum()).rem_euclid(n);
        let id = &order[usize::try_from(i).unwrap_or(0)];
        let wanted = !unread_only || data.conversation(id).is_some_and(|c| s.state().wants_attention(c));
        if wanted {
            let id = id.clone();
            open(s, id.clone());
            return Ok(json!({"conversation": id}));
        }
    }
    if unread_only { Err(CommandError("nothing unread".into())) } else { Ok(Value::Null) }
}

fn send(
    s: &mut Session,
    conv: ConversationId,
    text: &str,
    reply_to: Option<MessageId>,
    mentions: Vec<OutgoingMention>,
    channel_mentions: Vec<OutgoingChannelMention>,
) -> Result<Value, CommandError> {
    send_with_images(s, conv, text, reply_to, mentions, channel_mentions, Vec::new())
}

fn send_with_images(
    s: &mut Session,
    conv: ConversationId,
    text: &str,
    reply_to: Option<MessageId>,
    mentions: Vec<OutgoingMention>,
    channel_mentions: Vec<OutgoingChannelMention>,
    images: Vec<hallway_model::OutgoingImage>,
) -> Result<Value, CommandError> {
    let text = crate::emoji::shortcodes(text, s.state().ui.skin_tone);
    let body = text.trim();
    if body.is_empty() && images.is_empty() {
        return Err(CommandError("nothing to send".into()));
    }
    let state = s.state_mut();
    let me = state.data.me.clone().ok_or_else(|| CommandError("not signed in yet".into()))?;
    let quotes = if reply_to.is_none() { state.ui.quoting.take() } else { None };
    state.ui.next_ref += 1;
    let client_ref = format!("local-{}", state.ui.next_ref);
    let mut mentioned_ids: Vec<PersonId> = Vec::new();
    for m in &mentions {
        if !mentioned_ids.contains(&m.person) {
            mentioned_ids.push(m.person.clone());
        }
    }
    let pending_channels: Vec<hallway_model::ChannelMention> = channel_mentions
        .iter()
        .filter(|cm| cm.notify)
        .map(|cm| hallway_model::ChannelMention { id: Some(cm.conversation.to_string()), text: cm.text.clone(), kind: Some("channel".into()) })
        .collect();
    let message = hallway_model::Message {
        id: MessageId::new(format!("pending:{client_ref}")),
        conversation: conv.clone(),
        author: me,
        sent: s.clock.now(),
        body: body.to_string(),
        reply_to: reply_to.clone(),
        quotes: quotes.clone(),
        mentions: mentioned_ids,
        channel_mentions: pending_channels,
        reactions: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        edited: false,
        deleted: false,
        web_url: None,
        call_event: None,
    };
    let state = s.state_mut();
    state.data.pending.push(Pending {
        client_ref: client_ref.clone(),
        message,
        mentions: mentions.clone(),
        channel_mentions: channel_mentions.clone(),
        images: images.clone(),
        failed: None,
        file: None,
    });
    state.queue.push_back(ProviderRequest::Send {
        conversation: conv,
        body: body.to_string(),
        mentions,
        channel_mentions,
        images,
        reply_to,
        quotes,
        client_ref: client_ref.clone(),
    });
    Ok(json!({"clientRef": client_ref}))
}

// ---- runs ----

fn run_sync(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let state = s.state_mut();
    state.ui.saved_offline = false;
    // Retry pictures and link/document previews that failed transiently (offline, or still rendering).
    state.data.images.retain(|_, p| !matches!(p, crate::data::Pic::Failed(_)));
    state.data.previews.retain(|_, p| !matches!(p, crate::data::PreviewState::Failed));
    state.queue.push_back(ProviderRequest::Snapshot);
    if let Some(selected) = state.ui.selected.clone() {
        crate::data::request_load(state, selected);
    }
    Ok(Value::Null)
}

fn run_window(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let flag = |key: &str| p.get(key).map(|v| v.as_bool().ok_or_else(|| CommandError(format!("{key}: true or false")))).transpose();
    let (focused, visible) = (flag("focused")?, flag("visible")?);
    let state = s.state_mut();
    let was = state.ui.window.in_front();
    if let Some(f) = focused {
        state.ui.window.unfocused = !f;
    }
    if let Some(v) = visible {
        state.ui.window.hidden = !v;
    }
    // Back at the window: what arrived in the open conversation meanwhile is seen now, with
    // the "new" line before it.
    if !was
        && let Some(conv) = state.ui.selected.clone()
        && crate::data::reading_conversation(state, &conv)
        && let Some(c) = state.data.conversation(&conv)
        && {
            let (u, m) = state.data.unread(c);
            u > 0 || m > 0
        }
    {
        crate::data::mark_read(state, &conv);
    }
    Ok(Value::Null)
}

fn run_notifications_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let mut prefs = s.state().ui.notify.clone();
    for (key, slot) in [
        ("enabled", &mut prefs.enabled),
        ("direct", &mut prefs.direct),
        ("mentions", &mut prefs.mentions),
        ("preview", &mut prefs.preview),
        ("sound", &mut prefs.sound),
    ] {
        if let Some(v) = p.get(key) {
            *slot = v.as_bool().ok_or_else(|| CommandError(format!("{key}: true or false")))?;
        }
    }
    s.state_mut().ui.notify = prefs;
    Ok(Value::Null)
}

/// The person's own message named by `message`, else the one the cursor is on, else (for
/// editing) their newest in the box with the keyboard. It must be theirs, sent, and not deleted.
fn own_message(s: &Session, p: &Value, newest: bool) -> Result<(ConversationId, hallway_model::Message), CommandError> {
    let state = s.state();
    let conv = conversation_arg(s, p)?;
    let me = state.data.me.clone().ok_or_else(|| CommandError("not signed in yet".into()))?;
    let msgs = state.data.messages(&conv);
    let named = match opt_str(p, "message")? {
        Some(_) => Some(message_arg(s, &conv, p)?),
        None => state.ui.cursor.clone().filter(|c| msgs.iter().any(|m| &m.id == c)),
    };
    let found = match named {
        Some(id) => msgs.iter().find(|m| m.id == id),
        None if newest => {
            // In the thread box, the newest of the thread; elsewhere, of the conversation.
            let thread = (state.ui.focus == Focus::Thread).then(|| state.ui.thread.clone()).flatten();
            msgs.iter().rev().find(|m| {
                m.author == me && !m.deleted && !m.is_call_event() && (thread.is_none() || m.reply_to == thread || Some(&m.id) == thread.as_ref())
            })
        }
        None => None,
    };
    let m = found.ok_or_else(|| CommandError("select a message you sent".into()))?;
    if m.author != me {
        return Err(CommandError("only messages you sent can be changed".into()));
    }
    if m.deleted {
        return Err(CommandError("that message was deleted".into()));
    }
    if m.is_call_event() {
        return Err(CommandError("call events can't be edited or deleted".into()));
    }
    Ok((conv, m.clone()))
}

fn run_edit(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (conv, m) = own_message(s, p, true)?;
    let channel = s.state().data.conversation(&conv).is_some_and(hallway_model::Conversation::is_channel);
    let state = s.state_mut();
    if let Some(old) = state.ui.editing.take() {
        state.ui.drafts.insert(old.key.clone(), old.stashed);
        state.ui.draft_cursors.remove(&old.key);
        state.ui.draft_history.remove(&old.key);
        state.ui.draft_mentions.insert(old.key.clone(), old.stashed_mentions);
        state.ui.draft_channel_mentions.insert(old.key, old.stashed_channel_mentions);
    }
    // A thread reply is edited in the thread's box, everything else in the conversation's.
    let key = match &m.reply_to {
        Some(root) if channel => {
            state.ui.thread = Some(root.clone());
            state.ui.focus = Focus::Thread;
            (conv, Some(root.clone()))
        }
        _ => {
            state.ui.focus = Focus::Composer;
            (conv, None)
        }
    };
    let (edit_body, edit_channels) = crate::view::prepare_edit_channels(state, &m);
    let stashed = state.ui.drafts.insert(key.clone(), edit_body).unwrap_or_default();
    state.ui.draft_cursors.remove(&key);
    state.ui.draft_history.remove(&key);
    let stashed_mentions = state.ui.draft_mentions.remove(&key).unwrap_or_default();
    let stashed_channel_mentions = state.ui.draft_channel_mentions.insert(key.clone(), edit_channels).unwrap_or_default();
    state.ui.editing = Some(crate::ui::Editing { key, message: m.id.clone(), stashed, stashed_mentions, stashed_channel_mentions });
    state.ui.confirm_delete = None;
    Ok(json!({"editing": m.id}))
}

/// Save the edit in the box with the keyboard (`composer.send` while editing).
fn save_edit(s: &mut Session) -> Result<Value, CommandError> {
    let state = s.state_mut();
    let Some(editing) = state.ui.editing.clone() else { return Err(CommandError("nothing is being edited".into())) };
    let raw = state.ui.drafts.get(&editing.key).cloned().unwrap_or_default();
    let mentions = state.ui.draft_mentions.get(&editing.key).map(|ms| crate::mentions::outgoing(&raw, ms)).unwrap_or_default();
    let explicit_channels = state.ui.draft_channel_mentions.get(&editing.key).cloned().unwrap_or_default();
    let conv = editing.key.0.clone();
    let channel_mentions = crate::mentions::outgoing_channels(state, &conv, &raw, &explicit_channels);
    let text = crate::emoji::shortcodes(raw.trim(), state.ui.skin_tone);
    if text.is_empty() {
        return Err(CommandError("an edit can't be empty: Delete removes a message".into()));
    }
    let original = state.data.message(&conv, &editing.message);
    let unchanged = original.is_some_and(|m| m.body.trim() == text && channel_mentions.is_empty());
    let root = original.and_then(|m| m.reply_to.clone());
    state.ui.editing = None;
    state.ui.drafts.insert(editing.key.clone(), editing.stashed);
    state.ui.draft_cursors.remove(&editing.key);
    state.ui.draft_history.remove(&editing.key);
    state.ui.draft_mentions.insert(editing.key.clone(), editing.stashed_mentions);
    state.ui.draft_channel_mentions.insert(editing.key.clone(), editing.stashed_channel_mentions);
    if !unchanged {
        state.ui.changing.insert(editing.message.clone(), crate::ui::Change { key: editing.key, text: Some(text.clone()) });
        state.queue.push_back(ProviderRequest::EditMessage {
            conversation: conv,
            message: editing.message.clone(),
            root,
            body: text,
            mentions,
            channel_mentions,
        });
    }
    Ok(json!({"saved": editing.message}))
}

fn run_cancel_edit(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let state = s.state_mut();
    if let Some(old) = state.ui.editing.take() {
        state.ui.drafts.insert(old.key.clone(), old.stashed);
        state.ui.draft_cursors.remove(&old.key);
        state.ui.draft_history.remove(&old.key);
        state.ui.draft_mentions.insert(old.key.clone(), old.stashed_mentions);
        state.ui.draft_channel_mentions.insert(old.key, old.stashed_channel_mentions);
    }
    Ok(Value::Null)
}

fn editing(s: &Session) -> Result<(), String> {
    if s.state().ui.editing.is_some() { Ok(()) } else { Err("nothing is being edited".into()) }
}

fn run_delete(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (conv, m) = own_message(s, p, false)?;
    let confirm = opt_bool(p, "confirm")?.unwrap_or(false);
    let state = s.state_mut();
    if !confirm {
        state.ui.confirm_delete = Some((conv, m.id.clone()));
        return Ok(json!({"confirm": m.id}));
    }
    state.ui.confirm_delete = None;
    let key = (conv.clone(), m.reply_to.clone());
    state.ui.changing.insert(m.id.clone(), crate::ui::Change { key, text: None });
    state.queue.push_back(ProviderRequest::DeleteMessage { conversation: conv, message: m.id.clone(), root: m.reply_to.clone() });
    Ok(json!({"deleting": m.id}))
}

fn run_cancel_delete(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    s.state_mut().ui.confirm_delete = None;
    Ok(Value::Null)
}

fn confirming(s: &Session) -> Result<(), String> {
    if s.state().ui.confirm_delete.is_some() { Ok(()) } else { Err("no deletion is being asked about".into()) }
}

fn run_select(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = str_param(p, "conversation")?;
    let conv = s.state().data.find_conversation(id).map(|c| c.id.clone()).ok_or_else(|| CommandError(format!("no conversation `{id}`")))?;
    open(s, conv);
    Ok(Value::Null)
}

fn run_next(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    select_relative(s, 1, false)
}
fn run_prev(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    select_relative(s, -1, false)
}
fn run_next_unread(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    select_relative(s, 1, true)
}
fn run_prev_unread(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    select_relative(s, -1, true)
}

fn run_quick_switch(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = opt_str(p, "query")?.unwrap_or("").to_string();
    let ui = &mut s.state_mut().ui;
    ui.switcher = Some(Switcher { query, selected: 0, picked: Vec::new() });
    ui.focus = Focus::QuickSwitcher;
    Ok(Value::Null)
}

fn run_switch_query(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = str_param(p, "query")?.to_string();
    if let Some(sw) = s.state_mut().ui.switcher.as_mut() {
        sw.query = query;
        sw.selected = 0;
    }
    Ok(Value::Null)
}

fn run_switch_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let count = s.state().ui.switcher.as_ref().map_or(0, |sw| switcher::switcher_hits_for(s.state(), sw).len());
    if let Some(sw) = s.state_mut().ui.switcher.as_mut()
        && count > 0
    {
        let n = i64::try_from(count).unwrap_or(1);
        let cur = i64::try_from(sw.selected).unwrap_or(0);
        sw.selected = usize::try_from((cur + delta).clamp(0, n - 1)).unwrap_or(0);
    }
    Ok(Value::Null)
}

fn run_switch_accept(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(sw) = s.state().ui.switcher.clone() else { return Err(CommandError("the quick switcher is not open".into())) };
    let explicit_index = opt_i64(p, "index")?;
    if !sw.picked.is_empty() && explicit_index.is_none() && sw.query.trim().is_empty() {
        return run_switch_start_chat(s, p);
    }
    let index = explicit_index.map_or(sw.selected, |i| usize::try_from(i).unwrap_or(usize::MAX));
    let results = switcher::switcher_hits_for(s.state(), &sw);
    let hit = results.get(index).cloned().ok_or_else(|| CommandError(format!("no result {index}; there are {}", results.len())))?;
    if !sw.picked.is_empty() {
        let Some(person) = switcher::hit_person(s.state(), &hit) else {
            return Err(CommandError("pick a person to add to the new chat".into()));
        };
        return pick_person_in_switcher(s, person);
    }
    let state = s.state_mut();
    state.ui.switcher = None;
    state.ui.focus = Focus::Composer;
    match hit {
        switcher::Hit::Conversation(conv) => {
            open(s, conv.clone());
            Ok(json!({"conversation": conv}))
        }
        switcher::Hit::Person(person) => start_chat(s, vec![person]),
    }
}

fn pick_person_in_switcher(s: &mut Session, person: PersonId) -> Result<Value, CommandError> {
    if !s.state().data.has(Capability::StartChats) {
        return Err(CommandError("this provider cannot start new chats".into()));
    }
    if s.state().data.is_me(&person) {
        return Err(CommandError("you are already in every chat you start".into()));
    }
    let Some(sw) = s.state_mut().ui.switcher.as_mut() else { return Err(CommandError("the quick switcher is not open".into())) };
    if !sw.picked.contains(&person) {
        sw.picked.push(person);
    }
    sw.query.clear();
    sw.selected = 0;
    Ok(json!({"picked": sw.picked}))
}

fn run_switch_pick(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(sw) = s.state().ui.switcher.clone() else { return Err(CommandError("the quick switcher is not open".into())) };
    let person = match opt_str(p, "person")? {
        Some(id) => PersonId::new(id),
        None => {
            let index = opt_i64(p, "index")?.map_or(sw.selected, |i| usize::try_from(i).unwrap_or(usize::MAX));
            let results = switcher::switcher_hits_for(s.state(), &sw);
            let hit = results.get(index).cloned().ok_or_else(|| CommandError(format!("no result {index}; there are {}", results.len())))?;
            switcher::hit_person(s.state(), &hit).ok_or_else(|| CommandError("only people can be added to a group chat".into()))?
        }
    };
    pick_person_in_switcher(s, person)
}

fn run_switch_unpick(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let person = opt_str(p, "person")?.map(PersonId::new);
    let Some(sw) = s.state_mut().ui.switcher.as_mut() else { return Err(CommandError("the quick switcher is not open".into())) };
    match person {
        Some(id) => sw.picked.retain(|p| p != &id),
        None => {
            sw.picked.pop();
        }
    }
    sw.selected = 0;
    Ok(json!({"picked": sw.picked}))
}

fn run_switch_start_chat(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let Some(sw) = s.state().ui.switcher.clone() else { return Err(CommandError("the quick switcher is not open".into())) };
    if sw.picked.is_empty() {
        return Err(CommandError("pick at least one person first".into()));
    }
    let state = s.state_mut();
    state.ui.switcher = None;
    state.ui.focus = Focus::Composer;
    start_chat(s, sw.picked)
}

fn run_switch_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.switcher = None;
    ui.focus = Focus::Composer;
    Ok(Value::Null)
}

fn run_focus_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let pane = str_param(p, "pane")?;
    let focus = Focus::from_id(pane)
        .filter(|f| !matches!(f, Focus::QuickSwitcher | Focus::Browser))
        .ok_or_else(|| CommandError(format!("no pane `{pane}`; panes: sidebar, timeline, composer, thread")))?;
    if focus == Focus::Thread && s.state().ui.thread.is_none() {
        return Err(CommandError("no thread is open".into()));
    }
    s.state_mut().ui.focus = focus;
    Ok(Value::Null)
}

fn cycle_focus(s: &mut Session, step: i64) -> Result<Value, CommandError> {
    let thread = s.state().ui.thread.is_some();
    let panes: Vec<Focus> = Focus::PANES.into_iter().filter(|f| *f != Focus::Thread || thread).collect();
    let cur = panes.iter().position(|f| *f == s.state().ui.focus).unwrap_or(0);
    let n = i64::try_from(panes.len()).unwrap_or(1);
    let next = (i64::try_from(cur).unwrap_or(0) + step).rem_euclid(n);
    let focus = panes[usize::try_from(next).unwrap_or(0)];
    s.state_mut().ui.focus = focus;
    Ok(json!({"focus": focus}))
}

fn run_focus_next(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    cycle_focus(s, 1)
}
fn run_focus_prev(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    cycle_focus(s, -1)
}

/// Messages the timeline cursor moves over: the open thread's, else the timeline's roots.
fn cursor_targets(s: &Session) -> Vec<MessageId> {
    let state = s.state();
    let Some(conv) = state.ui.selected.as_ref().and_then(|c| state.data.conversation(c)) else { return Vec::new() };
    let msgs = state.data.messages(&conv.id);
    // Messages not sent yet come last, as the timeline shows them, so a failed one can be reached.
    let pending: Vec<&hallway_model::Message> = state.data.pending.iter().map(|p| &p.message).filter(|m| m.conversation == conv.id).collect();
    match (&state.ui.thread, state.ui.focus) {
        (Some(root), Focus::Thread) => std::iter::once(root.clone())
            .chain(msgs.iter().chain(pending.iter().copied()).filter(|m| m.reply_to.as_ref() == Some(root)).map(|m| m.id.clone()))
            .collect(),
        _ => msgs.iter().chain(pending.iter().copied()).filter(|m| m.reply_to.is_none() || !conv.is_channel()).map(|m| m.id.clone()).collect(),
    }
}

fn run_timeline_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(-1);
    let targets = cursor_targets(s);
    if targets.is_empty() {
        return Ok(Value::Null);
    }
    let n = i64::try_from(targets.len()).unwrap_or(1);
    let cur = s.state().ui.cursor.as_ref().and_then(|c| targets.iter().position(|t| t == c)).map_or(n, |i| i64::try_from(i).unwrap_or(0));
    // Moving up past the earliest loaded message asks for the page before it.
    if cur + delta < 0
        && let Some(conv) = s.state().ui.selected.clone()
    {
        crate::data::request_older(s.state_mut(), &conv);
    }
    let next = (cur + delta).clamp(0, n - 1);
    let id = targets[usize::try_from(next).unwrap_or(0)].clone();
    s.state_mut().ui.cursor = Some(id.clone());
    Ok(json!({"message": id}))
}

fn run_load_older(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let asked = crate::data::request_older(s.state_mut(), &conv);
    let data = &s.state().data;
    Ok(json!({"asked": asked, "complete": data.complete.contains(&conv)}))
}

fn run_timeline_select(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, &json!({}))?;
    // A message not sent yet can be selected too (to send it again or discard it).
    let unsent =
        opt_str(p, "message")?.and_then(|id| s.state().data.pending.iter().find(|x| x.message.id.as_str() == id && x.message.conversation == conv));
    let id = match unsent {
        Some(x) => x.message.id.clone(),
        None => message_arg(s, &conv, p)?,
    };
    s.state_mut().ui.cursor = Some(id);
    Ok(Value::Null)
}

fn draft_mut(s: &mut Session) -> Result<&mut String, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    Ok(s.state_mut().ui.drafts.entry(key).or_default())
}

fn current_selection(state: &crate::State, key: &crate::ui::DraftKey) -> crate::composer::DraftSelection {
    let draft = state.ui.drafts.get(key).map(String::as_str).unwrap_or_default();
    state.ui.draft_cursors.get(key).copied().map_or_else(|| crate::composer::DraftSelection::collapsed(draft.len()), |s| s.clamp(draft))
}

fn shift_and_reconcile(
    state: &mut crate::State,
    key: &crate::ui::DraftKey,
    draft: &str,
    replaced: Option<&std::ops::Range<usize>>,
    inserted_len: usize,
) {
    if let Some(ms) = state.ui.draft_mentions.get_mut(key) {
        if let Some(r) = replaced {
            for m in ms.iter_mut() {
                crate::composer::shift_range(&mut m.start, r, inserted_len);
            }
        }
        crate::mentions::reconcile(draft, ms);
    }
    if let Some(cs) = state.ui.draft_channel_mentions.get_mut(key) {
        if let Some(r) = replaced {
            for c in cs.iter_mut() {
                crate::composer::shift_range(&mut c.start, r, inserted_len);
            }
        }
        crate::mentions::reconcile_channels(draft, cs);
    }
}

fn push_undo(state: &mut crate::State, key: &crate::ui::DraftKey, old_draft: &str, old_sel: crate::composer::DraftSelection) {
    state.ui.draft_history.entry(key.clone()).or_default().push(old_draft, old_sel);
}

fn run_set_text(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text = str_param(p, "text")?.to_string();
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    push_undo(state, &key, &old_draft, old_sel);
    state.ui.drafts.insert(key.clone(), text.clone());
    state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(text.len()));
    shift_and_reconcile(state, &key, &text, None, 0);
    typing(state, None);
    Ok(Value::Null)
}

/// After the draft changed by typing: what was turned into an emoji or live Markdown (for
/// Backspace to put back), and the suggestions start again from the first.
fn typing(state: &mut crate::State, converted: Option<crate::ui::Converted>) {
    state.ui.converted = converted;
    state.ui.suggestion = 0;
}

fn run_insert(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text = str_param(p, "text")?.to_string();
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let (emoticons, tone) = (!state.ui.emoticons_off, state.ui.skin_tone);
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    push_undo(state, &key, &old_draft, old_sel);
    let (before, sel_after, replaced) = crate::composer::replace_selection(&old_draft, old_sel, &text);
    // One character typed (not pasted text) may finish `:name:`, an emoticon, or live Markdown.
    let single = text.chars().count() == 1;
    let turned = single
        .then(|| {
            let prefix = &before[..sel_after.cursor];
            let suffix = &before[sel_after.cursor..];
            crate::emoji::typed(prefix, emoticons, tone)
                .map(|p| {
                    let c = p.len();
                    (format!("{p}{suffix}"), c)
                })
                .or_else(|| crate::composer::live_markdown_replace(&before, sel_after.cursor))
        })
        .flatten();
    let (final_draft, final_cursor, converted) = match turned {
        Some((after, after_cursor)) => {
            let conv = crate::ui::Converted {
                key: key.clone(),
                before: before.clone(),
                before_cursor: sel_after.cursor,
                after: after.clone(),
                after_cursor,
            };
            (after, after_cursor, Some(conv))
        }
        None => (before, sel_after.cursor, None),
    };
    let delta_inserted = final_draft.len().saturating_sub(old_draft.len().saturating_sub(replaced.len()));
    state.ui.drafts.insert(key.clone(), final_draft.clone());
    state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(final_cursor));
    shift_and_reconcile(state, &key, &final_draft, Some(&replaced), delta_inserted);
    typing(state, converted);
    Ok(Value::Null)
}

fn run_backspace(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let converted = state.ui.converted.take();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    // Right after typing turned text into an emoji or live Markdown, Backspace puts back what was typed.
    if let Some(c) = converted.filter(|c| c.key == key && old_draft == c.after && old_sel.anchor.is_none() && old_sel.cursor == c.after_cursor) {
        push_undo(state, &key, &old_draft, old_sel);
        state.ui.drafts.insert(key.clone(), c.before.clone());
        state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(c.before_cursor));
        shift_and_reconcile(state, &key, &c.before, None, 0);
        typing(state, None);
        return Ok(Value::Null);
    }
    if old_sel.anchor.is_none() && old_sel.cursor == old_draft.len() {
        let mut draft = old_draft.clone();
        let mentions = state.ui.draft_mentions.entry(key.clone()).or_default();
        let handled_m = crate::mentions::backspace(&mut draft, mentions);
        let handled_c = if handled_m {
            false
        } else {
            let channels = state.ui.draft_channel_mentions.entry(key.clone()).or_default();
            crate::mentions::backspace_channel(&mut draft, channels)
        };
        if handled_m || handled_c {
            push_undo(state, &key, &old_draft, old_sel);
            state.ui.drafts.insert(key.clone(), draft.clone());
            state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(draft.len()));
            shift_and_reconcile(state, &key, &draft, None, 0);
            typing(state, None);
            return Ok(Value::Null);
        }
    }
    if let Some(range) = crate::composer::delete_range(&old_draft, old_sel, false, "char") {
        push_undo(state, &key, &old_draft, old_sel);
        let mut next = String::with_capacity(old_draft.len() - range.len());
        next.push_str(&old_draft[..range.start]);
        next.push_str(&old_draft[range.end..]);
        state.ui.drafts.insert(key.clone(), next.clone());
        state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(range.start));
        shift_and_reconcile(state, &key, &next, Some(&range), 0);
    }
    typing(state, None);
    Ok(Value::Null)
}

fn run_composer_delete(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let direction = opt_str(p, "direction")?.unwrap_or("forward");
    let unit = opt_str(p, "unit")?.unwrap_or("char");
    let forward = match direction {
        "backward" => false,
        "forward" => true,
        other => return Err(CommandError(format!("unknown direction `{other}`; use backward or forward"))),
    };
    if !forward && unit == "char" {
        return run_backspace(s, p);
    }
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    if let Some(range) = crate::composer::delete_range(&old_draft, old_sel, forward, unit) {
        push_undo(state, &key, &old_draft, old_sel);
        let mut next = String::with_capacity(old_draft.len() - range.len());
        next.push_str(&old_draft[..range.start]);
        next.push_str(&old_draft[range.end..]);
        state.ui.drafts.insert(key.clone(), next.clone());
        state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(range.start));
        shift_and_reconcile(state, &key, &next, Some(&range), 0);
    }
    typing(state, None);
    Ok(Value::Null)
}

fn run_move_cursor(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let extend = opt_bool(p, "extend")?.unwrap_or(false);
    let state = s.state_mut();
    let draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    let next = if let Some(off) = p.get("offset").and_then(Value::as_u64) {
        let offset = usize::try_from(off).unwrap_or(draft.len());
        crate::composer::set_cursor(&draft, old_sel, offset, extend)
    } else {
        let delta = opt_i64(p, "delta")?.unwrap_or(0);
        let unit = opt_str(p, "unit")?.unwrap_or("char");
        crate::composer::move_cursor(&draft, old_sel, delta, unit, extend)
    };
    state.ui.draft_cursors.insert(key, next);
    state.ui.converted = None;
    Ok(json!({"cursor": next.cursor, "anchor": next.anchor}))
}

fn run_select_all(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let len = state.ui.drafts.get(&key).map_or(0, String::len);
    let sel = crate::composer::DraftSelection { cursor: len, anchor: (len > 0).then_some(0) };
    state.ui.draft_cursors.insert(key, sel);
    Ok(json!({"cursor": sel.cursor, "anchor": sel.anchor}))
}

fn run_select_word(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let offset =
        p.get("offset").and_then(Value::as_u64).and_then(|o| usize::try_from(o).ok()).unwrap_or_else(|| current_selection(state, &key).cursor);
    let sel = crate::composer::select_word(&draft, offset);
    state.ui.draft_cursors.insert(key, sel);
    Ok(json!({"cursor": sel.cursor, "anchor": sel.anchor}))
}

fn run_copy(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let sel = current_selection(state, &key);
    let range = sel.range(&draft);
    if range.start < range.end {
        let text = draft[range].to_string();
        state.ui.copied.push(text.clone());
        return Ok(json!({"text": text}));
    }
    Ok(Value::Null)
}

fn run_cut(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    let range = old_sel.range(&old_draft);
    if range.start >= range.end {
        return Ok(Value::Null);
    }
    let cut = old_draft[range.clone()].to_string();
    push_undo(state, &key, &old_draft, old_sel);
    let mut next = String::with_capacity(old_draft.len() - range.len());
    next.push_str(&old_draft[..range.start]);
    next.push_str(&old_draft[range.end..]);
    state.ui.copied.push(cut.clone());
    state.ui.drafts.insert(key.clone(), next.clone());
    state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(range.start));
    shift_and_reconcile(state, &key, &next, Some(&range), 0);
    typing(state, None);
    Ok(json!({"text": cut}))
}

fn run_paste(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text = str_param(p, "text")?.to_string();
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    push_undo(state, &key, &old_draft, old_sel);
    let (next, next_sel, replaced) = crate::composer::smart_paste(&old_draft, old_sel, &text);
    let inserted = next.len().saturating_sub(old_draft.len().saturating_sub(replaced.len()));
    state.ui.drafts.insert(key.clone(), next.clone());
    state.ui.draft_cursors.insert(key.clone(), next_sel);
    shift_and_reconcile(state, &key, &next, Some(&replaced), inserted);
    typing(state, None);
    Ok(Value::Null)
}

fn run_undo(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let cur_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let cur_sel = current_selection(state, &key);
    let prev = state.ui.draft_history.get_mut(&key).and_then(|h| h.undo(crate::composer::HistoryEntry { draft: cur_draft, sel: cur_sel }));
    if let Some(entry) = prev {
        state.ui.drafts.insert(key.clone(), entry.draft.clone());
        state.ui.draft_cursors.insert(key.clone(), entry.sel);
        shift_and_reconcile(state, &key, &entry.draft, None, 0);
        typing(state, None);
    }
    Ok(Value::Null)
}

fn run_redo(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let cur_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let cur_sel = current_selection(state, &key);
    let next = state.ui.draft_history.get_mut(&key).and_then(|h| h.redo(crate::composer::HistoryEntry { draft: cur_draft, sel: cur_sel }));
    if let Some(entry) = next {
        state.ui.drafts.insert(key.clone(), entry.draft.clone());
        state.ui.draft_cursors.insert(key.clone(), entry.sel);
        shift_and_reconcile(state, &key, &entry.draft, None, 0);
        typing(state, None);
    }
    Ok(Value::Null)
}

fn run_newline(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    push_undo(state, &key, &old_draft, old_sel);
    let (next, next_sel, replaced) = crate::composer::smart_newline(&old_draft, old_sel);
    let inserted = next.len().saturating_sub(old_draft.len().saturating_sub(replaced.len()));
    state.ui.drafts.insert(key.clone(), next.clone());
    state.ui.draft_cursors.insert(key.clone(), next_sel);
    shift_and_reconcile(state, &key, &next, Some(&replaced), inserted);
    typing(state, None);
    Ok(Value::Null)
}

fn run_format(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let kind = str_param(p, "kind")?;
    let url = opt_str(p, "url")?;
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    let (next, next_sel) = crate::composer::apply_format(&old_draft, old_sel, kind, url).ok_or_else(|| {
        CommandError(format!("unknown format `{kind}`; use bold, italic, strike, code, codeBlock, quote, bulletList, orderedList, or link"))
    })?;
    push_undo(state, &key, &old_draft, old_sel);
    state.ui.drafts.insert(key.clone(), next.clone());
    state.ui.draft_cursors.insert(key.clone(), next_sel);
    shift_and_reconcile(state, &key, &next, None, 0);
    typing(state, None);
    Ok(json!({"draft": next, "cursor": next_sel.cursor, "anchor": next_sel.anchor}))
}

fn run_toggle_toolbar(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    match opt_bool(p, "open")? {
        Some(open) => ui.toolbar_hidden = !open,
        None => ui.toolbar_hidden = !ui.toolbar_hidden,
    }
    Ok(json!({"open": !ui.toolbar_hidden}))
}

fn run_open_emoji(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    let back = match ui.focus {
        Focus::Thread => Focus::Thread,
        _ => Focus::Composer,
    };
    ui.picker = Some(crate::ui::Picker { target: crate::ui::PickerTarget::Composer, query: String::new(), selected: 0, back });
    ui.focus = Focus::Picker;
    Ok(Value::Null)
}

fn run_attach(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    use base64::Engine as _;
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let name = str_param(p, "name")?.trim().to_string();
    if name.is_empty() || name.len() > 200 || name.contains(['/', '\\']) || name.chars().any(char::is_control) || name == "." || name == ".." {
        return Err(CommandError("`name` must be a file name, without folders".into()));
    }
    let data = str_param(p, "data")?;
    if data.len() > MAX_FILE.div_ceil(3) * 4 {
        return Err(CommandError(format!("files over {} MB can't be shared here", MAX_FILE >> 20)));
    }
    let bytes =
        base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| CommandError("`data` must be the file's bytes in base64".into()))?;
    if bytes.len() > MAX_FILE {
        return Err(CommandError(format!("files over {} MB can't be shared here", MAX_FILE >> 20)));
    }
    let mime = hallway_model::inline_image_mime(&name).map(str::to_string);
    let inline_image = mime.is_some() && bytes.len() <= hallway_model::MAX_INLINE_IMAGE_BYTES;
    let state = s.state_mut();
    state.ui.next_attachment += 1;
    let id = format!("att-{}", state.ui.next_attachment);
    let preview_image = mime.as_ref().and_then(|_| {
        let pic = crate::images::decode(&bytes).ok()?;
        let img_id = hallway_model::ImageId::new(format!("draft-attachment:{id}"));
        state.data.images.insert(img_id.clone(), crate::data::Pic::Ready(std::sync::Arc::new(pic)));
        Some(img_id)
    });
    state.ui.draft_attachments.entry(key).or_default().push(crate::composer::StagedAttachment {
        id: id.clone(),
        name: name.clone(),
        content_type: mime,
        inline_image,
        preview_image,
        bytes: std::sync::Arc::new(bytes),
    });
    Ok(json!({"id": id, "name": name, "inlineImage": inline_image}))
}

fn run_remove_attachment(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = str_param(p, "id")?;
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    if let Some(list) = state.ui.draft_attachments.get_mut(&key)
        && let Some(pos) = list.iter().position(|a| a.id == id)
    {
        let removed = list.remove(pos);
        if let Some(img_id) = removed.preview_image {
            state.data.images.remove(&img_id);
        }
        if list.is_empty() {
            state.ui.draft_attachments.remove(&key);
        }
    }
    Ok(Value::Null)
}

fn run_clear_attachments(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    if let Some(list) = state.ui.draft_attachments.remove(&key) {
        for a in list {
            if let Some(img_id) = a.preview_image {
                state.data.images.remove(&img_id);
            }
        }
    }
    Ok(Value::Null)
}

/// A person offered by `@mention` completion.
#[derive(Clone, Debug)]
pub(crate) struct MentionChoice {
    pub(crate) person: PersonId,
    pub(crate) name: String,
    pub(crate) detail: Option<String>,
    pub(crate) presence: Presence,
}

/// What the focused composer is currently completing at the end of its draft.
pub(crate) enum ActiveCompletion {
    Emoji(usize, Vec<(String, String)>),
    Mention(usize, Vec<MentionChoice>),
    Channel(usize, Vec<crate::mentions::ChannelChoice>),
}

impl ActiveCompletion {
    fn open(&self) -> usize {
        match self {
            Self::Emoji(o, _) | Self::Mention(o, _) | Self::Channel(o, _) => *o,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Emoji(_, v) => v.len(),
            Self::Mention(_, v) => v.len(),
            Self::Channel(_, v) => v.len(),
        }
    }
}

/// The active completion (`:emoji`, `@mention`, or `#channel`) at the focused draft's cursor.
pub(crate) fn active_completion(state: &crate::State) -> Option<ActiveCompletion> {
    let key = state.ui.draft_key()?;
    let draft = state.ui.drafts.get(&key).map(String::as_str).unwrap_or_default();
    if state.ui.suggestions_dismissed.as_deref() == Some(draft) {
        return None;
    }
    let sel = current_selection(state, &key);
    if sel.anchor.is_some() {
        return None;
    }
    let prefix = &draft[..sel.cursor];
    let existing = state.ui.draft_mentions.get(&key).map(Vec::as_slice).unwrap_or(&[]);
    let existing_ch = state.ui.draft_channel_mentions.get(&key).map(Vec::as_slice).unwrap_or(&[]);
    let emoji = crate::emoji::completing(prefix).and_then(|(open, q)| {
        let list = crate::emoji::suggest(q, state.ui.skin_tone);
        (!list.is_empty()).then_some(ActiveCompletion::Emoji(open, list))
    });
    let mention = crate::mentions::completing(prefix, existing).and_then(|(open, q)| {
        let list: Vec<MentionChoice> = crate::mentions::suggest(state, q)
            .into_iter()
            .map(|p| MentionChoice { person: p.id.clone(), name: p.display_name.clone(), detail: p.status_text.clone(), presence: p.presence })
            .collect();
        (!list.is_empty()).then_some(ActiveCompletion::Mention(open, list))
    });
    let channel = crate::mentions::completing_channel(prefix, existing_ch).and_then(|(open, q)| {
        let list = crate::mentions::suggest_channels(state, q);
        (!list.is_empty()).then_some(ActiveCompletion::Channel(open, list))
    });
    [emoji, mention, channel].into_iter().flatten().max_by_key(ActiveCompletion::open)
}

fn run_complete(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let active = active_completion(s.state()).ok_or_else(|| CommandError("nothing is suggested".into()))?;
    let index = match p.get("index") {
        Some(v) => usize::try_from(v.as_u64().ok_or_else(|| CommandError("index: a number".into()))?).unwrap_or(usize::MAX),
        None => s.state().ui.suggestion,
    };
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    let state = s.state_mut();
    let old_draft = state.ui.drafts.get(&key).cloned().unwrap_or_default();
    let old_sel = current_selection(state, &key);
    let cursor = old_sel.cursor;
    match active {
        ActiveCompletion::Emoji(open, found) => {
            let (emoji, _) = found.get(index).cloned().ok_or_else(|| CommandError("no emoji is suggested there".into()))?;
            push_undo(state, &key, &old_draft, old_sel);
            let insert = format!("{emoji} ");
            let mut draft = String::with_capacity(old_draft.len() + insert.len());
            draft.push_str(&old_draft[..open]);
            draft.push_str(&insert);
            let new_cursor = draft.len();
            draft.push_str(&old_draft[cursor..]);
            state.ui.drafts.insert(key.clone(), draft.clone());
            state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(new_cursor));
            shift_and_reconcile(state, &key, &draft, Some(&(open..cursor)), insert.len());
            typing(state, None);
            Ok(json!({"emoji": emoji}))
        }
        ActiveCompletion::Mention(open, found) => {
            let chosen = found.get(index).cloned().ok_or_else(|| CommandError("no person is suggested there".into()))?;
            push_undo(state, &key, &old_draft, old_sel);
            let token = format!("@{}", chosen.name);
            let insert = format!("{token} ");
            let mut draft = String::with_capacity(old_draft.len() + insert.len());
            draft.push_str(&old_draft[..open]);
            draft.push_str(&insert);
            let new_cursor = draft.len();
            draft.push_str(&old_draft[cursor..]);
            state.ui.drafts.insert(key.clone(), draft.clone());
            state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(new_cursor));
            shift_and_reconcile(state, &key, &draft, Some(&(open..cursor)), insert.len());
            state.ui.draft_mentions.entry(key).or_default().push(crate::ui::DraftMention {
                start: open,
                len: token.len(),
                person: chosen.person.clone(),
                full_name: chosen.name.clone(),
            });
            typing(state, None);
            Ok(json!({"person": chosen.person, "name": chosen.name}))
        }
        ActiveCompletion::Channel(open, found) => {
            let chosen = found.get(index).cloned().ok_or_else(|| CommandError("no channel is suggested there".into()))?;
            push_undo(state, &key, &old_draft, old_sel);
            let token = format!("#{}", chosen.name);
            let insert = format!("{token} ");
            let mut draft = String::with_capacity(old_draft.len() + insert.len());
            draft.push_str(&old_draft[..open]);
            draft.push_str(&insert);
            let new_cursor = draft.len();
            draft.push_str(&old_draft[cursor..]);
            state.ui.drafts.insert(key.clone(), draft.clone());
            state.ui.draft_cursors.insert(key.clone(), crate::composer::DraftSelection::collapsed(new_cursor));
            shift_and_reconcile(state, &key, &draft, Some(&(open..cursor)), insert.len());
            state.ui.draft_channel_mentions.entry(key).or_default().push(crate::ui::DraftChannelMention {
                start: open,
                len: token.len(),
                conversation: chosen.conversation.clone(),
            });
            typing(state, None);
            Ok(json!({"conversation": chosen.conversation, "name": chosen.name, "notify": chosen.notify}))
        }
    }
}

fn run_suggestion_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let n = active_completion(s.state()).map_or(0, |a| a.len());
    if n == 0 {
        return Err(CommandError("nothing is suggested".into()));
    }
    let delta = p.get("delta").and_then(Value::as_i64).unwrap_or(1);
    let at = i64::try_from(s.state().ui.suggestion).unwrap_or(0) + delta;
    let n = i64::try_from(n).unwrap_or(1);
    s.state_mut().ui.suggestion = usize::try_from(at.rem_euclid(n)).unwrap_or(0);
    Ok(Value::Null)
}

fn run_dismiss_suggestions(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let draft = draft_mut(s)?.clone();
    s.state_mut().ui.suggestions_dismissed = Some(draft);
    Ok(Value::Null)
}

fn run_emoticons(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let on = p.get("on").and_then(Value::as_bool).ok_or_else(|| CommandError("on: true or false".into()))?;
    let ui = &mut s.state_mut().ui;
    ui.emoticons_off = !on;
    ui.settings_dirty = true;
    Ok(Value::Null)
}

fn run_external_previews(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let on = p.get("on").and_then(Value::as_bool).ok_or_else(|| CommandError("on: true or false".into()))?;
    let state = s.state_mut();
    state.ui.external_previews_off = !on;
    if on {
        state.data.previews.retain(|_, p| !matches!(p, crate::data::PreviewState::Failed));
    }
    Ok(json!({"external": on}))
}

fn run_channel_slugs(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let on = p.get("on").and_then(Value::as_bool).ok_or_else(|| CommandError("on: true or false".into()))?;
    s.state_mut().ui.channel_slugs_off = !on;
    Ok(json!({"slugNames": on}))
}

fn channel_rename_open(s: &Session) -> Result<(), String> {
    if s.state().ui.channel_rename.is_some() { Ok(()) } else { Err("channel rename dialog is not open".into()) }
}

fn resolve_channel(s: &Session, p: &Value) -> Result<ConversationId, CommandError> {
    let id = match opt_str(p, "conversation")? {
        Some(id) => ConversationId::new(id),
        None => s.state().ui.selected.clone().ok_or_else(|| CommandError("no channel is selected".into()))?,
    };
    let conv = s.state().data.conversation(&id).ok_or_else(|| CommandError(format!("unknown conversation {id}")))?;
    if !conv.is_channel() {
        return Err(CommandError("only channels can be renamed locally".into()));
    }
    Ok(id)
}

fn apply_channel_rename(s: &mut Session, id: &ConversationId, raw: &str) -> Value {
    let cleaned = crate::settings::clean_channel_name(raw);
    let state = s.state_mut();
    if cleaned.is_empty() {
        let removed = state.ui.channel_names.remove(id).is_some();
        if removed {
            state.ui.settings_dirty = true;
            state.ui.notice = Some("Restored original channel name.".into());
        }
        json!({"conversation": id, "name": Value::Null})
    } else {
        state.ui.channel_names.insert(id.clone(), cleaned.clone());
        state.ui.settings_dirty = true;
        state.ui.notice = Some(format!("Renamed to #{cleaned} (local only)."));
        json!({"conversation": id, "name": cleaned})
    }
}

fn run_channel_rename(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = resolve_channel(s, p)?;
    let name = p.get("name").and_then(Value::as_str).unwrap_or("");
    Ok(apply_channel_rename(s, &id, name))
}

fn run_channel_rename_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = resolve_channel(s, p)?;
    let initial = s
        .state()
        .ui
        .channel_names
        .get(&id)
        .cloned()
        .unwrap_or_else(|| s.state().data.conversation(&id).map(|c| crate::view::conversation_label_for(s.state(), c).1).unwrap_or_default());
    let state = s.state_mut();
    let back =
        if state.ui.focus == Focus::ChannelRename { state.ui.channel_rename.as_ref().map_or(Focus::Sidebar, |r| r.back) } else { state.ui.focus };
    state.ui.channel_rename = Some(crate::ui::ChannelRename { conversation: id.clone(), text: initial, back });
    state.ui.focus = Focus::ChannelRename;
    Ok(json!({"conversation": id}))
}

fn run_channel_rename_set_text(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text: String = str_param(p, "text")?.chars().take(80).collect();
    if let Some(r) = s.state_mut().ui.channel_rename.as_mut() {
        r.text = text;
    }
    Ok(Value::Null)
}

fn run_channel_rename_save(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let Some(r) = s.state_mut().ui.channel_rename.take() else {
        return Err(CommandError("channel rename dialog is not open".into()));
    };
    s.state_mut().ui.focus = r.back;
    Ok(apply_channel_rename(s, &r.conversation, &r.text))
}

fn run_channel_rename_reset(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let Some(r) = s.state_mut().ui.channel_rename.take() else {
        return Err(CommandError("channel rename dialog is not open".into()));
    };
    s.state_mut().ui.focus = r.back;
    Ok(apply_channel_rename(s, &r.conversation, ""))
}

fn run_channel_rename_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let state = s.state_mut();
    if let Some(r) = state.ui.channel_rename.take() {
        state.ui.focus = r.back;
    }
    Ok(Value::Null)
}

fn run_skin_tone(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let tone = p
        .get("tone")
        .and_then(Value::as_u64)
        .and_then(|t| u8::try_from(t).ok())
        .filter(|t| *t <= crate::emoji::TONE_COUNT)
        .ok_or_else(|| CommandError("tone: 0 (the default yellow) to 5 (darkest)".into()))?;
    let ui = &mut s.state_mut().ui;
    ui.skin_tone = tone;
    ui.settings_dirty = true;
    Ok(Value::Null)
}

fn has_suggestions(s: &Session) -> Result<(), String> {
    if active_completion(s.state()).is_none() {
        Err("nothing is suggested: type : and two letters for emoji, or @ for a person".into())
    } else {
        Ok(())
    }
}

fn run_composer_send(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let key = s.state().ui.draft_key().ok_or_else(|| CommandError("no conversation is open".into()))?;
    // Editing in this box: Enter saves the edit (no slash commands, nothing new sent).
    if s.state().ui.editing.as_ref().is_some_and(|e| e.key == key) {
        return save_edit(s);
    }
    let text = s.state().ui.drafts.get(&key).cloned().unwrap_or_default();
    let mentions = s.state().ui.draft_mentions.get(&key).map(|ms| crate::mentions::outgoing(&text, ms)).unwrap_or_default();
    let explicit_channels = s.state().ui.draft_channel_mentions.get(&key).cloned().unwrap_or_default();
    let channel_mentions = crate::mentions::outgoing_channels(s.state(), &key.0, &text, &explicit_channels);
    let staged = s.state().ui.draft_attachments.get(&key).cloned().unwrap_or_default();
    let result = if staged.is_empty() {
        match crate::slash::run(s, &text)? {
            crate::slash::Outcome::Send(text) => send(s, key.0.clone(), &text, key.1.clone(), mentions, channel_mentions)?,
            crate::slash::Outcome::Ran(v) => v,
        }
    } else {
        let mut inline_images = Vec::new();
        let mut inline_bytes = 0usize;
        let mut files = Vec::new();
        for a in &staged {
            if a.inline_image
                && let Some(ct) = &a.content_type
                && inline_bytes.saturating_add(a.bytes.len()) <= hallway_model::MAX_INLINE_IMAGE_BYTES
            {
                inline_bytes += a.bytes.len();
                inline_images.push(hallway_model::OutgoingImage { name: a.name.clone(), content_type: ct.clone(), bytes: a.bytes.as_ref().clone() });
            } else {
                files.push(a);
            }
        }
        let mut last_result = Value::Null;
        let mut text_sent = false;
        if !inline_images.is_empty() || (!text.trim().is_empty() && files.is_empty()) {
            last_result = send_with_images(s, key.0.clone(), &text, key.1.clone(), mentions, channel_mentions, inline_images)?;
            text_sent = true;
        }
        for f in files {
            let caption = if !text_sent {
                text_sent = true;
                crate::emoji::shortcodes(&text, s.state().ui.skin_tone).trim().to_string()
            } else {
                String::new()
            };
            last_result = queue_file(s, key.0.clone(), f.name.clone(), f.bytes.clone(), caption, key.1.clone())?;
        }
        last_result
    };
    let state = s.state_mut();
    state.ui.drafts.remove(&key);
    state.ui.draft_cursors.remove(&key);
    state.ui.draft_history.remove(&key);
    state.ui.draft_mentions.remove(&key);
    state.ui.draft_channel_mentions.remove(&key);
    if let Some(list) = state.ui.draft_attachments.remove(&key) {
        for a in list {
            if let Some(img_id) = a.preview_image {
                state.data.images.remove(&img_id);
            }
        }
    }
    Ok(result)
}

fn run_chat_send(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let text = str_param(p, "text")?.to_string();
    let reply_to = match opt_str(p, "replyTo")? {
        Some(_) => Some(message_arg(s, &conv, &json!({"message": p.get("replyTo")}))?),
        None => None,
    };
    let channel_mentions = crate::mentions::outgoing_channels(s.state(), &conv, &text, &[]);
    send(s, conv, &text, reply_to, Vec::new(), channel_mentions)
}

fn run_react(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let message = message_arg(s, &conv, p)?;
    let emoji = str_param(p, "emoji")?.to_string();
    let custom = s.state().data.message(&conv, &message).is_some_and(|m| m.reactions.iter().any(|r| r.custom && r.emoji == emoji));
    if custom {
        return Err(CommandError(format!(
            "{emoji} is one of your organisation's own emoji: it can't be added or taken back from here, since Microsoft Graph accepts only standard emoji"
        )));
    }
    // A name (:tada:) reacts with its emoji; clicking a reaction pill with `useTone: true` uses
    // the person's chosen skin tone when adding.
    let emoji =
        emoji.strip_prefix(':').and_then(|n| n.strip_suffix(':')).and_then(|n| crate::emoji::by_name(n, s.state().ui.skin_tone)).unwrap_or(emoji);
    let use_tone = opt_bool(p, "useTone")?.unwrap_or(false);
    let me = s.state().data.me.clone();
    let already = s
        .state()
        .data
        .message(&conv, &message)
        .is_some_and(|m| m.reactions.iter().any(|r| r.emoji == emoji && me.as_ref().is_some_and(|me| r.by.contains(me))));
    let on = opt_bool(p, "on")?.unwrap_or(!already);
    let emoji = if on && use_tone { crate::emoji::with_tone(&emoji, s.state().ui.skin_tone) } else { emoji };
    if on {
        remember_emoji(s.state_mut(), &emoji);
    }
    s.state_mut().queue.push_back(ProviderRequest::React { conversation: conv, message, emoji, on });
    Ok(json!({"on": on}))
}

/// Emoji remembered as recent (newest first).
const RECENT_EMOJI: usize = 16;

/// `emoji` was just used: first among the recent ones, kept with the account.
fn remember_emoji(state: &mut crate::State, emoji: &str) {
    let recent = &mut state.ui.recent_emoji;
    recent.retain(|e| e != emoji);
    recent.insert(0, emoji.to_string());
    recent.truncate(RECENT_EMOJI);
    state.ui.settings_dirty = true;
}

fn run_react_pick(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conversation = conversation_arg(s, p)?;
    let message = message_arg(s, &conversation, p)?;
    let ui = &mut s.state_mut().ui;
    let back = if ui.focus == Focus::Picker { ui.picker.as_ref().map_or(Focus::Timeline, |p| p.back) } else { ui.focus };
    ui.picker = Some(crate::ui::Picker {
        target: crate::ui::PickerTarget::React { conversation, message: message.clone() },
        query: String::new(),
        selected: 0,
        back,
    });
    ui.focus = Focus::Picker;
    Ok(json!({"message": message}))
}

fn run_picker_query(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = str_param(p, "query")?.to_string();
    if let Some(picker) = s.state_mut().ui.picker.as_mut() {
        picker.query = query;
        picker.selected = 0;
    }
    Ok(Value::Null)
}

fn run_picker_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let count = i64::try_from(crate::view::picker_items(s.state()).len()).unwrap_or(0);
    if let Some(picker) = s.state_mut().ui.picker.as_mut()
        && count > 0
    {
        let at = i64::try_from(picker.selected).unwrap_or(0).saturating_add(delta).clamp(0, count - 1);
        picker.selected = usize::try_from(at).unwrap_or(0);
    }
    Ok(Value::Null)
}

fn close_picker(state: &mut crate::State) {
    if let Some(picker) = state.ui.picker.take() {
        state.ui.focus = picker.back;
    }
}

fn run_picker_accept(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(picker) = s.state().ui.picker.clone() else { return Err(CommandError("the emoji picker is not open".into())) };
    let emoji = match opt_str(p, "emoji")? {
        Some(e) => e.to_string(),
        None => {
            let items = crate::view::picker_items(s.state());
            let index = opt_i64(p, "index")?.map_or(picker.selected, |i| usize::try_from(i).unwrap_or(usize::MAX));
            items.get(index).map(|(e, _)| e.toned(s.state().ui.skin_tone)).ok_or_else(|| CommandError("no emoji there".into()))?
        }
    };
    close_picker(s.state_mut());
    match picker.target {
        crate::ui::PickerTarget::React { conversation, message } => {
            if !s.state().data.has(Capability::React) {
                return Err(CommandError("reactions are unavailable".into()));
            }
            run_react(s, &json!({"conversation": conversation, "message": message, "emoji": emoji}))
        }
        crate::ui::PickerTarget::Status => {
            remember_emoji(s.state_mut(), &emoji);
            if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
                ed.emoji = Some(emoji.clone());
            }
            Ok(json!({"emoji": emoji}))
        }
        crate::ui::PickerTarget::Composer => {
            remember_emoji(s.state_mut(), &emoji);
            let _ = run_insert(s, &json!({"text": format!("{emoji} ")}))?;
            Ok(json!({"emoji": emoji}))
        }
    }
}

fn run_picker_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    close_picker(s.state_mut());
    Ok(Value::Null)
}

fn picker_open(s: &Session) -> Result<(), String> {
    if s.state().ui.picker.is_some() { Ok(()) } else { Err("the emoji picker is not open".into()) }
}

/// The conversation unread from `message` on: here, and (for chats) for the person's other
/// clients too. It stays unread while it is open, until it is opened again or marked read.
fn run_mark_unread(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let message = message_arg(s, &conv, p)?;
    let state = s.state_mut();
    let msgs = state.data.messages(&conv);
    let at = msgs.iter().position(|m| m.id == message).ok_or_else(|| CommandError(format!("no message `{message}` in {conv}")))?;
    let from = msgs[at].sent;
    let before = at.checked_sub(1).map(|i| msgs[i].id.clone());
    let Some(c) = state.data.conversation_mut(&conv) else { return Err(CommandError(format!("no conversation `{conv}`"))) };
    c.last_read = before;
    c.last_read_at = Some(from.checked_sub_signed(chrono::Duration::milliseconds(1)).unwrap_or(from));
    state.ui.kept_unread = Some(conv.clone());
    state.ui.new_marker = Some((conv.clone(), message.clone()));
    if state.data.has(Capability::MarkRead) {
        state.queue.push_back(ProviderRequest::MarkUnread { conversation: conv.clone(), from });
    }
    Ok(json!({"conversation": conv, "from": message}))
}

fn run_mark_read(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let state = s.state_mut();
    mark_read(state, &conv);
    state.ui.new_marker = None;
    Ok(Value::Null)
}

fn run_mark_all_read(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ids: Vec<ConversationId> = s.state().data.conversations.iter().map(|c| c.id.clone()).collect();
    let state = s.state_mut();
    for id in &ids {
        mark_read(state, id);
    }
    state.ui.new_marker = None;
    Ok(json!({"conversations": ids.len()}))
}

fn run_thread_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, &json!({}))?;
    let message = message_arg(s, &conv, p)?;
    let state = s.state_mut();
    let is_channel = state.data.conversation(&conv).is_some_and(|c| c.is_channel());
    let root = state.data.message(&conv, &message).map(|m| m.reply_to.clone().unwrap_or_else(|| m.id.clone()));
    let root = root.ok_or_else(|| CommandError(format!("no message `{message}`")))?;
    if is_channel {
        seen_thread(state, &conv, &root);
        state.ui.channel_details = None;
        state.ui.thread = Some(root.clone());
        state.ui.focus = Focus::Thread;
        Ok(json!({"thread": root}))
    } else {
        // Chats have no threads: the reply quotes the message instead.
        state.ui.quoting = Some(message.clone());
        state.ui.focus = Focus::Composer;
        Ok(json!({"quoting": message}))
    }
}

/// The person has the thread in front of them: what is in it now is seen (its newest reply,
/// even when the service's clock runs ahead of this one).
fn seen_thread(state: &mut crate::State, conv: &ConversationId, root: &MessageId) {
    let newest = state.data.messages(conv).iter().filter(|m| m.reply_to.as_ref() == Some(root)).map(|m| m.sent).max();
    let at = newest.map_or(state.now, |n| n.max(state.now));
    let now = state.now;
    // Older than threads are shown: remembering them changes nothing.
    state.ui.threads_seen.retain(|_, at| now - *at < chrono::Duration::days(THREADS_SEEN_DAYS));
    state.ui.threads_seen.insert(root.clone(), at);
    state.ui.settings_dirty = true;
}

/// How long a look at a thread is remembered.
const THREADS_SEEN_DAYS: i64 = 90;

fn run_thread_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.thread = None;
    if ui.focus == Focus::Thread {
        ui.focus = Focus::Composer;
    }
    Ok(Value::Null)
}

fn run_cancel_quote(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    s.state_mut().ui.quoting = None;
    Ok(Value::Null)
}

fn run_toggle_section(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let section = str_param(p, "section")?.to_string();
    let known = ["starred", "channels", "direct", "meetings"].contains(&section.as_str()) || s.state().ui.sections.iter().any(|c| c.id == section);
    if !known {
        return Err(CommandError(format!("no section `{section}`")));
    }
    let ui = &mut s.state_mut().ui;
    if !ui.collapsed.remove(&section) {
        ui.collapsed.insert(section.clone());
    }
    Ok(json!({"collapsed": crate::view::is_collapsed(ui, &section)}))
}

fn run_star(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let starred = &mut s.state_mut().ui.starred;
    let on = opt_bool(p, "on")?.unwrap_or(!starred.contains(&conv));
    starred.retain(|c| c != &conv);
    if on {
        starred.push(conv);
    }
    Ok(json!({"starred": on}))
}

fn section_id(name: &str) -> String {
    let slug: String = name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    format!("custom:{}", slug.trim_matches('-'))
}

fn run_create_section(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let name = str_param(p, "name")?.trim().to_string();
    if name.is_empty() {
        return Err(CommandError("a section needs a name".into()));
    }
    let id = section_id(&name);
    let sections = &mut s.state_mut().ui.sections;
    if sections.iter().any(|c| c.id == id) {
        return Err(CommandError(format!("there is already a section called {name}")));
    }
    sections.push(CustomSection { id: id.clone(), name, members: Vec::new() });
    Ok(json!({"section": id}))
}

fn run_move_to(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let section = str_param(p, "section")?.to_string();
    let ui = &mut s.state_mut().ui;
    for sec in &mut ui.sections {
        sec.members.retain(|c| c != &conv);
    }
    match section.as_str() {
        "default" | "channels" | "direct" => {}
        _ => {
            let sec = ui.sections.iter_mut().find(|c| c.id == section).ok_or_else(|| CommandError(format!("no section `{section}`")))?;
            sec.members.push(conv);
        }
    }
    Ok(Value::Null)
}

fn run_remove_section(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let section = str_param(p, "section")?.to_string();
    let ui = &mut s.state_mut().ui;
    let before = ui.sections.len();
    ui.sections.retain(|c| c.id != section);
    if ui.sections.len() == before {
        return Err(CommandError(format!("no section `{section}`")));
    }
    Ok(Value::Null)
}

fn run_sidebar_add(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let state = s.state_mut();
    state.ui.hidden.remove(&conv);
    add_to_sidebar(state, &conv);
    Ok(json!({"conversation": conv}))
}

/// Take `conv` out of the sidebar: out of what the person kept, starred and their sections; a
/// chat also out of the current chats until its next message.
/// Bring `conv` into the sidebar: a channel is kept there; a chat counts as active now (it shows
/// with the recent ones and ages out with them, unless starred).
fn add_to_sidebar(state: &mut crate::State, conv: &ConversationId) {
    if state.data.transient.contains(conv) {
        return;
    }
    let now = state.now;
    if state.data.conversation(conv).is_some_and(|c| !c.is_channel()) {
        state.ui.touched.retain(|_, at| now - *at < chrono::Duration::days(TOUCHED_DAYS));
        state.ui.touched.insert(conv.clone(), now);
        state.ui.settings_dirty = true;
    } else if !crate::view::kept(state, conv) {
        state.ui.sidebar.push(conv.clone());
        state.ui.settings_dirty = true;
    }
}

/// How long a chat's opening is remembered (well past when it stops counting as recent).
const TOUCHED_DAYS: i64 = 60;

fn take_out(state: &mut crate::State, conv: &ConversationId) {
    let now = state.now;
    let hidden_at = state.data.last_message_activity(conv).map_or(now, |a| a.max(now));
    let is_chat = state.data.conversation(conv).is_some_and(|c| !c.is_channel());
    let ui = &mut state.ui;
    ui.sidebar.retain(|c| c != conv);
    ui.touched.remove(conv);
    ui.starred.retain(|c| c != conv);
    for sec in &mut ui.sections {
        sec.members.retain(|c| c != conv);
    }
    if is_chat {
        ui.hidden.insert(conv.clone(), hidden_at);
    }
    ui.settings_dirty = true;
}

fn run_sidebar_remove(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    remove_from_sidebar(s, &conv);
    Ok(json!({"conversation": conv}))
}

fn remove_from_sidebar(s: &mut Session, conv: &ConversationId) {
    let order = sidebar_order(s.state());
    take_out(s.state_mut(), conv);
    let ui = &mut s.state_mut().ui;
    // Taking out the open conversation opens the next one along.
    if ui.selected.as_ref() == Some(conv) {
        let at = order.iter().position(|c| c == conv).unwrap_or(0);
        let next = order.iter().skip(at + 1).chain(order.iter().take(at).rev()).find(|c| *c != conv).cloned();
        ui.selected = None;
        ui.thread = None;
        ui.cursor = None;
        if let Some(next) = next {
            open(s, next);
        }
    }
}

fn run_sidebar_mute(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let Some(c) = s.state().data.conversation(&conv) else {
        return Err(CommandError(format!("no conversation {conv}")));
    };
    let label = crate::view::conversation_label_for(s.state(), c).1;
    let was_muted = s.state().ui.muted.contains(&conv);
    let on = p.get("muted").and_then(Value::as_bool).unwrap_or(!was_muted);
    let ui = &mut s.state_mut().ui;
    if on {
        ui.muted.insert(conv.clone());
        ui.notice = Some(format!("Muted {label}."));
    } else {
        ui.muted.remove(&conv);
        ui.notice = Some(format!("Unmuted {label}."));
    }
    ui.settings_dirty = true;
    Ok(json!({"conversation": conv, "muted": on}))
}

fn run_chat_hide(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let Some(c) = s.state().data.conversation(&conv) else {
        return Err(CommandError(format!("no conversation {conv}")));
    };
    if c.is_channel() {
        return Err(CommandError("Only chats can be hidden in Teams; use sidebar.remove for channels.".into()));
    }
    remove_from_sidebar(s, &conv);
    s.state_mut().queue.push_back(ProviderRequest::HideChat { conversation: conv.clone() });
    Ok(json!({"conversation": conv}))
}

fn run_copy_link(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv_id = conversation_arg(s, p)?;
    let msg_id = opt_str(p, "message")?
        .map(MessageId::new)
        .or_else(|| s.state().ui.cursor.clone())
        .ok_or_else(|| CommandError("select a message first".into()))?;
    let conv = s.state().data.conversation(&conv_id).ok_or_else(|| CommandError(format!("no conversation {conv_id}")))?;
    let m = s.state().data.message(&conv_id, &msg_id).ok_or_else(|| CommandError(format!("no message {msg_id}")))?;
    let url = crate::view::message_link(conv, m).ok_or_else(|| CommandError("No web link is available for this chat message.".into()))?;
    let ui = &mut s.state_mut().ui;
    ui.copied.push(url.clone());
    ui.notice = Some("Link copied.".into());
    Ok(json!({"url": url}))
}

fn run_chat_remind(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv_id = conversation_arg(s, p)?;
    let msg_id = opt_str(p, "message")?
        .map(MessageId::new)
        .or_else(|| s.state().ui.cursor.clone())
        .ok_or_else(|| CommandError("select a message first".into()))?;
    let conv = s.state().data.conversation(&conv_id).ok_or_else(|| CommandError(format!("no conversation {conv_id}")))?;
    let m = s.state().data.message(&conv_id, &msg_id).ok_or_else(|| CommandError(format!("no message {msg_id}")))?;
    let now = s.clock.now();
    let at = match opt_str(p, "when")? {
        None => now + chrono::Duration::hours(1),
        Some(raw) => {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
                dt.with_timezone(&chrono::Utc)
            } else {
                let zone = crate::view::local(&s.state().ui).zone;
                crate::slash::reminder(&format!("me check {raw}"), now, zone)
                    .map(|(_, at)| at)
                    .map_err(|_| CommandError("`when` must be e.g. \"in 30m\", \"at 16:00\", \"tomorrow\", or an ISO time".into()))?
            }
        }
    };
    if at <= now {
        return Err(CommandError("that time has passed".into()));
    }
    let author = s.state().data.person_name(&m.author);
    let plain = crate::markup::plain(&m.body).split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet: String = plain.chars().take(100).collect();
    let more = if plain.chars().count() > 100 { "…" } else { "" };
    let mut text = if snippet.is_empty() { format!("Message from {author}") } else { format!("{author}: {snippet}{more}") };
    if let Some(url) = crate::view::message_link(conv, m) {
        text.push_str(&format!(" ({url})"));
    }
    s.state_mut().queue.push_back(ProviderRequest::CreateReminder { text: text.clone(), at });
    Ok(json!({"text": text, "at": at.to_rfc3339()}))
}

fn run_profile_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let person = match opt_str(p, "person")? {
        Some(id) => PersonId::new(id),
        None => {
            let state = s.state();
            let conv = opt_str(p, "conversation")?.map(ConversationId::new).or_else(|| state.ui.selected.clone());
            let from_msg = opt_str(p, "message")?
                .map(MessageId::new)
                .or_else(|| state.ui.cursor.clone())
                .and_then(|msg_id| conv.as_ref().and_then(|c| state.data.message(c, &msg_id)))
                .map(|m| m.author.clone());
            let from_dm = conv.as_ref().and_then(|c| state.data.conversation(c)).and_then(|c| state.data.other_person(c)).map(|p| p.id.clone());
            from_msg.or(from_dm).ok_or_else(|| CommandError("no person selected".into()))?
        }
    };
    let state = s.state_mut();
    let back = if state.ui.focus == Focus::Profile { state.ui.profile.as_ref().map_or(Focus::Timeline, |(_, b)| *b) } else { state.ui.focus };
    state.ui.profile = Some((person.clone(), back));
    state.ui.focus = Focus::Profile;
    if !state.data.profiles.contains_key(&person) && state.data.has(Capability::Conversations) && state.data.loading_profile.insert(person.clone()) {
        state.queue.push_back(ProviderRequest::LoadProfile { person: person.clone() });
    }
    Ok(json!({"person": person}))
}

fn run_profile_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some((_, back)) = ui.profile.take()
        && ui.focus == Focus::Profile
    {
        ui.focus = back;
    }
    Ok(Value::Null)
}

fn run_pinned_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let state = s.state_mut();
    let back = if state.ui.focus == Focus::Pinned { state.ui.pinned.as_ref().map_or(Focus::Timeline, |(_, _, b)| *b) } else { state.ui.focus };
    state.ui.pinned = Some((conv.clone(), 0, back));
    state.ui.focus = Focus::Pinned;
    if state.data.has(Capability::Messages)
        && state.data.conversation(&conv).is_some_and(|c| !c.is_channel())
        && state.data.pinned_asked.insert(conv.clone())
    {
        state.queue.push_back(ProviderRequest::LoadPinned { conversation: conv.clone() });
    }
    Ok(json!({"conversation": conv}))
}

fn run_pinned_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some((_, _, back)) = ui.pinned.take()
        && ui.focus == Focus::Pinned
    {
        ui.focus = back;
    }
    Ok(Value::Null)
}

fn channel_details_open(s: &Session) -> Result<(), String> {
    if s.state().ui.channel_details.is_some() { Ok(()) } else { Err("channel details are not open".into()) }
}

fn run_channel_details_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    if !s.state().data.conversation(&conv).is_some_and(hallway_model::Conversation::is_channel) {
        return Err(CommandError("only channels have channel details".into()));
    }
    let state = s.state_mut();
    let back =
        if state.ui.focus == Focus::ChannelDetails { state.ui.channel_details.as_ref().map_or(Focus::Timeline, |(_, b)| *b) } else { state.ui.focus };
    state.ui.thread = None;
    state.ui.channel_details = Some((conv.clone(), back));
    state.ui.focus = Focus::ChannelDetails;
    if state.data.has(Capability::Messages)
        && !state.data.channel_details.contains_key(&conv)
        && state.data.loading_channel_details.insert(conv.clone())
    {
        state.queue.push_back(ProviderRequest::LoadChannelDetails { conversation: conv.clone() });
    }
    Ok(json!({"conversation": conv}))
}

fn run_channel_details_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some((_, back)) = ui.channel_details.take()
        && ui.focus == Focus::ChannelDetails
    {
        ui.focus = back;
    }
    Ok(Value::Null)
}

fn run_pinned_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let state = s.state_mut();
    let Some((conv, idx, _)) = state.ui.pinned.as_mut() else {
        return Err(CommandError("pinned messages are not open".into()));
    };
    let len = state.data.pinned.get(conv).map_or(0, Vec::len);
    if len > 0 {
        let cur = i64::try_from((*idx).min(len - 1)).unwrap_or(0);
        let max = i64::try_from(len - 1).unwrap_or(0);
        *idx = usize::try_from((cur + delta).clamp(0, max)).unwrap_or(0);
    }
    Ok(Value::Null)
}

fn run_pinned_go(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (conv, chosen) = {
        let state = s.state();
        let Some((conv, idx, _)) = state.ui.pinned.as_ref() else {
            return Err(CommandError("pinned messages are not open".into()));
        };
        let index = opt_i64(p, "index")?.map_or(*idx, |i| usize::try_from(i).unwrap_or(usize::MAX));
        let msg = state.data.pinned.get(conv).and_then(|list| list.get(index)).cloned();
        (conv.clone(), msg)
    };
    let Some(msg) = chosen else {
        return Err(CommandError("no pinned message there".into()));
    };
    let state = s.state_mut();
    state.ui.pinned = None;
    if state.data.message(&conv, &msg.id).is_none() {
        state.data.insert(msg.clone());
    }
    open_in(state, conv.clone());
    state.ui.cursor = Some(msg.id.clone());
    state.ui.focus = Focus::Timeline;
    Ok(json!({"conversation": conv, "message": msg.id}))
}

fn profile_open(s: &Session) -> Result<(), String> {
    if s.state().ui.profile.is_some() { Ok(()) } else { Err("no profile card is open".into()) }
}

fn pinned_open(s: &Session) -> Result<(), String> {
    if s.state().ui.pinned.is_some() { Ok(()) } else { Err("pinned messages are not open".into()) }
}

/// A row of the open browser: a conversation (with, for threads, the thread's first message),
/// or someone to start a chat with.
#[derive(Clone)]
enum Row {
    Conversation(ConversationId, Option<MessageId>),
    Person(hallway_model::PersonId),
}

/// What the open browser lists.
fn browse_items(s: &Session) -> Vec<Row> {
    let Some(b) = s.state().ui.browser.as_ref() else { return Vec::new() };
    match b.kind {
        BrowseKind::Threads => switcher::threads(s.state(), &b.query).into_iter().map(|t| Row::Conversation(t.conversation, Some(t.root))).collect(),
        kind => switcher::browse_hits(s.state(), kind, &b.query)
            .into_iter()
            .map(|h| match h {
                switcher::Hit::Conversation(c) => Row::Conversation(c, None),
                switcher::Hit::Person(p) => Row::Person(p),
            })
            .collect(),
    }
}

fn browser_len(s: &Session) -> usize {
    browse_items(s).len()
}

fn run_browse_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = opt_str(p, "query")?.unwrap_or("").to_string();
    let kind = match opt_str(p, "kind")?.unwrap_or("channels") {
        "channels" => BrowseKind::Channels,
        "chats" => BrowseKind::Chats,
        "threads" => BrowseKind::Threads,
        "meetings" => BrowseKind::Meetings,
        other => return Err(CommandError(format!("no list of `{other}`: channels, chats, meetings or threads"))),
    };
    let ui = &mut s.state_mut().ui;
    ui.browser = Some(Browser { kind, query, selected: 0 });
    ui.switcher = None;
    ui.focus = Focus::Browser;
    Ok(Value::Null)
}

fn run_browse_query(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = str_param(p, "query")?.to_string();
    if let Some(b) = s.state_mut().ui.browser.as_mut() {
        b.query = query;
        b.selected = 0;
    }
    Ok(Value::Null)
}

/// The start of the group `p` names: `index` (which group) or `delta` (from the one the cursor is
/// in, wrapping around). `None` when the results aren't grouped.
fn group_start(groups: &[(switcher::Group, usize, usize)], selected: usize, p: &Value) -> Result<Option<usize>, CommandError> {
    if groups.is_empty() {
        return Ok(None);
    }
    let n = i64::try_from(groups.len()).unwrap_or(1);
    let target = match opt_i64(p, "index")? {
        Some(i) => i.clamp(0, n - 1),
        None => {
            let here = groups.iter().position(|(_, start, count)| (*start..start + count).contains(&selected));
            let delta = opt_i64(p, "delta")?.unwrap_or(1);
            here.map_or(if delta < 0 { n - 1 } else { 0 }, |h| (i64::try_from(h).unwrap_or(0) + delta).rem_euclid(n))
        }
    };
    Ok(groups.get(usize::try_from(target).unwrap_or(0)).map(|(_, start, _)| *start))
}

fn run_browse_group(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(b) = s.state().ui.browser.clone() else { return Err(CommandError("no list is open".into())) };
    if b.kind != crate::ui::BrowseKind::Chats || !switcher::grouped(&b.query) {
        return Err(CommandError("results are grouped while searching the chat history".into()));
    }
    let all = switcher::browse_hits(s.state(), b.kind, &b.query);
    let groups = switcher::groups(s.state(), &all);
    if let Some(start) = group_start(&groups, b.selected, p)?
        && let Some(open) = s.state_mut().ui.browser.as_mut()
    {
        open.selected = start;
    }
    Ok(Value::Null)
}

fn run_switch_group(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(sw) = s.state().ui.switcher.clone() else { return Err(CommandError("the quick switcher is not open".into())) };
    let ranked = switcher::switcher_hits_for(s.state(), &sw);
    let groups = if sw.picked.is_empty() && switcher::grouped(&sw.query) { switcher::groups(s.state(), &ranked) } else { Vec::new() };
    if let Some(start) = group_start(&groups, sw.selected, p)?
        && let Some(open) = s.state_mut().ui.switcher.as_mut()
    {
        open.selected = start;
    }
    Ok(Value::Null)
}

fn run_browse_older(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let asked = crate::data::request_older_chats(s.state_mut());
    Ok(json!({"asked": asked}))
}

fn run_browse_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let count = browser_len(s);
    // Going on past the end of the chat history looks further back.
    let chats = s.state().ui.browser.as_ref().is_some_and(|b| b.kind.chat_like());
    let at_end = s.state().ui.browser.as_ref().is_some_and(|b| b.selected + 1 >= count);
    if chats && delta > 0 && at_end {
        crate::data::request_older_chats(s.state_mut());
    }
    if let Some(b) = s.state_mut().ui.browser.as_mut()
        && count > 0
    {
        let n = i64::try_from(count).unwrap_or(i64::MAX);
        let cur = i64::try_from(b.selected).unwrap_or(0);
        b.selected = usize::try_from(cur.saturating_add(delta).clamp(0, n - 1)).unwrap_or(0);
    }
    Ok(Value::Null)
}

/// The row the browser's `index` (or its cursor) points at.
fn browsed_row(s: &Session, p: &Value) -> Result<Row, CommandError> {
    let Some(b) = s.state().ui.browser.clone() else { return Err(CommandError("no list is open".into())) };
    let index = opt_i64(p, "index")?.map_or(b.selected, |i| usize::try_from(i).unwrap_or(usize::MAX));
    let all = browse_items(s);
    all.get(index).cloned().ok_or_else(|| CommandError(format!("no row {index}; there are {}", all.len())))
}

/// The conversation the browser's `index` (or its cursor) points at.
fn browsed(s: &Session, p: &Value) -> Result<(ConversationId, Option<MessageId>), CommandError> {
    match browsed_row(s, p)? {
        Row::Conversation(c, t) => Ok((c, t)),
        Row::Person(_) => Err(CommandError("that's someone to start a chat with, not a conversation yet".into())),
    }
}

fn run_browse_accept(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    if let Row::Person(person) = browsed_row(s, p)? {
        let ui = &mut s.state_mut().ui;
        ui.browser = None;
        ui.focus = Focus::Composer;
        return start_chat(s, vec![person]);
    }
    let (conv, thread) = browsed(s, p)?;
    let ui = &mut s.state_mut().ui;
    ui.browser = None;
    ui.focus = Focus::Composer;
    open(s, conv.clone());
    if let Some(root) = thread {
        let state = s.state_mut();
        seen_thread(state, &conv, &root);
        state.ui.thread = Some(root.clone());
        state.ui.focus = Focus::Thread;
        return Ok(json!({"conversation": conv, "thread": root}));
    }
    Ok(json!({"conversation": conv}))
}

fn run_browse_toggle(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (conv, thread) = browsed(s, p)?;
    if thread.is_some() {
        return Err(CommandError("threads aren't kept in the sidebar; their channel is".into()));
    }
    let state = s.state_mut();
    let shown = state.data.conversation(&conv).is_some_and(|c| crate::view::in_sidebar(state, c));
    if shown {
        take_out(state, &conv);
    } else {
        state.ui.hidden.remove(&conv);
        add_to_sidebar(state, &conv);
    }
    Ok(json!({"conversation": conv, "inSidebar": !shown}))
}

fn run_browse_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.browser = None;
    ui.focus = Focus::Composer;
    Ok(Value::Null)
}

fn run_dismiss(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    s.state_mut().ui.notice = None;
    Ok(Value::Null)
}

fn run_notice(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text = str_param(p, "text")?.trim().to_string();
    s.state_mut().ui.notice = (!text.is_empty()).then_some(text);
    Ok(Value::Null)
}

/// The failed send `p` names (`message`: its id in the view), or the one under the timeline
/// cursor, or the newest in the open conversation.
fn failed_send(s: &Session, p: &Value) -> Result<usize, CommandError> {
    let state = s.state();
    let named = opt_str(p, "message")?.map(str::to_string).or_else(|| state.ui.cursor.as_ref().map(ToString::to_string));
    let failed = |i: &usize| state.data.pending.get(*i).is_some_and(|x| x.failed.is_some());
    let by_id = named.and_then(|id| state.data.pending.iter().position(|x| x.message.id.as_str() == id)).filter(failed);
    let newest = || {
        let conv = state.ui.selected.as_ref()?;
        (0..state.data.pending.len()).rev().find(|i| failed(i) && state.data.pending.get(*i).is_some_and(|x| &x.message.conversation == conv))
    };
    by_id.or_else(newest).ok_or_else(|| CommandError("no message failed to send here".into()))
}

fn run_retry(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let i = failed_send(s, p)?;
    let now = s.clock.now();
    let state = s.state_mut();
    let old = state.data.pending.remove(i);
    state.ui.next_ref += 1;
    let client_ref = format!("local-{}", state.ui.next_ref);
    let message = hallway_model::Message { id: MessageId::new(format!("pending:{client_ref}")), sent: now, ..old.message };
    let request = match &old.file {
        Some((name, bytes)) => ProviderRequest::SendFile {
            conversation: message.conversation.clone(),
            name: name.clone(),
            bytes: bytes.to_vec(),
            text: message.body.clone(),
            reply_to: message.reply_to.clone(),
            client_ref: client_ref.clone(),
        },
        None => ProviderRequest::Send {
            conversation: message.conversation.clone(),
            body: message.body.clone(),
            mentions: old.mentions.clone(),
            channel_mentions: old.channel_mentions.clone(),
            images: old.images.clone(),
            reply_to: message.reply_to.clone(),
            quotes: message.quotes.clone(),
            client_ref: client_ref.clone(),
        },
    };
    state.queue.push_back(request);
    if state.ui.cursor.as_ref().is_some_and(|c| c.as_str().starts_with("pending:")) {
        state.ui.cursor = Some(message.id.clone());
    }
    state.data.pending.push(Pending {
        client_ref: client_ref.clone(),
        message,
        mentions: old.mentions,
        channel_mentions: old.channel_mentions,
        images: old.images,
        failed: None,
        file: old.file,
    });
    Ok(json!({"clientRef": client_ref}))
}

/// Largest file the app shares, in bytes.
const MAX_FILE: usize = 100 << 20;

fn queue_file(
    s: &mut Session,
    conv: ConversationId,
    name: String,
    bytes: std::sync::Arc<Vec<u8>>,
    text: String,
    reply_to: Option<MessageId>,
) -> Result<Value, CommandError> {
    let now = s.clock.now();
    let state = s.state_mut();
    let me = state.data.me.clone().ok_or_else(|| CommandError("not signed in yet".into()))?;
    state.ui.next_ref += 1;
    let client_ref = format!("local-{}", state.ui.next_ref);
    let message = hallway_model::Message {
        id: MessageId::new(format!("pending:{client_ref}")),
        conversation: conv.clone(),
        author: me,
        sent: now,
        body: text.clone(),
        reply_to: reply_to.clone(),
        quotes: None,
        mentions: Vec::new(),
        channel_mentions: Vec::new(),
        reactions: Vec::new(),
        images: Vec::new(),
        attachments: vec![hallway_model::Attachment::File { name: name.clone(), url: String::new(), size: u64::try_from(bytes.len()).ok() }],
        edited: false,
        deleted: false,
        web_url: None,
        call_event: None,
    };
    state.queue.push_back(ProviderRequest::SendFile {
        conversation: conv,
        name: name.clone(),
        bytes: bytes.to_vec(),
        text,
        reply_to,
        client_ref: client_ref.clone(),
    });
    state.data.pending.push(Pending {
        client_ref: client_ref.clone(),
        message,
        mentions: Vec::new(),
        channel_mentions: Vec::new(),
        images: Vec::new(),
        failed: None,
        file: Some((name, bytes)),
    });
    Ok(json!({"clientRef": client_ref}))
}

fn run_send_file(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    use base64::Engine as _;
    let conv = conversation_arg(s, p)?;
    let name = str_param(p, "name")?.trim().to_string();
    if name.is_empty() || name.len() > 200 || name.contains(['/', '\\']) || name.chars().any(char::is_control) || name == "." || name == ".." {
        return Err(CommandError("`name` must be a file name, without folders".into()));
    }
    let data = str_param(p, "data")?;
    if data.len() > MAX_FILE.div_ceil(3) * 4 {
        return Err(CommandError(format!("files over {} MB can't be shared here", MAX_FILE >> 20)));
    }
    let bytes =
        base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| CommandError("`data` must be the file's bytes in base64".into()))?;
    if bytes.len() > MAX_FILE {
        return Err(CommandError(format!("files over {} MB can't be shared here", MAX_FILE >> 20)));
    }
    let text = opt_str(p, "text")?.unwrap_or_default().trim().to_string();
    let reply_to = match opt_str(p, "replyTo")? {
        Some(r) => Some(message_arg(s, &conv, &json!({"message": r}))?),
        None => None,
    };
    queue_file(s, conv, name, std::sync::Arc::new(bytes), text, reply_to)
}

fn run_discard(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let i = failed_send(s, p)?;
    let state = s.state_mut();
    let old = state.data.pending.remove(i);
    if state.ui.cursor.as_ref() == Some(&old.message.id) {
        state.ui.cursor = None;
    }
    // Back into the draft, so nothing typed is lost.
    if let Some(key) = state.ui.draft_key() {
        let draft = state.ui.drafts.entry(key).or_default();
        if draft.is_empty() {
            draft.clone_from(&old.message.body);
        }
    }
    Ok(Value::Null)
}

/// An address the app will hand to a browser: https only, no spaces or control characters.
fn openable(url: &str) -> Result<String, CommandError> {
    let ok = url.starts_with("https://") && url.len() < 4096 && !url.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok { Ok(url.to_string()) } else { Err(CommandError("only https:// links open".into())) }
}

fn run_link_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let url = openable(str_param(p, "url")?)?;
    if let Some(conv) = crate::view::channel_from_teams_url(s.state(), &url) {
        open(s, conv.clone());
        return Ok(json!({"conversation": conv}));
    }
    s.state_mut().ui.opened.push(url.clone());
    Ok(json!({"url": url}))
}

/// The links a message offers, in the order a person meets them: files, then card links, then
/// addresses in the text.
pub(crate) fn links_of(m: &hallway_model::Message) -> Vec<String> {
    use hallway_model::Attachment;
    let mut out = Vec::new();
    for a in &m.attachments {
        match a {
            Attachment::File { url, .. } => out.push(url.clone()),
            Attachment::Card { actions, .. } => out.extend(actions.iter().map(|a| a.url.clone())),
        }
    }
    out.extend(crate::markup::links(&m.body));
    out.retain(|u| openable(u).is_ok());
    out.dedup();
    out
}

fn run_chat_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let id = message_arg(s, &conv, p)?;
    let m = s.state().data.message(&conv, &id).ok_or_else(|| CommandError(format!("no message `{id}`")))?;
    // A picture opens big here; a file (even with a document preview) or a link opens in the browser.
    let browser = p.get("browser").and_then(Value::as_bool).unwrap_or(false);
    if !browser
        && p.get("index").is_none()
        && let Some(first) = m.images.iter().find(|i| !i.preview)
    {
        let first = first.clone();
        show_picture(s, first.clone());
        return Ok(json!({"viewer": first.id}));
    }
    let links = links_of(m);
    let index = usize::try_from(opt_i64(p, "index")?.unwrap_or(0)).map_err(|_| CommandError("`index` can't be negative".into()))?;
    let url = links.get(index).cloned().ok_or_else(|| {
        CommandError(if links.is_empty() { "this message has no links or files".into() } else { format!("it has {} links", links.len()) })
    })?;
    s.state_mut().ui.opened.push(url.clone());
    Ok(json!({"url": url, "links": links}))
}

/// Show `image` big, over everything; Esc (`image.close`) goes back to where the keyboard was.
fn show_picture(s: &mut Session, image: hallway_model::ImageRef) {
    let ui = &mut s.state_mut().ui;
    let back = match &ui.viewer {
        Some((_, back)) => *back,
        None => ui.focus,
    };
    ui.viewer = Some((image, back));
    ui.focus = Focus::Viewer;
}

fn document_open_check(s: &Session) -> Result<(), String> {
    if s.state().ui.document.is_some() { Ok(()) } else { Err("no document preview is open".into()) }
}

fn document_params() -> Value {
    json!({
        "type": "object",
        "required": ["url"],
        "properties": {
            "url": {"type": "string"},
            "title": {"type": "string"}
        }
    })
}

fn run_document_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let url = str_param(p, "url")?;
    if !url.starts_with("https://") {
        return Err(CommandError("document preview requires an https:// URL".into()));
    }
    let fallback = opt_str(p, "title")?.filter(|t| !t.trim().is_empty()).unwrap_or("Document").to_string();
    let state = s.state_mut();
    let back = match &state.ui.document {
        Some((_, _, back)) => *back,
        None => state.ui.focus,
    };
    state.ui.document = Some((url.to_string(), fallback, back));
    state.ui.focus = Focus::Document;
    if state.data.has(Capability::Images) {
        let needs_fetch = match state.data.previews.get(url) {
            None | Some(crate::data::PreviewState::Failed) => true,
            Some(crate::data::PreviewState::Ready(p)) => p.markdown.is_none() && state.data.markdown_tried.insert(url.to_string()),
            Some(crate::data::PreviewState::Loading) => false,
        };
        if needs_fetch {
            state.data.previews.insert(url.to_string(), crate::data::PreviewState::Loading);
            state.queue.push_back(ProviderRequest::LoadPreview { url: url.to_string() });
        }
    }
    Ok(json!({"url": url}))
}

fn run_document_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some((_, _, back)) = ui.document.take()
        && ui.focus == Focus::Document
    {
        ui.focus = back;
    }
    Ok(Value::Null)
}

fn run_image_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let data = &s.state().data;
    let image = match opt_str(p, "image")? {
        Some(want) => data
            .messages(&conv)
            .iter()
            .flat_map(|m| &m.images)
            .chain(data.previews.values().filter_map(|p| match p {
                crate::data::PreviewState::Ready(lp) => lp.image.as_ref(),
                _ => None,
            }))
            .find(|i| i.id.as_str() == want && (!i.preview || matches!(data.images.get(&i.id), Some(crate::data::Pic::Ready(_)))))
            .cloned(),
        None => {
            let id = message_arg(s, &conv, p)?;
            data.message(&conv, &id).and_then(|m| {
                m.images
                    .iter()
                    .find(|i| !i.preview)
                    .or_else(|| m.images.iter().find(|i| matches!(data.images.get(&i.id), Some(crate::data::Pic::Ready(_)))))
                    .cloned()
            })
        }
    };
    let image = image.ok_or_else(|| CommandError("no such picture in this conversation".into()))?;
    let id = image.id.clone();
    show_picture(s, image);
    Ok(json!({"viewer": id}))
}

fn run_image_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some((_, back)) = ui.viewer.take() {
        ui.focus = back;
    }
    Ok(Value::Null)
}

fn viewer_open(s: &Session) -> Result<(), String> {
    if s.state().ui.viewer.is_some() { Ok(()) } else { Err("no picture is shown".into()) }
}

/// Open the chat with `people`: the one-to-one chat with one person if there is one, else ask
/// the provider to make it; it opens when it arrives (`chatStarted`).
fn start_chat(s: &mut Session, people: Vec<hallway_model::PersonId>) -> Result<Value, CommandError> {
    let state = s.state_mut();
    let me = state.data.me.clone().ok_or_else(|| CommandError("not signed in yet".into()))?;
    let others: Vec<_> = people.into_iter().filter(|p| *p != me).collect();
    if others.is_empty() {
        return Err(CommandError("name someone to start a chat with".into()));
    }
    if let [one] = others.as_slice()
        && let Some(c) = state
            .data
            .conversations
            .iter()
            .find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting && c.members.contains(one))
    {
        let id = c.id.clone();
        open(s, id.clone());
        return Ok(json!({"conversation": id}));
    }
    if !state.data.has(Capability::StartChats) {
        return Err(CommandError("Starting chats isn't available: no provider offers it.".into()));
    }
    state.ui.next_ref += 1;
    let client_ref = format!("chat-{}", state.ui.next_ref);
    let names: Vec<String> = others.iter().map(|p| state.data.person_name(p)).collect();
    state.ui.starting = Some(client_ref.clone());
    state.ui.notice = Some(format!("Starting a chat with {}…", names.join(", ")));
    state.queue.push_back(ProviderRequest::StartChat { people: others, client_ref: client_ref.clone() });
    Ok(json!({"starting": client_ref}))
}

fn run_chat_start(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let people: Vec<hallway_model::PersonId> = p
        .get("people")
        .and_then(Value::as_array)
        .ok_or_else(|| CommandError("`people` must be a list of person ids".into()))?
        .iter()
        .filter_map(Value::as_str)
        .map(hallway_model::PersonId::new)
        .collect();
    start_chat(s, people)
}

fn run_reader_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    use crate::ui::{Reader, ReaderKind};
    let kind = match opt_str(p, "kind")?.unwrap_or("unreads") {
        "unreads" => ReaderKind::Unreads,
        "threads" => ReaderKind::Threads,
        "drafts" => ReaderKind::Drafts,
        other => return Err(CommandError(format!("no reader of `{other}`: unreads, threads or drafts"))),
    };
    let ui = &mut s.state_mut().ui;
    ui.browser = None;
    ui.switcher = None;
    ui.thread = None;
    ui.reader = Some(Reader { kind, cursor: 0 });
    ui.focus = Focus::Reader;
    Ok(Value::Null)
}

fn run_reader_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let state = s.state_mut();
    state.ui.reader = None;
    state.ui.focus = Focus::Composer;
    if let Some(conv) = state.ui.selected.clone()
        && crate::data::reading_conversation(state, &conv)
        && let Some(c) = state.data.conversation(&conv)
        && {
            let (u, m) = state.data.unread(c);
            u > 0 || m > 0
        }
    {
        crate::data::mark_read(state, &conv);
    }
    Ok(Value::Null)
}

/// What a reader lists: a conversation, and a thread's first message for a thread.
type ReaderItem = (ConversationId, Option<MessageId>);

/// The reader's items, and the cursor kept inside them.
fn reader_at(s: &Session, p: &Value) -> Result<(Vec<ReaderItem>, usize), CommandError> {
    let Some(r) = s.state().ui.reader.clone() else { return Err(CommandError("no reader is open".into())) };
    let items = crate::view::reader_items(s.state(), r.kind);
    let index = opt_i64(p, "index")?.map_or(r.cursor, |i| usize::try_from(i).unwrap_or(usize::MAX));
    Ok((items, index))
}

fn run_reader_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let (items, cursor) = reader_at(s, &json!({}))?;
    let n = i64::try_from(items.len()).unwrap_or(0);
    if let Some(r) = s.state_mut().ui.reader.as_mut()
        && n > 0
    {
        r.cursor = usize::try_from((i64::try_from(cursor.min(items.len() - 1)).unwrap_or(0) + delta).clamp(0, n - 1)).unwrap_or(0);
    }
    Ok(Value::Null)
}

/// Mark one reader item read (or discard one draft when reading drafts).
fn reader_read(state: &mut crate::State, item: &ReaderItem) {
    if state.ui.reader.as_ref().is_some_and(|r| r.kind == crate::ui::ReaderKind::Drafts) {
        let key = (item.0.clone(), item.1.clone());
        if let Some(editing) = state.ui.editing.as_mut()
            && editing.key == key
        {
            editing.stashed.clear();
            editing.stashed_mentions.clear();
            editing.stashed_channel_mentions.clear();
        } else {
            state.ui.drafts.remove(&key);
            state.ui.draft_mentions.remove(&key);
            state.ui.draft_channel_mentions.remove(&key);
        }
        return;
    }
    match &item.1 {
        None => mark_read(state, &item.0),
        Some(root) => seen_thread(state, &item.0, root),
    }
}

fn run_reader_mark_read(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (items, index) = reader_at(s, p)?;
    let item = items.get(index).cloned().ok_or_else(|| CommandError("nothing there to mark read".into()))?;
    reader_read(s.state_mut(), &item);
    Ok(json!({"conversation": item.0}))
}

fn run_reader_mark_all(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let (items, _) = reader_at(s, &json!({}))?;
    for item in &items {
        reader_read(s.state_mut(), item);
    }
    Ok(json!({"marked": items.len()}))
}

fn run_reader_go(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let (items, index) = reader_at(s, p)?;
    let (conv, root) = items.get(index).cloned().ok_or_else(|| CommandError("nothing there to open".into()))?;
    open(s, conv.clone());
    if let Some(root) = root {
        let state = s.state_mut();
        seen_thread(state, &conv, &root);
        state.ui.thread = Some(root.clone());
        state.ui.focus = Focus::Thread;
        return Ok(json!({"conversation": conv, "thread": root}));
    }
    Ok(json!({"conversation": conv}))
}

fn reader_open(s: &Session) -> Result<(), String> {
    if s.state().ui.reader.is_some() { Ok(()) } else { Err("no reader is open".into()) }
}

fn run_search_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = opt_str(p, "query")?.unwrap_or("").to_string();
    let ui = &mut s.state_mut().ui;
    ui.switcher = None;
    ui.search = Some(crate::ui::Search { query: query.clone(), ..Default::default() });
    ui.focus = Focus::Search;
    if !query.trim().is_empty() {
        return run_search_run(s, &json!({}));
    }
    Ok(Value::Null)
}

fn run_search_query(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let query = str_param(p, "query")?.to_string();
    if let Some(search) = s.state_mut().ui.search.as_mut() {
        search.query = query;
        search.selected = 0;
    }
    Ok(Value::Null)
}

/// Ask the provider to search for what is typed (results already loaded show as it is typed).
fn run_search_run(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    if let Some(q) = opt_str(p, "query")? {
        run_search_query(s, &json!({"query": q}))?;
    }
    let has = s.state().data.has(Capability::Search);
    let state = s.state_mut();
    let search = state.ui.search.as_mut().ok_or_else(|| CommandError("search is not open".into()))?;
    let query = search.query.trim().to_string();
    if hallway_model::search::parse(&query).is_empty() {
        return Err(CommandError("type something to search for".into()));
    }
    if has {
        state.ui.next_ref += 1;
        let id = state.ui.next_ref;
        if let Some(search) = state.ui.search.as_mut() {
            search.ran = Some((search.query.clone(), id));
            search.loading = true;
        }
        state.queue.push_back(ProviderRequest::Search { query, id });
    } else if let Some(search) = state.ui.search.as_mut() {
        search.ran = Some((search.query.clone(), 0));
    }
    Ok(Value::Null)
}

fn run_search_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let count = i64::try_from(crate::search::results(s.state()).len()).unwrap_or(0);
    if let Some(search) = s.state_mut().ui.search.as_mut()
        && count > 0
    {
        let cur = i64::try_from(search.selected).unwrap_or(0);
        search.selected = usize::try_from((cur + delta).clamp(0, count - 1)).unwrap_or(0);
    }
    Ok(Value::Null)
}

/// Go to a result: its conversation, with the cursor on it (in its thread, for a reply).
fn run_search_accept(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let Some(search) = s.state().ui.search.clone() else { return Err(CommandError("search is not open".into())) };
    let index = opt_i64(p, "index")?.map_or(search.selected, |i| usize::try_from(i).unwrap_or(usize::MAX));
    let results = crate::search::results(s.state());
    let mut m = results.get(index).cloned().ok_or_else(|| CommandError(format!("no result {index}; there are {}", results.len())))?;
    let state = s.state_mut();
    state.ui.search = None;
    state.ui.focus = Focus::Timeline;
    m.conversation = state.data.resolve_conversation_id(&m.conversation);
    state.data.ensure_conversation(&m.conversation, m.sent);
    open(s, m.conversation.clone());
    let state = s.state_mut();
    // Prefer the real loaded message when already here (even if Microsoft Search returned a
    // different Exchange id); otherwise keep the search hit temporarily until `LoadMessages`
    // replaces it with the real message.
    let target = match state.data.find_matching_message(&m).cloned() {
        Some(real) => real,
        None => {
            state.data.insert(m.clone());
            m
        }
    };
    match &target.reply_to {
        Some(root) => {
            state.ui.thread = Some(root.clone());
            state.ui.focus = Focus::Thread;
            state.ui.cursor = Some(target.id.clone());
        }
        None => state.ui.cursor = Some(target.id.clone()),
    }
    Ok(json!({"conversation": target.conversation, "message": target.id}))
}

fn run_search_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.search = None;
    ui.focus = Focus::Composer;
    Ok(Value::Null)
}

fn search_open(s: &Session) -> Result<(), String> {
    if s.state().ui.search.is_some() { Ok(()) } else { Err("search is not open".into()) }
}

fn run_presence_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let word = str_param(p, "availability")?;
    let presence = crate::status::parse_availability(word)
        .map_err(CommandError)?
        .ok_or_else(|| CommandError("availability must be available, busy, doNotDisturb, beRightBack, away, offline or automatic".into()))?;
    let minutes = opt_i64(p, "minutes")?.map(|m| u32::try_from(m.clamp(1, 7 * 24 * 60)).unwrap_or(60));
    s.state_mut().queue.push_back(ProviderRequest::SetPresence { presence, minutes });
    Ok(Value::Null)
}

fn remember_recent_status(
    state: &mut crate::State,
    emoji: Option<&str>,
    text: &str,
    expiry: crate::status::StatusExpiry,
    presence: Option<Presence>,
) {
    let emoji = emoji.unwrap_or_default().trim().to_string();
    let text = text.trim().to_string();
    if emoji.is_empty() && text.is_empty() {
        return;
    }
    if !emoji.is_empty() {
        remember_emoji(state, &emoji);
    }
    let recent = &mut state.ui.recent_statuses;
    recent.retain(|r| !(r.emoji == emoji && r.text == text));
    recent.insert(0, crate::status::StatusPreset { id: format!("recent-{}", state.ui.next_ref), emoji, text, expiry, presence, custom: false });
    state.ui.next_ref = state.ui.next_ref.saturating_add(1);
    recent.truncate(crate::status::MAX_RECENT_STATUSES);
    state.ui.settings_dirty = true;
}

/// Combined list of presets shown in the Status modal: user custom presets, built-ins, then recents
/// not already listed.
pub(crate) fn status_preset_list(ui: &crate::ui::Ui) -> Vec<(crate::status::StatusPreset, &'static str)> {
    let mut out = Vec::new();
    for p in &ui.status_presets {
        out.push((p.clone(), "Saved"));
    }
    for p in crate::status::default_presets() {
        if !out.iter().any(|(x, _)| x.emoji == p.emoji && x.text == p.text) {
            out.push((p, "Suggested"));
        }
    }
    for p in &ui.recent_statuses {
        if !out.iter().any(|(x, _)| x.emoji == p.emoji && x.text == p.text) {
            out.push((p.clone(), "Recent"));
        }
    }
    out
}

fn run_status_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let tone = s.state().ui.skin_tone;
    let raw_emoji = opt_str(p, "emoji")?.map(|e| crate::emoji::shortcodes(e.trim(), tone));
    let raw_text = opt_str(p, "text")?.map(|t| crate::emoji::shortcodes(t.trim(), tone)).unwrap_or_default();
    let combined = crate::status::compose_message(raw_emoji.as_deref(), &raw_text);
    let Some(message) = combined else {
        return run_status_clear(s, p);
    };
    if message.chars().count() > crate::status::MAX_STATUS_CHARS {
        return Err(CommandError(format!("a status is at most {} characters", crate::status::MAX_STATUS_CHARS)));
    }
    let now = s.clock.now();
    let zone = crate::view::local(&s.state().ui).zone;
    let expiry_choice = match opt_str(p, "expiry")? {
        Some(id) => crate::status::StatusExpiry::from_id(id).ok_or_else(|| CommandError(format!("unknown expiry `{id}`")))?,
        None => crate::status::StatusExpiry::Never,
    };
    let until = if let Some(iso) = opt_str(p, "until")? {
        Some(chrono::DateTime::parse_from_rfc3339(iso).map_err(|_| CommandError(format!("invalid expiry time `{iso}`")))?.with_timezone(&chrono::Utc))
    } else if let Some(mins) = opt_i64(p, "minutes")? {
        Some(now + chrono::Duration::minutes(mins.clamp(1, 60 * 24 * 365)))
    } else {
        expiry_choice.resolve(now, zone)
    };
    let availability = match opt_str(p, "availability")? {
        Some(w) => crate::status::parse_availability(w).map_err(CommandError)?,
        None => None,
    };
    let (split_emoji, split_text) = crate::status::split(&message);
    remember_recent_status(s.state_mut(), split_emoji.as_deref(), &split_text, expiry_choice, availability);
    s.state_mut().queue.push_back(ProviderRequest::SetStatus { text: Some(message), until });
    if let Some(presence) = availability {
        let mins = until.and_then(|u| u32::try_from((u - now).num_minutes().clamp(1, 7 * 24 * 60)).ok());
        s.state_mut().queue.push_back(ProviderRequest::SetPresence { presence, minutes: mins });
    }
    Ok(Value::Null)
}

fn run_status_clear(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let reset_presence = opt_bool(p, "resetPresence")?.unwrap_or(true);
    let state = s.state_mut();
    state.queue.push_back(ProviderRequest::SetStatus { text: None, until: None });
    if reset_presence {
        state.queue.push_back(ProviderRequest::SetPresence { presence: Presence::Unknown, minutes: None });
    }
    if let Some(ed) = state.ui.status_editor.take() {
        state.ui.focus = ed.back;
    }
    Ok(Value::Null)
}

fn status_editor_open(s: &Session) -> Result<(), String> {
    if s.state().ui.status_editor.is_some() { Ok(()) } else { Err("the status editor is not open".into()) }
}

fn run_status_open(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let now = s.clock.now();
    let state = s.state_mut();
    let current = state
        .data
        .me
        .as_ref()
        .and_then(|me| state.data.people.get(me))
        .filter(|p| p.status_expires_at.is_none_or(|t| t > now))
        .and_then(|p| p.status_text.as_deref());
    let (emoji, text) = current.map(crate::status::split).unwrap_or((None, String::new()));
    let back = if matches!(state.ui.focus, Focus::Status | Focus::Picker) {
        state.ui.status_editor.as_ref().map_or(Focus::Composer, |e| e.back)
    } else {
        state.ui.focus
    };
    state.ui.picker = None;
    state.ui.status_editor =
        Some(crate::status::StatusEditor { emoji, text, expiry: crate::status::StatusExpiry::Never, presence: None, selected: 0, back });
    state.ui.focus = Focus::Status;
    Ok(Value::Null)
}

fn run_status_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let state = s.state_mut();
    if let Some(ed) = state.ui.status_editor.take() {
        state.ui.focus = ed.back;
    }
    Ok(Value::Null)
}

fn run_status_set_draft(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let raw = str_param(p, "text")?;
    let emoticons = !s.state().ui.emoticons_off;
    let tone = s.state().ui.skin_tone;
    let mut text = crate::emoji::typed(raw, emoticons, tone).unwrap_or_else(|| raw.to_string());
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
        // When no status emoji is set yet, lift a leading emoji typed (or expanded via `:name:`)
        // into the dedicated emoji slot so setting a status feels effortless.
        if ed.emoji.is_none()
            && let Some((e, rest)) = crate::emoji::leading_emoji(&text)
            && (rest.is_empty() && text != raw || text.trim_start().len() > e.len() && text.trim_start()[e.len()..].starts_with(char::is_whitespace))
        {
            ed.emoji = Some(e);
            text = rest.to_string();
        }
        ed.text = text;
    }
    Ok(Value::Null)
}

fn run_status_set_emoji(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let raw = opt_str(p, "emoji")?.unwrap_or_default().trim();
    let tone = s.state().ui.skin_tone;
    let emoji = if raw.is_empty() {
        None
    } else {
        let expanded = crate::emoji::shortcodes(raw, tone);
        let trimmed = expanded.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    if let Some(e) = &emoji {
        remember_emoji(s.state_mut(), e);
    }
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
        ed.emoji = emoji;
    }
    Ok(Value::Null)
}

fn run_status_pick_emoji(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.picker = Some(crate::ui::Picker { target: crate::ui::PickerTarget::Status, query: String::new(), selected: 0, back: Focus::Status });
    ui.focus = Focus::Picker;
    Ok(Value::Null)
}

fn run_status_set_expiry(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = str_param(p, "expiry")?;
    let expiry = crate::status::StatusExpiry::from_id(id)
        .ok_or_else(|| CommandError(format!("unknown expiry `{id}`: never, 30m, 1h, 2h, 4h, today or week")))?;
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
        ed.expiry = expiry;
    }
    Ok(Value::Null)
}

fn run_status_set_presence(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let word = str_param(p, "availability")?;
    let presence = crate::status::parse_availability(word).map_err(CommandError)?;
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
        ed.presence = presence;
    }
    Ok(Value::Null)
}

fn run_status_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let count = i64::try_from(status_preset_list(&s.state().ui).len()).unwrap_or(0);
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut()
        && count > 0
    {
        let at = i64::try_from(ed.selected).unwrap_or(0).saturating_add(delta).clamp(0, count - 1);
        ed.selected = usize::try_from(at).unwrap_or(0);
    }
    Ok(Value::Null)
}

fn run_status_use_preset(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let list = status_preset_list(&s.state().ui);
    let chosen = if let Some(id) = opt_str(p, "id")? {
        list.iter().position(|(x, _)| x.id == id).ok_or_else(|| CommandError(format!("no status preset `{id}`")))?
    } else if let Some(i) = opt_i64(p, "index")? {
        let idx = usize::try_from(i).unwrap_or(usize::MAX);
        if idx >= list.len() {
            return Err(CommandError("no status preset at that index".into()));
        }
        idx
    } else {
        s.state().ui.status_editor.as_ref().map_or(0, |e| e.selected).min(list.len().saturating_sub(1))
    };
    let Some((preset, _)) = list.get(chosen).cloned() else {
        return Err(CommandError("no status presets available".into()));
    };
    if let Some(ed) = s.state_mut().ui.status_editor.as_mut() {
        ed.emoji = (!preset.emoji.is_empty()).then_some(preset.emoji);
        ed.text = preset.text;
        ed.expiry = preset.expiry;
        ed.presence = preset.presence;
        ed.selected = chosen;
    }
    if opt_bool(p, "apply")?.unwrap_or(false) {
        return run_status_apply(s, &Value::Null);
    }
    Ok(Value::Null)
}

fn run_status_save_preset(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let Some(ed) = s.state().ui.status_editor.clone() else {
        return Err(CommandError("the status editor is not open".into()));
    };
    let tone = s.state().ui.skin_tone;
    let text = crate::emoji::shortcodes(ed.text.trim(), tone);
    let emoji = ed.emoji.unwrap_or_default().trim().to_string();
    if emoji.is_empty() && text.is_empty() {
        return Err(CommandError("add an emoji or status text before saving a preset".into()));
    }
    if crate::status::compose_message((!emoji.is_empty()).then_some(emoji.as_str()), &text)
        .is_some_and(|m| m.chars().count() > crate::status::MAX_STATUS_CHARS)
    {
        return Err(CommandError(format!("a status is at most {} characters", crate::status::MAX_STATUS_CHARS)));
    }
    let state = s.state_mut();
    let id = format!("custom-{}", state.ui.next_ref);
    state.ui.next_ref = state.ui.next_ref.saturating_add(1);
    state.ui.status_presets.retain(|x| !(x.emoji == emoji && x.text == text));
    state
        .ui
        .status_presets
        .insert(0, crate::status::StatusPreset { id: id.clone(), emoji, text, expiry: ed.expiry, presence: ed.presence, custom: true });
    state.ui.status_presets.truncate(crate::status::MAX_CUSTOM_PRESETS);
    state.ui.settings_dirty = true;
    state.ui.notice = Some("Saved status preset".into());
    Ok(json!({"id": id}))
}

fn run_status_delete_preset(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = str_param(p, "id")?;
    let state = s.state_mut();
    let before = state.ui.status_presets.len();
    state.ui.status_presets.retain(|x| x.id != id);
    if state.ui.status_presets.len() == before {
        return Err(CommandError(format!("no saved status preset `{id}`")));
    }
    state.ui.settings_dirty = true;
    Ok(Value::Null)
}

fn run_status_apply(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let Some(ed) = s.state().ui.status_editor.clone() else {
        return Err(CommandError("the status editor is not open".into()));
    };
    let tone = s.state().ui.skin_tone;
    let expanded_text = crate::emoji::shortcodes(ed.text.trim(), tone);
    let combined = crate::status::compose_message(ed.emoji.as_deref(), &expanded_text);
    if let Some(msg) = &combined
        && msg.chars().count() > crate::status::MAX_STATUS_CHARS
    {
        return Err(CommandError(format!("a status is at most {} characters", crate::status::MAX_STATUS_CHARS)));
    }
    let now = s.clock.now();
    let zone = crate::view::local(&s.state().ui).zone;
    let had_status = s
        .state()
        .data
        .me
        .as_ref()
        .and_then(|me| s.state().data.people.get(me))
        .filter(|p| p.status_expires_at.is_none_or(|t| t > now))
        .and_then(|p| p.status_text.as_deref())
        .is_some();
    if let Some(msg) = combined {
        let until = ed.expiry.resolve(now, zone);
        let (se, st) = crate::status::split(&msg);
        remember_recent_status(s.state_mut(), se.as_deref(), &st, ed.expiry, ed.presence);
        s.state_mut().queue.push_back(ProviderRequest::SetStatus { text: Some(msg), until });
    } else if had_status {
        s.state_mut().queue.push_back(ProviderRequest::SetStatus { text: None, until: None });
        if ed.presence.is_none() {
            s.state_mut().queue.push_back(ProviderRequest::SetPresence { presence: Presence::Unknown, minutes: None });
        }
    }
    if let Some(presence) = ed.presence {
        let minutes = ed.expiry.minutes(now, zone);
        s.state_mut().queue.push_back(ProviderRequest::SetPresence { presence, minutes });
    }
    let state = s.state_mut();
    if let Some(ed) = state.ui.status_editor.take() {
        state.ui.focus = ed.back;
    }
    Ok(Value::Null)
}

/// `appearance.set`: a theme id, or "auto".
fn run_appearance_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let id = str_param(p, "theme")?.trim();
    let theme = match id {
        "auto" | "" => None,
        id if crate::appearance::palette(id).is_some() => Some(id.to_string()),
        id => {
            let ids: Vec<&str> = crate::appearance::PALETTES.iter().map(|p| p.id).collect();
            return Err(CommandError(format!("no colour theme \"{id}\": use auto or one of {}", ids.join(", "))));
        }
    };
    s.state_mut().ui.appearance.theme = theme;
    Ok(Value::Null)
}

/// `time.set`: any of zone, hours, dates; "auto" for the system's.
fn run_time_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let mut choices = s.state().ui.time.clone();
    if let Some(z) = p.get("zone").and_then(Value::as_str) {
        choices.zone = match z.trim() {
            "auto" | "" => None,
            z if crate::time::Zone::parse(z).is_some() => Some(z.to_string()),
            z => return Err(CommandError(format!("\"{z}\" isn't a time zone: use a name like Europe/Berlin, an offset like +05:30, or auto"))),
        };
    }
    if let Some(h) = p.get("hours").and_then(Value::as_str) {
        choices.hours = match h {
            "auto" => None,
            "24h" => Some(crate::time::Hours::H24),
            "12h" => Some(crate::time::Hours::H12),
            _ => return Err(CommandError("hours: 24h, 12h or auto".into())),
        };
    }
    if let Some(d) = p.get("dates").and_then(Value::as_str) {
        choices.dates = match d {
            "auto" => None,
            "month-day" => Some(crate::time::Dates::MonthDay),
            "day-month" => Some(crate::time::Dates::DayMonth),
            _ => return Err(CommandError("dates: month-day, day-month or auto".into())),
        };
    }
    s.state_mut().ui.time = choices;
    let l = crate::view::local(&s.state().ui);
    Ok(json!({"zone": l.zone.name(), "hours": l.hours, "dates": l.dates}))
}

fn run_reminder(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let text = str_param(p, "text")?.trim().to_string();
    if text.is_empty() {
        return Err(CommandError("a reminder needs something to remind you of".into()));
    }
    let at = chrono::DateTime::parse_from_rfc3339(str_param(p, "at")?)
        .map_err(|_| CommandError("`at` must be a time like 2026-11-25T15:30:00Z".into()))?
        .with_timezone(&chrono::Utc);
    if at <= s.clock.now() {
        return Err(CommandError("that time has passed".into()));
    }
    s.state_mut().queue.push_back(ProviderRequest::CreateReminder { text, at });
    Ok(json!({"at": at.to_rfc3339()}))
}

/// Whether `url` is a documented Microsoft Teams meeting join URL on an official Teams host.
pub(crate) fn is_teams_meeting_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let Some((authority, path_and_query)) = rest.split_once('/') else { return false };
    if authority.contains(['@', ':', '\\']) {
        return false;
    }
    let path = path_and_query.split(['?', '#']).next().unwrap_or(path_and_query);
    if path.split('/').any(|seg| seg == "..") {
        return false;
    }
    match authority.to_ascii_lowercase().as_str() {
        "teams.microsoft.com" | "teams.microsoft.us" | "teams.cloud.microsoft" => {
            path.strip_prefix("l/meetup-join/").is_some_and(|tail| !tail.is_empty())
        }
        "teams.live.com" => {
            path.strip_prefix("l/meetup-join/").is_some_and(|tail| !tail.is_empty())
                || path.strip_prefix("meet/").is_some_and(|tail| !tail.is_empty())
        }
        _ => false,
    }
}

/// A link that joins a meeting (the official client takes it, or a browser does).
pub(crate) fn meeting_link(body: &str) -> Option<String> {
    body.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '|'))
        .map(|w| w.trim_end_matches(['.', ',', ';', ':', '!', '?']))
        .find(|w| is_teams_meeting_url(w))
        .map(str::to_string)
}

fn run_meeting_join(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let from_message = match opt_str(p, "message")?.map(str::to_string).or_else(|| s.state().ui.cursor.as_ref().map(ToString::to_string)) {
        Some(id) => s.state().data.messages(&conv).iter().find(|m| m.id.as_str() == id).and_then(|m| meeting_link(&m.body)),
        None => None,
    };
    let url = from_message
        .or_else(|| s.state().data.conversation(&conv).and_then(|c| c.meeting_url.clone()))
        .or_else(|| s.state().ui.calls.active.get(&conv).and_then(|a| a.join_url.clone()))
        .ok_or_else(|| CommandError("no meeting to join here".into()))?;
    let url = openable(&url)?;
    let launched = crate::calls::launch_url(&url, s.state().ui.calls.prefs.launcher, s.state().ui.calls.has_teams_app);
    s.state_mut().ui.opened.push(launched.clone());
    Ok(json!({"url": launched}))
}

fn run_meeting_create(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let conv = conversation_arg(s, p)?;
    let default_subject =
        s.state().data.conversation(&conv).map(|c| crate::calls::default_meeting_subject(s.state(), c)).unwrap_or_else(|| "Meeting".into());
    let subject = opt_str(p, "subject")?.map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).unwrap_or(default_subject);
    let subject: String = subject.chars().take(200).collect();
    let reply_to = match opt_str(p, "replyTo")? {
        Some(r) if !r.trim().is_empty() => Some(MessageId::new(r.trim())),
        Some(_) => None,
        None if s.state().ui.focus == Focus::Thread => s.state().ui.thread.clone(),
        None => None,
    };
    let auto_join = opt_bool(p, "autoJoin")?.unwrap_or(false);
    s.state_mut().queue.push_back(ProviderRequest::CreateMeeting { conversation: conv, subject, reply_to, auto_join });
    Ok(Value::Null)
}

fn run_call(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let video = opt_bool(p, "video")?.unwrap_or(s.state().ui.calls.prefs.video);
    // Explicit `people` list (Profile Card, Quick Switcher, `/call @name`) rings those people directly.
    if let Some(arr) = p.get("people").and_then(Value::as_array) {
        let me = s.state().data.me.clone();
        let mut targets: Vec<PersonId> = Vec::new();
        for item in arr {
            let Some(id) = item.as_str().map(str::trim).filter(|x| !x.is_empty()) else {
                return Err(CommandError("each person must be a non-empty id".into()));
            };
            let pid = PersonId::new(id);
            if me.as_ref() != Some(&pid) && !targets.contains(&pid) {
                targets.push(pid);
            }
        }
        if targets.is_empty() {
            return Err(CommandError("choose at least one other person to call".into()));
        }
        return start_ring_call(s, targets, video);
    }

    let conv = conversation_arg(s, p)?;
    let conv_data = s.state().data.conversation(&conv).cloned().ok_or_else(|| CommandError("conversation not found".into()))?;

    // Meeting chat: jump straight into its Teams meeting.
    if conv_data.meeting
        && let Some(url) = conv_data.meeting_url
    {
        let url = openable(&url)?;
        let launched = crate::calls::launch_url(&url, s.state().ui.calls.prefs.launcher, s.state().ui.calls.has_teams_app);
        s.state_mut().ui.opened.push(launched.clone());
        return Ok(json!({"mode": "meeting", "url": launched}));
    }

    // Channel: Microsoft Teams cannot ring an entire channel; create a Teams meeting, post the Join
    // card into the channel/thread, and launch Teams immediately for the initiator.
    if conv_data.is_channel() {
        let default_subject = crate::calls::default_meeting_subject(s.state(), &conv_data);
        let subject = opt_str(p, "subject")?.map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).unwrap_or(default_subject);
        let subject: String = subject.chars().take(200).collect();
        let reply_to = match opt_str(p, "replyTo")? {
            Some(r) if !r.trim().is_empty() => Some(MessageId::new(r.trim())),
            Some(_) => None,
            None if s.state().ui.focus == Focus::Thread => s.state().ui.thread.clone(),
            None => None,
        };
        s.state_mut().queue.push_back(ProviderRequest::CreateMeeting { conversation: conv, subject, reply_to, auto_join: true });
        return Ok(json!({"mode": "channelMeeting"}));
    }

    // 1:1 DM or Group chat: ring every other member natively in Teams via `/l/call/0/0?users=...`.
    let me = s.state().data.me.clone();
    let targets: Vec<PersonId> = conv_data.members.into_iter().filter(|m| me.as_ref() != Some(m)).collect();
    if targets.is_empty() {
        return Err(CommandError("no other participants in this chat to call".into()));
    }
    start_ring_call(s, targets, video)
}

fn start_ring_call(s: &mut Session, targets: Vec<PersonId>, video: bool) -> Result<Value, CommandError> {
    let mut missing = std::collections::HashSet::new();
    for id in &targets {
        let has_email = s
            .state()
            .data
            .people
            .get(id)
            .and_then(|p| p.email.as_deref())
            .or_else(|| s.state().data.profiles.get(id).and_then(|pr| pr.user_principal_name.as_deref().or(pr.mail.as_deref())))
            .and_then(crate::calls::valid_call_address)
            .is_some();
        if !has_email {
            missing.insert(id.clone());
        }
    }
    if missing.is_empty() {
        crate::calls::finish_direct_call(s.state_mut(), &targets, video);
        let url = s.state().ui.opened.last().cloned();
        return Ok(json!({"mode": "ring", "video": video, "url": url}));
    }
    let state = s.state_mut();
    for id in &missing {
        if state.data.loading_profile.insert(id.clone()) {
            state.queue.push_back(ProviderRequest::LoadProfile { person: id.clone() });
        }
    }
    state.ui.calls.pending = Some(crate::calls::PendingCall { targets: targets.clone(), waiting: missing, video });
    state.ui.notice = Some("Looking up contact details for call…".into());
    Ok(json!({"mode": "ring", "video": video, "resolving": true}))
}

fn run_call_join(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    if let Some(alert_id) = opt_str(p, "alert")? {
        let alert = s
            .state()
            .ui
            .calls
            .alerts
            .iter()
            .find(|a| a.id == alert_id)
            .cloned()
            .ok_or_else(|| CommandError("that call alert is no longer active".into()))?;
        return join_alert(s, alert);
    }
    if opt_bool(p, "fromAlert")?.unwrap_or(false) {
        let alert = s.state().ui.calls.alerts.first().cloned().ok_or_else(|| CommandError("no active call alert".into()))?;
        return join_alert(s, alert);
    }
    run_meeting_join(s, p)
}

fn join_alert(s: &mut Session, alert: crate::calls::CallAlert) -> Result<Value, CommandError> {
    let url = alert.join_url.as_deref().ok_or_else(|| CommandError("this call alert has no join link".into()))?;
    let url = openable(url)?;
    let launched = crate::calls::launch_url(&url, s.state().ui.calls.prefs.launcher, s.state().ui.calls.has_teams_app);
    let state = s.state_mut();
    state.ui.calls.dismissed.insert(alert.id.clone());
    state.ui.calls.alerts.retain(|a| a.id != alert.id);
    state.ui.opened.push(launched.clone());
    Ok(json!({"url": launched, "alert": alert.id}))
}

fn run_call_dismiss(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let target = match opt_str(p, "alert")? {
        Some(id) => Some(id.to_string()),
        None => s.state().ui.calls.alerts.first().map(|a| a.id.clone()),
    };
    let Some(id) = target else { return Ok(Value::Null) };
    let state = s.state_mut();
    state.ui.calls.dismissed.insert(id.clone());
    state.ui.calls.alerts.retain(|a| a.id != id);
    Ok(json!({"dismissed": id}))
}

fn run_call_answer(_: &mut Session, _: &Value) -> Result<Value, CommandError> {
    // Reached only when a provider offers native call signaling (provider contract v1, ROADMAP.md).
    Err(CommandError("answering native calls requires a call provider plug-in".into()))
}

fn run_calls_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let mut prefs = s.state().ui.calls.prefs.clone();
    if let Some(raw) = opt_str(p, "launcher")? {
        prefs.launcher = crate::calls::CallLauncher::parse(raw).ok_or_else(|| CommandError("launcher must be auto, app, or web".into()))?;
    }
    if let Some(v) = opt_bool(p, "video")? {
        prefs.video = v;
    }
    if let Some(v) = opt_bool(p, "callNotifications")? {
        prefs.call_notifications = v;
    }
    if let Some(v) = opt_bool(p, "meetingReminders")? {
        prefs.meeting_reminders = v;
    }
    s.state_mut().ui.calls.prefs = prefs.clone();
    crate::calls::refresh_calendar_alerts(s.state_mut());
    Ok(serde_json::to_value(prefs).unwrap_or(Value::Null))
}

// ---- settings, multi-account & authentication ----

fn settings_open_check(s: &Session) -> Result<(), String> {
    if s.state().ui.settings_modal.is_some() { Ok(()) } else { Err("settings is not open".into()) }
}

fn run_settings_open(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let add_account = opt_bool(p, "addAccount")?.unwrap_or(false);
    let tab = if add_account {
        crate::account::SettingsTab::Account
    } else {
        match opt_str(p, "tab")? {
            Some(id) => crate::account::SettingsTab::from_id(id)
                .ok_or_else(|| CommandError(format!("unknown settings tab `{id}` (account, appearance, notifications, time, privacy)")))?,
            None => s.state().ui.settings_modal.as_ref().map_or(crate::account::SettingsTab::Account, |m| m.tab),
        }
    };
    let show_guide = opt_bool(p, "guide")?.unwrap_or(false);
    let ui = &mut s.state_mut().ui;
    let return_focus = match &ui.settings_modal {
        Some(existing) => existing.return_focus,
        None if ui.account.shows_sign_in_screen() => Focus::SignIn,
        None if ui.focus == Focus::Settings => Focus::Composer,
        None => ui.focus,
    };
    let add_request = if add_account {
        ui.next_ref += 1;
        ui.next_ref
    } else {
        0
    };
    ui.settings_modal =
        Some(crate::account::SettingsModal { tab, return_focus, confirm_sign_out: None, confirm_remove: None, show_guide, add_request, cursor: 0 });
    ui.focus = Focus::Settings;
    Ok(json!({"tab": tab.id()}))
}

fn run_settings_close(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    if let Some(modal) = ui.settings_modal.take() {
        ui.focus = if ui.account.shows_sign_in_screen() { Focus::SignIn } else { modal.return_focus };
    }
    Ok(json!({}))
}

fn run_settings_set_tab(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let tab = if let Some(id) = opt_str(p, "tab")? {
        crate::account::SettingsTab::from_id(id).ok_or_else(|| CommandError(format!("unknown settings tab `{id}`")))?
    } else if let Some(delta) = opt_i64(p, "delta")? {
        let cur = s.state().ui.settings_modal.as_ref().map_or(crate::account::SettingsTab::Account, |m| m.tab);
        let all = crate::account::SettingsTab::ALL;
        let idx = all.iter().position(|t| *t == cur).unwrap_or(0);
        let len = i64::try_from(all.len()).unwrap_or(1);
        let next = usize::try_from((i64::try_from(idx).unwrap_or(0) + delta).rem_euclid(len)).unwrap_or(0);
        all[next]
    } else {
        return Err(CommandError("pass `tab` or `delta`".into()));
    };
    let modal = s.state_mut().ui.settings_modal.as_mut().ok_or_else(|| CommandError("settings is not open".into()))?;
    modal.tab = tab;
    modal.cursor = 0;
    modal.confirm_sign_out = None;
    modal.confirm_remove = None;
    Ok(json!({"tab": tab.id()}))
}

fn run_settings_toggle_guide(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let open = opt_bool(p, "open")?;
    let modal = s.state_mut().ui.settings_modal.as_mut().ok_or_else(|| CommandError("settings is not open".into()))?;
    modal.show_guide = open.unwrap_or(!modal.show_guide);
    Ok(json!({"open": modal.show_guide}))
}

fn run_settings_move(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let delta = opt_i64(p, "delta")?.unwrap_or(1);
    let modal = s.state_mut().ui.settings_modal.as_mut().ok_or_else(|| CommandError("settings is not open".into()))?;
    let next = (i64::try_from(modal.cursor).unwrap_or(0) + delta).max(0);
    modal.cursor = usize::try_from(next).unwrap_or(0);
    Ok(json!({"cursor": modal.cursor}))
}

fn run_account_sign_in(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let method = opt_str(p, "method")?.unwrap_or("browser");
    let profile_id = opt_str(p, "profile")?.map(str::to_string).unwrap_or_else(|| s.state().ui.account.active_profile.clone());
    let select_account = opt_bool(p, "selectAccount")?.unwrap_or(false);
    let channel_edits_override = opt_bool(p, "channelEdits")?;
    let ui = &mut s.state_mut().ui;
    let profile =
        ui.account.profiles.iter_mut().find(|pr| pr.id == profile_id).ok_or_else(|| CommandError(format!("no account profile `{profile_id}`")))?;
    if let Some(ce) = channel_edits_override {
        profile.channel_edits = ce;
    }
    let channel_edits = profile.channel_edits;
    ui.account.active_profile = profile_id.clone();
    ui.account.error = None;
    ui.account.needs_reauth = false;
    match method {
        "browser" => {
            ui.account.mode = crate::account::AccountMode::SigningInBrowser { profile_id: profile_id.clone(), url: None };
            ui.account.actions.push(crate::account::AccountAction::SignInBrowser { profile_id: profile_id.clone(), channel_edits, select_account });
        }
        "deviceCode" => {
            ui.account.mode = crate::account::AccountMode::SigningInDeviceCode {
                profile_id: profile_id.clone(),
                user_code: None,
                verification_uri: None,
                message: None,
            };
            ui.account.actions.push(crate::account::AccountAction::SignInDeviceCode { profile_id: profile_id.clone(), channel_edits });
        }
        other => return Err(CommandError(format!("unknown sign-in method `{other}` (browser or deviceCode)"))),
    }
    if ui.settings_modal.is_none() {
        ui.focus = Focus::SignIn;
    }
    Ok(json!({"profile": profile_id, "method": method}))
}

fn run_account_cancel_sign_in(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.account.actions.push(crate::account::AccountAction::CancelSignIn);
    if ui.account.is_signing_in() {
        ui.account.mode = crate::account::AccountMode::SignedOut;
        if ui.settings_modal.is_none() {
            ui.focus = Focus::SignIn;
        }
    }
    ui.account.error = None;
    Ok(json!({}))
}

fn run_account_sign_out(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let profile_id = opt_str(p, "profile")?.map(str::to_string).unwrap_or_else(|| s.state().ui.account.active_profile.clone());
    let confirm = opt_bool(p, "confirm")?.unwrap_or(false);
    let ui = &mut s.state_mut().ui;
    if !confirm {
        if let Some(modal) = &mut ui.settings_modal {
            modal.confirm_sign_out = Some(profile_id.clone());
        } else {
            ui.notice = Some("Sign out from Settings -> Account (or pass confirm: true).".into());
        }
        return Ok(json!({"confirmRequired": true, "profile": profile_id}));
    }
    if let Some(modal) = &mut ui.settings_modal {
        modal.confirm_sign_out = None;
    }
    ui.account.actions.push(crate::account::AccountAction::SignOut { profile_id: profile_id.clone() });
    Ok(json!({"profile": profile_id}))
}

fn has_multiple_accounts(s: &Session) -> Result<(), String> {
    if s.state().ui.account.profiles.len() > 1 { Ok(()) } else { Err("only one account is configured".into()) }
}

fn run_account_switch(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let profile_id = if let Some(id) = opt_str(p, "profile")? {
        if !s.state().ui.account.profiles.iter().any(|pr| pr.id == id) {
            return Err(CommandError(format!("no account profile `{id}`")));
        }
        id.to_string()
    } else if let Some(index) = opt_i64(p, "index")? {
        let idx = usize::try_from(index).map_err(|_| CommandError("invalid account index".into()))?;
        s.state().ui.account.profiles.get(idx).map(|pr| pr.id.clone()).ok_or_else(|| CommandError(format!("no account at position {}", idx + 1)))?
    } else {
        return Err(CommandError("pass `profile` or `index`".into()));
    };
    let ui = &mut s.state_mut().ui;
    if ui.account.active_profile == profile_id && !ui.account.shows_sign_in_screen() {
        return Ok(json!({"profile": profile_id}));
    }
    ui.account.active_profile = profile_id.clone();
    ui.account.error = None;
    ui.account.actions.push(crate::account::AccountAction::SwitchProfile { profile_id: profile_id.clone() });
    Ok(json!({"profile": profile_id}))
}

fn run_account_save_profile(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let profile_id = opt_str(p, "profile")?.map(str::to_string).unwrap_or_else(|| s.state().ui.account.active_profile.clone());
    let label = opt_str(p, "label")?.map(str::trim).unwrap_or("").to_string();
    let client_id = crate::account::validate_optional_client_id(opt_str(p, "clientId")?).map_err(CommandError)?;
    let tenant = opt_str(p, "tenant")?.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let channel_edits = opt_bool(p, "channelEdits")?.unwrap_or(false);
    let sign_in_after = opt_bool(p, "signIn")?.unwrap_or(false);
    let ui = &mut s.state_mut().ui;
    let profile =
        ui.account.profiles.iter_mut().find(|pr| pr.id == profile_id).ok_or_else(|| CommandError(format!("no account profile `{profile_id}`")))?;
    let final_label = if label.is_empty() { profile.label.clone() } else { label };
    profile.label = final_label.clone();
    profile.client_id = client_id.clone();
    profile.tenant = tenant.clone();
    profile.channel_edits = channel_edits;
    ui.account.error = None;
    ui.account.actions.push(crate::account::AccountAction::SaveProfile {
        profile_id: profile_id.clone(),
        label: final_label,
        client_id,
        tenant,
        channel_edits,
        sign_in_after,
    });
    ui.notice = Some("Account registration settings saved.".into());
    Ok(json!({"profile": profile_id}))
}

fn run_account_add(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let label = opt_str(p, "label")?.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Work account").to_string();
    let client_id = crate::account::validate_optional_client_id(opt_str(p, "clientId")?).map_err(CommandError)?;
    let tenant = opt_str(p, "tenant")?.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let channel_edits = opt_bool(p, "channelEdits")?.unwrap_or(false);
    let sign_in_after = opt_bool(p, "signIn")?.unwrap_or(false);
    let ui = &mut s.state_mut().ui;
    // Generate a preview id locally for headless/test sessions; the app shell persists canonically.
    let base: String =
        label.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().trim_matches('-').to_string();
    let base = if base.is_empty() || base == "default" { "account".to_string() } else { base };
    let mut id = base.clone();
    let mut n = 2usize;
    while ui.account.profiles.iter().any(|pr| pr.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    ui.account.profiles.push(crate::account::AccountProfileState {
        id: id.clone(),
        label: label.clone(),
        client_id: client_id.clone(),
        tenant: tenant.clone(),
        channel_edits,
        user_name: None,
        signed_in: false,
        token_status: None,
    });
    ui.account.active_profile = id.clone();
    ui.account.error = None;
    ui.account.actions.push(crate::account::AccountAction::AddProfile { label, client_id, tenant, channel_edits, sign_in_after });
    Ok(json!({"profile": id}))
}

fn run_account_remove(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let profile_id = str_param(p, "profile")?.to_string();
    let confirm = opt_bool(p, "confirm")?.unwrap_or(false);
    let ui = &mut s.state_mut().ui;
    if ui.account.profiles.len() <= 1 {
        return Err(CommandError("you need at least one account profile".into()));
    }
    if !ui.account.profiles.iter().any(|pr| pr.id == profile_id) {
        return Err(CommandError(format!("no account profile `{profile_id}`")));
    }
    if !confirm {
        if let Some(modal) = &mut ui.settings_modal {
            modal.confirm_remove = Some(profile_id.clone());
        }
        return Ok(json!({"confirmRequired": true, "profile": profile_id}));
    }
    if let Some(modal) = &mut ui.settings_modal {
        modal.confirm_remove = None;
    }
    ui.account.profiles.retain(|pr| pr.id != profile_id);
    if ui.account.active_profile == profile_id
        && let Some(first) = ui.account.profiles.first()
    {
        ui.account.active_profile = first.id.clone();
    }
    ui.account.actions.push(crate::account::AccountAction::RemoveProfile { profile_id: profile_id.clone() });
    Ok(json!({"removed": profile_id}))
}

fn run_account_try_demo(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.account.mode = crate::account::AccountMode::Demo;
    ui.account.error = None;
    ui.settings_modal = None;
    ui.focus = Focus::Composer;
    ui.account.actions.push(crate::account::AccountAction::TryDemo);
    Ok(json!({}))
}

fn run_account_leave_demo(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.account.mode = crate::account::AccountMode::SignedOut;
    ui.settings_modal = None;
    ui.focus = Focus::SignIn;
    ui.account.actions.push(crate::account::AccountAction::LeaveDemo);
    Ok(json!({}))
}

fn run_cache_set_keep(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let keep = opt_bool(p, "keep")?.ok_or_else(|| CommandError("pass `keep`: true or false".into()))?;
    let ui = &mut s.state_mut().ui;
    ui.account.keep_saved = keep;
    ui.account.actions.push(crate::account::AccountAction::SetKeepSaved(keep));
    Ok(json!({"keep": keep}))
}

fn run_cache_clear(s: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let ui = &mut s.state_mut().ui;
    ui.account.actions.push(crate::account::AccountAction::ClearCache);
    ui.notice = Some("Cleared local offline cache.".into());
    Ok(json!({}))
}

fn run_relay_set(s: &mut Session, p: &Value) -> Result<Value, CommandError> {
    let url = crate::account::validate_optional_relay_url(opt_str(p, "url")?).map_err(CommandError)?;
    let clear_token = opt_bool(p, "clearToken")?.unwrap_or(false);
    let raw_token = opt_str(p, "token")?.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let token_action = if clear_token { Some(None) } else { raw_token.map(Some) };

    let ui = &mut s.state_mut().ui;
    ui.account.relay_url = url.clone();
    if clear_token {
        ui.account.relay_has_token = false;
    } else if matches!(token_action, Some(Some(_))) {
        ui.account.relay_has_token = true;
    }
    ui.account.relay_status = Some(match &url {
        Some(u) => format!("Configured ({u})"),
        None => "Manual refresh (F5) and on-open (no relay configured)".into(),
    });
    let has_token = ui.account.relay_has_token;
    ui.account.actions.push(crate::account::AccountAction::SetRelay { url: url.clone(), token: token_action });
    ui.notice = Some(match &url {
        Some(u) => format!("Live updates relay set to {u}."),
        None => "Live updates relay disabled; press F5 or reopen a conversation to refresh.".into(),
    });
    Ok(json!({"url": url, "hasToken": has_token}))
}

macro_rules! cmd {
    ($id:literal, $label:literal, $desc:literal, $effect:ident, $needs:expr, $journal:literal, $params:expr, $run:expr, $enabled:expr) => {
        CommandSpec {
            id: $id,
            label: $label,
            description: $desc,
            effect: Effect::$effect,
            needs: $needs,
            journal: $journal,
            params: $params,
            run: $run,
            enabled: $enabled,
        }
    };
}

/// Every command, in the order `engine.commands` lists them.
pub static COMMANDS: &[CommandSpec] = &[
    cmd!("app.sync", "Refresh", "Ask the provider for everything again.", Edits, None, true, none, run_sync, always),
    cmd!(
        "app.window",
        "Window state",
        "Front-ends report whether the window has focus and shows. Messages arriving in the open conversation are read only while it does, and a provider without live updates checks less often while it doesn't.",
        Edits,
        None,
        false,
        || props(json!({"focused": {"type": "boolean"}, "visible": {"type": "boolean"}}), &[]),
        run_window,
        always
    ),
    cmd!(
        "notifications.set",
        "Notification settings",
        "What notifies: enabled (all of it), direct (every message in a one-to-one chat), mentions (messages that mention you in group chats and channels), preview (show the words), sound. The apps keep it in their settings file.",
        Edits,
        None,
        true,
        || props(
            json!({
                "enabled": {"type": "boolean"},
                "direct": {"type": "boolean"},
                "mentions": {"type": "boolean"},
                "preview": {"type": "boolean"},
                "sound": {"type": "boolean"}
            }),
            &[]
        ),
        run_notifications_set,
        always
    ),
    cmd!(
        "chat.edit",
        "Edit message",
        "Edit a message you sent: the one named, the selected one, or your newest here. Its words go into the message box; Enter (composer.send) saves, Esc (composer.cancelEdit) keeps it as it was.",
        Edits,
        Some(Capability::Edit),
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_edit,
        has_conversation
    ),
    cmd!(
        "composer.cancelEdit",
        "Stop editing",
        "Leave the message as it was and give the box back its draft.",
        Edits,
        None,
        true,
        none,
        run_cancel_edit,
        editing
    ),
    cmd!(
        "chat.delete",
        "Delete message",
        "Delete a message you sent (the one named, or the selected one). Without confirm it asks first; confirm: true deletes.",
        Edits,
        Some(Capability::Delete),
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}, "confirm": {"type": "boolean"}}), &[]),
        run_delete,
        has_conversation
    ),
    cmd!("chat.cancelDelete", "Keep message", "Don't delete the message being asked about.", Edits, None, true, none, run_cancel_delete, confirming),
    cmd!(
        "chat.copyLink",
        "Copy link",
        "Copy a link to a message (the one named, or the selected one) to the clipboard.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_copy_link,
        has_conversation
    ),
    cmd!(
        "chat.remind",
        "Remind me",
        "Create a To Do reminder for a message (defaults to 1 hour from now; `when` accepts \"in 30m\", \"tomorrow\", \"at 16:00\", or ISO time).",
        Edits,
        Some(Capability::Reminders),
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}, "when": {"type": "string"}}), &[]),
        run_chat_remind,
        has_conversation
    ),
    cmd!(
        "chat.hide",
        "Hide chat",
        "Hide a chat in Microsoft Teams (`hideForUser`) and take it out of the sidebar.",
        Edits,
        Some(Capability::Conversations),
        true,
        optional_conversation,
        run_chat_hide,
        has_conversation
    ),
    cmd!("nav.select", "Open conversation", "Open a conversation and mark it read.", Edits, None, true, conversation_param, run_select, always),
    cmd!("nav.next", "Next conversation", "Open the next conversation in the sidebar.", Edits, None, true, none, run_next, always),
    cmd!("nav.prev", "Previous conversation", "Open the previous conversation in the sidebar.", Edits, None, true, none, run_prev, always),
    cmd!(
        "nav.nextUnread",
        "Next unread conversation",
        "Open the next conversation with unread messages.",
        Edits,
        None,
        true,
        none,
        run_next_unread,
        always
    ),
    cmd!(
        "nav.prevUnread",
        "Previous unread conversation",
        "Open the previous conversation with unread messages.",
        Edits,
        None,
        true,
        none,
        run_prev_unread,
        always
    ),
    cmd!(
        "nav.quickSwitch",
        "Jump to…",
        "Open the quick switcher, optionally with a query.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &[]),
        run_quick_switch,
        always
    ),
    cmd!(
        "quickSwitch.setQuery",
        "Search conversations",
        "Replace the quick switcher's query.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &["query"]),
        run_switch_query,
        switcher_open
    ),
    cmd!(
        "quickSwitch.move",
        "Move in results",
        "Move the quick switcher's selection.",
        Edits,
        None,
        true,
        delta_param,
        run_switch_move,
        switcher_open
    ),
    cmd!(
        "quickSwitch.accept",
        "Open result",
        "Open the selected (or given) result.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_switch_accept,
        switcher_open
    ),
    cmd!(
        "quickSwitch.pick",
        "Add person to new chat",
        "Add the selected (or given) person to the new group chat list in the quick switcher.",
        Edits,
        Some(Capability::StartChats),
        true,
        || props(json!({"index": {"type": "integer"}, "person": {"type": "string"}}), &[]),
        run_switch_pick,
        switcher_open
    ),
    cmd!(
        "quickSwitch.unpick",
        "Remove person from new chat",
        "Remove a picked person (or the last one) from the new group chat list in the quick switcher.",
        Edits,
        None,
        true,
        || props(json!({"person": {"type": "string"}}), &[]),
        run_switch_unpick,
        switcher_open
    ),
    cmd!(
        "quickSwitch.startChat",
        "Start chat with picked people",
        "Start a one-to-one or group chat with the people picked in the quick switcher.",
        Edits,
        Some(Capability::StartChats),
        true,
        none,
        run_switch_start_chat,
        switcher_open
    ),
    cmd!(
        "presence.set",
        "Set availability",
        "Show as available, busy, doNotDisturb, beRightBack, away or offline (for minutes, or until changed); automatic goes back to what the service decides.",
        Edits,
        Some(Capability::SetStatus),
        true,
        || props(
            json!({"availability": {"type": "string", "enum": ["available", "busy", "doNotDisturb", "beRightBack", "away", "offline", "automatic"]}, "minutes": {"type": "integer"}}),
            &["availability"]
        ),
        run_presence_set,
        always
    ),
    cmd!(
        "status.set",
        "Set status",
        "Set your status message (with optional emoji, expiry/minutes/until, and paired availability), expanding :shortcodes:.",
        Edits,
        Some(Capability::SetStatus),
        true,
        || props(
            json!({
                "emoji": {"type": "string"},
                "text": {"type": "string"},
                "minutes": {"type": "integer"},
                "until": {"type": "string"},
                "expiry": {"type": "string", "enum": ["never", "30m", "1h", "2h", "4h", "today", "week"]},
                "availability": {"type": "string", "enum": ["keep", "available", "busy", "doNotDisturb", "beRightBack", "away", "offline", "automatic"]}
            }),
            &[]
        ),
        run_status_set,
        always
    ),
    cmd!(
        "status.open",
        "Open status editor",
        "Open the status editor to pick an emoji, message, expiry, availability, or preset.",
        Edits,
        Some(Capability::SetStatus),
        true,
        none,
        run_status_open,
        always
    ),
    cmd!(
        "status.close",
        "Close status editor",
        "Close the status editor without saving.",
        Edits,
        None,
        true,
        none,
        run_status_close,
        status_editor_open
    ),
    cmd!(
        "status.setDraft",
        "Edit status text",
        "Set the text in the open status editor (expands :shortcodes: and lifts a leading emoji into the emoji slot).",
        Edits,
        None,
        true,
        || props(json!({"text": {"type": "string"}}), &["text"]),
        run_status_set_draft,
        status_editor_open
    ),
    cmd!(
        "status.setEmoji",
        "Set status emoji",
        "Set or clear the emoji in the open status editor.",
        Edits,
        None,
        true,
        || props(json!({"emoji": {"type": "string"}}), &[]),
        run_status_set_emoji,
        status_editor_open
    ),
    cmd!(
        "status.pickEmoji",
        "Choose status emoji",
        "Open the searchable emoji picker for the status editor.",
        Edits,
        None,
        true,
        none,
        run_status_pick_emoji,
        status_editor_open
    ),
    cmd!(
        "status.setExpiry",
        "Set status expiry",
        "Choose when the status clears automatically.",
        Edits,
        None,
        true,
        || props(json!({"expiry": {"type": "string", "enum": ["never", "30m", "1h", "2h", "4h", "today", "week"]}}), &["expiry"]),
        run_status_set_expiry,
        status_editor_open
    ),
    cmd!(
        "status.setPresence",
        "Set paired availability",
        "Choose the Teams availability to pair with the status (or keep current).",
        Edits,
        None,
        true,
        || props(
            json!({"availability": {"type": "string", "enum": ["keep", "available", "busy", "doNotDisturb", "beRightBack", "away", "offline", "automatic"]}}),
            &["availability"]
        ),
        run_status_set_presence,
        status_editor_open
    ),
    cmd!(
        "status.move",
        "Move in status presets",
        "Move the selection cursor over status presets and recent statuses.",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}}), &[]),
        run_status_move,
        status_editor_open
    ),
    cmd!(
        "status.usePreset",
        "Load a status preset",
        "Load a suggested, saved or recent status preset into the editor (or apply it immediately with `apply: true`).",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}, "id": {"type": "string"}, "apply": {"type": "boolean"}}), &[]),
        run_status_use_preset,
        status_editor_open
    ),
    cmd!(
        "status.savePreset",
        "Save status as preset",
        "Save the current emoji, text, expiry and availability as a personal preset roamed with your account.",
        Edits,
        None,
        true,
        none,
        run_status_save_preset,
        status_editor_open
    ),
    cmd!(
        "status.deletePreset",
        "Delete saved status preset",
        "Remove a personal saved status preset by id.",
        Edits,
        None,
        true,
        || props(json!({"id": {"type": "string"}}), &["id"]),
        run_status_delete_preset,
        status_editor_open
    ),
    cmd!(
        "status.apply",
        "Save status",
        "Apply the status message, expiry and availability from the open status editor.",
        Edits,
        Some(Capability::SetStatus),
        true,
        none,
        run_status_apply,
        status_editor_open
    ),
    cmd!(
        "meeting.join",
        "Join meeting",
        "Join the meeting a message links to (the one named or under the cursor), or this meeting chat's: in the official client or a browser.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_meeting_join,
        always
    ),
    cmd!(
        "meeting.create",
        "New meeting",
        "Create a Teams meeting and post a Join card in this conversation (or open thread) without auto-joining.",
        Edits,
        Some(Capability::Meetings),
        true,
        || props(
            json!({
                "conversation": {"type": "string"},
                "subject": {"type": "string"},
                "replyTo": {"type": "string"},
                "autoJoin": {"type": "boolean"}
            }),
            &[]
        ),
        run_meeting_create,
        always
    ),
    cmd!(
        "reminder.create",
        "Remind me",
        "A reminder of text at a time (RFC 3339), kept with your tasks.",
        Edits,
        Some(Capability::Reminders),
        true,
        || props(json!({"text": {"type": "string"}, "at": {"type": "string", "description": "When, as 2026-11-25T15:30:00Z"}}), &["text", "at"]),
        run_reminder,
        always
    ),
    cmd!(
        "status.clear",
        "Clear status",
        "Clear your status message and reset availability to automatic (pass `resetPresence: false` to keep current availability).",
        Edits,
        Some(Capability::SetStatus),
        true,
        || props(json!({"resetPresence": {"type": "boolean"}}), &[]),
        run_status_clear,
        always
    ),
    cmd!(
        "appearance.set",
        "Colour theme",
        "Choose the colour theme: auto (light or dark, as the system is) or a theme id (View.appearance.themes lists them). The apps keep it in their settings file.",
        Edits,
        None,
        true,
        || {
            let mut ids: Vec<&str> = vec!["auto"];
            ids.extend(crate::appearance::PALETTES.iter().map(|p| p.id));
            props(json!({"theme": {"type": "string", "enum": ids}}), &["theme"])
        },
        run_appearance_set,
        always
    ),
    cmd!(
        "time.set",
        "Time settings",
        "How times read: the time zone (an IANA name like Europe/Berlin, an offset like +05:30), a 24h or 12h clock, month-day or day-month dates; auto follows the system. The apps keep it in their settings file.",
        Edits,
        None,
        true,
        || props(
            json!({
                "zone": {"type": "string"},
                "hours": {"type": "string", "enum": ["auto", "24h", "12h"]},
                "dates": {"type": "string", "enum": ["auto", "month-day", "day-month"]}
            }),
            &[]
        ),
        run_time_set,
        always
    ),
    cmd!(
        "search.open",
        "Search",
        "Open search, optionally with a query to run: words, \"phrases\", from:@name, in:#channel, before:/after:/on:YYYY-MM-DD, has:file|link|image|reaction.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &[]),
        run_search_open,
        always
    ),
    cmd!(
        "search.setQuery",
        "Search: type",
        "Replace what is typed in search; loaded messages that match show at once.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &["query"]),
        run_search_query,
        search_open
    ),
    cmd!(
        "search.run",
        "Search: run",
        "Search everything the provider holds for what is typed (or for query).",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &[]),
        run_search_run,
        search_open
    ),
    cmd!(
        "search.move",
        "Search: move",
        "Move the search cursor.",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}}), &[]),
        run_search_move,
        search_open
    ),
    cmd!(
        "search.accept",
        "Search: go to result",
        "Open the conversation at the result under the cursor (or index).",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_search_accept,
        search_open
    ),
    cmd!("search.close", "Close search", "Close search.", Edits, None, true, none, run_search_close, search_open),
    cmd!("quickSwitch.close", "Close quick switcher", "Close the quick switcher.", Edits, None, true, none, run_switch_close, switcher_open),
    cmd!(
        "focus.set",
        "Focus pane",
        "Move keyboard focus to a pane: sidebar, timeline, composer or thread.",
        Edits,
        None,
        true,
        || props(json!({"pane": {"type": "string", "enum": ["sidebar", "timeline", "composer", "thread"]}}), &["pane"]),
        run_focus_set,
        always
    ),
    cmd!("focus.next", "Next pane", "Move keyboard focus to the next pane.", Edits, None, true, none, run_focus_next, always),
    cmd!("focus.prev", "Previous pane", "Move keyboard focus to the previous pane.", Edits, None, true, none, run_focus_prev, always),
    cmd!(
        "timeline.loadOlder",
        "Load earlier messages",
        "Load the page of messages before the earliest shown (scrolling to the top does this).",
        Edits,
        Some(Capability::Messages),
        true,
        optional_conversation,
        run_load_older,
        has_conversation
    ),
    cmd!(
        "timeline.move",
        "Move between messages",
        "Move the message cursor; negative moves to older messages.",
        Edits,
        None,
        true,
        delta_param,
        run_timeline_move,
        has_conversation
    ),
    cmd!(
        "timeline.select",
        "Select message",
        "Put the message cursor on a message.",
        Edits,
        None,
        true,
        || props(json!({"message": {"type": "string"}}), &["message"]),
        run_timeline_select,
        has_conversation
    ),
    cmd!("composer.setText", "Set draft", "Replace the focused composer's draft.", Edits, None, true, text_param, run_set_text, has_conversation),
    cmd!(
        "composer.insert",
        "Type",
        "Add text to the focused composer's draft. One character typed may turn what comes before it into an emoji: the closing colon of a :name: (:thumbsup:), and the space or line after an emoticon such as :) or <3 (unless turned off with composer.emoticons); never inside code or a link.",
        Edits,
        None,
        true,
        text_param,
        run_insert,
        has_conversation
    ),
    cmd!(
        "composer.complete",
        "Choose suggestion",
        "While a :name (emoji) or @name (mention) is typed, put the suggested item in its place: the one at index, or the one under the cursor.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer", "minimum": 0}}), &[]),
        run_complete,
        has_suggestions
    ),
    cmd!(
        "composer.moveSuggestion",
        "Next suggestion",
        "Move the cursor among the emoji or people suggested in the composer; negative moves back.",
        Edits,
        None,
        true,
        delta_param,
        run_suggestion_move,
        has_suggestions
    ),
    cmd!(
        "composer.dismissSuggestions",
        "Hide suggestions",
        "Hide the emoji or mention suggestions for what is being typed, until the draft changes.",
        Edits,
        None,
        true,
        none,
        run_dismiss_suggestions,
        has_suggestions
    ),
    cmd!(
        "emoji.skinTone",
        "Skin tone",
        "The skin tone for emoji that come in tones (hands, people), in the picker, suggestions and :names: typed: 0 the default yellow, 1 lightest to 5 darkest. Kept with the account.",
        Edits,
        None,
        true,
        || props(json!({"tone": {"type": "integer", "minimum": 0, "maximum": 5}}), &["tone"]),
        run_skin_tone,
        always
    ),
    cmd!(
        "composer.emoticons",
        "Emoticons to emoji",
        "Whether emoticons typed in a message box, such as :) and <3, turn into emoji (kept with the account). :names: always do.",
        Edits,
        None,
        true,
        || props(json!({"on": {"type": "boolean"}}), &["on"]),
        run_emoticons,
        always
    ),
    cmd!(
        "previews.external",
        "External link previews",
        "Whether non-Microsoft https:// links fetch OpenGraph previews and thumbnails directly from those sites (kept in config.toml; on by default on desktop and terminal).",
        Edits,
        None,
        true,
        || props(json!({"on": {"type": "boolean"}}), &["on"]),
        run_external_previews,
        always
    ),
    cmd!(
        "channels.slugNames",
        "Normalize channel names",
        "Whether channel names collapse to lowercase #channel-name-convention slugs (kept in config.toml under [channels] slug_names; on by default).",
        Edits,
        None,
        true,
        || props(json!({"on": {"type": "boolean"}}), &["on"]),
        run_channel_slugs,
        always
    ),
    cmd!(
        "channel.rename",
        "Rename channel locally",
        "Set or clear a local display name for a channel (empty name restores the Teams name; kept with your account settings, never changes Teams).",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "name": {"type": "string"}}), &[]),
        run_channel_rename,
        always
    ),
    cmd!(
        "channel.renameOpen",
        "Open channel rename dialog",
        "Open the modal to set or reset a local display name for a channel.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}}), &[]),
        run_channel_rename_open,
        always
    ),
    cmd!(
        "channel.renameSetText",
        "Set channel rename draft",
        "Replace the typed name in the open channel rename dialog.",
        Edits,
        None,
        true,
        || props(json!({"text": {"type": "string"}}), &["text"]),
        run_channel_rename_set_text,
        channel_rename_open
    ),
    cmd!(
        "channel.renameSave",
        "Save channel rename",
        "Apply the typed local name in the channel rename dialog and close it.",
        Edits,
        None,
        true,
        none,
        run_channel_rename_save,
        channel_rename_open
    ),
    cmd!(
        "channel.renameReset",
        "Reset channel rename",
        "Remove the local name override in the channel rename dialog and restore the Teams name.",
        Edits,
        None,
        true,
        none,
        run_channel_rename_reset,
        channel_rename_open
    ),
    cmd!(
        "channel.renameClose",
        "Close channel rename dialog",
        "Dismiss the channel rename dialog without saving.",
        Edits,
        None,
        true,
        none,
        run_channel_rename_close,
        channel_rename_open
    ),
    cmd!(
        "composer.backspace",
        "Delete character",
        "Remove the character before the cursor (or the current selection); right after typing turned text into an emoji or live Markdown, put back what was typed.",
        Edits,
        None,
        true,
        none,
        run_backspace,
        has_conversation
    ),
    cmd!(
        "composer.delete",
        "Delete text",
        "Delete the selection, or delete backward/forward by character, word, or line.",
        Edits,
        None,
        true,
        || props(
            json!({
                "direction": {"type": "string", "enum": ["backward", "forward"]},
                "unit": {"type": "string", "enum": ["char", "word", "line"]}
            }),
            &[]
        ),
        run_composer_delete,
        has_conversation
    ),
    cmd!(
        "composer.moveCursor",
        "Move cursor",
        "Move the composer cursor by delta/unit or to a byte offset, optionally extending the selection.",
        Edits,
        None,
        true,
        || props(
            json!({
                "delta": {"type": "integer"},
                "unit": {"type": "string", "enum": ["char", "word", "line", "lineVert", "all"]},
                "offset": {"type": "integer", "minimum": 0},
                "extend": {"type": "boolean"}
            }),
            &[]
        ),
        run_move_cursor,
        has_conversation
    ),
    cmd!(
        "composer.selectAll",
        "Select all",
        "Select the entire draft in the focused composer.",
        Edits,
        None,
        true,
        none,
        run_select_all,
        has_conversation
    ),
    cmd!(
        "composer.selectWord",
        "Select word",
        "Select the word around a byte offset in the focused composer.",
        Edits,
        None,
        true,
        || props(json!({"offset": {"type": "integer", "minimum": 0}}), &[]),
        run_select_word,
        has_conversation
    ),
    cmd!(
        "composer.copy",
        "Copy selection",
        "Copy the selected draft text to the clipboard.",
        ReadOnly,
        None,
        false,
        none,
        run_copy,
        has_conversation
    ),
    cmd!(
        "composer.cut",
        "Cut selection",
        "Copy the selected draft text to the clipboard and remove it from the draft.",
        Edits,
        None,
        true,
        none,
        run_cut,
        has_conversation
    ),
    cmd!(
        "composer.paste",
        "Paste text",
        "Paste text at the cursor; pasting an http(s) URL while text is selected turns the selection into a link.",
        Edits,
        None,
        true,
        text_param,
        run_paste,
        has_conversation
    ),
    cmd!("composer.undo", "Undo draft edit", "Undo the last edit in the focused composer.", Edits, None, true, none, run_undo, has_conversation),
    cmd!("composer.redo", "Redo draft edit", "Redo an undone edit in the focused composer.", Edits, None, true, none, run_redo, has_conversation),
    cmd!(
        "composer.newline",
        "Insert newline",
        "Insert a newline in the composer, continuing bullet lists, numbered lists, and quotes (or exiting on an empty item).",
        Edits,
        None,
        true,
        none,
        run_newline,
        has_conversation
    ),
    cmd!(
        "composer.format",
        "Format draft",
        "Toggle bold, italic, strike, code, codeBlock, quote, bulletList, orderedList, or link formatting at the cursor or selection.",
        Edits,
        None,
        true,
        || props(
            json!({
                "kind": {"type": "string", "enum": ["bold", "italic", "strike", "code", "codeBlock", "quote", "bulletList", "orderedList", "link"]},
                "url": {"type": "string"}
            }),
            &["kind"]
        ),
        run_format,
        has_conversation
    ),
    cmd!(
        "composer.toggleToolbar",
        "Toggle formatting bar",
        "Show or hide the composer's formatting toolbar.",
        Edits,
        None,
        true,
        || props(json!({"open": {"type": "boolean"}}), &[]),
        run_toggle_toolbar,
        has_conversation
    ),
    cmd!(
        "composer.openEmoji",
        "Insert emoji",
        "Open the emoji picker to insert an emoji into the focused composer.",
        Edits,
        None,
        true,
        none,
        run_open_emoji,
        has_conversation
    ),
    cmd!(
        "composer.attach",
        "Stage attachment",
        "Attach a file or image (base64) to the focused composer's draft, sent together with the message.",
        Edits,
        None,
        true,
        || props(json!({"name": {"type": "string"}, "data": {"type": "string"}}), &["name", "data"]),
        run_attach,
        has_conversation
    ),
    cmd!(
        "composer.removeAttachment",
        "Remove staged attachment",
        "Remove a staged file or image from the focused composer by id.",
        Edits,
        None,
        true,
        || props(json!({"id": {"type": "string"}}), &["id"]),
        run_remove_attachment,
        has_conversation
    ),
    cmd!(
        "composer.clearAttachments",
        "Clear staged attachments",
        "Remove all staged files and images from the focused composer.",
        Edits,
        None,
        true,
        none,
        run_clear_attachments,
        has_conversation
    ),
    cmd!(
        "composer.send",
        "Send",
        "Send the focused composer's draft.",
        Edits,
        Some(Capability::Send),
        true,
        none,
        run_composer_send,
        has_conversation
    ),
    cmd!(
        "composer.cancelQuote",
        "Cancel reply",
        "Stop quoting a message in the next chat message.",
        Edits,
        None,
        true,
        none,
        run_cancel_quote,
        has_conversation
    ),
    cmd!(
        "chat.send",
        "Post message",
        "Post a message, or a thread reply with replyTo, to a conversation.",
        Edits,
        Some(Capability::Send),
        true,
        || props(
            json!({"conversation": {"type": "string"}, "text": {"type": "string"}, "replyTo": {"type": "string", "description": "Root message of the thread (channels)"}}),
            &["text"]
        ),
        run_chat_send,
        always
    ),
    cmd!(
        "chat.react",
        "React",
        "Add or remove (on: false) a reaction; toggles when on is left out.",
        Edits,
        Some(Capability::React),
        true,
        || props(
            json!({"conversation": {"type": "string"}, "message": {"type": "string"}, "emoji": {"type": "string"}, "on": {"type": "boolean"}, "useTone": {"type": "boolean"}}),
            &["emoji"]
        ),
        run_react,
        always
    ),
    cmd!(
        "react.pick",
        "Add a reaction",
        "Choose an emoji to react to a message with (the one named, or the one under the cursor): recent ones first, then the rest; typing finds one by name.",
        Edits,
        Some(Capability::React),
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_react_pick,
        always
    ),
    cmd!(
        "picker.setQuery",
        "Find an emoji",
        "Find emoji by name in the open emoji picker.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &["query"]),
        run_picker_query,
        picker_open
    ),
    cmd!(
        "picker.move",
        "Move in the emoji picker",
        "Move the emoji picker's cursor by `delta` (a row is `columns` in the view).",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}}), &[]),
        run_picker_move,
        picker_open
    ),
    cmd!(
        "picker.accept",
        "Choose this emoji",
        "Use the emoji under the cursor (or `index`, or `emoji` itself), and close the picker.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}, "emoji": {"type": "string"}}), &[]),
        run_picker_accept,
        picker_open
    ),
    cmd!(
        "picker.close",
        "Close the emoji picker",
        "Close the emoji picker without reacting.",
        Edits,
        None,
        true,
        none,
        run_picker_close,
        picker_open
    ),
    cmd!(
        "chat.markUnread",
        "Mark unread",
        "Mark the conversation unread from a message on (the one named, or the one under the cursor); it stays unread until opened again or marked read. Chats are marked for your other clients too; a channel's read state stays on this computer.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_mark_unread,
        always
    ),
    cmd!(
        "chat.retry",
        "Send again",
        "Send a message that failed again: the one named, the one under the cursor, or the newest here.",
        Edits,
        Some(Capability::Send),
        true,
        || props(json!({"message": {"type": "string", "description": "The failed message's id in the view (pending:…)"}}), &[]),
        run_retry,
        always
    ),
    cmd!(
        "chat.sendFile",
        "Share a file",
        "Share a file (its bytes in base64) in a conversation, with optional text; agents and the CLI pass a path through the automation interface instead.",
        Edits,
        Some(Capability::Files),
        true,
        || props(
            json!({"conversation": {"type": "string"}, "name": {"type": "string"}, "data": {"type": "string", "description": "The file's bytes, base64"}, "text": {"type": "string"}, "replyTo": {"type": "string"}}),
            &["name", "data"]
        ),
        run_send_file,
        always
    ),
    cmd!(
        "chat.discard",
        "Discard unsent message",
        "Drop a message that failed to send; its text goes back into an empty draft.",
        Edits,
        None,
        true,
        || props(json!({"message": {"type": "string", "description": "The failed message's id in the view (pending:…)"}}), &[]),
        run_discard,
        always
    ),
    cmd!(
        "link.open",
        "Open link",
        "Open an https link in the browser (or the app that owns it).",
        Edits,
        None,
        true,
        || props(json!({"url": {"type": "string"}}), &["url"]),
        run_link_open,
        always
    ),
    cmd!(
        "chat.open",
        "Open picture, file or link",
        "Open a message's picture big (image.open), or with browser:true or an index its file, card link or link in the browser (the first by default).",
        Edits,
        None,
        true,
        || props(
            json!({"conversation": {"type": "string"}, "message": {"type": "string"}, "index": {"type": "integer"}, "browser": {"type": "boolean"}}),
            &[]
        ),
        run_chat_open,
        always
    ),
    cmd!(
        "reader.open",
        "Open a reader",
        "Read in the main pane: unread messages by conversation (kind unreads, the default) or the threads you're in (threads), without opening each.",
        Edits,
        None,
        true,
        || props(json!({"kind": {"type": "string", "enum": ["unreads", "threads"]}}), &[]),
        run_reader_open,
        always
    ),
    cmd!("reader.close", "Close the reader", "Back to the open conversation.", Edits, None, true, none, run_reader_close, reader_open),
    cmd!(
        "reader.move",
        "Move in the reader",
        "Move to the next (delta 1) or previous (delta -1) conversation or thread.",
        Edits,
        None,
        true,
        delta_param,
        run_reader_move,
        reader_open
    ),
    cmd!(
        "reader.markRead",
        "Mark read",
        "Mark the reader's current conversation (or the one at index) read, here and for the official clients, or its thread seen.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_reader_mark_read,
        reader_open
    ),
    cmd!("reader.markAllRead", "Mark all read", "Mark everything in the reader read.", Edits, None, true, none, run_reader_mark_all, reader_open),
    cmd!(
        "reader.go",
        "Go to it",
        "Open the reader's current conversation (or the one at index), or its thread.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_reader_go,
        reader_open
    ),
    cmd!(
        "chat.start",
        "Start a chat",
        "Open the chat with these people (ids, as search and the view give them): the one-to-one chat with one person, made if there is none yet; a group chat with more.",
        Edits,
        None,
        true,
        || props(json!({"people": {"type": "array", "items": {"type": "string"}}}), &["people"]),
        run_chat_start,
        always
    ),
    cmd!(
        "image.open",
        "Show picture",
        "Show a picture big, over everything: `image` names it, else the message's (`message`, default the selected one) first. Esc closes it.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "message": {"type": "string"}, "image": {"type": "string"}}), &[]),
        run_image_open,
        has_conversation
    ),
    cmd!("image.close", "Close picture", "Close the picture shown big.", Edits, None, true, none, run_image_close, viewer_open),
    cmd!(
        "chat.markRead",
        "Mark as read",
        "Mark a conversation (the open one by default) read.",
        Edits,
        None,
        true,
        optional_conversation,
        run_mark_read,
        always
    ),
    cmd!("chat.markAllRead", "Mark all as read", "Mark every conversation read.", Edits, None, true, none, run_mark_all_read, always),
    cmd!(
        "thread.open",
        "Reply in thread",
        "Open the thread of a message (channels), or quote it in the next message (chats).",
        Edits,
        None,
        true,
        || props(json!({"message": {"type": "string"}}), &[]),
        run_thread_open,
        has_conversation
    ),
    cmd!("thread.close", "Close thread", "Close the open thread.", Edits, None, true, none, run_thread_close, thread_open),
    cmd!(
        "sidebar.toggleSection",
        "Collapse or expand section",
        "Collapse or expand a sidebar section.",
        Edits,
        None,
        true,
        || props(json!({"section": {"type": "string"}}), &["section"]),
        run_toggle_section,
        always
    ),
    cmd!(
        "sidebar.star",
        "Star",
        "Star or unstar a conversation (toggles when on is left out).",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "on": {"type": "boolean"}}), &[]),
        run_star,
        always
    ),
    cmd!(
        "sidebar.createSection",
        "New section",
        "Add a sidebar section of your own.",
        Edits,
        None,
        true,
        || props(json!({"name": {"type": "string"}}), &["name"]),
        run_create_section,
        always
    ),
    cmd!(
        "sidebar.moveTo",
        "Move to section",
        "Move a conversation to a section of your own, or back with section \"default\".",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "section": {"type": "string"}}), &["section"]),
        run_move_to,
        always
    ),
    cmd!(
        "sidebar.removeSection",
        "Remove section",
        "Remove a section of your own; its conversations go back.",
        Edits,
        None,
        true,
        || props(json!({"section": {"type": "string"}}), &["section"]),
        run_remove_section,
        always
    ),
    cmd!(
        "sidebar.add",
        "Add to sidebar",
        "Keep a conversation in the sidebar (opening one adds it too).",
        Edits,
        None,
        true,
        optional_conversation,
        run_sidebar_add,
        always
    ),
    cmd!(
        "sidebar.remove",
        "Remove from sidebar",
        "Take a conversation out of the sidebar (and out of Starred and sections). A chat comes back when a new message arrives; anything comes back when opened.",
        Edits,
        None,
        true,
        optional_conversation,
        run_sidebar_remove,
        always
    ),
    cmd!(
        "sidebar.mute",
        "Mute conversation",
        "Mute or unmute a conversation (toggles when `muted` is omitted): muted conversations don't notify and aren't shown bold.",
        Edits,
        None,
        true,
        || props(json!({"conversation": {"type": "string"}, "muted": {"type": "boolean"}}), &[]),
        run_sidebar_mute,
        always
    ),
    cmd!(
        "profile.open",
        "Show profile",
        "Open a person's profile card (by person id, by a message's author, or the other person in a direct chat).",
        Edits,
        None,
        true,
        || props(json!({"person": {"type": "string"}, "conversation": {"type": "string"}, "message": {"type": "string"}}), &[]),
        run_profile_open,
        always
    ),
    cmd!("profile.close", "Close profile", "Close the profile card.", Edits, None, true, none, run_profile_close, profile_open),
    cmd!(
        "pinned.open",
        "Pinned messages",
        "Open the pinned messages of a chat.",
        Edits,
        Some(Capability::Messages),
        true,
        optional_conversation,
        run_pinned_open,
        has_conversation
    ),
    cmd!("pinned.close", "Close pinned messages", "Close the pinned messages panel.", Edits, None, true, none, run_pinned_close, pinned_open),
    cmd!(
        "pinned.move",
        "Move in pinned messages",
        "Move the cursor through the pinned messages list.",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}}), &[]),
        run_pinned_move,
        pinned_open
    ),
    cmd!(
        "pinned.go",
        "Open pinned message",
        "Jump to the selected pinned message in the timeline.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_pinned_go,
        pinned_open
    ),
    cmd!(
        "browse.open",
        "Browse",
        "Open the list of every channel (kind \"channels\", the default), every chat or every meeting's chat, newest first with its last message (kind \"chats\" or \"meetings\"), or the threads you're in (\"threads\"), to find one, open it, or add it to the sidebar.",
        Edits,
        Some(Capability::Conversations),
        true,
        || props(json!({"query": {"type": "string"}, "kind": {"type": "string", "enum": ["channels", "chats", "meetings", "threads"]}}), &[]),
        run_browse_open,
        always
    ),
    cmd!(
        "browse.setQuery",
        "Filter channels",
        "Show only channels whose name or team matches.",
        Edits,
        None,
        true,
        || props(json!({"query": {"type": "string"}}), &["query"]),
        run_browse_query,
        browser_open
    ),
    cmd!("browse.move", "Move in channels", "Move the cursor in the channel list.", Edits, None, true, delta_param, run_browse_move, browser_open),
    cmd!(
        "browse.accept",
        "Open",
        "Open the row under the cursor (or at index) and add it to the sidebar.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_browse_accept,
        browser_open
    ),
    cmd!(
        "browse.toggle",
        "Add to or remove from sidebar",
        "Add the row under the cursor (or at index) to the sidebar, or take it out, without opening it.",
        Edits,
        None,
        true,
        || props(json!({"index": {"type": "integer"}}), &[]),
        run_browse_toggle,
        browser_open
    ),
    cmd!("browse.close", "Close channel browser", "Close the channel browser.", Edits, None, true, none, run_browse_close, browser_open),
    cmd!(
        "browse.older",
        "Look further back",
        "Chat history: list the next page of older chats (at the start only recent ones are listed).",
        Edits,
        None,
        true,
        none,
        run_browse_older,
        browser_open
    ),
    cmd!(
        "browse.group",
        "Jump to group",
        "Searching the chat history: move to the next group of results (delta 1, the default), the previous (delta -1), or the one at index (people, group chats, meetings).",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}, "index": {"type": "integer"}}), &[]),
        run_browse_group,
        browser_open
    ),
    cmd!(
        "quickSwitch.group",
        "Jump to group",
        "Move to the next group of results (delta 1, the default), the previous (delta -1), or the one at index (people, channels, group chats, meetings).",
        Edits,
        None,
        true,
        || props(json!({"delta": {"type": "integer"}, "index": {"type": "integer"}}), &[]),
        run_switch_group,
        switcher_open
    ),
    cmd!("notice.dismiss", "Dismiss", "Hide the notice line.", Edits, None, true, none, run_dismiss, always),
    cmd!(
        "notice.show",
        "Show notice",
        "Show a line to the person (a front-end reports a refused key this way).",
        Edits,
        None,
        true,
        text_param,
        run_notice,
        always
    ),
    cmd!(
        "channel.details",
        "Channel details",
        "Show a channel's description, members and files.",
        Edits,
        None,
        true,
        optional_conversation,
        run_channel_details_open,
        has_conversation
    ),
    cmd!(
        "channel.detailsClose",
        "Close channel details",
        "Close the channel details modal.",
        Edits,
        None,
        true,
        none,
        run_channel_details_close,
        channel_details_open
    ),
    cmd!(
        "document.open",
        "Preview document",
        "Open a formatted Markdown file preview in the viewer.",
        Edits,
        None,
        true,
        document_params,
        run_document_open,
        always
    ),
    cmd!(
        "document.close",
        "Close document",
        "Close the formatted Markdown document viewer.",
        Edits,
        None,
        true,
        none,
        run_document_close,
        document_open_check
    ),
    cmd!(
        "call.start",
        "Start a call",
        "Ring people directly in Microsoft Teams (1:1/group chats or named people), or start and join a meeting in a channel.",
        Edits,
        Some(Capability::Meetings),
        true,
        || props(
            json!({
                "conversation": {"type": "string"},
                "people": {"type": "array", "items": {"type": "string"}},
                "video": {"type": "boolean"},
                "subject": {"type": "string"},
                "replyTo": {"type": "string"}
            }),
            &[]
        ),
        run_call,
        always
    ),
    cmd!(
        "call.join",
        "Join call or meeting",
        "Join an active call alert, an ongoing call, or a meeting link in the configured Teams client or browser.",
        Edits,
        None,
        true,
        || props(
            json!({
                "alert": {"type": "string"},
                "fromAlert": {"type": "boolean"},
                "conversation": {"type": "string"},
                "message": {"type": "string"}
            }),
            &[]
        ),
        run_call_join,
        always
    ),
    cmd!(
        "call.dismiss",
        "Dismiss call alert",
        "Dismiss an active floating call or meeting alert (by `alert` id, or the top alert).",
        Edits,
        None,
        true,
        || props(json!({"alert": {"type": "string"}}), &[]),
        run_call_dismiss,
        always
    ),
    cmd!(
        "call.answer",
        "Answer incoming call",
        "Answer a native incoming call inside Hallway (requires a call provider plug-in).",
        Edits,
        Some(Capability::Calls),
        true,
        optional_conversation,
        run_call_answer,
        has_conversation
    ),
    cmd!(
        "calls.set",
        "Call settings",
        "Configure how Hallway launches Teams calls and meetings (`launcher`: auto|app|web, `video`, `callNotifications`, `meetingReminders`).",
        Edits,
        None,
        true,
        || props(
            json!({
                "launcher": {"type": "string", "enum": ["auto", "app", "web"]},
                "video": {"type": "boolean"},
                "callNotifications": {"type": "boolean"},
                "meetingReminders": {"type": "boolean"}
            }),
            &[]
        ),
        run_calls_set,
        always
    ),
    cmd!(
        "settings.open",
        "Settings",
        "Open the Settings screen (tabs: account, appearance, notifications, time, privacy).",
        Edits,
        None,
        true,
        || props(
            json!({
                "tab": {"type": "string", "enum": ["account", "appearance", "notifications", "time", "privacy"]},
                "guide": {"type": "boolean"},
                "addAccount": {"type": "boolean"}
            }),
            &[]
        ),
        run_settings_open,
        always
    ),
    cmd!("settings.close", "Close settings", "Close the Settings screen.", Edits, None, true, none, run_settings_close, settings_open_check),
    cmd!(
        "settings.setTab",
        "Switch settings tab",
        "Switch the active tab in Settings by name (`tab`) or relative offset (`delta`).",
        Edits,
        None,
        true,
        || props(
            json!({
                "tab": {"type": "string", "enum": ["account", "appearance", "notifications", "time", "privacy"]},
                "delta": {"type": "integer"}
            }),
            &[]
        ),
        run_settings_set_tab,
        settings_open_check
    ),
    cmd!(
        "settings.toggleGuide",
        "Toggle custom app registration guide",
        "Expand or collapse the Entra app registration instructions in Settings -> Account.",
        Edits,
        None,
        true,
        || props(json!({"open": {"type": "boolean"}}), &[]),
        run_settings_toggle_guide,
        settings_open_check
    ),
    cmd!(
        "settings.move",
        "Move in settings",
        "Move the selection cursor in the Settings overlay.",
        Edits,
        None,
        true,
        delta_param,
        run_settings_move,
        settings_open_check
    ),
    cmd!(
        "account.signIn",
        "Sign in",
        "Start Microsoft sign-in for an account profile (`method`: browser or deviceCode).",
        Edits,
        None,
        false,
        || props(
            json!({
                "method": {"type": "string", "enum": ["browser", "deviceCode"]},
                "profile": {"type": "string"},
                "channelEdits": {"type": "boolean"},
                "selectAccount": {"type": "boolean"}
            }),
            &[]
        ),
        run_account_sign_in,
        always
    ),
    cmd!("account.cancelSignIn", "Cancel sign-in", "Cancel an in-progress sign-in.", Edits, None, false, none, run_account_cancel_sign_in, always),
    cmd!(
        "account.signOut",
        "Sign out",
        "Sign out of an account profile, removing its keychain token and local offline copy.",
        Edits,
        None,
        false,
        || props(json!({"profile": {"type": "string"}, "confirm": {"type": "boolean"}}), &[]),
        run_account_sign_out,
        always
    ),
    cmd!(
        "account.switch",
        "Switch account",
        "Switch to another configured account profile by `profile` id or 0-based `index`.",
        Edits,
        None,
        false,
        || props(json!({"profile": {"type": "string"}, "index": {"type": "integer", "minimum": 0}}), &[]),
        run_account_switch,
        has_multiple_accounts
    ),
    cmd!(
        "account.saveProfile",
        "Save account registration",
        "Save an account profile's label, custom client id, tenant, and channel-edit scope preference.",
        Edits,
        None,
        false,
        || props(
            json!({
                "profile": {"type": "string"},
                "label": {"type": "string"},
                "clientId": {"type": "string"},
                "tenant": {"type": "string"},
                "channelEdits": {"type": "boolean"},
                "signIn": {"type": "boolean"}
            }),
            &[]
        ),
        run_account_save_profile,
        always
    ),
    cmd!(
        "account.add",
        "Add account",
        "Add another Microsoft account profile (built-in or custom app registration).",
        Edits,
        None,
        false,
        || props(
            json!({
                "label": {"type": "string"},
                "clientId": {"type": "string"},
                "tenant": {"type": "string"},
                "channelEdits": {"type": "boolean"},
                "signIn": {"type": "boolean"}
            }),
            &[]
        ),
        run_account_add,
        always
    ),
    cmd!(
        "account.remove",
        "Remove account",
        "Remove an account profile and forget its keychain token.",
        Edits,
        None,
        false,
        || props(json!({"profile": {"type": "string"}, "confirm": {"type": "boolean"}}), &["profile"]),
        run_account_remove,
        always
    ),
    cmd!(
        "account.tryDemo",
        "Try demo workspace",
        "Open the built-in synthetic busy-org workspace without signing in.",
        Edits,
        None,
        false,
        none,
        run_account_try_demo,
        always
    ),
    cmd!(
        "account.leaveDemo",
        "Return to sign-in",
        "Leave the demo workspace and return to the Sign-In screen.",
        Edits,
        None,
        false,
        none,
        run_account_leave_demo,
        always
    ),
    cmd!(
        "cache.setKeep",
        "Keep local offline cache",
        "Toggle whether Hallway keeps an encrypted-permission local copy of your account for instant startup.",
        Edits,
        None,
        false,
        || props(json!({"keep": {"type": "boolean"}}), &["keep"]),
        run_cache_set_keep,
        always
    ),
    cmd!("cache.clear", "Clear local cache", "Delete locally cached account copies and pictures.", Edits, None, false, none, run_cache_clear, always),
    cmd!(
        "relay.set",
        "Configure live updates relay",
        "Set or clear the self-hosted Microsoft Graph webhook relay URL and optional bearer token (stored in the OS keychain, never journaled).",
        Edits,
        None,
        false,
        || props(
            json!({
                "url": {"type": "string", "description": "Relay base URL (https://..., or empty to disable)"},
                "token": {"type": "string", "description": "Optional relay bearer token to save in the OS keychain"},
                "clearToken": {"type": "boolean", "description": "Remove any saved relay bearer token"}
            }),
            &[]
        ),
        run_relay_set,
        always
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::COMMANDS;

    #[test]
    fn ids_are_unique_and_schemas_are_objects() {
        let mut seen = HashSet::new();
        for c in COMMANDS {
            assert!(seen.insert(c.id), "duplicate {}", c.id);
            assert_eq!(c.params_schema()["type"], "object", "{}", c.id);
        }
    }
}
