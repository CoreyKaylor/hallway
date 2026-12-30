//! Deterministic behaviour tests for the Graph relay subscription manager and E2E decryption.

use std::sync::{Arc, Mutex};

use chrono::Duration;
use hallway_auth::Config;
use hallway_engine::{Session, TimelineRow};
use hallway_graph::{GraphProvider, RelayFeed, RelayInput, RelayStatus};
use hallway_http::{Method, Response};
use hallway_model::Presence;
use hallway_provider::{Capability, Provider};
use hallway_relay_protocol::crypto::encrypt_for_test;
use hallway_relay_protocol::validation::TestIssuer;
use hallway_relay_protocol::{EphemeralKey, GraphNotification, GraphNotificationEnvelope};
use serde_json::json;

use super::{AllowAll, TestClock, row, t0, tenant, tokens};

#[derive(Clone, Default)]
pub(super) struct ScriptedFeed {
    inputs: Arc<Mutex<Vec<RelayInput>>>,
    watched: Arc<Mutex<Vec<Vec<String>>>>,
    identity_tokens: Arc<Mutex<Vec<Option<String>>>>,
}

impl ScriptedFeed {
    pub(super) fn push(&self, input: RelayInput) {
        self.inputs.lock().unwrap().push(input);
    }

    fn watched_updates(&self) -> Vec<Vec<String>> {
        self.watched.lock().unwrap().clone()
    }

    fn identity_updates(&self) -> Vec<Option<String>> {
        self.identity_tokens.lock().unwrap().clone()
    }
}

impl RelayFeed for ScriptedFeed {
    fn poll(&mut self) -> Vec<RelayInput> {
        std::mem::take(&mut *self.inputs.lock().unwrap())
    }

    fn set_watched(&mut self, conversations: Vec<String>) {
        self.watched.lock().unwrap().push(conversations);
    }

    fn set_identity_token(&mut self, token: Option<String>) {
        self.identity_tokens.lock().unwrap().push(token);
    }
}

