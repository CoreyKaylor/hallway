//! Changing what was said and what was read: editing and deleting the person's own messages,
//! and telling Microsoft what was read here, so the official clients' unread counts agree.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use hallway_http::Request;
use hallway_model::{ConversationId, MessageId, OutgoingChannelMention, OutgoingMention};
use hallway_provider::ProviderEvent;
use serde_json::json;

use super::{GraphProvider, Job, Target, seg};
use crate::body;

/// At most one "read" per chat this often: a lively chat read as it arrives would otherwise
/// send one per message.
const READ_EVERY_SECONDS: i64 = 10;

/// Reads to report, batched and causally serialized with unread requests per chat.
#[derive(Default)]
pub(super) struct Reads {
    /// The newest message read in each chat and not reported yet.
    waiting: HashMap<ConversationId, MessageId>,
    /// A `markUnread` deferred until an in-flight `markRead` for the same chat completes.
    pending_unread: HashMap<ConversationId, DateTime<Utc>>,
    /// Per-chat sequence number bumped on every `read` or `unread`, so stale `MarkRead`
    /// responses never clobber a newer `MarkUnread` state.
    seq: HashMap<ConversationId, u64>,
    /// When each chat's read was last reported.
    sent: HashMap<ConversationId, DateTime<Utc>>,
    /// Reporting failed and hasn't worked since (said once).
    pub(super) failing: bool,
}

impl Reads {
    fn next_seq(&mut self, conversation: &ConversationId) -> u64 {
        let entry = self.seq.entry(conversation.clone()).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }
}

impl GraphProvider {
    /// The JSON Graph takes for a message's words: the shared markup as HTML, its mentions, and
    /// any inline `hostedContents` images (`<img src="../hostedContents/{id}/$value">`).
    pub(super) fn message_body(
        &self,
        text: &str,
        explicit: &[OutgoingMention],
        channel_mentions: &[OutgoingChannelMention],
        images: &[hallway_model::OutgoingImage],
    ) -> serde_json::Value {
        use base64::Engine as _;
        let (mut out, mut html, _) = self.build_message_body(text, explicit, channel_mentions);
        if !images.is_empty() {
            let mut hosted = Vec::with_capacity(images.len());
            for (idx, img) in images.iter().enumerate() {
                let id = (idx + 1).to_string();
                let alt = craft_html::escape(&img.name);
                if !html.is_empty() {
                    html.push_str("<br>");
                }
                html.push_str(&format!("<img src=\"../hostedContents/{id}/$value\" alt=\"{alt}\">"));
                hosted.push(json!({
                    "@microsoft.graph.temporaryId": id,
                    "contentBytes": base64::engine::general_purpose::STANDARD.encode(&img.bytes),
                    "contentType": img.content_type,
                }));
            }
            out["body"]["content"] = json!(html);
            out["hostedContents"] = json!(hosted);
        }
        out
    }

    pub(super) fn build_message_body(
        &self,
        text: &str,
        explicit: &[OutgoingMention],
        channel_mentions: &[OutgoingChannelMention],
    ) -> (serde_json::Value, String, Vec<body::Mention>) {
        let people: Vec<(String, String)> = self.people.values().map(|p| (p.id.to_string(), p.display_name.clone())).collect();
        let explicit: Vec<(String, String, String)> = explicit
            .iter()
            .map(|m| {
                let display = self.people.get(&m.person).map_or_else(|| m.text.clone(), |p| p.display_name.clone());
                (m.person.to_string(), m.text.clone(), display)
            })
            .collect();
        let channels: Vec<body::HtmlChannel> = channel_mentions
            .iter()
            .filter_map(|cm| {
                let (team, channel) = match self.targets.get(&cm.conversation) {
                    Some(Target::Channel { team, channel }) => (team.as_str(), channel.as_str()),
                    _ => cm.conversation.as_str().split_once('/')?,
                };
                let meta = self.channel_meta.get(&cm.conversation);
                let display_name = meta.and_then(|m| m.display_name.clone()).or_else(|| cm.display_name.clone()).unwrap_or_else(|| cm.text.clone());
                if cm.notify {
                    Some(body::HtmlChannel::Notify {
                        draft_text: cm.text.clone(),
                        id: channel.to_string(),
                        display_name,
                        identity_type: "channel".into(),
                    })
                } else {
                    let is_primary = self.primary.get(team).is_some_and(|p| p == channel) || display_name.eq_ignore_ascii_case("general");
                    let team_name = self.teams.iter().find(|t| t.id.as_str() == team).map(|t| t.name.as_str()).filter(|n| !n.is_empty());
                    let label = match (is_primary, team_name) {
                        (true, Some(t)) if !t.eq_ignore_ascii_case(&display_name) => format!("{t} - {display_name}"),
                        _ => display_name.clone(),
                    };
                    let url = meta.and_then(|m| m.web_url.clone()).unwrap_or_else(|| {
                        format!("https://teams.microsoft.com/l/channel/{}/{}?groupId={}", seg(channel), seg(&display_name), seg(team))
                    });
                    Some(body::HtmlChannel::Link { draft_text: cm.text.clone(), label, url })
                }
            })
            .collect();
        let (html, mentions) = body::to_html_with_mentions(text, &explicit, &channels, &people);
        let mut out = json!({ "body": { "contentType": "html", "content": html } });
        if !mentions.is_empty() {
            out["mentions"] = mentions
                .iter()
                .enumerate()
                .map(|(i, m)| match m {
                    body::Mention::User { user, text, display_name } => json!({
                        "id": i,
                        "mentionText": text,
                        "mentioned": {"user": {"id": user, "displayName": display_name, "userIdentityType": "aadUser"}}
                    }),
                    body::Mention::Channel { id, display_name, identity_type } => json!({
                        "id": i,
                        "mentionText": display_name,
                        "mentioned": {
                            "conversation": {
                                "@odata.type": "microsoft.graph.teamworkConversationIdentity",
                                "id": id,
                                "displayName": display_name,
                                "conversationIdentityType": identity_type,
                            }
                        }
                    }),
                })
                .collect();
        }
        (out, html, mentions)
    }

