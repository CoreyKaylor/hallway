//! Graph's resources to the engine's model.

use chrono::{DateTime, Utc};
use hallway_model::{CallEvent, ConversationId, Message, MessageId, Person, PersonId, Presence, Reaction};

use crate::body;
use crate::wire;

/// The person a message or reaction came from: a user, or an app posting as itself.
pub fn author(from: &wire::From) -> Option<Person> {
    let (prefix, who) = match (&from.user, &from.application) {
        (Some(u), _) if u.id.is_some() => ("", u),
        (_, Some(a)) if a.id.is_some() => ("app:", a),
        _ => return None,
    };
    let id = format!("{prefix}{}", who.id.as_deref().unwrap_or_default());
    let name = who.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| "Unknown".into());
    let photo = body::profile_photo(&id);
    Some(Person {
        id: PersonId::new(id),
        display_name: name,
        presence: Presence::Unknown,
        activity: None,
        status_text: None,
        status_expires_at: None,
        photo,
        email: None,
    })
}

/// Reactions Graph names with words, from before reactions were any emoji.
fn emoji_of(reaction_type: &str) -> String {
    match reaction_type {
        "like" => "👍".into(),
        "heart" => "❤️".into(),
        "laugh" => "😆".into(),
        "surprised" => "😮".into(),
        "sad" => "😢".into(),
        "angry" => "😠".into(),
        other => hallway_model::clean_inline(other),
    }
}

/// One of the organisation's own emoji as a reaction: its name as `:name:` (letters, digits and a
/// few marks only, at most 40) and its picture, when Microsoft Graph keeps it.
fn custom_reaction(r: &wire::Reaction, by: PersonId) -> Reaction {
    let name: String = r
        .display_name
        .as_deref()
        .unwrap_or_default()
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+'))
        .take(40)
        .collect();
    let name = if name.is_empty() { "custom".to_string() } else { name };
    let image = r.reaction_content_url.as_deref().and_then(body::hosted_content);
    Reaction { emoji: format!(":{name}:"), by: vec![by], custom: true, image }
}

/// A message, and the people named on it. `None` for non-call system events or messages without
/// an author or timestamp.
pub fn message(conversation: &ConversationId, m: &wire::ChatMessage, root: Option<&str>) -> Option<(Message, Vec<Person>)> {
    let (msg, mut people, mentions_people) = message_with_hints(conversation, m, root)?;
    for p in mentions_people {
        if !people.iter().any(|existing| existing.id == p.id) {
            people.push(p);
        }
    }
    Some((msg, people))
}