#[test]
fn relay_e2e_encrypted_chat_and_presence_arrive_without_extra_graph_get() {
    let seed = [0x42; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let expected_key = EphemeralKey::generate_from_seed(seed, t0()).expect("deterministic key");

    let microsoft = TestIssuer::new([0x77; 32], "ms-key-1").expect("signing key");
    let genuine = microsoft.sign(&TestIssuer::claims("client-1", "tenant-1", t0())).expect("validation token");

    let transport = tenant()
        .on(Method::Get, "/discovery/v2.0/keys", 200, &microsoft.jwks())
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-auto", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        // `Scripted::once` prepends (LIFO): list second call first so 1st=presence, 2nd=chats.
        .once(
            Method::Post,
            "/v1.0/subscriptions",
            Ok(Response::new(201, json!({"id": "sub-chats", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())),
        )
        .once(
            Method::Post,
            "/v1.0/subscriptions",
            Ok(Response::new(201, json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())),
        )
        .on(Method::Patch, "/v1.0/subscriptions/", 200, &json!({"id": "sub-chats", "expirationDateTime": "2026-11-24T17:10:00Z"}).to_string())
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "");

    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);

    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    // Open the group chat so messages render in the timeline.
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);

    // Relay becomes ready with a signed hook URL.
    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: false });
    session.settle(&mut provider);

    assert!(provider.info().capabilities.has(Capability::Realtime));
    assert!(matches!(provider.relay_status(), RelayStatus::Live { subscriptions, .. } if subscriptions >= 2));

    // Extract the clientState Graph received for the chats and presence subscriptions.
    let sub_reqs: Vec<serde_json::Value> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
        .map(|r| serde_json::from_slice(&r.body.clone().unwrap_or_default()).unwrap())
        .collect();
    assert!(sub_reqs.len() >= 2, "created presence and chats subscriptions: {sub_reqs:?}");
    let presence_req = sub_reqs.iter().find(|v| v["resource"].as_str().unwrap_or("").contains("presences")).expect("presence sub");
    let chats_req = sub_reqs.iter().find(|v| v["resource"].as_str().unwrap_or("").contains("getAllMessages")).expect("chats sub");
    assert_eq!(chats_req["includeResourceData"], json!(true));
    assert_eq!(chats_req["encryptionCertificate"], json!(expected_key.certificate_base64()));
    assert_eq!(chats_req["notificationUrl"], json!("https://relay.example.test/hook/signed-tok"));
    assert_eq!(chats_req["lifecycleNotificationUrl"], json!("https://relay.example.test/hook/signed-tok"));

    // Microsoft's public keys are asked for without the person's token.
    let keys_req = seen.lock().unwrap().iter().find(|r| r.url.contains("/discovery/")).cloned().expect("signing keys fetched");
    assert!(!keys_req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")), "no token sent for public keys");

    let chats_state = chats_req["clientState"].as_str().unwrap().to_string();
    let presence_state = presence_req["clientState"].as_str().unwrap().to_string();
    let gets_before = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/messages")).count();

    // Deliver an E2E encrypted rich ChatMessage notification (zero follow-up Graph GET!).
    let pushed_msg = json!({
        "id": "g-live-1",
        "chatId": "c-group",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:31:00Z",
        "lastModifiedDateTime": "2026-11-24T15:31:00Z",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "html", "content": "<p>Glaze batch 42 is ready!</p>"}
    });
    let enc_msg =
        encrypt_for_test(&expected_key.public_key(), expected_key.certificate_id(), [0x19; 32], [0x29; 32], pushed_msg.to_string().as_bytes())
            .expect("encrypt message");

    // Also include a forged notification with wrong clientState — must be ignored.
    let envelope = GraphNotificationEnvelope {
        value: vec![
            GraphNotification {
                subscription_id: "sub-chats".into(),
                client_state: Some("forged-state".into()),
                change_type: Some("created".into()),
                encrypted_content: Some(enc_msg.clone()),
                ..GraphNotification::default()
            },
            GraphNotification {
                subscription_id: "sub-chats".into(),
                client_state: Some(chats_state.clone()),
                change_type: Some("created".into()),
                encrypted_content: Some(enc_msg),
                ..GraphNotification::default()
            },
        ],
        validation_tokens: vec![genuine.clone()],
    };
    feed.push(RelayInput::Notification { payload: serde_json::to_string(&envelope).unwrap() });
    session.settle(&mut provider);

    let gets_after = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/messages")).count();
    assert_eq!(gets_after, gets_before, "rich encrypted notification needs zero follow-up Graph GETs");

    let tl = session.view().timeline.expect("timeline");
    let matching = tl.rows.iter().filter(|row| matches!(row, TimelineRow::Message(m) if m.body.contains("Glaze batch 42 is ready!"))).count();
    assert_eq!(matching, 1, "genuine encrypted message rendered once and forged one dropped");

    // Deliver an E2E encrypted rich Presence notification for Bo.
    let pushed_presence = json!({"id": "u-bo", "availability": "DoNotDisturb", "activity": "Presenting"});
    let enc_presence =
        encrypt_for_test(&expected_key.public_key(), expected_key.certificate_id(), [0x3a; 32], [0x4a; 32], pushed_presence.to_string().as_bytes())
            .expect("encrypt presence");
    let p_env = GraphNotificationEnvelope {
        value: vec![GraphNotification {
            subscription_id: "sub-presence".into(),
            client_state: Some(presence_state),
            change_type: Some("updated".into()),
            encrypted_content: Some(enc_presence),
            ..GraphNotification::default()
        }],
        validation_tokens: vec![genuine],
    };
    feed.push(RelayInput::Notification { payload: serde_json::to_string(&p_env).unwrap() });
    session.settle(&mut provider);

    assert_eq!(row(&session.view(), "c-dm").and_then(|x| x.presence), Some(Presence::DoNotDisturb));

    // Advance clock to trigger automatic renewal before 55m expiry.
    clock.advance(Duration::minutes(42));
    session.settle(&mut provider);
    let patch_count = seen.lock().unwrap().iter().filter(|r| r.method == Method::Patch && r.url.contains("/subscriptions/")).count();
    assert!(patch_count >= 1, "expiring subscriptions are automatically renewed via PATCH");

    // Clean shutdown deletes active subscriptions.
    provider.shutdown_subscriptions();
    session.settle(&mut provider);
    let delete_count = seen.lock().unwrap().iter().filter(|r| r.method == Method::Delete && r.url.contains("/subscriptions/")).count();
    assert!(delete_count >= 2, "shutdown deletes active Graph subscriptions");
}