    /// Where a message lives: `…/messages/{id}`, or `…/messages/{root}/replies/{id}` for a
    /// channel reply. Chats are addressed under `base` (the chat paths differ by request).
    fn message_path(&self, conversation: &ConversationId, message: &MessageId, root: Option<&MessageId>, chat_base: &str) -> Option<String> {
        let target = self.targets.get(conversation).cloned().or_else(|| match conversation.as_str().split_once('/') {
            Some((team, channel)) => Some(Target::Channel { team: team.into(), channel: channel.into() }),
            None if !conversation.as_str().is_empty() => Some(Target::Chat(conversation.to_string())),
            None => None,
        })?;
        let root = root.cloned().or_else(|| self.cache.get(&(conversation.clone(), message.clone())).and_then(|m| m.reply_to.clone()));
        Some(match (target, root) {
            (Target::Chat(id), _) => format!("{chat_base}/chats/{}/messages/{}", seg(&id), seg(message.as_str())),
            (Target::Channel { team, channel }, Some(root)) => {
                format!("/teams/{}/channels/{}/messages/{}/replies/{}", seg(&team), seg(&channel), seg(root.as_str()), seg(message.as_str()))
            }
            (Target::Channel { team, channel }, None) => {
                format!("/teams/{}/channels/{}/messages/{}", seg(&team), seg(&channel), seg(message.as_str()))
            }
        })
    }

    fn change_failed(&mut self, request: &str, message: &MessageId, error: String) {
        self.out.push(ProviderEvent::Failed { request: request.into(), client_ref: Some(message.to_string()), error });
    }

    /// `editMessage`: `PATCH` the message with its new words, preserving existing hosted images
    /// and Graph attachments so editing a caption never wipes attached media or files.
    pub(super) fn edit(
        &mut self,
        conversation: &ConversationId,
        message: &MessageId,
        root: Option<&MessageId>,
        text: &str,
        mentions: &[OutgoingMention],
        channel_mentions: &[OutgoingChannelMention],
    ) {
        let Some(path) = self.message_path(conversation, message, root, "") else {
            return self.change_failed("editMessage", message, format!("no conversation {conversation}; refresh the list"));
        };
        let (mut payload, html, sent_mentions) = self.build_message_body(text, mentions, channel_mentions);
        let mut channel_ids = Vec::new();
        let mut edited_channels = Vec::new();
        for (i, m) in sent_mentions.iter().enumerate() {
            if let body::Mention::Channel { id, display_name, identity_type } = m {
                if let Ok(idx) = u32::try_from(i) {
                    channel_ids.push(idx);
                }
                edited_channels.push(hallway_model::ChannelMention {
                    id: Some(id.clone()),
                    text: display_name.clone(),
                    kind: Some(identity_type.clone()),
                });
            }
        }
        let stored = body::read_with_mentions(&html, true, &channel_ids).0;
        let key = (conversation.clone(), message.clone());
        let mut patch_html = html;
        if let Some(cached) = self.cache.get(&key) {
            for img in &cached.images {
                if img.preview || !body::graph_picture(&img.id) {
                    continue;
                }
                if !patch_html.is_empty() {
                    patch_html.push_str("<br>");
                }
                patch_html.push_str(&format!("<img src=\"{}/{}\"", self.base, craft_html::escape(img.id.as_str())));
                if let Some(alt) = &img.alt {
                    patch_html.push_str(&format!(" alt=\"{}\"", craft_html::escape(alt)));
                }
                if let Some(w) = img.width {
                    patch_html.push_str(&format!(" width=\"{w}\""));
                }
                if let Some(h) = img.height {
                    patch_html.push_str(&format!(" height=\"{h}\""));
                }
                patch_html.push('>');
            }
        }
        if let Some(raw_atts) = self.raw_attachments.get(&key) {
            let mut preserved = Vec::with_capacity(raw_atts.len());
            for att in raw_atts {
                let mut obj = serde_json::Map::new();
                if let Some(id) = &att.id {
                    obj.insert("id".into(), json!(id));
                    patch_html.push_str(&format!("<attachment id=\"{}\"></attachment>", craft_html::escape(id)));
                }
                if let Some(ct) = &att.content_type {
                    obj.insert("contentType".into(), json!(ct));
                }
                if let Some(url) = &att.content_url {
                    obj.insert("contentUrl".into(), json!(url));
                }
                if let Some(content) = &att.content {
                    obj.insert("content".into(), json!(content));
                }
                if let Some(name) = &att.name {
                    obj.insert("name".into(), json!(name));
                }
                if let Some(thumb) = &att.thumbnail_url {
                    obj.insert("thumbnailUrl".into(), json!(thumb));
                }
                if !obj.is_empty() {
                    preserved.push(serde_json::Value::Object(obj));
                }
            }
            if !preserved.is_empty() {
                payload["attachments"] = serde_json::Value::Array(preserved);
            }
        }
        payload["body"]["content"] = json!(patch_html);
        let request = Request::patch_json(self.url(&path), &payload);
        self.start(
            Job::Edit {
                conversation: conversation.clone(),
                message: message.clone(),
                root: root.cloned(),
                text: stored,
                channel_mentions: edited_channels,
            },
            request,
        );
    }

