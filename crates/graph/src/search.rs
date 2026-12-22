//! Searching messages through Microsoft Search (`POST /search/query`, entity type `chatMessage`):
//! the query people type, as KQL, and the hits read back as messages.

use chrono::{DateTime, Utc};
use hallway_model::search::{Has, SearchQuery};
use hallway_model::{ConversationId, Message, MessageId, Person, PersonId, Presence};
use serde::Deserialize;

use crate::body;

/// The KQL for a parsed query. `in:` and `has:` other than files aren't KQL for messages: the
/// engine applies those to the hits.
pub fn kql(q: &SearchQuery) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', ""));
    let mut parts: Vec<String> = q.words.iter().map(|w| if w.contains(char::is_whitespace) { quote(w) } else { w.replace('"', "") }).collect();
    for f in &q.from {
        parts.push(format!("from:{}", quote(f)));
    }
    if let Some(d) = q.before {
        parts.push(format!("sent<{d}"));
    }
    if let Some(d) = q.after {
        parts.push(format!("sent>{d}"));
    }
    if let Some(d) = q.on {
        parts.push(format!("sent={d}"));
    }
    if q.has.contains(&Has::File) {
        parts.push("hasattachment:true".into());
    }
    parts.join(" ")
}

#[derive(Deserialize)]
pub struct Answer {
    #[serde(default, deserialize_with = "crate::wire::null_to_default")]
    value: Vec<Container>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Container {
    #[serde(default, deserialize_with = "crate::wire::null_to_default")]
    hits_containers: Vec<Hits>,
}

#[derive(Deserialize)]
struct Hits {
    #[serde(default, deserialize_with = "crate::wire::null_to_default")]
    hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    #[serde(default)]
    summary: Option<String>,
    resource: Resource,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    id: String,
    #[serde(default)]
    created_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    channel_identity: Option<ChannelIdentity>,
    #[serde(default)]
    reply_to_id: Option<String>,
    #[serde(default)]
    web_link: Option<String>,
    #[serde(default)]
    body: Option<crate::wire::Body>,
    #[serde(default)]
    from: Option<From>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChannelIdentity {
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct From {
    #[serde(default)]
    email_address: Option<Email>,
}

#[derive(Deserialize)]
struct Email {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    address: Option<String>,
}

/// The hits as messages (with the hit's summary as the text), and the people who wrote them.
/// Search names authors by address, not id, so they are `mail:` people of their own.
pub fn hits(answer: Answer) -> (Vec<Message>, Vec<Person>) {
    let mut messages = Vec::new();
    let mut people: Vec<Person> = Vec::new();
    for hit in answer.value.into_iter().flat_map(|c| c.hits_containers).flat_map(|h| h.hits) {
        let r = hit.resource;
        let non_empty = |s: Option<String>| s.filter(|v| !v.trim().is_empty());
        // Prefer `channelIdentity` when present (some channel search hits also carry an empty or
        // thread-only `chatId`); fall back to non-empty `chatId` for direct/group/meeting chats.
        let conversation = r
            .channel_identity
            .and_then(|c| {
                let team = non_empty(c.team_id)?;
                let channel = non_empty(c.channel_id)?;
                Some(crate::provider::channel_id(&team, &channel).to_string())
            })
            .or_else(|| non_empty(r.chat_id));
        let (Some(conversation), Some(sent)) = (conversation, r.created_date_time) else { continue };
        let email = r.from.and_then(|f| f.email_address);
        let name = email.as_ref().and_then(|e| e.name.as_deref()).map(hallway_model::clean_inline).filter(|n| !n.is_empty());
        let address = email.and_then(|e| e.address).map(|a| hallway_model::clean_inline(&a).to_lowercase()).unwrap_or_default();
        let email_val = (!address.is_empty()).then(|| address.clone());
        let key = if !address.is_empty() {
            address
        } else if let Some(n) = &name {
            n.to_lowercase()
        } else {
            "unknown".into()
        };
        let author = PersonId::new(format!("mail:{key}"));
        if let Some(name) = name
            && !people.iter().any(|p| p.id == author)
        {
            people.push(Person {
                id: author.clone(),
                display_name: name,
                presence: Presence::Unknown,
                activity: None,
                status_text: None,
                status_expires_at: None,
                photo: None,
                email: email_val,
            });
        }
        // Prefer a full body when Graph includes it; otherwise clean Microsoft Search's summary
        // snippet (`<c0>…</c0>` match tags vanish via HTML parsing, `<ddd/>` becomes an ellipsis).
        let text = match r.body.as_ref().and_then(|b| b.content.as_deref()).filter(|c| !c.trim().is_empty()) {
            Some(content) => {
                let is_html = r.body.as_ref().and_then(|b| b.content_type.as_deref()).is_none_or(|t| !t.eq_ignore_ascii_case("text"));
                body::read(content, is_html).0
            }
            None => {
                let raw = hit.summary.as_deref().unwrap_or_default().replace("<ddd/>", " … ").replace("<ddd />", " … ");
                body::read(&raw, true).0
            }
        };
        let reply_to = r.reply_to_id.filter(|id| !id.trim().is_empty() && *id != r.id).map(MessageId::new);
        let web_url = r.web_link.filter(|u| u.starts_with("https://"));
        messages.push(Message {
            id: MessageId::new(r.id),
            conversation: ConversationId::new(conversation),
            author,
            sent,
            body: text,
            reply_to,
            quotes: None,
            mentions: Vec::new(),
            channel_mentions: Vec::new(),
            reactions: Vec::new(),
            images: Vec::new(),
            attachments: Vec::new(),
            edited: false,
            deleted: false,
            web_url,
            call_event: None,
        });
    }
    (messages, people)
}

#[cfg(test)]
mod tests {
    use hallway_model::search::parse;

    use super::kql;

    #[test]
    fn typed_modifiers_become_kql() {
        let k = kql(&parse(r#"kiln "glaze order" from:@Ada before:2026-12-01 has:file in:#general"#));
        assert_eq!(k, r#"kiln "glaze order" from:"ada" sent<2026-12-01 hasattachment:true"#);
        assert!(!kql(&parse(r#"a"b"#)).contains("\"\""), "quotes typed can't break out");
    }
}