#[test]
fn relay_chats_all_403_falls_back_to_per_chat_and_disconnect_restores_polling() {
    let seed = [0x7c; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        // First subscription (presence) succeeds, second (chats/getAllMessages) returns 403,
        // subsequent per-chat subscriptions succeed.
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-per-chat", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        // `Scripted::once` prepends (LIFO): 1st=presence (201), 2nd=chats/getAllMessages (403).
        .once(
            Method::Post,
            "/v1.0/subscriptions",
            Ok(Response::new(403, json!({"error": {"code": "Forbidden", "message": "getAllMessages restricted"}}).to_string())),
        )
        .once(
            Method::Post,
            "/v1.0/subscriptions",
            Ok(Response::new(201, json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())),
        );

    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);

    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: false });
    session.settle(&mut provider);

    // Fallback created a per-chat subscription for /chats/c-group/messages.
    let sub_resources: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body.clone().unwrap_or_default()).unwrap()["resource"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert!(sub_resources.iter().any(|r| r.contains("/chats/c-group/messages")), "fell back to per-chat subscription: {sub_resources:?}");

    // While live, 10 minutes passing in normal ticks (no sleep jump) does NOT trigger any background timer polling.
    let checks_while_live_before = seen.lock().unwrap().iter().filter(|r| r.url.contains("/chats/c-group/messages")).count();
    for _ in 0..20 {
        clock.advance(Duration::seconds(30));
        session.settle(&mut provider);
    }
    let checks_while_live_after = seen.lock().unwrap().iter().filter(|r| r.url.contains("/chats/c-group/messages")).count();
    assert_eq!(checks_while_live_after, checks_while_live_before, "live relay runs zero background polling timers");

    // Losing a live connection triggers one catch-up check, and does NOT resume timer polling on retry loops.
    feed.push(RelayInput::Reconnecting { reason: "network reset".into() });
    session.settle(&mut provider);
    assert!(matches!(provider.relay_status(), RelayStatus::Reconnecting { .. }));
    let checks_after_disconnect = seen.lock().unwrap().iter().filter(|r| r.url.contains("/chats/c-group/messages")).count();
    assert!(checks_after_disconnect > checks_while_live_after, "disconnect immediately triggers one catch-up check");

    // Repeated Reconnecting retries and idle time do NOT trigger periodic polling.
    feed.push(RelayInput::Reconnecting { reason: "still offline".into() });
    clock.advance(Duration::minutes(2));
    session.settle(&mut provider);
    let checks_after_retry = seen.lock().unwrap().iter().filter(|r| r.url.contains("/chats/c-group/messages")).count();
    assert_eq!(checks_after_retry, checks_after_disconnect, "no periodic polling timers during reconnect retries");
}

#[test]
fn org_fanout_skips_chat_channel_subs_suppresses_polls_and_fetches_on_poke() {
    let seed = [0x91; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();

    let poked_page = json!({
        "value": [{
            "id": "m-poked-1",
            "chatId": "c-group",
            "messageType": "message",
            "createdDateTime": "2026-11-24T15:31:00Z",
            "lastModifiedDateTime": "2026-11-24T15:31:00Z",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "html", "content": "<p>Fetched right after org poke!</p>"}
        }]
    });

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/me/calendarView?", 200, &json!({"value": []}).to_string())
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        // Filtered check triggered by the org fan-out poke returns the new message.
        .instead(Method::Get, "/chats/c-group/messages?$top=50&$orderby=lastModifiedDateTime", 200, &poked_page.to_string());

    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);

    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    // Load both a chat and a channel so both are in `live.loaded`.
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);
    session.execute("nav.select", &json!({"conversation": "t-1/ch-gen"})).unwrap();
    session.settle(&mut provider);

    // Org fan-out relay connects.
    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);

    assert!(matches!(provider.relay_status(), RelayStatus::Live { org_fanout: true, presence: true, chats: 0, channels: 0, chats_all: false, .. }));

    // Client created ONLY the presence subscription (zero per-chat or per-channel subs).
    let sub_resources: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body.clone().unwrap_or_default()).unwrap()["resource"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert_eq!(sub_resources.len(), 1, "only presence subscription created in org fan-out mode: {sub_resources:?}");
    assert!(sub_resources[0].contains("/communications/presences"));

    // Watched conversation list was sent to the relay feed.
    let watched = feed.watched_updates();
    assert!(!watched.is_empty(), "org fan-out pushes watched conversations to relay");
    assert!(watched.last().unwrap().iter().any(|c| c == "c-group"));
    assert!(watched.last().unwrap().iter().any(|c| c == "t-1/ch-gen"));

    // Switching back to an already-loaded conversation while org fan-out is live skips redundant GET.
    let gets_before_switch = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/chats/c-group/messages")).count();
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);
    let gets_after_switch = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/chats/c-group/messages")).count();
    assert_eq!(gets_after_switch, gets_before_switch, "switching loaded chats with live org fan-out does not immediately re-poll");

    // 130s passing does NOT trigger routine background channel polling in org fan-out mode.
    let chan_gets_before = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/channels/ch-gen/messages")).count();
    clock.advance(Duration::seconds(130));
    session.settle(&mut provider);
    let chan_gets_after = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/channels/ch-gen/messages")).count();
    assert_eq!(chan_gets_after, chan_gets_before, "org fan-out disables routine round-robin channel polling");

    // Receiving a Poke immediately runs a single filtered GET and delivers the message to the timeline.
    feed.push(RelayInput::Poke { conversation: "c-group".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);
    let tl = session.view().timeline.expect("timeline");
    assert!(
        tl.rows.iter().any(|row| matches!(row, TimelineRow::Message(m) if m.body.contains("Fetched right after org poke!"))),
        "poke fetched and delivered the new message"
    );

    // Simulating a laptop wake clock jump (> 180s) triggers an immediate catch-up resync (including channels).
    clock.advance(Duration::seconds(200));
    session.settle(&mut provider);
    let chan_gets_after_wake = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/channels/ch-gen/messages")).count();
    assert!(chan_gets_after_wake > chan_gets_after, "sleep/wake clock jump triggers catch-up check across loaded channels");
}