/// A message, the authoritative people on it (its author or call participants), and lower-priority
/// fallback people extracted from `@mentions` (which Teams often shortens to a first name).
pub(crate) fn message_with_hints(
    conversation: &ConversationId,
    m: &wire::ChatMessage,
    root: Option<&str>,
) -> Option<(Message, Vec<Person>, Vec<Person>)> {
    if m.message_type.as_deref().is_some_and(|t| t != "message") {
        let (msg, people) = call_event_message(conversation, m, root)?;
        return Some((msg, people, Vec::new()));
    }
    let sent: DateTime<Utc> = m.created_date_time?;
    let author = author(m.from.as_ref()?)?;
    let people = vec![author.clone()];
    let mut mention_people = Vec::new();
    let deleted = m.deleted_date_time.is_some();
    let mut channel_ids: Vec<u32> = Vec::new();
    let mut mentions = Vec::new();
    let mut channel_mentions = Vec::new();
    for mention in &m.mentions {
        let Some(mentioned) = mention.mentioned.as_ref() else { continue };
        if let Some(u) = mentioned.user.as_ref()
            && let Some(id) = &u.id
        {
            let id = PersonId::new(id.clone());
            if !mentions.contains(&id) {
                mentions.push(id.clone());
            }
            if let Some(name) = u.display_name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()) {
                let photo = body::profile_photo(id.as_str());
                mention_people.push(Person {
                    id,
                    display_name: name,
                    presence: Presence::Unknown,
                    activity: None,
                    status_text: None,
                    status_expires_at: None,
                    photo,
                    email: None,
                });
            }
        } else if let Some(conv) = mentioned.conversation.as_ref() {
            if let Some(at_id) = mention.id {
                channel_ids.push(at_id);
            }
            let text = mention.mention_text.as_deref().or(conv.display_name.as_deref()).map(hallway_model::clean_inline).filter(|t| !t.is_empty());
            if let Some(text) = text {
                channel_mentions.push(hallway_model::ChannelMention {
                    id: conv.id.clone(),
                    text,
                    kind: conv.conversation_identity_type.clone().or_else(|| Some("channel".into())),
                });
            }
        } else if let Some(tag) = mentioned.tag.as_ref() {
            let text = mention.mention_text.as_deref().or(tag.display_name.as_deref()).map(hallway_model::clean_inline).filter(|t| !t.is_empty());
            if let Some(text) = text {
                channel_mentions.push(hallway_model::ChannelMention { id: tag.id.clone(), text, kind: Some("tag".into()) });
            }
        }
    }
    let (mut body, mut images) = match (&m.body, deleted) {
        (Some(b), false) => body::read_with_mentions(
            b.content.as_deref().unwrap_or_default(),
            !b.content_type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("text")),
            &channel_ids,
        ),
        _ => (String::new(), Vec::new()),
    };
    if let Some(subject) = m.subject.as_deref().map(hallway_model::clean_inline).map(|s| body::neutralize_links(&s)).filter(|s| !s.is_empty())
        && !deleted
    {
        body = if body.is_empty() { format!("*{subject}*") } else { format!("*{subject}*\n{body}") };
    }
    let mut reactions: Vec<Reaction> = Vec::new();
    for r in &m.reactions {
        let Some(user) = r.user.as_ref().and_then(|u| u.user.as_ref()) else { continue };
        let Some(id) = user.id.clone() else { continue };
        let by = PersonId::new(id);
        let reaction =
            if r.reaction_type == "custom" { custom_reaction(r, by.clone()) } else { Reaction::new(emoji_of(&r.reaction_type), vec![by.clone()]) };
        if reaction.emoji.is_empty() {
            continue;
        }
        match reactions.iter_mut().find(|x| x.emoji == reaction.emoji && x.image == reaction.image) {
            Some(x) if !x.by.contains(&by) => x.by.push(by),
            Some(_) => {}
            None => reactions.push(reaction),
        }
    }
    // Pictures attached as files show as pictures too (their preview), as in the official client.
    if !deleted {
        images.extend(m.attachments.iter().filter_map(crate::cards::picture));
    }
    let message = Message {
        id: MessageId::new(m.id.clone()),
        conversation: conversation.clone(),
        author: author.id,
        sent,
        body,
        reply_to: root.or(m.reply_to_id.as_deref()).filter(|r| *r != m.id).map(MessageId::new),
        quotes: None,
        mentions,
        channel_mentions,
        reactions,
        images,
        attachments: m.attachments.iter().filter_map(crate::cards::attachment).collect(),
        edited: m.last_edited_date_time.is_some() && !deleted,
        deleted,
        web_url: m.web_url.clone().filter(|u| u.starts_with("https://")),
        call_event: None,
    };
    Some((message, people, mention_people))
}

/// Map a Graph `systemEventMessage` carrying a call/meeting `eventDetail` into a structured
/// `Message` with `call_event` set; all other system events return `None`.
fn call_event_message(conversation: &ConversationId, m: &wire::ChatMessage, root: Option<&str>) -> Option<(Message, Vec<Person>)> {
    let detail = m.event_detail.as_ref()?;
    let odata = detail.odata_type.as_deref()?;
    let sent: DateTime<Utc> = m.created_date_time?;
    let mut people = Vec::new();
    let initiator = detail.initiator.as_ref().and_then(author);
    if let Some(ref p) = initiator {
        people.push(p.clone());
    }
    let author_id = initiator.as_ref().map(|p| p.id.clone()).unwrap_or_else(|| PersonId::new("system"));
    let call_id = detail.call_id.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty());
    let call_type = detail.call_event_type.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty());
    let call_event = match odata {
        "#microsoft.graph.callStartedEventMessageDetail" => CallEvent::Started { call_id, call_type, initiator: initiator.map(|p| p.id) },
        "#microsoft.graph.callEndedEventMessageDetail" => {
            let mut participants = Vec::new();
            for entry in &detail.call_participants {
                if let Some(p) = entry.participant.as_ref().and_then(author) {
                    if !participants.contains(&p.id) {
                        participants.push(p.id.clone());
                    }
                    if !people.iter().any(|existing| existing.id == p.id) {
                        people.push(p);
                    }
                }
            }
            CallEvent::Ended {
                call_id,
                call_type,
                duration_seconds: detail.call_duration.as_deref().and_then(parse_iso_duration_seconds),
                participants,
            }
        }
        "#microsoft.graph.callRecordingEventMessageDetail" => {
            if detail.call_recording_status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("failure") || s.eq_ignore_ascii_case("initial")) {
                return None;
            }
            CallEvent::Recording {
                call_id,
                name: detail.call_recording_display_name.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty()),
                duration_seconds: detail.call_recording_duration.as_deref().and_then(parse_iso_duration_seconds),
                url: detail.call_recording_url.clone().filter(|u| u.starts_with("https://")),
            }
        }
        "#microsoft.graph.callTranscriptEventMessageDetail" => {
            CallEvent::Transcript { call_id, url: detail.call_transcript_url.clone().filter(|u| u.starts_with("https://")) }
        }
        _ => return None,
    };
    let message = Message {
        id: MessageId::new(m.id.clone()),
        conversation: conversation.clone(),
        author: author_id,
        sent,
        body: String::new(),
        reply_to: root.or(m.reply_to_id.as_deref()).filter(|r| *r != m.id).map(MessageId::new),
        quotes: None,
        mentions: Vec::new(),
        channel_mentions: Vec::new(),
        reactions: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        edited: false,
        deleted: m.deleted_date_time.is_some(),
        web_url: m.web_url.clone().filter(|u| u.starts_with("https://")),
        call_event: Some(call_event),
    };
    Some((message, people))
}

