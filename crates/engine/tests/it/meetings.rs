use hallway_engine::{CallAlertKind, TimelineRow};
use hallway_fixtures::Scenario;
use hallway_model::{CallEvent, ConversationId, Message, MessageId};
use hallway_provider::ProviderEvent;
use serde_json::json;

use crate::support::{Harness, message_bodies};

#[test]
fn slash_meet_posts_a_join_card_without_auto_joining() {
    let mut h = Harness::new("new-user");
    h.run("composer.setText", json!({"text": "/meet Kiln review"}));
    h.run("composer.send", json!({}));
    assert!(h.session.take_opened().is_empty(), "/meet does not auto-join");
    let rows = h.view().timeline.unwrap().rows;
    let card = rows.iter().find_map(|r| match r {
        TimelineRow::Message(m) => m.meeting_card.clone().map(|c| (m.id.clone(), c)),
        _ => None,
    });
    let (msg_id, card) = card.expect("a structured meeting card was posted");
    assert_eq!(card.subject, "Kiln review");
    assert!(card.url.contains("meetup-join"));
    let bodies = message_bodies(&h.view());
    assert!(bodies.iter().any(|b| b.contains("Kiln review")));
    // Explicit Join opens the meeting URL.
    h.run("meeting.join", json!({"message": msg_id}));
    let opened = h.session.take_opened();
    assert_eq!(opened.len(), 1);
    assert!(opened[0].contains("meetup-join"));
}

#[test]
fn slash_call_in_dm_rings_in_teams_and_respects_launcher_setting() {
    let mut h = Harness::new("busy-org");
    let dm = h
        .provider
        .scenario()
        .conversations
        .iter()
        .find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting)
        .unwrap()
        .id
        .clone();
    h.open(dm.as_str());
    h.run("composer.setText", json!({"text": "/call"}));
    h.run("composer.send", json!({}));
    let opened = h.session.take_opened();
    assert_eq!(opened.len(), 1, "direct call launches Teams");
    assert!(opened[0].starts_with("https://teams.microsoft.com/l/call/0/0?users="), "{}", opened[0]);
    assert!(!opened[0].contains("withVideo=true"));

    // With an OS Teams app handler detected, Auto rewrites to msteams://.
    h.session.set_has_teams_app(true);
    h.run("composer.setText", json!({"text": "/call video"}));
    h.run("composer.send", json!({}));
    let opened = h.session.take_opened();
    assert_eq!(opened.len(), 1);
    assert!(opened[0].starts_with("msteams://teams.microsoft.com/l/call/0/0?users="), "{}", opened[0]);
    assert!(opened[0].contains("withVideo=true"));

    // Switching launcher to web keeps https:// even when desktop app is detected.
    h.run("calls.set", json!({"launcher": "web"}));
    h.run("call.start", json!({}));
    let opened = h.session.take_opened();
    assert!(opened[0].starts_with("https://teams.microsoft.com/l/call/0/0?users="), "{}", opened[0]);
}

#[test]
fn slash_call_in_channel_posts_meeting_card_and_auto_joins() {
    let mut h = Harness::new("busy-org");
    let chan = h.provider.scenario().conversations.iter().find(|c| c.is_channel()).unwrap().id.clone();
    h.open(chan.as_str());
    h.run("composer.setText", json!({"text": "/call Standup"}));
    h.run("composer.send", json!({}));
    let opened = h.session.take_opened();
    assert_eq!(opened.len(), 1, "channel /call auto-joins the initiator");
    assert!(opened[0].contains("meetup-join"));
    let has_card = h
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .any(|r| matches!(r, TimelineRow::Message(m) if m.meeting_card.as_ref().is_some_and(|c| c.subject == "Standup")));
    assert!(has_card, "channel /call also posts a Join Meeting card");
}