#[test]
fn org_fanout_poke_on_unloaded_calendar_meeting_loads_comments_and_notifies() {
    let seed = [0xa5; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let meet_id = "19:meeting_cal_poke@thread.v2";

    let cal_events = json!({"value": [
        {
            "id": "ev-live",
            "subject": "Architecture sync",
            "start": {"dateTime": "2026-11-24T15:15:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-11-24T16:15:00.0000000", "timeZone": "UTC"},
            "isOnlineMeeting": true,
            "isCancelled": false,
            "onlineMeetingProvider": "teamsForBusiness",
            "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_cal_poke%40thread.v2/0"}
        }
    ]});
    let meet_chat = json!({
        "id": meet_id,
        "chatType": "meeting",
        "topic": "Architecture sync",
        "members": [
            {"userId": "u-me", "displayName": "Rosa Quill"},
            {"userId": "u-bo", "displayName": "Bo Lindqvist"}
        ],
        "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:00:00Z"}
    });
    let meet_messages = json!({"value": [
        {
            "id": "m-meet-poke-1",
            "chatId": meet_id,
            "messageType": "message",
            "createdDateTime": "2026-11-24T15:31:00Z",
            "lastModifiedDateTime": "2026-11-24T15:31:00Z",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "html", "content": "<p>Can we share the diagram?</p>"}
        }
    ]});

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/me/calendarView?", 200, &cal_events.to_string())
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        .on(Method::Get, &format!("/chats/{meet_id}?$expand=members"), 200, &meet_chat.to_string())
        .on(Method::Get, &format!("/chats/{meet_id}/messages"), 200, &meet_messages.to_string());

    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);

    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    // Org fan-out relay connects and watches the calendar meeting even though it was never opened.
    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);
    assert!(feed.watched_updates().last().is_some_and(|w| w.iter().any(|c| c == meet_id)));

    // Receiving a poke for the unloaded calendar meeting immediately loads its messages and notifies,
    // even though `/me/chats` has not been updated with the meeting chat yet.
    feed.push(RelayInput::Poke { conversation: meet_id.into(), change_type: Some("created".into()) });
    session.settle(&mut provider);

    let v = session.view();
    let meet_row = row(&v, meet_id).expect("poked meeting pops up in collapsed Meetings section");
    assert_eq!(meet_row.unread, 1);
    let notes = session.take_notifications();
    assert!(notes.iter().any(|n| n.conversation.as_str() == meet_id && n.body.contains("diagram")), "meeting comment notified: {notes:?}");
}

