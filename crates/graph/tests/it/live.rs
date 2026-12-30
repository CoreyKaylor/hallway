//! Without a live relay: zero periodic background Teams API polling timers, debounced on-open
//! refresh when switching to a loaded conversation, and full on-demand refresh via F5 (`app.sync`).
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

/// Switch away from `c-group` and back after `seconds` to exercise debounced on-open refresh.
fn reopen_group(r: &mut Run, seconds: i64) {
    r.run("nav.select", json!({"conversation": "c-dm"}));
    r.clock.advance(Duration::seconds(seconds));
    r.run("nav.select", json!({"conversation": "c-group"}));
}

#[test]
fn no_background_polling_runs_on_idle_ticks_and_opening_refreshes_with_debounce() {
    let found = json!({"value": [message("g4", "2026-11-24T15:30:20Z", "u-bo", "Kiln is hot")]});
    let mut r = with_group_open(tenant().once(
        Method::Get,
        "lastModifiedDateTime%20gt%202026-11-24T15:00:00.000Z",
        Ok(Response::new(200, found.to_string())),
    ));
    let checks_start = checks(&r);
    let chats_start = r.requests_to("/me/chats?").len();
    let presence_start = r.requests_to("getPresencesByUserId").len();

    // Waiting 10 minutes across Active, Idle, and Away triggers ZERO background Teams API polls.
    wait(&mut r, 5);
    r.run("app.window", json!({"focused": false}));
    wait(&mut r, 3);
    r.run("app.window", json!({"visible": false}));
    wait(&mut r, 2);
    assert_eq!(checks(&r), checks_start, "no background open-chat polling");
    assert_eq!(r.requests_to("/me/chats?").len(), chats_start, "no background chat-list polling");
    assert_eq!(r.requests_to("getPresencesByUserId").len(), presence_start, "no background presence polling");

    // Reopening the loaded chat after >=15s runs ONE debounced check and delivers the new message.
    r.run("app.window", json!({"visible": true, "focused": true}));
    reopen_group(&mut r, 1);
    assert_eq!(checks(&r), checks_start + 1, "reopening after >15s runs one debounced check");
    assert!(bodies(&r.view()).iter().any(|b| b == "Kiln is hot"), "what the on-open check found shows");

    // Switching away and back within the 15s debounce skips redundant GETs.
    let after_first = checks(&r);
    reopen_group(&mut r, 5);
    assert_eq!(checks(&r), after_first, "reopening within 15s debounce skips redundant check");

    // Manual F5 (`app.sync`) reloads the open conversation and chat list on demand.
    let loads_before_f5 = r.requests_to("/chats/c-group/messages").len();
    r.run("app.sync", json!({}));
    assert!(r.requests_to("/chats/c-group/messages").len() > loads_before_f5, "F5 refreshes the open conversation");
    assert!(r.requests_to("/me/chats?").len() > chats_start, "F5 refreshes the chat list");
}

