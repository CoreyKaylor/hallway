use hallway_engine::{Focus, TimelineRow};
use serde_json::json;

use crate::support::{Harness, unread_of};

#[test]
fn opening_a_conversation_marks_it_read_and_places_the_new_line() {
    let mut h = Harness::new("busy-org");
    let target = h
        .view()
        .sidebar
        .sections
        .iter()
        .flat_map(|s| s.rows.clone())
        .find(|r| r.unread > 1 && !r.selected)
        .map(|r| r.conversation.to_string())
        .unwrap();
    h.open(&target);
    let v = h.view();
    assert_eq!(unread_of(&v, &target), 0);
    let rows = &v.timeline.unwrap().rows;
    let new_at = rows.iter().position(|r| matches!(r, TimelineRow::New { .. } | TimelineRow::Day { new: true, .. })).expect("a New line");
    let rules = rows.windows(2).filter(|w| matches!(w[0], TimelineRow::Day { .. }) && matches!(w[1], TimelineRow::New { .. })).count();
    assert_eq!(rules, 0, "a New line on a day's first message shares the day's rule");
    assert!(rows.iter().skip(new_at).any(|r| matches!(r, TimelineRow::Message(_))), "messages follow the New line");
}

#[test]
fn next_unread_visits_only_unread_conversations_until_none_are_left() {
    let mut h = Harness::new("busy-org");
    let unread_before = h.view().sidebar.sections.iter().flat_map(|s| &s.rows).filter(|r| r.unread > 0 && !r.muted).count();
    assert!(unread_before > 3);
    let mut visits = 0;
    while h.try_run("nav.nextUnread", json!({})).is_ok() {
        visits += 1;
        assert!(visits <= unread_before, "nextUnread must not loop");
    }
    assert_eq!(visits, unread_before);
    let left = h.view().sidebar.sections.iter().flat_map(|s| &s.rows).filter(|r| r.unread > 0 && !r.muted).count();
    assert_eq!(left, 0);
}

#[test]
fn quick_switcher_finds_by_partial_name_and_opens_it() {
    let mut h = Harness::new("busy-org");
    h.run("nav.quickSwitch", json!({}));
    assert_eq!(h.view().focus, Focus::QuickSwitcher);
    h.run("quickSwitch.setQuery", json!({"query": "incid"}));
    let results = h.view().quick_switcher.unwrap().results;
    assert!(!results.is_empty());
    assert!(results.iter().all(|r| r.label.contains("incid") || r.detail.as_deref().unwrap_or("").to_lowercase().contains("incid")));
    let chosen = results[0].conversation.clone();
    h.run("quickSwitch.accept", json!({}));
    let v = h.view();
    assert!(v.quick_switcher.is_none());
    assert_eq!(v.timeline.unwrap().conversation, chosen);
    assert_eq!(v.focus, Focus::Composer);
}

#[test]
fn switcher_with_no_match_says_so() {
    let mut h = Harness::new("new-user");
    h.run("nav.quickSwitch", json!({"query": "zzzzqqq"}));
    let sw = h.view().quick_switcher.unwrap();
    assert!(sw.results.is_empty());
    assert!(sw.empty.is_some());
}

#[test]
fn unknown_commands_and_bad_params_change_nothing() {
    let mut h = Harness::new("new-user");
    let before = h.session.revision();
    let err = h.try_run("nav.selekt", json!({})).unwrap_err();
    assert!(err.contains("did you mean"));
    assert!(h.try_run("nav.select", json!({"conversation": 5})).is_err());
    assert!(h.try_run("nav.select", json!({"conversation": "nope"})).is_err());
    assert_eq!(h.session.revision(), before);
}