/// A push the relay could have made up: right `clientState`, right encryption, but no proof that
/// Microsoft Graph sent it. Its content never shows; the client asks Graph instead.
#[test]
fn relayed_content_without_a_genuine_validation_token_is_fetched_from_graph_instead() {
    let seed = [0x33; 32];
    let microsoft = TestIssuer::new([0x77; 32], "ms-key-1").expect("signing key");
    let impostor = TestIssuer::new([0x78; 32], "ms-key-1").expect("impostor key");
    let rotated = TestIssuer::new([0x79; 32], "ms-key-2").expect("rotated key");
    let claims = TestIssuer::claims("client-1", "tenant-1", t0());
    let key = EphemeralKey::generate_from_seed(seed, t0()).expect("deterministic key");

    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let sub = json!({"id": "sub-any", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string();
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &sub)
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        .on(Method::Get, "/discovery/v2.0/keys", 200, &rotated.jwks())
        .once(Method::Get, "/discovery/v2.0/keys", Ok(Response::new(200, microsoft.jwks())))
        .once(Method::Post, "/v1.0/subscriptions", Ok(Response::new(201, sub.replace("sub-any", "sub-chats"))))
        .once(Method::Post, "/v1.0/subscriptions", Ok(Response::new(201, sub.replace("sub-any", "sub-presence"))));
    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);
    session.execute("nav.select", &json!({"conversation": "c-group"})).unwrap();
    session.settle(&mut provider);
    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: false });
    session.settle(&mut provider);

    let count = |part: &str| seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains(part)).count();
    let state = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
        .map(|r| serde_json::from_slice::<serde_json::Value>(&r.body.clone().unwrap_or_default()).unwrap())
        .find(|v| v["resource"].as_str().unwrap_or("").contains("getAllMessages"))
        .and_then(|v| v["clientState"].as_str().map(str::to_string))
        .expect("chats subscription");
    let push = |id: &str, tokens: serde_json::Value| {
        let message = json!({
            "id": id, "chatId": "c-group", "messageType": "message",
            "createdDateTime": "2026-11-24T15:31:00Z", "lastModifiedDateTime": "2026-11-24T15:31:00Z",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "text", "content": format!("Pushed as {id}")}
        });
        let enc = encrypt_for_test(&key.public_key(), key.certificate_id(), [0x19; 32], [0x29; 32], message.to_string().as_bytes()).expect("encrypt");
        let payload = json!({"validationTokens": tokens, "value": [{
            "subscriptionId": "sub-chats", "clientState": state, "changeType": "created",
            "resource": format!("chats('c-group')/messages('{id}')"), "encryptedContent": enc
        }]});
        feed.push(RelayInput::Notification { payload: payload.to_string() });
    };
    let shows = |session: &Session, id: &str| {
        let text = format!("Pushed as {id}");
        session.view().timeline.is_some_and(|t| t.rows.iter().any(|r| matches!(r, TimelineRow::Message(m) if m.body.contains(&text))))
    };

    let mut other_app = claims.clone();
    other_app["aud"] = json!("client-2");
    let unproven = [
        ("none", json!([])),
        ("null", serde_json::Value::Null),
        ("garbage", json!(["not-a-token"])),
        ("impostor", json!([impostor.sign(&claims).unwrap()])),
        ("other-app", json!([microsoft.sign(&other_app).unwrap()])),
    ];
    for (id, tokens) in unproven {
        clock.advance(Duration::seconds(1));
        let before = count("/chats/c-group/messages");
        push(id, tokens);
        session.settle(&mut provider);
        assert!(!shows(&session, id), "{id}: unproven content is not shown");
        assert_eq!(count("/chats/c-group/messages"), before + 1, "{id}: Graph is asked once instead");
    }

    push("genuine", json!([microsoft.sign(&claims).unwrap()]));
    session.settle(&mut provider);
    assert!(shows(&session, "genuine"));

    // Microsoft rotates its keys: the unknown key is looked up, at most once every five minutes.
    let after_rotation = rotated.sign(&claims).unwrap();
    let keys_before = count("/discovery/");

    // A bogus notification whose clientState doesn't match must not trigger a signing-key refresh.
    let spoofed_enc = encrypt_for_test(&key.public_key(), key.certificate_id(), [0x19; 32], [0x29; 32], b"{}").expect("encrypt");
    let spoofed = json!({"validationTokens": [after_rotation], "value": [{
        "subscriptionId": "sub-chats", "clientState": "wrong-state", "changeType": "created",
        "resource": "chats('c-group')/messages('spoofed')", "encryptedContent": spoofed_enc
    }]});
    feed.push(RelayInput::Notification { payload: spoofed.to_string() });
    session.settle(&mut provider);
    clock.advance(Duration::minutes(6));
    session.settle(&mut provider);
    assert_eq!(count("/discovery/"), keys_before, "unmatched clientState must not mark signing keys unknown");

    push("rotated-1", json!([after_rotation]));
    session.settle(&mut provider);
    assert!(!shows(&session, "rotated-1"));
    assert_eq!(count("/discovery/"), keys_before + 1, "genuine subscription with unknown key triggers refresh once retry window passed");
    push("rotated-2", json!([after_rotation]));
    session.settle(&mut provider);
    assert!(shows(&session, "rotated-2"), "tokens under the new key are accepted");
}

#[test]
fn signing_keys_401_and_malformed_body_do_not_refresh_tokens_or_surface_error() {
    let seed = [0x44; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let sub = json!({"id": "sub-any", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string();
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &sub)
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        // 1st JWKS fetch returns 401; 2nd (after 5m retry window) returns malformed 200 HTML.
        .once(Method::Get, "/discovery/v2.0/keys", Ok(Response::new(200, "<html>not json</html>")))
        .once(Method::Get, "/discovery/v2.0/keys", Ok(Response::new(401, "unauthorized")));
    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: false });
    session.settle(&mut provider);

    assert!(!seen.lock().unwrap().iter().any(|r| r.url.contains("/oauth2/")), "401 on public signing keys must not expire or refresh OAuth tokens");
    assert!(session.view().notice.is_none(), "401 on signing keys stays quiet");

    clock.advance(Duration::minutes(6));
    session.settle(&mut provider);
    assert_eq!(seen.lock().unwrap().iter().filter(|r| r.url.contains("/discovery/")).count(), 2, "retries signing keys after retry window");
    assert!(session.view().notice.is_none(), "malformed signing-keys response stays quiet");
}