#[test]
fn a_message_found_once_is_reported_once_and_a_deletion_changes_it() {
    let deleted = json!({"value": [{"id": "g3", "messageType": "message", "createdDateTime": "2026-11-24T15:00:00Z",
        "lastModifiedDateTime": "2026-11-24T15:30:30Z", "deletedDateTime": "2026-11-24T15:30:30Z",
        "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}}, "body": {"contentType": "html", "content": ""}}]});
    let transport = tenant()
        // After the deletion, nothing has changed since.
        .instead(Method::Get, "lastModifiedDateTime%20gt%202026-11-24T15:30:30.000Z", 200, r#"{"value": []}"#)
        .once(Method::Get, "lastModifiedDateTime%20gt", Ok(Response::new(200, deleted.to_string())));
    let mut r = with_group_open(transport);
    reopen_group(&mut r, 16);
    assert!(!bodies(&r.view()).iter().any(|b| b.contains("Thursday")), "the deleted message no longer reads as it did");
    // Later on-open checks answer with what is already shown: nothing changes, nothing is unread.
    reopen_group(&mut r, 16);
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
fn a_new_message_in_another_chat_comes_in_with_manual_sync() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    let dm = json!({"value": [message("d1", "2026-11-24T15:30:40Z", "u-bo", "Got a minute?")]});
    // Answers are taken newest-added first: the snapshot's list, then F5's list.
    let transport = tenant()
        .once(Method::Get, "/chats/c-dm/messages?$top", Ok(Response::new(200, dm.to_string())))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T15:30:40Z"))))
        .once(Method::Get, lists, Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))));
    let mut r = with_group_open(transport);
    assert_eq!(row(&r.view(), "c-dm").map(|x| x.unread), Some(0));
    assert!(r.session.take_notifications().is_empty(), "the unread group chat was there at the start: no notification");
    r.run("app.sync", json!({}));
    assert!(row(&r.view(), "c-dm").is_some_and(|x| x.unread > 0), "the 1:1 chat is unread with its new message");
    let shown = r.session.take_notifications();
    assert!(shown.len() == 1 && shown[0].conversation.as_str() == "c-dm" && shown[0].body == "Got a minute?", "{shown:?}");
    r.run("app.sync", json!({}));
    assert!(r.session.take_notifications().is_empty(), "once, not on every refresh");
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
    r.run("app.sync", json!({}));
    assert!(row(&r.view(), "c-dm").is_some_and(|x| x.unread > 0), "the message that moved the chat is loaded and unread");
}

#[test]
fn a_chat_graph_refuses_is_marked_there_not_retried_and_says_why_when_opened() {
    let lists = "/me/chats?$expand=members,lastMessagePreview";
    let refused = r#"{"error":{"code":"Forbidden","message":"Insufficient privileges (InsufficientPrivileges)"}}"#;
    let transport =
        tenant().instead(Method::Get, "/chats/c-dm/messages", 403, refused).instead(Method::Get, lists, 200, &chat_list("2026-11-24T15:30:40Z"));
    let mut r = with_group_open(transport);
    let asked = r.requests_to("/chats/c-dm/messages").len();
    assert_eq!(asked, 1, "asked once in the background, not retried");
    assert!(r.view().notice.is_none(), "a load nobody asked for doesn't take the notice line: {:?}", r.view().notice);
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let t = r.view().timeline.unwrap();
    assert!(!t.loading && t.empty.is_some_and(|e| e.contains("InsufficientPrivileges")), "opening it says why");
}

#[test]
fn a_refused_check_stops_that_conversation_only() {
    let refused = Response::new(404, r#"{"error":{"code":"NotFound","message":"gone"}}"#);
    let mut r = with_group_open(tenant().once(Method::Get, "lastModifiedDateTime%20gt", Ok(refused)));
    // First debounced reopen hits 404 -> marks c-group refused and removes it from loaded checks.
    reopen_group(&mut r, 16);
    let after_refusal = checks(&r);
    // Subsequent reopens do NOT re-check the refused chat, while c-dm still refreshes normally.
    let dm_before = r.requests_to("/chats/c-dm/messages").len();
    reopen_group(&mut r, 16);
    assert_eq!(checks(&r), after_refusal, "the refused chat isn't checked again");
    assert!(r.requests_to("/chats/c-dm/messages").len() > dm_before, "other conversations still refresh on open");
}

#[test]
fn when_graph_asks_to_wait_open_debounce_widens() {
    let busy = Response::new(429, r#"{"error":{"code":"TooManyRequests","message":"slow down"}}"#).with_header("Retry-After", "1");
    let mut r = with_group_open(tenant().once(Method::Get, "lastModifiedDateTime%20gt", Ok(busy)));
    // First debounced reopen triggers 429 -> slow_down() doubles open debounce from 15s to 30s.
    reopen_group(&mut r, 16);
    // Let the 1s Retry-After retry settle before measuring the throttled debounce window.
    r.clock.advance(Duration::seconds(2));
    r.settle();
    let after_429 = checks(&r);
    // Reopening after 20s (< 30s throttled debounce) is skipped.
    reopen_group(&mut r, 20);
    assert_eq!(checks(&r), after_429, "throttled debounce skips reopen at 20s");
    // Reopening after 35s (> 30s throttled debounce) proceeds.
    reopen_group(&mut r, 35);
    assert!(checks(&r) > after_429, "throttled debounce allows reopen after 30s");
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

    // First debounced reopen: page 1 arrives, page 2 fails -> `g5` shows, `g4` not yet, and
    // `since` must not advance past `g4`.
    reopen_group(&mut r, 16);
    let shown = bodies(&r.view());
    assert!(shown.iter().any(|b| b == "Newest after sleep"), "page 1 message arrived: {shown:?}");
    assert!(!shown.iter().any(|b| b == "Older burst message"), "page 2 failed on first try");

    // Next debounced reopen still queries from 15:00:00Z and recovers `g4`, advancing `since` to 15:32:00Z.
    reopen_group(&mut r, 16);
    let shown = bodies(&r.view());
    assert!(shown.iter().any(|b| b == "Older burst message"), "page 2 message recovered on retry: {shown:?}");
    reopen_group(&mut r, 16);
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
    reopen_group(&mut r, 16);
    let followups = r.requests_to("$skiptoken=same").len();
    assert_eq!(followups, 1, "repeating nextLink is followed at most once: {followups}");
}

#[test]
fn read_marker_only_chat_list_change_does_not_recheck_open_chat() {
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
    let feed = super::relay::ScriptedFeed::default();
    let clock = super::TestClock(std::sync::Arc::new(std::sync::Mutex::new(super::t0())));
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(Method::Get, lists, Ok(Response::new(200, read_only_move))).once(
        Method::Get,
        lists,
        Ok(Response::new(200, chat_list("2026-11-24T09:00:00Z"))),
    );
    let seen = transport.seen.clone();
    let mut provider = hallway_graph::GraphProvider::new(
        hallway_auth::Config::new("client-1"),
        Some(tokens(600)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(super::AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), [0x77; 32]);
    let mut session = hallway_engine::Session::new(clock);
    session.settle(&mut provider);
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);

    let checks_before =
        seen.lock().unwrap().iter().filter(|q| q.url.contains("/chats/c-group/messages") && q.url.contains("lastModifiedDateTime")).count();
    // Poke for an unknown chat triggers CheckChats, returning a read-marker-only move on c-group.
    feed.push(hallway_graph::RelayInput::Poke { conversation: "c-unknown".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);
    let checks_after =
        seen.lock().unwrap().iter().filter(|q| q.url.contains("/chats/c-group/messages") && q.url.contains("lastModifiedDateTime")).count();
    assert_eq!(checks_after, checks_before, "read-marker-only chat list change does not re-check open chat");
}

#[test]
fn presence_refreshes_on_focus_regain_conversation_switch_and_profile_open_with_debounce() {
    let bo_busy = json!({"value": [
        {"id": "u-me", "availability": "Available", "activity": "Available"},
        {"id": "u-bo", "availability": "Busy", "activity": "InACall"},
        {"id": "u-ama", "availability": "Available", "activity": "Available"}
    ]})
    .to_string();
    let bo_away = json!({"value": [
        {"id": "u-me", "availability": "Available", "activity": "Available"},
        {"id": "u-bo", "availability": "Away", "activity": "Away"},
        {"id": "u-ama", "availability": "Available", "activity": "Available"}
    ]})
    .to_string();
    let bo_profile = json!({"id": "u-bo", "displayName": "Bo Lindqvist", "jobTitle": "Kiln Master"}).to_string();
    let bo_dnd = json!({"value": [{"id": "u-bo", "availability": "DoNotDisturb", "activity": "Presenting"}]}).to_string();

    let initial_available = json!({"value": [
        {"id": "u-me", "availability": "Available", "activity": "Available"},
        {"id": "u-bo", "availability": "Available", "activity": "Available"},
        {"id": "u-ama", "availability": "Available", "activity": "Available"}
    ]})
    .to_string();
    let transport = tenant()
        .on(Method::Get, "/users/u-bo?", 200, &bo_profile)
        // LIFO for `.once`: 1st & 2nd=startup (snapshot + opening c-group), 3rd=focus (Busy),
        // 4th=conversation switch (Away), 5th=profile open (DoNotDisturb).
        .once(Method::Post, "getPresencesByUserId", Ok(Response::new(200, bo_dnd)))
        .once(Method::Post, "getPresencesByUserId", Ok(Response::new(200, bo_away)))
        .once(Method::Post, "getPresencesByUserId", Ok(Response::new(200, bo_busy)))
        .once(Method::Post, "getPresencesByUserId", Ok(Response::new(200, initial_available.clone())))
        .once(Method::Post, "getPresencesByUserId", Ok(Response::new(200, initial_available)));
    let mut r = with_group_open(transport);
    let p_start = r.requests_to("getPresencesByUserId").len();

    // 1. Sitting unfocused/away triggers ZERO background presence fetches.
    r.run("app.window", json!({"focused": false}));
    wait(&mut r, 2);
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start, "no background presence polling while unfocused");

    // 2. Regaining focus after >=60s triggers ONE batched presence fetch and updates Bo to Busy.
    r.run("app.window", json!({"focused": true}));
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start + 1, "regaining focus after staleness fetches presence once");
    assert_eq!(row(&r.view(), "c-dm").and_then(|x| x.presence), Some(hallway_model::Presence::Busy));

    // Rapid focus toggles within debounce window trigger ZERO extra presence fetches.
    r.run("app.window", json!({"focused": false}));
    r.clock.advance(Duration::seconds(10));
    r.run("app.window", json!({"focused": true}));
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start + 1, "focus regain within debounce window skips fetch");

    // 3. Switching conversations after >=30s (no live presence push) triggers ONE debounced fetch.
    r.clock.advance(Duration::seconds(35));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start + 2, "switching chats after staleness refreshes presence");
    assert_eq!(row(&r.view(), "c-dm").and_then(|x| x.presence), Some(hallway_model::Presence::Away));

    // Switching again within 30s does not refetch.
    r.clock.advance(Duration::seconds(10));
    r.run("nav.select", json!({"conversation": "c-group"}));
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start + 2, "switching chats within debounce skips fetch");

    // 4. Opening a person's profile after >=30s refreshes their presence on demand.
    r.clock.advance(Duration::seconds(35));
    r.run("profile.open", json!({"person": "u-bo"}));
    assert_eq!(r.requests_to("getPresencesByUserId").len(), p_start + 3, "opening profile after staleness refreshes presence");
    assert_eq!(row(&r.view(), "c-dm").and_then(|x| x.presence), Some(hallway_model::Presence::DoNotDisturb));
}
