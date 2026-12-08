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

/// Reads to report, batched.
#[derive(Default)]
pub(super) struct Reads {
    /// The newest message read in each chat and not reported yet.
    waiting: HashMap<ConversationId, MessageId>,
    /// When each chat's read was last reported.
    sent: HashMap<ConversationId, DateTime<Utc>>,
    /// Reporting failed and hasn't worked since (said once).
    pub(super) failing: bool,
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

    fn build_message_body(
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
        let target = self.targets.get(conversation).cloned().or_else(|| {
            conversation.as_str().split_once('/').map(|(team, channel)| Target::Channel { team: team.into(), channel: channel.into() })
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

    /// `editMessage`: `PATCH` the message with its new words.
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
        let (payload, html, sent_mentions) = self.build_message_body(text, mentions, channel_mentions);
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
        let now = self.clock.now();
        let recent = self.reads.sent.get(conversation).is_some_and(|t| now - *t < Duration::seconds(READ_EVERY_SECONDS));
        if recent || self.reading(conversation) {
            self.reads.waiting.insert(conversation.clone(), message.clone());
        } else {
            self.reads.sent.insert(conversation.clone(), now);
            self.mark_read(conversation, message);
        }
    }

    /// `markUnread`: a read still waiting to go would undo it, so it doesn't go.
    pub(super) fn unread(&mut self, conversation: &ConversationId, from: chrono::DateTime<chrono::Utc>) {
        self.reads.waiting.remove(conversation);
        self.mark_unread(conversation, from);
    }

    fn reading(&self, conversation: &ConversationId) -> bool {
        self.pending(|j| matches!(j, Job::MarkRead { conversation: c, .. } if c == conversation))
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
            .filter(|(c, _)| !self.reading(c))
            .map(|(c, m)| (c.clone(), m.clone()))
            .collect();
        for (c, m) in due {
            self.reads.waiting.remove(&c);
            self.reads.sent.insert(c.clone(), at);
            self.mark_read(&c, &m);
        }
    }
}