#[test]
fn malicious_relay_unknown_pokes_and_resync_bursts_do_not_multiply_graph_gets() {
    let seed = [0x55; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let sub = json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string();
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/v1.0/subscriptions", 201, &sub).on(
        Method::Delete,
        "/v1.0/subscriptions/",
        204,
        "",
    );
    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);

    let before_chats = seen.lock().unwrap().iter().filter(|r| r.method == Method::Get && r.url.contains("/me/chats")).count();

    // Flood 50 pokes with unknown attacker-invented chat IDs and 20 rapid Resync frames.
    for i in 0..50 {
        feed.push(RelayInput::Poke { conversation: format!("attacker-chat-{i}"), change_type: Some("created".into()) });
    }
    for _ in 0..20 {
        feed.push(RelayInput::Resync { reason: "flood".into() });
    }
    session.settle(&mut provider);

    let reqs = seen.lock().unwrap();
    let attacker_gets = reqs.iter().filter(|r| r.url.contains("attacker-chat-")).count();
    let after_chats = reqs.iter().filter(|r| r.method == Method::Get && r.url.contains("/me/chats")).count();
    assert_eq!(attacker_gets, 0, "unknown relay poke IDs must never trigger direct per-chat Graph GETs");
    assert!(
        after_chats - before_chats <= 2,
        "burst of unknown pokes and resyncs must coalesce into at most a couple /me/chats GETs (got {})",
        after_chats - before_chats
    );
}

#[test]
fn relay_auth_required_refreshes_id_token_and_unloaded_sidebar_channel_poke_loads_messages() {
    let seed = [0x66; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let sub = json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string();
    let refreshed = json!({
        "access_token": "access-refreshed",
        "refresh_token": "refresh-2",
        "id_token": "fresh-oidc-id-token",
        "expires_in": 3600,
        "scope": "openid offline_access Chat.ReadWrite"
    })
    .to_string();
    let chan_page = json!({"value": [{
        "id": "m-chan-poke-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:35:00Z",
        "lastModifiedDateTime": "2026-11-24T15:35:00Z",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "html", "content": "<p><at id=\"0\">Rosa Quill</at> check the kiln!</p>"},
        "mentions": [{"id": 0, "mentionText": "Rosa Quill", "mentioned": {"user": {"id": "u-me", "displayName": "Rosa Quill"}}}]
    }]})
    .to_string();

    let transport = tenant()
        .on(Method::Post, "/oauth2/v2.0/token", 200, &refreshed)
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &sub)
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        .instead(Method::Get, "/teams/t-1/channels/ch-gen/messages", 200, &chan_page);
    let seen = transport.seen.clone();

    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    // Keep `t-1/ch-gen` in the sidebar without ever opening it.
    session.execute("sidebar.keep", &json!({"conversation": "t-1/ch-gen"})).ok();
    session.settle(&mut provider);

    // 1. Relay signals AuthRequired (e.g. expired 1h id_token) -> GraphProvider refreshes and
    //    hands the fresh OIDC id_token directly to the relay feed.
    feed.push(RelayInput::AuthRequired);
    session.settle(&mut provider);
    assert!(
        feed.identity_updates().iter().any(|t| t.as_deref() == Some("fresh-oidc-id-token")),
        "AuthRequired must refresh OAuth tokens and forward fresh id_token: {:?}",
        feed.identity_updates()
    );

    // 2. Relay connects in org fan-out mode and delivers a poke for the kept-but-unloaded channel.
    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);
    feed.push(RelayInput::Poke { conversation: "t-1/ch-gen".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);

    let loaded_chan = seen.lock().unwrap().iter().any(|r| r.method == Method::Get && r.url.contains("/teams/t-1/channels/ch-gen/messages"));
    assert!(loaded_chan, "poke on an unloaded sidebar channel must fetch its messages");
}