/// Parse an ISO-8601 duration such as `"PT12M34S"`, `"PT1H2M3.5S"`, or `"P1DT2H"` into whole seconds.
pub fn parse_iso_duration_seconds(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let rest = s.strip_prefix('P')?;
    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };
    let mut total: u64 = 0;
    let mut any = false;
    let mut num = String::new();
    for ch in date_part.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
        } else {
            let v: u64 = num.parse().ok()?;
            num.clear();
            let mult = match ch {
                'D' => 86_400,
                'W' => 604_800,
                _ => return None,
            };
            total = total.checked_add(v.checked_mul(mult)?)?;
            any = true;
        }
    }
    if let Some(tp) = time_part {
        for ch in tp.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                num.push(ch);
            } else {
                let whole_str = num.split('.').next().unwrap_or("");
                let v: u64 = whole_str.parse().ok()?;
                num.clear();
                let mult = match ch {
                    'H' => 3_600,
                    'M' => 60,
                    'S' => 1,
                    _ => return None,
                };
                total = total.checked_add(v.checked_mul(mult)?)?;
                any = true;
            }
        }
    }
    any.then_some(total)
}

pub fn presence(availability: Option<&str>) -> Presence {
    match availability.unwrap_or_default() {
        "Available" => Presence::Available,
        "BeRightBack" => Presence::BeRightBack,
        "AvailableIdle" | "Away" | "BusyIdle" => Presence::Away,
        "Busy" | "InACall" | "InAMeeting" | "InAConferenceCall" => Presence::Busy,
        "DoNotDisturb" | "Presenting" | "Focusing" | "UrgentInterruptionsOnly" => Presence::DoNotDisturb,
        "Offline" => Presence::Offline,
        _ => Presence::Unknown,
    }
}

/// Human-readable activity when Microsoft Graph reports something more specific than the base
/// availability (e.g. `InAMeeting`, `Presenting`, `Focusing`).
pub fn activity(activity: Option<&str>) -> Option<String> {
    let label = match activity? {
        "InAMeeting" => "In a meeting",
        "InACall" | "InAConferenceCall" => "In a call",
        "Presenting" => "Presenting",
        "Focusing" => "Focusing",
        "UrgentInterruptionsOnly" => "Urgent interruptions only",
        "OutOfOffice" => "Out of office",
        _ => return None,
    };
    Some(label.to_string())
}

/// Read a Graph `presenceStatusMessage`: plain text (cleaning HTML when Teams sends it) and
/// UTC expiry time when set. Empty or whitespace-only messages count as cleared (`None`).
pub fn status_message(msg: Option<&wire::PresenceStatusMessage>) -> (Option<String>, Option<DateTime<Utc>>) {
    let Some(msg) = msg else { return (None, None) };
    let text = msg.message.as_ref().and_then(|b| {
        let raw = b.content.as_deref()?;
        let is_html = b.content_type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("html"));
        let plain = if is_html { body::read(raw, true).0 } else { raw.to_string() };
        let collapsed = hallway_model::clean_inline(&plain);
        (!collapsed.is_empty()).then_some(collapsed)
    });
    let expires = if text.is_some() { msg.expiry_date_time.as_ref().and_then(parse_utc_date_time) } else { None };
    (text, expires)
}

pub(crate) fn parse_utc_date_time(dt: &wire::DateTimeZone) -> Option<DateTime<Utc>> {
    let raw = dt.date_time.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    // Graph's sentinel for "no expiry" in Teams is year 9999 (e.g. 9999-12-30T23:59:59).
    if raw.starts_with("9999-") {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(raw) {
        return Some(parsed.with_timezone(&Utc));
    }
    // Graph returns naive ISO-8601 strings paired with `timeZone: "UTC"`.
    let tz = dt.time_zone.as_deref().unwrap_or("UTC");
    if tz.eq_ignore_ascii_case("UTC") || tz.eq_ignore_ascii_case("Etc/UTC") {
        let naive = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S"))
            .ok()?;
        return Some(DateTime::from_naive_utc_and_offset(naive, Utc));
    }
    None
}
