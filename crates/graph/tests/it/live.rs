//! Without live updates: checks of the open conversation, the chat list and loaded channels,
//! at a pace that follows how lively the conversation is and how present the person is.
//!
//! Provenance: synthetic Graph JSON in the shapes Microsoft documents, as in main.rs.

use chrono::Duration;
use hallway_http::{Method, Response, Scripted};
use serde_json::json;

use super::{Run, bodies, row, tenant, tokens};

/// Requests that check the group chat for changes (not its first load).
fn checks(r: &Run) -> usize {
    r.requests_to("/chats/c-group/messages").iter().filter(|q| q.url.contains("lastModifiedDateTime")).count()
}

/// Let `minutes` pass in five-second steps, as the apps' idle ticks do.
fn wait(r: &mut Run, minutes: i64) {
    for _ in 0..minutes * 12 {
        r.clock.advance(Duration::seconds(5));
        r.settle();
    }
}

fn message(id: &str, at: &str, author: &str, text: &str) -> serde_json::Value {
    json!({"id": id, "messageType": "message", "createdDateTime": at, "lastModifiedDateTime": at,
           "from": {"user": {"id": author, "displayName": "Bo Lindqvist"}},
           "body": {"contentType": "text", "content": text}})
}

fn with_group_open(transport: Scripted) -> Run {
    let mut r = Run::new(transport.on(Method::Post, "markChatReadForUser", 204, ""), Some(tokens(600)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r
}

#[test]
fn a_lively_open_chat_is_checked_more_often_than_a_quiet_one_and_a_hidden_window_least() {
    // The check after the newest message (15:00) finds one at 15:30:20.
    let found = json!({"value": [message("g4", "2026-11-24T15:30:20Z", "u-bo", "Kiln is hot")]});
    let mut r = with_group_open(tenant().once(
        Method::Get,
        "lastModifiedDateTime%20gt%202026-11-24T15:00:00.000Z",
        Ok(Response::new(200, found.to_string())),
    ));
    let start = checks(&r);
    wait(&mut r, 2);
    let lively = checks(&r) - start;
    assert!(bodies(&r.view()).iter().any(|b| b == "Kiln is hot"), "what a check finds shows");

    // Ten quiet minutes later, with the person still there.
    wait(&mut r, 10);
    r.run("focus.set", json!({"pane": "timeline"}));
    let before = checks(&r);
    wait(&mut r, 2);
    let quiet = checks(&r) - before;

    r.run("app.window", json!({"visible": false}));
    let before = checks(&r);
    wait(&mut r, 2);
    let hidden = checks(&r) - before;

    assert!(lively > quiet && quiet > hidden, "lively {lively}, quiet {quiet}, hidden {hidden}");
}

#[test]
fn a_message_found_once_is_reported_once_and_a_deletion_changes_it() {
    let deleted = json!({"value": [{"id": "g3", "messageType": "message", "createdDateTime": "2026-11-24T15:00:00Z",
        "lastModifiedDateTime": "2026-11-24T15:30:30Z", "deletedDateTime": "2026-11-24T15:30:30Z",
        "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}}, "body": {"contentType": "html", "content": ""}}]});
    // Opening a chat loaded earlier checks it at once.
    let transport = tenant()
        // After the deletion, nothing has changed since.
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:30:30.000Z", 200, r#"{"value": []}"#)
        .once(Method::Get, "lastModifiedDateTime%20gt", Ok(Response::new(200, deleted.to_string())));
    let mut r = with_group_open(transport);
    wait(&mut r, 1);
    assert!(!bodies(&r.view()).iter().any(|b| b.contains("Thursday")), "the deleted message no longer reads as it did");
    // Later checks answer with what is already shown: nothing changes, nothing is unread.
    wait(&mut r, 2);
    assert_eq!(row(&r.view(), "c-group").map(|x| x.unread), Some(0));
}

/// The chat list with the 1:1 chat's newest message at `dm_at`.
fn chat_list(dm_at: &str) -> String {
    json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": "u-me", "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": dm_at},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}},
        {"id": "c-group", "chatType": "group", "topic": "Kiln schedule", "members": [
            {"userId": "u-me", "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"},
            {"userId": "u-ama", "displayName": "Ama Serwaa"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T15:00:00Z"},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:00:00Z"}}
    ]})
    .to_string()
}

#[test]
fn a_new_message_in_another_chat_comes_in_with_the_chat_list() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    let dm = json!({"value": [message("d1", "2026-11-24T15:30:40Z", "u-bo", "Got a minute?")]});
    // Answers are taken newest-added first: the snapshot's list, then the check's.
    let transport = tenant()
        .once(Method::Get, "/chats/c-dm/messages?$top", Ok(Response::new(200, dm.to_string())))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T15:30:40Z"))))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))));
    let mut r = with_group_open(transport);
    assert_eq!(row(&r.view(), "c-dm").map(|x| x.unread), Some(0));
    assert!(r.session.take_notifications().is_empty(), "the unread group chat was there at the start: no notification");
    wait(&mut r, 1);
    assert!(row(&r.view(), "c-dm").is_some_and(|x| x.unread > 0), "the 1:1 chat is unread with its new message");
    let shown = r.session.take_notifications();
    assert!(shown.len() == 1 && shown[0].conversation.as_str() == "c-dm" && shown[0].body == "Got a minute?", "{shown:?}");
    wait(&mut r, 2);
    assert!(r.session.take_notifications().is_empty(), "once, not at every check");
}

#[test]
fn a_chat_read_earlier_loads_again_when_its_newest_message_moves() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    let earlier = json!({"value": [message("d0", "2026-11-24T09:00:00Z", "u-bo", "Morning")]});
    let later =
        json!({"value": [message("d1", "2026-11-24T15:30:40Z", "u-bo", "Got a minute?"), message("d0", "2026-11-24T09:00:00Z", "u-bo", "Morning")]});
    let transport = tenant()
        .once(Method::Get, "/chats/c-dm/messages?$top", Ok(Response::new(200, later.to_string())))
        .once(Method::Get, "/chats/c-dm/messages?$top", Ok(Response::new(200, earlier.to_string())))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T15:30:40Z"))))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))));
    let mut r = with_group_open(transport);
    r.run("nav.select", json!({"conversation": "c-dm"}));
    r.run("nav.select", json!({"conversation": "c-group"}));
    assert_eq!(row(&r.view(), "c-dm").map(|x| x.unread), Some(0), "read when it was open");
    wait(&mut r, 1);
    assert!(row(&r.view(), "c-dm").is_some_and(|x| x.unread > 0), "the message that moved the chat is loaded and unread");
}

#[test]
fn a_chat_graph_refuses_is_marked_there_not_retried_and_says_why_when_opened() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    let refused = r#"{"error":{"code":"Forbidden","message":"Insufficient privileges (InsufficientPrivileges)"}}"#;
    let transport = tenant()
        .instead(Method::Get, "/chats/c-dm/messages", 403, refused)
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T15:30:40Z"))))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))));
    let mut r = with_group_open(transport);
    wait(&mut r, 3);
    let asked = r.requests_to("/chats/c-dm/messages").len();
    assert_eq!(asked, 1, "asked once in the background, not again at every check");
    assert!(r.view().notice.is_none(), "a load nobody asked for doesn't take the notice line: {:?}", r.view().notice);
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let t = r.view().timeline.unwrap();
    assert!(!t.loading && t.empty.is_some_and(|e| e.contains("InsufficientPrivileges")), "opening it says why");
}

#[test]
fn a_refused_check_stops_that_conversation_only() {
    let refused = Response::new(404, r#"{"error":{"code":"NotFound","message":"gone"}}"#);
    let mut r = with_group_open(tenant().once(Method::Get, "lastModifiedDateTime%20gt", Ok(refused)));
    let (checked, listed) = (checks(&r), r.requests_to("/me/chats?").len());
    wait(&mut r, 2);
    assert_eq!(checks(&r), checked, "the refused chat isn't checked again");
    assert!(r.requests_to("/me/chats?").len() - listed >= 3, "the rest keep their pace");
}

#[test]
fn when_graph_asks_to_wait_checks_slow_down() {
    let busy = Response::new(429, r#"{"error":{"code":"TooManyRequests","message":"slow down"}}"#).with_header("Retry-After", "1");
    let mut calm = with_group_open(tenant());
    let mut slowed = with_group_open(tenant().once(Method::Get, "lastModifiedDateTime%20gt", Ok(busy)));
    for r in [&mut calm, &mut slowed] {
        wait(r, 1);
    }
    let (a, b) = (checks(&calm), checks(&slowed));
    wait(&mut calm, 5);
    wait(&mut slowed, 5);
    assert!(checks(&slowed) - b < checks(&calm) - a, "fewer checks after Graph said it was busy");
}

#[test]
fn multipage_check_burst_follows_next_link_and_recovers_if_interrupted() {
    let page2_url = "https://graph.microsoft.com/v1.0/chats/c-group/messages?$skiptoken=burst-p2";
    let page1 = json!({
        "value": [message("g5", "2026-11-24T15:32:00Z", "u-bo", "Newest after sleep")],
        "@odata.nextLink": page2_url
    });
    let page2 = json!({
        "value": [message("g4", "2026-11-24T15:31:00Z", "u-bo", "Older burst message")]
    });

    // First attempt: page 2 fails (500), so `since` must stay at 15:00:00Z.
    // Second attempt: both pages succeed, delivering both messages and advancing `since` to 15:32:00Z.
    let transport = tenant()
        .instead(Method::Get, "$skiptoken=burst-p2", 200, &page2.to_string())
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:00:00.000Z", 200, &page1.to_string())
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:32:00.000Z", 200, r#"{"value": []}"#)
        .once(Method::Get, "$skiptoken=burst-p2", Ok(Response::new(500, r#"{"error":{"code":"InternalServerError","message":"transient"}}"#)));
    let mut r = with_group_open(transport);

    // First check runs on opening the already-loaded unread chat: page 1 arrives, page 2 fails ->
    // `g5` shows, `g4` not yet, and `since` must not advance past `g4`.
    let shown = bodies(&r.view());
    assert!(shown.iter().any(|b| b == "Newest after sleep"), "page 1 message arrived: {shown:?}");
    assert!(!shown.iter().any(|b| b == "Older burst message"), "page 2 failed on first try");

    // After the 60s failure backoff, retry still queries from 15:00:00Z and recovers `g4`, then
    // advances `since` to 15:32:00Z for subsequent checks.
    wait(&mut r, 2);
    let shown = bodies(&r.view());
    assert!(shown.iter().any(|b| b == "Older burst message"), "page 2 message recovered on retry: {shown:?}");
    assert!(
        r.requests_to("/chats/c-group/messages").iter().any(|q| q.url.contains("lastModifiedDateTime%20gt%202026-11-24T15:32:00.000Z")),
        "since advances to 15:32:00Z once pagination completes"
    );
}

#[test]
fn repeating_next_link_in_check_stops_without_looping() {
    let loop_url = "https://graph.microsoft.com/v1.0/chats/c-group/messages?$skiptoken=same";
    let looping = json!({
        "value": [message("g5", "2026-11-24T15:32:00Z", "u-bo", "Loop page")],
        "@odata.nextLink": loop_url
    });
    let transport = tenant()
        .instead(Method::Get, "$skiptoken=same", 200, &looping.to_string())
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:00:00.000Z", 200, &looping.to_string())
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:32:00.000Z", 200, r#"{"value": []}"#);
    let mut r = with_group_open(transport);
    wait(&mut r, 1);
    let followups = r.requests_to("$skiptoken=same").len();
    assert_eq!(followups, 1, "repeating nextLink is followed at most once: {followups}");
}

#[test]
fn presence_polling_pauses_when_window_is_hidden_and_read_marker_changes_do_not_recheck_open_chat() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    // Same message timestamp on c-group (15:00:00Z), only read marker moved forward.
    let read_only_move = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": "u-me", "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z"},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}},
        {"id": "c-group", "chatType": "group", "topic": "Kiln schedule", "members": [
            {"userId": "u-me", "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"},
            {"userId": "u-ama", "displayName": "Ama Serwaa"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T15:00:00Z"},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}}
    ]})
    .to_string();
    let transport = tenant().once(Method::Get, lists, Ok(Response::new(200, read_only_move))).once(
        Method::Get,
        lists,
        Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))),
    );
    let mut r = with_group_open(transport);

    // Hide the window -> Activity::Away pauses presence polling completely.
    r.run("app.window", json!({"visible": false}));
    let presence_before = r.requests_to("getPresencesByUserId").len();
    let checks_before = checks(&r);
    wait(&mut r, 3);
    assert_eq!(r.requests_to("getPresencesByUserId").len(), presence_before, "Away pauses presence polling");
    assert_eq!(checks(&r), checks_before, "read-marker-only chat list change does not re-check open chat");
}