#[test]
fn org_fanout_poke_for_unknown_channel_refreshes_known_team_and_ignores_unknown_team() {
    let seed = [0xd4; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();

    let sub = json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string();
    let updated_channels = json!({"value": [
        {"id": "ch-gen", "displayName": "General"},
        {"id": "ch-new", "displayName": "Kiln Alerts"}
    ]})
    .to_string();
    let new_chan_msgs = json!({"value": [{
        "id": "m-new-ch-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:32:00Z",
        "lastModifiedDateTime": "2026-11-24T15:32:00Z",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "html", "content": "<p><at id=\"0\">Rosa Quill</at> New channel is live!</p>"},
        "mentions": [{"id": 0, "mentionText": "Rosa Quill", "mentioned": {"user": {"id": "u-me", "displayName": "Rosa Quill"}}}]
    }]})
    .to_string();

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &sub)
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        .on(Method::Get, "/teams/t-1/channels/ch-new/messages", 200, &new_chan_msgs)
        // First listing returns General only (from tenant()); subsequent /allChannels returns Kiln Alerts too.
        .once(Method::Get, "/teams/t-1/allChannels", Ok(Response::new(200, updated_channels)))
        .once(
            Method::Get,
            "/teams/t-1/allChannels",
            Ok(Response::new(200, json!({"value": [{"id": "ch-gen", "displayName": "General"}]}).to_string())),
        );
    let seen = transport.seen.clone();

    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);
    let _ = session.take_notifications();

    // 1. Poke for an unknown team ID triggers ZERO Graph requests (anti-amplification).
    let reqs_before_unknown = seen.lock().unwrap().len();
    feed.push(RelayInput::Poke { conversation: "t-forged/ch-secret".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);
    assert_eq!(seen.lock().unwrap().len(), reqs_before_unknown, "forged/unknown team poke must not issue any Graph requests");

    // 2. Poke for a newly created channel in known team `t-1` refreshes `/teams/t-1/allChannels`,
    //    discovers `t-1/ch-new`, loads its messages, and fires a mention notification.
    let all_channels_before = seen.lock().unwrap().iter().filter(|r| r.url.contains("/teams/t-1/allChannels")).count();
    feed.push(RelayInput::Poke { conversation: "t-1/ch-new".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);

    let all_channels_after = seen.lock().unwrap().iter().filter(|r| r.url.contains("/teams/t-1/allChannels")).count();
    assert_eq!(all_channels_after, all_channels_before + 1, "unknown channel poke in known team refreshes team channels");
    assert!(
        seen.lock().unwrap().iter().any(|r| r.url.contains("/teams/t-1/channels/ch-new/messages")),
        "newly discovered channel messages loaded after team refresh"
    );
    let notes = session.take_notifications();
    assert!(notes.iter().any(|n| n.conversation.as_str() == "t-1/ch-new"), "new channel @mention fired notification: {notes:?}");

    // 3. Another unknown channel poke for the same team within the 30s cooldown is rate-limited.
    feed.push(RelayInput::Poke { conversation: "t-1/ch-another".into(), change_type: Some("created".into()) });
    session.settle(&mut provider);
    let all_channels_cooldown = seen.lock().unwrap().iter().filter(|r| r.url.contains("/teams/t-1/allChannels")).count();
    assert_eq!(all_channels_cooldown, all_channels_after, "team-channel refresh respects 30s cooldown");
}

#[test]
fn presence_conflict_reconciles_orphan_and_webhook_preserves_status_message() {
    let seed = [0x88; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();
    let expected_key = EphemeralKey::generate_from_seed(seed, t0()).expect("deterministic key");
    let microsoft = TestIssuer::new([0x77; 32], "ms-key-1").expect("signing key");
    let genuine = microsoft.sign(&TestIssuer::claims("client-1", "tenant-1", t0())).expect("validation token");

    let initial_presence = json!({"value": [
        {"id": "u-me", "availability": "Available", "activity": "Available"},
        {"id": "u-bo", "availability": "Available", "activity": "Available",
         "statusMessage": {"message": {"content": "In the studio", "contentType": "text"},
                           "expiryDateTime": {"dateTime": "2026-11-24T18:00:00", "timeZone": "UTC"}}},
        {"id": "u-ama", "availability": "Busy", "activity": "InAMeeting"}
    ]})
    .to_string();
    let existing_subs = json!({"value": [
        {"id": "sub-orphan-presence", "resource": "/communications/presences?$filter=id in ('u-me','u-bo')"},
        {"id": "sub-other-chat", "resource": "/chats/c-group/messages"}
    ]})
    .to_string();
    let conflict = json!({"error": {"code": "ExtensionError", "message": "Operation: Create; Exception: [Status Code: Conflict; Reason: A subscription already exists.]"}}).to_string();

    let transport = tenant()
        .instead(Method::Post, "getPresencesByUserId", 200, &initial_presence)
        .on(Method::Get, "/discovery/v2.0/keys", 200, &microsoft.jwks())
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/v1.0/subscriptions", 200, &existing_subs)
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        // First POST fails with conflict; after orphan DELETE, second POST succeeds.
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-presence-2", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        .once(Method::Post, "/v1.0/subscriptions", Ok(Response::new(403, conflict)));

    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);

    assert!(matches!(provider.relay_status(), RelayStatus::Live { presence: true, .. }));
    assert!(provider.live_status().is_some_and(|s| s.contains("presence push active")), "live status: {:?}", provider.live_status());

    // Confirm exact serialized sequence: POST (403) -> GET /subscriptions -> DELETE orphan -> POST (201),
    // and unrelated chat subscription was not deleted.
    let sub_ops: Vec<(Method, String)> =
        seen.lock().unwrap().iter().filter(|r| r.url.contains("/v1.0/subscriptions")).map(|r| (r.method, r.url.clone())).collect();
    let first_post = sub_ops.iter().position(|(m, _)| *m == Method::Post).expect("initial POST");
    let list_get = sub_ops.iter().position(|(m, _)| *m == Method::Get).expect("orphan GET");
    let orphan_del = sub_ops.iter().position(|(m, u)| *m == Method::Delete && u.ends_with("/sub-orphan-presence")).expect("orphan DELETE");
    let second_post = sub_ops.iter().rposition(|(m, _)| *m == Method::Post).expect("recreated POST");
    assert!(first_post < list_get && list_get < orphan_del && orphan_del < second_post, "serialized orphan cleanup: {sub_ops:?}");
    assert!(!sub_ops.iter().any(|(m, u)| *m == Method::Delete && u.contains("sub-other-chat")), "non-presence subscriptions untouched");

    // Extract clientState of the recreated subscription and push a rich presence webhook without `statusMessage`.
    let state = seen
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body.clone().unwrap_or_default()).unwrap()["clientState"].as_str().unwrap().to_string()
        })
        .expect("recreated presence clientState");
    let pushed_presence = json!({"id": "u-bo", "availability": "Away", "activity": "Away"});
    let enc =
        encrypt_for_test(&expected_key.public_key(), expected_key.certificate_id(), [0x51; 32], [0x61; 32], pushed_presence.to_string().as_bytes())
            .expect("encrypt");
    let env = GraphNotificationEnvelope {
        value: vec![GraphNotification {
            subscription_id: "sub-presence-2".into(),
            client_state: Some(state),
            change_type: Some("updated".into()),
            encrypted_content: Some(enc),
            ..GraphNotification::default()
        }],
        validation_tokens: vec![genuine],
    };
    feed.push(RelayInput::Notification { payload: serde_json::to_string(&env).unwrap() });
    session.settle(&mut provider);

    assert_eq!(row(&session.view(), "c-dm").and_then(|x| x.presence), Some(Presence::Away));
    assert!(
        row(&session.view(), "c-dm").and_then(|x| x.status_text.clone()).is_some_and(|s| s.contains("In the studio")),
        "unexpired status text preserved across webhook"
    );
}