    /// `hideChat`: hide a chat in Teams for the signed-in user (`hideForUser`).
    pub(super) fn hide_chat(&mut self, conversation: &ConversationId) {
        let Some(target) = self.target(conversation, "hideChat", None) else { return };
        let Target::Chat(id) = target else {
            self.out.push(ProviderEvent::Failed {
                request: "hideChat".into(),
                client_ref: None,
                error: "only chats can be hidden in Teams; use sidebar.remove for channels".into(),
            });
            return;
        };
        let (Some(me), Some(tenant)) = (self.me.clone(), self.tenant.clone()) else {
            self.out.push(ProviderEvent::Failed {
                request: "hideChat".into(),
                client_ref: None,
                error: "Microsoft Graph did not say which organisation you are in, so the chat is hidden on this device only".into(),
            });
            return;
        };
        let body = json!({ "user": { "id": me.as_str(), "tenantId": tenant } });
        let request = Request::post_json(self.url(&format!("/chats/{}/hideForUser", seg(&id))), &body);
        self.start(Job::HideChat { chat_id: id }, request);
    }

    /// `deleteMessage`: `softDelete` (a chat's under the signed-in user).
    pub(super) fn delete(&mut self, conversation: &ConversationId, message: &MessageId, root: Option<&MessageId>) {
        let Some(me) = self.me.clone() else {
            return self.change_failed("deleteMessage", message, "not signed in yet".into());
        };
        let Some(path) = self.message_path(conversation, message, root, &format!("/users/{}", seg(me.as_str()))) else {
            return self.change_failed("deleteMessage", message, format!("no conversation {conversation}; refresh the list"));
        };
        let request = Request::post_empty(self.url(&format!("{path}/softDelete")));
        self.start(Job::Delete { conversation: conversation.clone(), message: message.clone(), root: root.cloned() }, request);
    }

    /// Graph took the change (204): report the message as it now is. One this provider never
    /// loaded (shown from the saved copy) is read back from Graph.
    pub(super) fn changed(
        &mut self,
        conversation: &ConversationId,
        message: &MessageId,
        root: Option<&MessageId>,
        edit: Option<(&str, &[hallway_model::ChannelMention])>,
    ) {
        let Some(m) = self.cache.get_mut(&(conversation.clone(), message.clone())) else {
            let request = if edit.is_some() { "editMessage" } else { "deleteMessage" };
            match self.message_path(conversation, message, root, "") {
                Some(path) => {
                    let url = self.url(&path);
                    let job = Job::Reread { conversation: conversation.clone(), root: root.cloned(), request };
                    self.start(job, Request::get(url));
                }
                None => self.reread_failed(request),
            }
            return;
        };
        match edit {
            Some((t, channel_mentions)) => {
                t.clone_into(&mut m.body);
                m.channel_mentions = channel_mentions.to_vec();
                m.edited = true;
            }
            None => {
                m.body.clear();
                m.deleted = true;
                m.channel_mentions.clear();
                m.images.clear();
                m.attachments.clear();
            }
        }
        let message = m.clone();
        self.out.push(ProviderEvent::MessageChanged { message });
    }