#[test]
fn call_with_missing_email_resolves_profile_then_rings() {
    let mut s = Scenario::load("busy-org").unwrap();
    let dm = s.conversations.iter().find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting).unwrap().clone();
    let target = dm.members.iter().find(|id| *id != &s.me).unwrap().clone();
    for p in &mut s.people {
        if p.id == target {
            p.email = None;
        }
    }
    let mut h = Harness::with(s);
    h.open(dm.id.as_str());
    h.run("call.start", json!({}));
    let opened = h.session.take_opened();
    assert_eq!(opened.len(), 1, "LoadProfile resolved email and launched the ring call");
    assert!(opened[0].contains("teams.microsoft.com/l/call/0/0?users="));
    assert!(opened[0].contains("@example.test"));
}

#[test]
fn call_events_track_active_call_without_false_unreads_and_clear_on_end() {
    let mut h = Harness::new("busy-org");
    let dm =
        h.provider.scenario().conversations.iter().find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting).unwrap().clone();
    let other = dm.members.iter().find(|m| *m != &h.provider.scenario().me).unwrap().clone();
    h.open(dm.id.as_str());
    let now = h.provider.scenario().now;
    let started = Message {
        id: MessageId::new("sys-call-start"),
        conversation: dm.id.clone(),
        author: other.clone(),
        sent: now + chrono::Duration::minutes(2),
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
        web_url: Some("https://teams.microsoft.com/l/meetup-join/19%3alive/0".into()),
        call_event: Some(CallEvent::Started { call_id: Some("call-1".into()), call_type: Some("call".into()), initiator: Some(other.clone()) }),
    };
    h.session.apply(ProviderEvent::MessagePosted { message: started, client_ref: None });
    let v = h.view();
    assert!(v.timeline.as_ref().unwrap().active_call.is_some(), "timeline shows active call");
    assert!(!v.call_alerts.is_empty(), "live started call raises a calm alert");
    assert_eq!(v.call_alerts[0].kind, CallAlertKind::CallStarted);

    // Call ends -> clears active call and CallStarted alert.
    let ended = Message {
        id: MessageId::new("sys-call-end"),
        conversation: dm.id.clone(),
        author: other.clone(),
        sent: now + chrono::Duration::minutes(5),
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
        call_event: Some(CallEvent::Ended {
            call_id: Some("call-1".into()),
            call_type: Some("call".into()),
            duration_seconds: Some(185),
            participants: vec![other, h.provider.scenario().me.clone()],
        }),
    };
    h.session.apply(ProviderEvent::MessagePosted { message: ended, client_ref: None });
    let v = h.view();
    assert!(v.timeline.as_ref().unwrap().active_call.is_none(), "active call clears on end");
    assert!(v.call_alerts.is_empty(), "CallStarted alert clears on end");
    let has_end_row = v.timeline.unwrap().rows.into_iter().any(
        |r| matches!(r, TimelineRow::Message(m) if m.call_event.as_ref().is_some_and(|e| e.detail.as_deref() == Some("3m 05s · 2 participants"))),
    );
    assert!(has_end_row, "call ended row formats duration and participants");
}