#[test]
fn journal_replays_to_the_same_view() {
    let mut a = Harness::new("busy-org");
    a.run("nav.nextUnread", json!({}));
    a.run("nav.quickSwitch", json!({"query": "design"}));
    a.run("quickSwitch.accept", json!({}));
    // Reaction picker workflow (prerequisites react.pick / picker.setQuery must be journaled).
    a.run("timeline.move", json!({"delta": -1}));
    a.run("react.pick", json!({}));
    a.run("picker.setQuery", json!({"query": "rocket"}));
    a.run("picker.accept", json!({}));
    // Status modal workflow (status.open / status.setDraft / status.usePreset must be journaled).
    a.run("status.open", json!({}));
    a.run("status.setDraft", json!({"text": "Deep focus"}));
    a.run("status.usePreset", json!({"index": 0}));
    a.run("status.close", json!({}));
    // Composer cursor movement with multi-step delta must replay to identical text.
    a.run("composer.setText", json!({"text": "hello world"}));
    a.run("composer.moveCursor", json!({"delta": -5, "unit": "char"}));
    a.run("composer.insert", json!({"text": "brave "}));
    a.run("composer.send", json!({}));
    let mut b = Harness::new("busy-org");
    for e in a.session.journal(false) {
        b.run(&e.command, e.params);
    }
    let (va, vb) = (serde_json::to_value(a.view()).unwrap(), serde_json::to_value(b.view()).unwrap());
    assert_eq!(va, vb);
}

#[test]
fn redacted_journal_hides_text_but_keeps_commands() {
    let mut h = Harness::new("new-user");
    h.run("composer.setText", json!({"text": "secret plans", "extra": "unknown-secret"}));
    let secret_b64 = "VE9QX1NFQ1JFVF9LRVk="; // "TOP_SECRET_KEY"
    h.run("chat.sendFile", json!({"name": "id_rsa", "data": secret_b64, "text": "private caption"}));
    let people =
        h.provider.scenario().people.iter().filter(|p| p.id != h.provider.scenario().me).take(1).map(|p| p.id.to_string()).collect::<Vec<_>>();
    h.run("chat.start", json!({"people": people}));

    // Even unredacted journals must never retain uploaded file bytes.
    let raw = serde_json::to_string(&h.session.journal(false)).unwrap();
    assert!(!raw.contains(secret_b64), "unredacted journal leaked file bytes: {raw}");

    let j = h.session.journal(true);
    let text = serde_json::to_string(&j).unwrap();
    assert!(!text.contains("secret plans"));
    assert!(!text.contains("unknown-secret"), "unknown extra keys must be redacted");
    assert!(!text.contains("id_rsa"), "file name must be redacted");
    assert!(!text.contains("private caption"), "caption must be redacted");
    assert!(!text.contains(secret_b64), "file bytes must never appear");
    if let Some(pid) = people.first() {
        assert!(!text.contains(pid), "people array entries must be redacted: {text}");
    }
    assert!(text.contains("composer.setText"));
    assert!(text.contains("chat.sendFile"));
}

#[test]
fn searching_chats_by_name_puts_the_person_first_and_groups_the_rest() {
    use hallway_model::ConversationKind;
    let mut h = Harness::new("busy-org");
    let s = h.provider.scenario().clone();
    // Someone with a one-to-one chat who is also in group chats.
    let (person, dm) = s
        .conversations
        .iter()
        .filter(|c| matches!(c.kind, ConversationKind::Direct))
        .filter_map(|c| c.members.iter().find(|m| **m != s.me).map(|p| (p.clone(), c.id.clone())))
        .find(|(p, _)| s.conversations.iter().any(|c| matches!(c.kind, ConversationKind::Group) && c.members.contains(p)))
        .expect("busy-org has such a person");
    let name = s.people.iter().find(|p| p.id == person).unwrap().display_name.clone();
    h.run("browse.open", json!({"kind": "chats"}));
    h.run("browse.setQuery", json!({"query": name.split_whitespace().next().unwrap()}));
    let b = h.view().browser.unwrap();
    assert_eq!(b.groups.first().map(|g| g.label.as_str()), Some("People"), "people first: {:?}", b.groups);
    assert!(b.groups.iter().any(|g| g.label == "Group chats"), "the chats they're in follow, as a group");
    assert_eq!(b.rows[0].conversation, dm, "their own chat is the first result");
    assert_eq!(b.rows[0].group.as_deref(), Some("People"), "a heading starts each group");
    // Tab jumps to the next group.
    let next = b.groups[1].start;
    h.run("browse.group", json!({"delta": 1}));
    assert!(h.view().browser.unwrap().rows.iter().any(|r| r.selected && r.group.is_some()), "the cursor is on the next group's first row");
    assert_eq!(h.view().browser.unwrap().groups.iter().position(|g| g.current), Some(1), "{next}");
    h.run("browse.group", json!({"delta": -1}));
    assert!(h.view().browser.unwrap().rows[0].selected, "and back");
}