    /// A message read back after a change: report it as it now is.
    pub(super) fn on_reread(&mut self, conversation: &ConversationId, root: Option<&MessageId>, m: &crate::wire::ChatMessage) {
        self.remember_attachments(conversation, m);
        if let Some((message, people, mention_people)) = crate::map::message_with_hints(conversation, m, root.map(MessageId::as_str)) {
            self.learn(people);
            self.learn_fallback(mention_people);
            self.cache.insert((conversation.clone(), message.id.clone()), message.clone());
            self.out.push(ProviderEvent::MessageChanged { message });
        }
    }

    /// The change went through but the message couldn't be read back: it shows at the next check.
    pub(super) fn reread_failed(&mut self, request: &str) {
        self.out
            .push(ProviderEvent::Confirmed { request: request.into(), detail: "Changed. It shows as changed at the next check or refresh.".into() });
    }

    /// `markRead`: tell Microsoft the chat is read, at most once per chat every few seconds; a
    /// read that has to wait goes with the next one.
    pub(super) fn read(&mut self, conversation: &ConversationId, message: &MessageId) {
        self.reads.pending_unread.remove(conversation);
        let seq = self.reads.next_seq(conversation);
        let now = self.clock.now();
        let recent = self.reads.sent.get(conversation).is_some_and(|t| now - *t < Duration::seconds(READ_EVERY_SECONDS));
        if recent || self.reading(conversation) || self.unreading(conversation) {
            self.reads.waiting.insert(conversation.clone(), message.clone());
        } else {
            self.reads.sent.insert(conversation.clone(), now);
            self.mark_read(conversation, message, seq);
        }
    }

    /// `markUnread`: a read still waiting to go would undo it, so it doesn't go. If a `markRead`
    /// is already in flight for this chat, defer `markUnread` until it finishes so Graph applies
    /// them in causal order.
    pub(super) fn unread(&mut self, conversation: &ConversationId, from: chrono::DateTime<chrono::Utc>) {
        self.reads.waiting.remove(conversation);
        self.reads.next_seq(conversation);
        if self.reading(conversation) {
            self.reads.pending_unread.insert(conversation.clone(), from);
        } else {
            self.mark_unread(conversation, from);
        }
    }

    /// Called when an in-flight `MarkRead` succeeds. Emits `ReadMarked` only when no newer read or
    /// unread superseded it, then dispatches any deferred `markUnread` for the same chat.
    pub(super) fn on_read_marked(&mut self, conversation: ConversationId, message: MessageId, seq: u64) {
        self.reads.failing = false;
        if self.reads.seq.get(&conversation).copied() == Some(seq) {
            self.out.push(ProviderEvent::ReadMarked { conversation: conversation.clone(), message });
        }
        self.after_read_settled(&conversation);
    }

    /// Called after a `MarkRead` finishes (success or failure): dispatch any deferred `markUnread`
    /// waiting behind it.
    pub(super) fn after_read_settled(&mut self, conversation: &ConversationId) {
        if let Some(from) = self.reads.pending_unread.remove(conversation) {
            self.mark_unread(conversation, from);
        }
    }

    /// Called after a `MarkUnread` finishes: flush any newer read that waited behind it.
    pub(super) fn after_unread_settled(&mut self, conversation: &ConversationId) {
        if let Some(message) = self.reads.waiting.remove(conversation) {
            let seq = self.reads.seq.get(conversation).copied().unwrap_or(0);
            self.reads.sent.insert(conversation.clone(), self.clock.now());
            self.mark_read(conversation, &message, seq);
        }
    }

    fn reading(&self, conversation: &ConversationId) -> bool {
        self.pending(|j| matches!(j, Job::MarkRead { conversation: c, .. } if c == conversation))
    }

    fn unreading(&self, conversation: &ConversationId) -> bool {
        self.pending(|j| matches!(j, Job::MarkUnread { conversation: c } if c == conversation))
    }

    /// Report reads that waited: those whose turn has come, or (`now`, when the person leaves the
    /// chat or the window) every one not already on its way.
    pub(super) fn flush_reads(&mut self, now: bool) {
        let at = self.clock.now();
        let due: Vec<(ConversationId, MessageId)> = self
            .reads
            .waiting
            .iter()
            .filter(|(c, _)| now || self.reads.sent.get(*c).is_none_or(|t| at - *t >= Duration::seconds(READ_EVERY_SECONDS)))
            .filter(|(c, _)| !self.reading(c) && !self.unreading(c))
            .map(|(c, m)| (c.clone(), m.clone()))
            .collect();
        for (c, m) in due {
            self.reads.waiting.remove(&c);
            let seq = self.reads.seq.get(&c).copied().unwrap_or(0);
            self.reads.sent.insert(c.clone(), at);
            self.mark_read(&c, &m, seq);
        }
    }
}
