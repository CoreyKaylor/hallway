//! Notifications: which arrivals notify and what they say (docs/notifications.md).

use chrono::Duration;
use hallway_engine::Notification;
use hallway_fixtures::Scenario;
use hallway_model::{ConversationKind, Message, MessageId, PersonId};
use serde_json::json;

use crate::support::Harness;

/// A conversation of this kind and someone in it who isn't me.
fn place(h: &Harness, kind: fn(&ConversationKind) -> bool) -> (String, PersonId) {
    let s = h.provider.scenario();
    let c = s.conversations.iter().find(|c| kind(&c.kind) && c.members.iter().any(|m| *m != s.me)).expect("such a conversation");
    let who = c.members.iter().find(|m| **m != s.me).expect("someone else").clone();
    (c.id.to_string(), who)
}

fn direct(k: &ConversationKind) -> bool {
    matches!(k, ConversationKind::Direct)
}
fn group(k: &ConversationKind) -> bool {
    matches!(k, ConversationKind::Group)
}
fn channel(k: &ConversationKind) -> bool {
    matches!(k, ConversationKind::Channel { .. })
}

/// `author` posts `text` in `conversation` a minute after the app opened, mentioning me or not.
fn arrive(h: &mut Harness, id: &str, conversation: &str, author: &PersonId, text: &str, mention: bool) -> Vec<Notification> {
    let s = h.provider.scenario();
    let mut m = s.messages.iter().find(|m| m.conversation.as_str() == conversation).cloned().unwrap_or_else(|| Message {
        id: MessageId::new(id),
        conversation: hallway_model::ConversationId::new(conversation),
        author: author.clone(),
        sent: s.now,
        body: String::new(),
        reply_to: None,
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
    });
    m.id = MessageId::new(id);
    m.author = author.clone();
    // A second later each time, as messages do.
    m.sent = s.now + Duration::minutes(1) + Duration::seconds(i64::try_from(s.messages.len()).unwrap_or(0));
    m.body = text.into();
    m.reply_to = None;
    m.deleted = false;
    m.mentions = if mention { vec![s.me.clone()] } else { Vec::new() };
    h.provider.arrive(m);
    h.session.settle(&mut h.provider);
    h.session.take_notifications()
}

/// Open something other than `conversation`, so its messages arrive out of sight.
fn look_elsewhere(h: &mut Harness, conversation: &str) {
    let other = h.provider.scenario().conversations.iter().find(|c| c.id.as_str() != conversation).unwrap().id.to_string();
    h.open(&other);
}

#[test]
fn what_was_there_when_the_app_opened_does_not_notify() {
    let mut h = Harness::new("busy-org");
    assert!(h.session.take_notifications().is_empty(), "unread backlog is not news");
}

#[test]
fn every_new_one_to_one_message_notifies_with_who_and_what() {
    let mut h = Harness::new("busy-org");
    let (dm, who) = place(&h, direct);
    look_elsewhere(&mut h, &dm);
    let shown = arrive(&mut h, "n1", &dm, &who, "Are you *free* at 3?", false);
    assert_eq!(shown.len(), 1);
    let name = h.provider.scenario().people.iter().find(|p| p.id == who).unwrap().display_name.clone();
    assert!(shown[0].title.contains(&name), "{:?}", shown[0]);
    assert_eq!(shown[0].body, "Are you free at 3?", "plain text, markup gone");
    assert!(h.view().notifications.recent.iter().any(|n| n.message.as_str() == "n1"), "agents see what was shown");
    let again = arrive(&mut h, "n1", &dm, &who, "Are you *free* at 3?", false);
    assert!(again.is_empty(), "a message notifies once");
}

#[test]
fn group_chats_and_channels_notify_only_when_they_mention_me() {
    let mut h = Harness::new("busy-org");
    for kind in [group as fn(&ConversationKind) -> bool, channel] {
        let (conv, who) = place(&h, kind);
        look_elsewhere(&mut h, &conv);
        assert!(arrive(&mut h, &format!("{conv}-plain"), &conv, &who, "lunch?", false).is_empty(), "{conv}: no mention, no notification");
        assert_eq!(arrive(&mut h, &format!("{conv}-at"), &conv, &who, "@me lunch?", true).len(), 1, "{conv}: a mention notifies");
    }
}