#[test]
fn someone_never_chatted_with_is_found_by_name_and_a_chat_with_them_starts_there() {
    use hallway_model::ConversationKind;
    let mut h = Harness::new("busy-org");
    let s = h.provider.scenario().clone();
    let with_chat: Vec<_> = s.conversations.iter().filter(|c| matches!(c.kind, ConversationKind::Direct)).flat_map(|c| c.members.clone()).collect();
    let stranger = s.people.iter().find(|p| p.id != s.me && !with_chat.contains(&p.id)).expect("someone without a one-to-one chat").clone();
    let first = stranger.display_name.split_whitespace().next().unwrap().to_string();
    h.run("nav.quickSwitch", json!({}));
    h.run("quickSwitch.setQuery", json!({"query": first}));
    let sw = h.view().quick_switcher.unwrap();
    let i = sw.results.iter().position(|r| r.person.as_ref() == Some(&stranger.id)).expect("offered by name");
    assert_eq!(sw.results[i].detail.as_deref(), Some("Start a chat"));
    let people = sw.groups.iter().find(|g| g.label == "People").expect("under People");
    assert!((people.start..people.start + people.count).contains(&i));

    h.run("quickSwitch.accept", json!({"index": i}));
    let v = h.view();
    let open = v.timeline.expect("the new chat opens").conversation;
    let chat = h.provider.scenario().conversations.iter().find(|c| c.id == open).unwrap().clone();
    assert!(matches!(chat.kind, ConversationKind::Direct) && chat.members.contains(&stranger.id), "a one-to-one chat with them");
    assert_eq!(v.focus, Focus::Composer, "ready to write");

    // Asked again, the same chat opens: no second one.
    let count = h.provider.scenario().conversations.len();
    h.run("chat.start", json!({"people": [stranger.id]}));
    assert_eq!(h.view().timeline.unwrap().conversation, open);
    assert_eq!(h.provider.scenario().conversations.len(), count);
}

#[test]
fn picking_multiple_people_in_quick_switcher_starts_a_group_chat() {
    use hallway_model::ConversationKind;
    let mut h = Harness::new("busy-org");
    let s = h.provider.scenario().clone();
    let others: Vec<_> = s.people.iter().filter(|p| p.id != s.me).take(2).cloned().collect();
    assert_eq!(others.len(), 2);

    h.run("nav.quickSwitch", json!({}));
    h.run("quickSwitch.setQuery", json!({"query": others[0].display_name}));
    let sw = h.view().quick_switcher.unwrap();
    let first_idx = sw.results.iter().position(|r| r.pickable.as_ref() == Some(&others[0].id)).expect("first person pickable");
    h.run("quickSwitch.pick", json!({"index": first_idx}));

    let sw = h.view().quick_switcher.unwrap();
    assert_eq!(sw.picked.len(), 1);
    assert_eq!(sw.picked[0].id, others[0].id);
    assert!(sw.query.is_empty(), "query clears ready for the next name");
    assert!(sw.results.iter().all(|r| r.pickable.as_ref() != Some(&others[0].id)), "already-picked person is hidden");

    // In picking mode, typing the second person and accepting adds them to the list.
    h.run("quickSwitch.setQuery", json!({"query": others[1].display_name}));
    let sw = h.view().quick_switcher.unwrap();
    let second_idx = sw.results.iter().position(|r| r.pickable.as_ref() == Some(&others[1].id)).expect("second person offered");
    h.run("quickSwitch.accept", json!({"index": second_idx}));
    assert_eq!(h.view().quick_switcher.unwrap().picked.len(), 2);

    // Unpick and re-pick verifies chip removal.
    h.run("quickSwitch.unpick", json!({"person": others[1].id}));
    assert_eq!(h.view().quick_switcher.unwrap().picked.len(), 1);
    h.run("quickSwitch.pick", json!({"person": others[1].id}));
    assert_eq!(h.view().quick_switcher.unwrap().picked.len(), 2);

    // Accepting with an empty query starts the group chat.
    h.run("quickSwitch.accept", json!({}));
    let v = h.view();
    assert!(v.quick_switcher.is_none());
    let open = v.timeline.expect("the new group chat opens").conversation;
    let chat = h.provider.scenario().conversations.iter().find(|c| c.id == open).unwrap().clone();
    assert!(matches!(chat.kind, ConversationKind::Group));
    assert!(chat.members.contains(&others[0].id) && chat.members.contains(&others[1].id));
    assert_eq!(v.focus, Focus::Composer);
}