#[test]
fn starting_calendar_meeting_raises_alert_and_os_notification_only_when_unfocused() {
    let mut s = Scenario::load("new-user").unwrap();
    let cal_id = ConversationId::new("19:meeting_soon@thread.v2");
    s.conversations.push(hallway_model::Conversation {
        id: cal_id.clone(),
        kind: hallway_model::ConversationKind::Group,
        name: Some("Sprint planning".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: Some("https://teams.microsoft.com/l/meetup-join/19%3asprint/0".into()),
        meeting_at: Some(s.now + chrono::Duration::minutes(1)),
        primary: false,
        meeting: true,
        last_message: None,
    });
    let mut h = Harness::with(s);
    let v = h.view();
    assert_eq!(v.call_alerts.len(), 1);
    assert_eq!(v.call_alerts[0].title, "Sprint planning");
    assert_eq!(v.call_alerts[0].kind, CallAlertKind::CalendarReminder);
    // Window is focused -> no duplicate OS notification.
    assert!(h.session.take_notifications().is_empty(), "focused window does not double-notify OS");

    // Joining from the alert opens the meeting and dismisses the alert.
    h.run("call.join", json!({"fromAlert": true}));
    assert_eq!(h.session.take_opened().len(), 1);
    assert!(h.view().call_alerts.is_empty());

    // When unfocused, an incoming meeting invite raises both an alert and an OS notification with Join action.
    h.run("app.window", json!({"focused": false, "visible": true}));
    let conv = h.provider.scenario().conversations[0].id.clone();
    let other = h.provider.scenario().people.iter().find(|p| p.id != h.provider.scenario().me).unwrap().id.clone();
    let invite = Message {
        id: MessageId::new("m-invite"),
        conversation: conv.clone(),
        author: other,
        sent: h.provider.scenario().now + chrono::Duration::minutes(1),
        body: "Quick sync: https://teams.microsoft.com/l/meetup-join/19%3async/0".into(),
        reply_to: None,
        quotes: None,
        mentions: vec![h.provider.scenario().me.clone()],
        channel_mentions: Vec::new(),
        reactions: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        edited: false,
        deleted: false,
        web_url: None,
        call_event: None,
    };
    h.session.apply(ProviderEvent::MessagePosted { message: invite, client_ref: None });
    assert_eq!(h.view().call_alerts.len(), 1);
    let notes = h.session.take_notifications();
    assert!(notes.iter().any(|n| n.action_label.as_deref() == Some("Join") && n.action_url.as_deref().is_some_and(|u| u.contains("meetup-join"))));
    h.run("call.dismiss", json!({}));
    assert!(h.view().call_alerts.is_empty());
}

#[test]
fn a_meeting_chat_and_a_meeting_link_both_join() {
    let mut s = Scenario::load("new-user").unwrap();
    let conv: ConversationId = s.conversations[0].id.clone();
    s.conversations[0].meeting_url = Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_x/0".into());
    let mut h = Harness::with(s);
    h.open(conv.as_str());
    assert!(h.view().timeline.unwrap().meeting.is_some());
    h.run("meeting.join", json!({}));
    assert!(h.session.take_opened()[0].contains("meetup-join"));
    let mut plain = Harness::new("busy-org");
    assert!(plain.try_run("meeting.join", json!({})).is_err(), "nothing to join says so");
}

#[test]
fn a_calendar_meeting_without_messages_shows_in_meetings_and_is_not_unread() {
    let mut s = Scenario::load("new-user").unwrap();
    let cal_id = ConversationId::new("19:meeting_upcoming@thread.v2");
    s.conversations.push(hallway_model::Conversation {
        id: cal_id.clone(),
        kind: hallway_model::ConversationKind::Group,
        name: Some("Design critique".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_upcoming%40thread.v2/0".into()),
        meeting_at: Some(s.now + chrono::Duration::days(1)),
        primary: false,
        meeting: true,
        last_message: None,
    });
    let mut h = Harness::with(s);
    h.run("browse.open", json!({"kind": "meetings"}));
    let b = h.view().browser.expect("meetings browser");
    assert_eq!(b.rows.len(), 1);
    assert_eq!(b.rows[0].label, "Design critique");
    assert_eq!(b.rows[0].when.as_deref(), Some("Tomorrow"));
    assert!(!b.rows[0].unread, "a scheduled meeting with no messages is not unread");
}

#[test]
fn active_meeting_exposes_joinable_meeting_metadata_and_wording() {
    let mut s = Scenario::load("busy-org").unwrap();
    let other = s.people.iter().find(|p| p.id != s.me).unwrap().id.clone();
    let meet_id = ConversationId::new("19:meeting_active@thread.v2");
    let now = s.now;
    s.conversations.push(hallway_model::Conversation {
        id: meet_id.clone(),
        kind: hallway_model::ConversationKind::Group,
        name: Some("Architecture review".into()),
        members: vec![s.me.clone(), other.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: Some("https://teams.microsoft.com/l/meetup-join/19%3aarch_review/0".into()),
        meeting_at: Some(now + chrono::Duration::minutes(5)),
        primary: false,
        meeting: true,
        last_message: None,
    });
    let mut h = Harness::with(s);
    h.run("sidebar.toggleSection", json!({"section": "meetings"}));
    h.open(meet_id.as_str());
    let started = Message {
        id: MessageId::new("sys-meet-live"),
        conversation: meet_id.clone(),
        author: other.clone(),
        sent: now + chrono::Duration::minutes(1),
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
        call_event: Some(CallEvent::Started { call_id: Some("meet-1".into()), call_type: Some("meeting".into()), initiator: Some(other) }),
    };
    h.session.apply(ProviderEvent::MessagePosted { message: started, client_ref: None });
    let v = h.view();
    let row = v.sidebar.sections.iter().flat_map(|sec| &sec.rows).find(|r| r.conversation == meet_id).expect("meeting row in sidebar");
    assert!(row.meeting, "sidebar row identifies meeting conversations");
    assert!(row.active_call, "sidebar row shows active call state");
    assert!(row.active_call_can_join, "meeting with join URL is directly joinable from sidebar");
    let ac = v.timeline.as_ref().unwrap().active_call.as_ref().expect("timeline shows active meeting");
    assert!(ac.is_meeting);
    assert!(ac.can_join);
    assert!(ac.label.starts_with("Meeting in progress"), "{}", ac.label);
    assert_eq!(v.call_alerts[0].title, "Architecture review");
    assert!(v.call_alerts[0].detail.starts_with("Meeting started"), "{}", v.call_alerts[0].detail);
}

#[test]
fn meetings_sort_live_unread_single_imminent_then_commented_newest_first() {
    let mut s = Scenario::load("new-user").unwrap();
    let now = s.now;
    let other = s.people.iter().find(|p| p.id != s.me).unwrap().id.clone();
    let mk = |id: &str, name: &str, meeting_at: Option<chrono::DateTime<chrono::Utc>>, last_activity: Option<chrono::DateTime<chrono::Utc>>| {
        hallway_model::Conversation {
            id: ConversationId::new(id),
            kind: hallway_model::ConversationKind::Group,
            name: Some(name.into()),
            members: vec![s.me.clone(), other.clone()],
            last_read: None,
            muted: false,
            last_activity,
            last_read_at: last_activity,
            meeting_url: Some(format!("https://teams.microsoft.com/l/meetup-join/{id}/0")),
            meeting_at,
            primary: false,
            meeting: true,
            last_message: None,
        }
    };
    // Insert intentionally out of order, including two empty meetings within 15m and empty future/past ones.
    s.conversations.push(mk("m-next-week", "Next week planning", Some(now + chrono::Duration::days(7)), None));
    s.conversations.push(mk("m-past-empty", "Last week retro", Some(now - chrono::Duration::days(5)), None));
    s.conversations.push(mk("m-tomorrow", "Tomorrow standup", Some(now + chrono::Duration::days(1)), None));
    s.conversations.push(mk("m-commented-older", "Yesterday sync", Some(now + chrono::Duration::days(6)), Some(now - chrono::Duration::days(1))));
    s.conversations.push(mk("m-commented-recent", "Morning triage", None, Some(now - chrono::Duration::hours(2))));
    s.conversations.push(mk("m-soon-2", "Starting in 14m", Some(now + chrono::Duration::minutes(14)), None));
    s.conversations.push(mk("m-soon-1", "Starting in 10m", Some(now + chrono::Duration::minutes(10)), None));
    s.conversations.push(mk("m-live", "Live incident bridge", Some(now + chrono::Duration::minutes(30)), None));

    let mut h = Harness::with(s);
    h.run("sidebar.toggleSection", json!({"section": "meetings"}));
    // Mark `m-live` as having an active call.
    h.session.apply(ProviderEvent::MessagePosted {
        message: Message {
            id: MessageId::new("sys-live-1"),
            conversation: ConversationId::new("m-live"),
            author: other.clone(),
            sent: now,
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
            call_event: Some(CallEvent::Started { call_id: Some("c1".into()), call_type: Some("meeting".into()), initiator: Some(other) }),
        },
        client_ref: None,
    });

    // Sidebar keeps only the single next empty upcoming meeting within 15m (`m-soon-1`), never
    // flooding ahead of commented meetings with `m-soon-2`, `m-tomorrow`, `m-next-week`, or `m-past-empty`.
    let v = h.view();
    let sidebar_ids: Vec<&str> =
        v.sidebar.sections.iter().find(|sec| sec.id == "meetings").expect("meetings section").rows.iter().map(|r| r.conversation.as_str()).collect();
    assert_eq!(sidebar_ids, vec!["m-live", "m-soon-1", "m-commented-recent", "m-commented-older"], "sidebar meetings order");

    // Meetings browser still lists every meeting, with commented meetings ahead of empty future/past ones.
    h.run("browse.open", json!({"kind": "meetings"}));
    let browser_ids: Vec<String> = h.view().browser.expect("browser").rows.into_iter().map(|r| r.conversation.to_string()).collect();
    assert_eq!(
        browser_ids,
        vec!["m-live", "m-soon-1", "m-soon-2", "m-commented-recent", "m-commented-older", "m-tomorrow", "m-next-week", "m-past-empty"],
        "browser meetings order"
    );
}

#[test]
fn hiding_or_removing_an_upcoming_meeting_takes_it_out_of_the_sidebar_until_a_new_message_arrives() {
    let mut s = Scenario::load("new-user").unwrap();
    let now = s.now;
    let other = s.people.iter().find(|p| p.id != s.me).unwrap().id.clone();
    let upcoming = ConversationId::new("19:meeting_soon@thread.v2");
    let recurring = ConversationId::new("19:meeting_recurring@thread.v2");
    let mk = |id: &ConversationId, name: &str, meeting_at: chrono::DateTime<chrono::Utc>, last_activity: Option<chrono::DateTime<chrono::Utc>>| {
        hallway_model::Conversation {
            id: id.clone(),
            kind: hallway_model::ConversationKind::Group,
            name: Some(name.into()),
            members: vec![s.me.clone(), other.clone()],
            last_read: None,
            muted: false,
            last_activity,
            last_read_at: None,
            meeting_url: Some(format!("https://teams.microsoft.com/l/meetup-join/{id}/0")),
            meeting_at: Some(meeting_at),
            primary: false,
            meeting: true,
            last_message: None,
        }
    };
    s.conversations.push(mk(&upcoming, "Starting soon sync", now + chrono::Duration::minutes(10), None));
    s.conversations.push(mk(&recurring, "Weekly standup", now + chrono::Duration::days(3), Some(now - chrono::Duration::hours(2))));

    let mut h = Harness::with(s);
    h.run("sidebar.toggleSection", json!({"section": "meetings"}));
    let in_meetings = |h: &Harness, id: &ConversationId| h.view().sidebar.sections.iter().flat_map(|sec| &sec.rows).any(|r| &r.conversation == id);
    assert!(in_meetings(&h, &upcoming) && in_meetings(&h, &recurring), "imminent empty meeting and commented recurring meeting start in the sidebar");

    // Tapping `x` (`sidebar.remove`) removes an imminent messageless meeting immediately.
    h.run("sidebar.remove", json!({"conversation": upcoming}));
    assert!(!in_meetings(&h, &upcoming), "sidebar.remove hides an upcoming meeting despite future meeting_at");

    // Opening a recurring meeting and clicking Hide in the header (`chat.hide`) removes it and switches away.
    h.open(recurring.as_str());
    h.run("chat.hide", json!({"conversation": recurring}));
    assert!(!in_meetings(&h, &recurring), "chat.hide removes a recurring meeting despite future meeting_at");
    assert!(h.view().timeline.is_some_and(|t| t.conversation != recurring), "hiding the open meeting selects another conversation");

    // A genuinely new message sent after hiding brings the meeting back into the sidebar.
    h.session.apply(ProviderEvent::MessagePosted {
        message: Message {
            id: MessageId::new("m-after-hide"),
            conversation: upcoming.clone(),
            author: other,
            sent: now + chrono::Duration::minutes(5),
            body: "Agenda is posted".into(),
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
        },
        client_ref: None,
    });
    assert!(in_meetings(&h, &upcoming), "a new message brings a hidden meeting back");
}

#[test]
fn unread_meeting_comments_surface_above_empty_upcoming_meetings_and_notify() {
    let mut s = Scenario::load("new-user").unwrap();
    let now = s.now;
    let other = s.people.iter().find(|p| p.id != s.me).unwrap().id.clone();
    let mk = |id: &str, name: &str, meeting_at: Option<chrono::DateTime<chrono::Utc>>, last_activity: Option<chrono::DateTime<chrono::Utc>>| {
        hallway_model::Conversation {
            id: ConversationId::new(id),
            kind: hallway_model::ConversationKind::Group,
            name: Some(name.into()),
            members: vec![s.me.clone(), other.clone()],
            last_read: None,
            muted: false,
            last_activity,
            last_read_at: last_activity,
            meeting_url: Some(format!("https://teams.microsoft.com/l/meetup-join/{id}/0")),
            meeting_at,
            primary: false,
            meeting: true,
            last_message: None,
        }
    };
    s.conversations.push(mk("m-tomorrow", "Tomorrow planning", Some(now + chrono::Duration::days(1)), None));
    s.conversations.push(mk("m-soon", "Next in 10m", Some(now + chrono::Duration::minutes(10)), None));
    s.conversations.push(mk("m-recurring", "Weekly standup", Some(now + chrono::Duration::days(7)), None));
    s.conversations.push(mk("m-read-recent", "Earlier review", Some(now - chrono::Duration::hours(3)), Some(now - chrono::Duration::hours(2))));

    let mut h = Harness::with(s);
    // Keep Meetings collapsed initially: empty scheduled meetings and read meetings stay tucked away.
    let collapsed_rows = |h: &Harness| {
        h.view()
            .sidebar
            .sections
            .into_iter()
            .find(|sec| sec.id == "meetings")
            .map(|sec| sec.rows.into_iter().map(|r| r.conversation.to_string()).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    assert!(collapsed_rows(&h).is_empty(), "empty and read meetings stay hidden while collapsed");

    // A comment arrives in the recurring meeting without an @mention.
    h.session.apply(ProviderEvent::MessagePosted {
        message: Message {
            id: MessageId::new("m-comment-1"),
            conversation: ConversationId::new("m-recurring"),
            author: other.clone(),
            sent: now + chrono::Duration::minutes(2),
            body: "Dropped the slides in the chat".into(),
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
        },
        client_ref: None,
    });
    let notes = h.session.take_notifications();
    assert_eq!(notes.len(), 1, "unmuted meeting comment notifies even without an @mention");
    assert_eq!(notes[0].conversation.as_str(), "m-recurring");
    assert_eq!(collapsed_rows(&h), vec!["m-recurring"], "unread meeting pops up while collapsed");

    // Expanding Meetings shows unread first, then the single next imminent empty meeting (within 15m),
    // then recent commented meetings — leaving tomorrow's empty calendar entry out of the sidebar.
    h.run("sidebar.toggleSection", json!({"section": "meetings"}));
    let expanded_ids: Vec<String> = h
        .view()
        .sidebar
        .sections
        .into_iter()
        .find(|sec| sec.id == "meetings")
        .unwrap()
        .rows
        .into_iter()
        .map(|r| r.conversation.to_string())
        .collect();
    assert_eq!(expanded_ids, vec!["m-recurring", "m-soon", "m-read-recent"]);

    // Muting a meeting stops notifications for subsequent comments.
    h.run("sidebar.mute", json!({"conversation": "m-recurring", "muted": true}));
    h.session.apply(ProviderEvent::MessagePosted {
        message: Message {
            id: MessageId::new("m-comment-2"),
            conversation: ConversationId::new("m-recurring"),
            author: other,
            sent: now + chrono::Duration::minutes(3),
            body: "Another note".into(),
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
        },
        client_ref: None,
    });
    assert!(h.session.take_notifications().is_empty(), "muted meeting suppresses comment notifications");
}