#[test]
fn the_conversation_in_front_of_me_does_not_notify_until_i_look_away() {
    let mut h = Harness::new("busy-org");
    let (dm, who) = place(&h, direct);
    h.open(&dm);
    assert!(arrive(&mut h, "n1", &dm, &who, "hi", false).is_empty(), "I'm looking at it");
    h.run("app.window", json!({"focused": false}));
    assert_eq!(arrive(&mut h, "n2", &dm, &who, "still there?", false).len(), 1, "the window is behind another");
}

#[test]
fn my_own_messages_do_not_disturb_and_muted_chats_stay_quiet() {
    let mut scenario = Scenario::load("busy-org").unwrap();
    let (muted, me) = {
        let c = scenario.conversations.iter_mut().find(|c| matches!(c.kind, ConversationKind::Direct)).unwrap();
        c.muted = true;
        (c.id.to_string(), scenario.me.clone())
    };
    let mut h = Harness::with(scenario);
    let (dm, who) = place(&h, |k| matches!(k, ConversationKind::Direct));
    let dm = if dm == muted {
        let s = h.provider.scenario();
        let c = s.conversations.iter().find(|c| direct(&c.kind) && c.id.as_str() != muted).expect("a second one-to-one chat");
        c.id.to_string()
    } else {
        dm
    };
    look_elsewhere(&mut h, &muted);
    assert!(arrive(&mut h, "m1", &muted, &who, "psst", false).is_empty(), "muted");
    look_elsewhere(&mut h, &dm);
    assert!(arrive(&mut h, "m2", &dm, &me, "my own", false).is_empty(), "mine");
    h.run("presence.set", json!({"availability": "doNotDisturb"}));
    assert!(arrive(&mut h, "m3", &dm, &who, "urgent?", false).is_empty(), "do not disturb");
}

#[test]
fn a_burst_becomes_one_notification_and_previews_can_be_hidden() {
    let mut h = Harness::new("busy-org");
    let (dm, who) = place(&h, direct);
    look_elsewhere(&mut h, &dm);
    h.run("notifications.set", json!({"preview": false}));
    let first = arrive(&mut h, "b1", &dm, &who, "secret one", false);
    let second = arrive(&mut h, "b2", &dm, &who, "secret two", false);
    assert_eq!((first.len(), second.len()), (1, 1));
    assert!(second[0].count > first[0].count && second[0].conversation == first[0].conversation, "the second replaces the first");
    assert!(!second[0].body.contains("secret"), "no words with previews off: {:?}", second[0].body);
}

#[test]
fn view_tracks_dot_only_unreads_separately_from_numbered_badge() {
    let mut h = Harness::new("busy-org");
    // Start completely read so badge and has_unread both clear.
    h.run("chat.markAllRead", json!({}));
    let clean = h.view();
    assert_eq!(clean.badge, 0);
    assert!(!clean.has_unread);

    // An unread channel message without a mention flips has_unread on while keeping badge at 0.
    let (chan, who) = place(&h, channel);
    look_elsewhere(&mut h, &chan);
    let _ = arrive(&mut h, "u1", &chan, &who, "status update", false);
    let dot = h.view();
    assert_eq!(dot.badge, 0, "channel message without mention does not raise numbered badge");
    assert!(dot.has_unread, "channel unread turns on subtle dot indicator");

    // A mention raises the numbered badge count.
    let _ = arrive(&mut h, "u2", &chan, &who, "@me take a look", true);
    let numbered = h.view();
    assert_eq!(numbered.badge, 1, "mention raises numbered badge");
    assert!(numbered.has_unread);

    // Marking everything read clears both indicators.
    h.run("chat.markAllRead", json!({}));
    let cleared = h.view();
    assert_eq!(cleared.badge, 0);
    assert!(!cleared.has_unread);
}