#[test]
fn presence_subscription_expansion_deletes_before_recreating() {
    let seed = [0x99; 32];
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let feed = ScriptedFeed::default();

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Delete, "/v1.0/subscriptions/", 204, "")
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-p2", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        .once(
            Method::Post,
            "/v1.0/subscriptions",
            Ok(Response::new(201, json!({"id": "sub-p1", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())),
        );
    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(120)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), seed);
    let mut session = Session::new(clock.clone());
    session.settle(&mut provider);

    feed.push(RelayInput::Ready { hook_url: "https://relay.example.test/hook/signed-tok".into(), org_fanout: true });
    session.settle(&mut provider);
    assert!(matches!(provider.relay_status(), RelayStatus::Live { presence: true, .. }));

    // Expand watched people via WatchPresence (including a colon-containing non-Graph ID that must be filtered out).
    let _ = provider.handle(&hallway_provider::ProviderRequest::WatchPresence {
        people: vec![
            hallway_model::PersonId::new("u-me"),
            hallway_model::PersonId::new("u-bo"),
            hallway_model::PersonId::new("u-ama"),
            hallway_model::PersonId::new("u-new"),
            hallway_model::PersonId::new("addr:external@example.com"),
        ],
    });
    // Trigger debounce start, then advance past the 5s debounce window.
    session.settle(&mut provider);
    clock.advance(Duration::seconds(6));
    session.settle(&mut provider);

    let sub_ops: Vec<(Method, String, Option<serde_json::Value>)> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.url.contains("/v1.0/subscriptions"))
        .map(|r| (r.method, r.url.clone(), r.body.as_ref().and_then(|b| serde_json::from_slice(b).ok())))
        .collect();
    let del_idx = sub_ops.iter().position(|(m, u, _)| *m == Method::Delete && u.ends_with("/sub-p1")).expect("DELETE sub-p1");
    let post2_idx = sub_ops.iter().rposition(|(m, _, _)| *m == Method::Post).expect("replacement POST");
    assert!(del_idx < post2_idx, "DELETE must complete before replacement POST: {sub_ops:?}");
    let resource = sub_ops[post2_idx].2.as_ref().and_then(|v| v["resource"].as_str()).unwrap_or("");
    assert!(resource.contains("'u-new'") && resource.contains("'u-bo'") && !resource.contains("addr:"), "merged valid ids: {resource}");
}
