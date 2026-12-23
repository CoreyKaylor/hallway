//! Editing and deleting my messages, and telling Microsoft what was read here.
//!
//! Provenance: synthetic Graph JSON in the shapes Microsoft documents, as in main.rs.

use chrono::Duration;
use hallway_http::{Method, Response, Scripted};
use serde_json::json;

use super::{Run, bodies, tenant, tokens};

fn mine(id: &str, at: &str, text: &str) -> String {
    reply(id, None, at, text)
}

/// A message I sent, as Graph answers the send: a reply names its thread's first message.
fn reply(id: &str, root: Option<&str>, at: &str, text: &str) -> String {
    json!({"id": id, "replyToId": root, "messageType": "message", "createdDateTime": at, "lastModifiedDateTime": at,
           "from": {"user": {"id": "u-me", "displayName": "Rosa Quill"}}, "body": {"contentType": "text", "content": text}})
    .to_string()
}

fn run(transport: Scripted) -> Run {
    Run::new(transport.on(Method::Post, "markChatReadForUser", 204, ""), Some(tokens(600)))
}

#[test]
fn edits_and_deletions_go_where_graph_documents_them() {
    let transport = tenant()
        .on(Method::Post, "/chats/c-group/messages", 201, &mine("g9", "2026-11-24T15:30:01Z", "teh kiln"))
        .on(Method::Patch, "/chats/c-group/messages/g9", 204, "")
        .on(Method::Post, "/users/u-me/chats/c-group/messages/g9/softDelete", 204, "")
        .on(Method::Post, "/channels/ch-gen/messages/r1/replies", 201, &reply("r1x", Some("r1"), "2026-11-24T15:30:02Z", "count me in"))
        .on(Method::Patch, "/channels/ch-gen/messages/r1/replies/r1x", 204, "");
    let mut r = run(transport);
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.send", json!({"text": "teh kiln"}));
    r.run("chat.edit", json!({"message": "g9"}));
    r.run("composer.setText", json!({"text": "the *kiln*"}));
    r.run("composer.send", json!({}));
    let patch = r.requests_to("/chats/c-group/messages/g9");
    assert!(patch.iter().any(|q| q.method == Method::Patch && q.body_text().contains("<b>kiln</b>")), "the new words as HTML: {patch:?}");
    assert!(bodies(&r.view()).contains(&"the *kiln*".to_string()));
    r.run("chat.delete", json!({"message": "g9", "confirm": true}));
    assert_eq!(r.requests_to("/softDelete").len(), 1, "a chat message is deleted under the signed-in user");
    assert!(bodies(&r.view()).contains(&"This message was deleted.".to_string()));

    // A channel reply is edited at its place in the thread.
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    r.run("chat.send", json!({"text": "count me in", "replyTo": "r1"}));
    r.run("chat.edit", json!({"message": "r1x"}));
    r.run("composer.setText", json!({"text": "count me in twice"}));
    r.run("composer.send", json!({}));
    assert!(r.requests_to("/messages/r1/replies/r1x").iter().any(|q| q.method == Method::Patch));
}

#[test]
fn a_message_known_only_from_the_saved_copy_is_read_back_after_an_edit() {
    let sent = || tenant().on(Method::Post, "/chats/c-group/messages", 201, &mine("g9", "2026-11-24T15:30:01Z", "teh kiln"));
    let mut first = run(sent());
    first.run("nav.select", json!({"conversation": "c-group"}));
    first.run("chat.send", json!({"text": "teh kiln"}));
    let copy = first.session.saved_copy().unwrap();
    // The next start shows the copy; Graph's newest page doesn't include g9 (the scripted one is older).
    let transport = sent().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Patch, "/chats/c-group/messages/g9", 204, "").instead(
        Method::Get,
        "/chats/c-group/messages/g9",
        200,
        &mine("g9", "2026-11-24T15:30:01Z", "the kiln"),
    );
    let mut r = Run::with_copy(transport, Some(tokens(600)), copy);
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.edit", json!({"message": "g9"}));
    r.run("composer.setText", json!({"text": "the kiln"}));
    r.run("composer.send", json!({}));
    assert!(r.requests_to("/chats/c-group/messages/g9").iter().any(|q| q.method == Method::Get), "read back from Graph");
    let row = r.view().timeline.unwrap().rows.into_iter().find_map(|x| match x {
        hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "g9" => Some(m),
        _ => None,
    });
    assert!(row.is_some_and(|m| m.body == "the kiln" && m.change.is_none()), "changed, and no longer saving");
}

#[test]
fn a_channel_edit_without_consent_says_so_and_keeps_the_words() {
    let refused = r#"{"error":{"code":"Forbidden","message":"Missing scope permissions on the request."}}"#;
    let transport = tenant().on(Method::Post, "/channels/ch-gen/messages", 201, &mine("c9", "2026-11-24T15:30:01Z", "hello all")).on(
        Method::Patch,
        "/channels/ch-gen/messages/c9",
        403,
        refused,
    );
    let mut r = run(transport);
    r.run("chat.send", json!({"text": "hello all"}));
    r.run("chat.edit", json!({"message": "c9"}));
    r.run("composer.setText", json!({"text": "hello everyone"}));
    r.run("composer.send", json!({}));
    let v = r.view();
    assert!(v.notice.as_deref().is_some_and(|n| n.contains("consent")), "{:?}", v.notice);
    assert_eq!(v.composer.map(|c| c.draft).as_deref(), Some("hello everyone"), "the words wait in the box");
}

fn reads(r: &Run) -> usize {
    r.requests_to("/chats/c-group/markChatReadForUser").len()
}

#[test]
fn what_is_read_here_is_told_to_microsoft_in_batches_and_at_once_on_leaving() {
    let found = format!(
        r#"{{"value": [{}]}}"#,
        json!({"id": "g4", "messageType": "message", "createdDateTime": "2026-11-24T15:30:00.500Z",
        "lastModifiedDateTime": "2026-11-24T15:30:00.500Z", "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "text", "content": "Kiln is hot"}})
    );
    let mut r = run(tenant().once(Method::Get, "lastModifiedDateTime%20gt", Ok(Response::new(200, found))));
    // Advance past the on-open debounce window so opening the already-loaded unread chat checks for new messages.
    r.clock.advance(Duration::seconds(16));
    r.run("nav.select", json!({"conversation": "c-group"}));
    assert!(bodies(&r.view()).contains(&"Kiln is hot".to_string()), "a message arrived as I looked");
    let opened = reads(&r);
    assert!(opened >= 1, "opening the chat told Microsoft");
    r.clock.advance(Duration::seconds(5));
    r.settle();
    assert_eq!(reads(&r), opened, "the message read as it arrived waits for the batch");
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    assert_eq!(reads(&r), opened + 1, "leaving the chat reports it at once");
    for _ in 0..6 {
        r.clock.advance(Duration::seconds(5));
        r.settle();
    }
    assert_eq!(reads(&r), opened + 1, "nothing new read, nothing more said");
}
