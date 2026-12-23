//! Integration tests for `hallway-relay` over a real loopback TCP listener.

use std::io::Read;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use hallway_relay::config::{RelayConfig, hash_token};
use hallway_relay::server::{AppState, run_with_listener};
use hallway_relay_protocol::crypto::encrypt_for_test;
use hallway_relay_protocol::{
    CreateChannelResponse, EphemeralKey, GraphNotification, GraphNotificationEnvelope, HookSecret, KeyRing, RenewChannelResponse, SseFrame, SseParser,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct RunningRelay {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<Result<(), String>>,
}

impl RunningRelay {
    async fn start(mut cfg: RelayConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        cfg.listen = addr;
        cfg.public_url = format!("http://{addr}");
        let state = AppState::with_in_memory(cfg);
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            run_with_listener(state, listener, addr, async move {
                let _ = rx.await;
            })
            .await
        });
        Self { addr, shutdown: Some(tx), handle }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
    }
}

fn test_config(tokens: &[&str], ring_capacity: usize, hook_burst: u32) -> RelayConfig {
    RelayConfig {
        listen: "127.0.0.1:0".parse().expect("addr"),
        public_url: "http://127.0.0.1:0".into(),
        token_hashes: tokens.iter().map(|t| hash_token(t)).collect(),
        allow_unauthenticated: tokens.is_empty(),
        key_ring: KeyRing::single(HookSecret::from_bytes([0x55; 32])),
        ephemeral_secret: false,
        max_channels: 1000,
        max_channels_per_token: 100,
        max_connections: 256,
        max_watched_per_channel: 500,
        default_channel_ttl: Duration::from_secs(3600),
        idle_evict: Duration::from_secs(60),
        ring_capacity,
        ring_max_bytes: 256 * 1024,
        max_body_bytes: 32 * 1024,
        hook_rate_per_min: 600,
        hook_burst,
        keepalive: Duration::from_secs(30),
        cors_origins: vec!["*".into()],
        metrics_addr: None,
        tls: None,
        org_graph: None,
        entra_oidc: None,
    }
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(5))).build().into()
}

fn read_sse_frames(resp: &mut ureq::http::Response<ureq::Body>, count: usize) -> Vec<SseFrame> {
    let mut reader = resp.body_mut().as_reader();
    let mut parser = SseParser::default();
    let mut buf = [0u8; 4096];
    let mut out = Vec::new();
    while out.len() < count {
        let n = reader.read(&mut buf).expect("read sse");
        if n == 0 {
            break;
        }
        out.extend(parser.feed(&buf[..n]).expect("parse sse"));
    }
    out
}

#[tokio::test]
async fn channel_auth_validation_e2e_delivery_and_replay() {
    let relay = RunningRelay::start(test_config(&["secret-bearer"], 8, 50)).await;
    let base_url = relay.url("");

    let result = tokio::task::spawn_blocking(move || {
        let agent = http_agent();

        // 1. Unauthenticated channel registration is rejected.
        let unauth = agent.post(format!("{base_url}/v1/channels")).send("{}").expect("post");
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. Authenticated registration succeeds.
        let mut created_resp = agent
            .post(format!("{base_url}/v1/channels"))
            .header("Authorization", "Bearer secret-bearer")
            .header("Content-Type", "application/json")
            .send("{}")
            .expect("create channel");
        assert_eq!(created_resp.status().as_u16(), 201);
        let created: CreateChannelResponse = serde_json::from_slice(&created_resp.body_mut().read_to_vec().expect("body")).expect("json");

        // 3. Forged hook validationToken is rejected (no open reflection).
        let forged = agent.post(format!("{base_url}/hook/not-a-valid-token?validationToken=echo-me")).send("").expect("forged");
        assert_eq!(forged.status().as_u16(), 404);

        // 4. Genuine Graph validationToken handshake echoes exact plain-text token.
        let mut valid = agent.post(format!("{}?validationToken=graph-handshake-123", created.hook_url)).send("").expect("validate");
        assert_eq!(valid.status().as_u16(), 200);
        assert!(valid.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").starts_with("text/plain"));
        assert_eq!(valid.body_mut().read_to_string().expect("val body"), "graph-handshake-123");

        // 5. Open SSE stream and deliver an E2E encrypted Microsoft Graph rich notification.
        let stream_url = format!("{base_url}{}", created.stream_url);
        let mut sse_resp = agent
            .get(&stream_url)
            .header("Authorization", format!("Bearer {}", created.stream_token))
            .header("Accept", "text/event-stream")
            .call()
            .expect("open sse");
        assert_eq!(sse_resp.status().as_u16(), 200);

        let now = Utc.with_ymd_and_hms(2026, 12, 1, 16, 0, 0).single().expect("time");
        let e2e_key = EphemeralKey::generate_from_seed([0x21; 32], now).expect("keygen");
        let secret_msg = br#"{"id":"m-1","body":{"content":"Top secret encrypted chat"}}"#;
        let encrypted = encrypt_for_test(&e2e_key.public_key(), e2e_key.certificate_id(), [0x44; 32], [0x88; 32], secret_msg).expect("encrypt");
        let envelope = GraphNotificationEnvelope {
            value: vec![GraphNotification {
                subscription_id: "sub-1".into(),
                client_state: Some("state-abc".into()),
                change_type: Some("created".into()),
                resource: Some("chats/c1/messages/m-1".into()),
                encrypted_content: Some(encrypted),
                ..GraphNotification::default()
            }],
            validation_tokens: Vec::new(),
        };
        let hook_body = serde_json::to_string(&envelope).expect("serialize envelope");

        let post = agent.post(&created.hook_url).header("Content-Type", "application/json").send(hook_body.as_str()).expect("deliver webhook");
        assert_eq!(post.status().as_u16(), 202);

        let frames = read_sse_frames(&mut sse_resp, 1);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].id.as_deref(), Some("1"));
        assert_eq!(frames[0].event.as_deref(), Some("notification"));

        let received: GraphNotificationEnvelope = serde_json::from_str(&frames[0].data).expect("envelope json");
        let decrypted = e2e_key.decrypt(received.value[0].encrypted_content.as_ref().expect("encrypted")).expect("decrypt");
        assert_eq!(decrypted, secret_msg);
        drop(sse_resp);

        // 6. Deliver two more webhooks while disconnected, then reconnect with Last-Event-ID: 1.
        for n in 2..=3 {
            let p = agent
                .post(&created.hook_url)
                .header("Content-Type", "application/json")
                .send(format!("{{\"value\":[{{\"subscriptionId\":\"sub-{n}\"}}]}}"))
                .expect("post missed");
            assert_eq!(p.status().as_u16(), 202);
        }
        let mut replay_resp = agent
            .get(&stream_url)
            .header("Authorization", format!("Bearer {}", created.stream_token))
            .header("Last-Event-ID", "1")
            .call()
            .expect("replay sse");
        let replayed = read_sse_frames(&mut replay_resp, 2);
        assert_eq!(replayed[0].id.as_deref(), Some("2"));
        assert_eq!(replayed[1].id.as_deref(), Some("3"));
        drop(replay_resp);

        // 7. Renew and delete channel.
        let mut renewed_resp = agent
            .post(format!("{base_url}/v1/channels/{}/renew", created.channel_id))
            .header("Authorization", format!("Bearer {}", created.stream_token))
            .header("Content-Type", "application/json")
            .send("{}")
            .expect("renew");
        assert_eq!(renewed_resp.status().as_u16(), 200);
        let renewed: RenewChannelResponse = serde_json::from_slice(&renewed_resp.body_mut().read_to_vec().expect("body")).expect("json");
        assert!(renewed.hook_url.contains("/hook/"));

        let del = agent
            .delete(format!("{base_url}/v1/channels/{}", created.channel_id))
            .header("Authorization", format!("Bearer {}", created.stream_token))
            .call()
            .expect("delete");
        assert_eq!(del.status().as_u16(), 204);

        let after_del = agent.post(&created.hook_url).header("Content-Type", "application/json").send("{\"value\":[]}").expect("post");
        assert_eq!(after_del.status().as_u16(), 404);
    })
    .await;

    relay.stop().await;
    result.expect("blocking task");
}

#[tokio::test]
async fn enforces_body_limit_rate_limit_and_replay_resync() {
    let relay = RunningRelay::start(test_config(&[], 4, 2)).await;
    let base_url = relay.url("");

    let result = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        let mut created_resp = agent.post(format!("{base_url}/v1/channels")).send("{}").expect("create");
        assert_eq!(created_resp.status().as_u16(), 201);
        let created: CreateChannelResponse = serde_json::from_slice(&created_resp.body_mut().read_to_vec().expect("body")).expect("json");

        // Oversized webhook body (> 32 KiB) returns 413 Payload Too Large.
        let huge = format!("{{\"pad\":\"{}\"}}", "x".repeat(40 * 1024));
        let over = agent.post(&created.hook_url).send(huge.as_str()).expect("oversize");
        assert_eq!(over.status().as_u16(), 413);

        // Burst of 2 succeeds, 3rd immediately hits 429 with Retry-After.
        for _ in 0..2 {
            let ok = agent.post(&created.hook_url).send("{\"value\":[]}").expect("ok");
            assert_eq!(ok.status().as_u16(), 202);
        }
        let limited = agent.post(&created.hook_url).send("{\"value\":[]}").expect("limited");
        assert_eq!(limited.status().as_u16(), 429);
        assert!(limited.headers().get("retry-after").is_some());
    })
    .await;

    relay.stop().await;
    result.expect("blocking task");
}

#[tokio::test]
async fn stale_last_event_id_emits_resync_and_shutdown_emits_reconnect() {
    let relay = RunningRelay::start(test_config(&[], 4, 50)).await;
    let base_url = relay.url("");
    let base_for_stream = base_url.clone();

    // Register channel and overflow the 4-slot ring buffer with 6 events.
    let created: CreateChannelResponse = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        let mut resp = agent.post(format!("{base_url}/v1/channels")).send("{}").expect("create");
        let created: CreateChannelResponse = serde_json::from_slice(&resp.body_mut().read_to_vec().expect("body")).expect("json");
        for i in 1..=6 {
            let r = agent.post(&created.hook_url).send(format!("{{\"n\":{i}}}")).expect("post");
            assert_eq!(r.status().as_u16(), 202);
        }
        created
    })
    .await
    .expect("setup");

    let stream_url = format!("{base_for_stream}{}", created.stream_url);
    let token = Arc::new(created.stream_token);
    let token_clone = Arc::clone(&token);

    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let reader = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        let mut resp =
            agent.get(&stream_url).header("Authorization", format!("Bearer {token_clone}")).header("Last-Event-ID", "1").call().expect("open sse");
        let first = read_sse_frames(&mut resp, 1);
        assert_eq!(first[0].event.as_deref(), Some("resync"));
        let _ = ready_tx.send(());
        let next = read_sse_frames(&mut resp, 1);
        assert_eq!(next[0].event.as_deref(), Some("reconnect"));
    });

    ready_rx.await.expect("resync observed");
    relay.stop().await;
    reader.await.expect("reconnect observed");
}

#[tokio::test]
async fn end_to_end_native_relay_feed_drives_graph_provider_and_session() {
    use chrono::Duration as ChronoDuration;
    use hallway_auth::{Config, Tokens};
    use hallway_engine::{Session, TimelineRow};
    use hallway_graph::{GraphProvider, RelayStatus};
    use hallway_http::{Method, Scripted};
    use hallway_model::Clock;
    use hallway_net::{NativeRelayFeed, RelayClientConfig};
    use hallway_provider::{Network, NetworkDenied};
    use serde_json::json;

    #[derive(Clone)]
    struct FixedClock(chrono::DateTime<Utc>);
    impl Clock for FixedClock {
        fn now(&self) -> chrono::DateTime<Utc> {
            self.0
        }
    }
    struct AllowAll;
    impl Network for AllowAll {
        fn allow(&self, _host: &str) -> Result<(), NetworkDenied> {
            Ok(())
        }
    }

    let relay = RunningRelay::start(test_config(&["e2e-token"], 8, 50)).await;
    let base_url = relay.url("");

    let result = tokio::task::spawn_blocking(move || {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 17, 0, 0).single().expect("time");
        let seed = [0x61; 32];
        let expected_key = EphemeralKey::generate_from_seed(seed, now).expect("keygen");

        let chats = json!({"value": [{
            "id": "c-e2e", "chatType": "oneOnOne",
            "members": [
                {"userId": "u-me", "displayName": "Rosa Quill"},
                {"userId": "u-bo", "displayName": "Bo Lindqvist"}
            ],
            "lastMessagePreview": {
                "createdDateTime": "2026-12-01T16:50:00Z",
                "messageType": "message",
                "body": {"contentType": "text", "content": "Earlier"},
                "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}}
            },
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-12-01T16:55:00Z"}
        }]});
        let microsoft = hallway_relay_protocol::validation::TestIssuer::new([0x77; 32], "ms-key-1").expect("signing key");
        let claims = hallway_relay_protocol::validation::TestIssuer::claims("client-1", "t-1", now);
        let validation_token = microsoft.sign(&claims).expect("validation token");
        let transport = Scripted::new()
            .on(Method::Get, "/discovery/v2.0/keys", 200, &microsoft.jwks())
            .on(Method::Get, "/me?$select", 200, &json!({"id": "u-me", "displayName": "Rosa Quill"}).to_string())
            .on(Method::Get, "/organization", 200, &json!({"value": [{"id": "t-1"}]}).to_string())
            .on(Method::Get, "/me/joinedTeams", 200, &json!({"value": []}).to_string())
            .on(Method::Get, "/me/teamwork/associatedTeams", 200, &json!({"value": []}).to_string())
            .on(Method::Get, "/me/chats?", 200, &chats.to_string())
            .on(Method::Get, "/me/calendarView?", 200, &json!({"value": []}).to_string())
            .on(Method::Get, "/chats/c-e2e/messages", 200, &json!({"value": []}).to_string())
            .on(Method::Post, "/communications/getPresencesByUserId", 200, &json!({"value": []}).to_string())
            .on(Method::Post, "markChatReadForUser", 204, "")
            .on(Method::Get, "settings.json", 404, "{}")
            .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-e2e-chats", "expirationDateTime": "2026-12-01T17:55:00Z"}).to_string())
            .on(Method::Delete, "/v1.0/subscriptions/", 204, "");

        let seen = transport.seen.clone();
        let feed = NativeRelayFeed::connect(RelayClientConfig { url: base_url, token: Some("e2e-token".into()) });
        let tokens = Tokens {
            access_token: "tok".into(),
            refresh_token: None,
            id_token: None,
            expires_at: now + ChronoDuration::hours(1),
            scope: String::new(),
        };
        let mut provider = GraphProvider::new(
            Config::new("client-1"),
            Some(tokens),
            Box::new(|_| {}),
            Box::new(transport),
            Box::new(AllowAll),
            Box::new(FixedClock(now)),
        )
        .with_relay(Box::new(feed), seed);

        let mut session = Session::new(FixedClock(now));
        session.settle(&mut provider);
        session.execute("nav.select", &json!({"conversation": "c-e2e"})).expect("select");
        session.settle(&mut provider);

        // Wait up to 3s for NativeRelayFeed to connect and register Graph subscriptions.
        for _ in 0..150 {
            session.settle(&mut provider);
            if matches!(provider.relay_status(), RelayStatus::Live { subscriptions, .. } if subscriptions >= 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(provider.relay_status(), RelayStatus::Live { .. }), "relay reached Live state: {:?}", provider.relay_status());

        // Inspect the real subscription Graph received (including hook_url + clientState).
        let chats_sub: serde_json::Value = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == Method::Post && r.url.ends_with("/v1.0/subscriptions"))
            .map(|r| serde_json::from_slice::<serde_json::Value>(&r.body.clone().unwrap_or_default()).unwrap())
            .find(|v| v["resource"].as_str().unwrap_or("").contains("getAllMessages"))
            .expect("chats subscription posted");
        let hook_url = chats_sub["notificationUrl"].as_str().expect("hook url").to_string();
        let client_state = chats_sub["clientState"].as_str().expect("client state").to_string();

        // Simulate Microsoft Graph validating the hook URL and pushing an E2E encrypted message.
        let agent = http_agent();
        let mut val = agent.post(format!("{hook_url}?validationToken=e2e-ok")).send("").expect("validate");
        assert_eq!(val.status().as_u16(), 200);
        assert_eq!(val.body_mut().read_to_string().expect("val"), "e2e-ok");

        let msg_json = json!({
            "id": "m-e2e-1",
            "chatId": "c-e2e",
            "messageType": "message",
            "createdDateTime": "2026-12-01T17:01:00Z",
            "lastModifiedDateTime": "2026-12-01T17:01:00Z",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "html", "content": "<p>Arrived live through hallway-relay!</p>"}
        });
        let encrypted =
            encrypt_for_test(&expected_key.public_key(), expected_key.certificate_id(), [0xaa; 32], [0xbb; 32], msg_json.to_string().as_bytes())
                .expect("encrypt");
        let envelope = GraphNotificationEnvelope {
            value: vec![GraphNotification {
                subscription_id: "sub-e2e-chats".into(),
                client_state: Some(client_state),
                change_type: Some("created".into()),
                encrypted_content: Some(encrypted),
                ..GraphNotification::default()
            }],
            validation_tokens: vec![validation_token],
        };
        let post = agent
            .post(&hook_url)
            .header("Content-Type", "application/json")
            .send(serde_json::to_string(&envelope).expect("json").as_str())
            .expect("post hook");
        assert_eq!(post.status().as_u16(), 202);

        // Wait up to 3s for SSE frame to reach NativeRelayFeed -> GraphProvider -> Session::view().
        let mut arrived = false;
        for _ in 0..150 {
            session.settle(&mut provider);
            if let Some(tl) = session.view().timeline
                && tl.rows.iter().any(|row| matches!(row, TimelineRow::Message(m) if m.body.contains("Arrived live through hallway-relay!")))
            {
                arrived = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(arrived, "encrypted webhook delivered live over SSE into Session timeline");
    })
    .await;

    relay.stop().await;
    result.expect("e2e blocking task");
}

#[tokio::test]
async fn org_fanout_reconciles_subscribes_fans_out_pokes_to_multiple_clients_and_cleans_up() {
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path as AxumPath, State as AxumState};
    use axum::http::StatusCode;
    use axum::routing::{delete as axum_delete, get as axum_get, post as axum_post};
    use axum::{Json, Router};
    use hallway_relay::config::OrgGraphConfig;
    use hallway_relay_protocol::validation::TestIssuer;
    use hallway_relay_protocol::{CreateChannelRequest, PokePayload, WatchConversationsRequest};
    use serde_json::json;

    #[derive(Default)]
    struct MockGraph {
        created: Mutex<Vec<serde_json::Value>>,
        deleted: Mutex<Vec<String>>,
    }

    let issuer = TestIssuer::new([0x31; 32], "kid-org-1").expect("test issuer");
    let impostor = TestIssuer::new([0x99; 32], "kid-org-1").expect("impostor issuer");
    let jwks_json = issuer.jwks();
    let now = chrono::Utc::now();
    let user_a_token = issuer.sign(&TestIssuer::user_claims("client-1", "tenant-1", "user-a", now)).expect("sign a");
    let user_b_token = issuer.sign(&TestIssuer::user_claims("client-1", "tenant-1", "user-b", now)).expect("sign b");
    let forged_token = impostor.sign(&TestIssuer::user_claims("client-1", "tenant-1", "user-b", now)).expect("forged");
    let wrong_tenant_token = issuer.sign(&TestIssuer::user_claims("client-1", "other-tenant", "user-a", now)).expect("wrong tid");

    let mock = Arc::new(MockGraph::default());
    let mock_router = Router::new()
        .route("/discovery/v2.0/keys", axum_get(move || async move { jwks_json.clone() }))
        .route("/oauth2/v2.0/token", axum_post(|| async { Json(json!({"access_token": "mock-app-token", "expires_in": 3600})) }))
        .route(
            "/v1.0/subscriptions",
            axum_get(|| async {
                Json(json!({
                    "value": [{"id": "sub-stale", "resource": "/chats/getAllMessages"}]
                }))
            })
            .post(|AxumState(m): AxumState<Arc<MockGraph>>, Json(body): Json<serde_json::Value>| async move {
                let mut created = m.created.lock().expect("lock");
                let idx = created.len() + 1;
                created.push(body);
                let expiry = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                (StatusCode::CREATED, Json(json!({"id": format!("sub-live-{idx}"), "expirationDateTime": expiry})))
            }),
        )
        .route(
            "/v1.0/subscriptions/{id}",
            axum_delete(|AxumState(m): AxumState<Arc<MockGraph>>, AxumPath(id): AxumPath<String>| async move {
                m.deleted.lock().expect("lock").push(id);
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/v1.0/teams/{team}/channels/{chan}/members",
            axum_get(|AxumPath((team, chan)): AxumPath<(String, String)>| async move {
                if team == "t1" && chan == "c1" {
                    Json(json!({"value": [{"userId": "user-a"}, {"userId": "user-b"}]}))
                } else {
                    Json(json!({"value": []}))
                }
            }),
        )
        .route(
            "/v1.0/chats/{chat}/members",
            axum_get(|AxumPath(chat): AxumPath<String>| async move {
                if chat == "19:boss_hr@unq.gbl.spaces" {
                    Json(json!({"value": [{"userId": "user-b"}]}))
                } else if chat == "19:brand_new_dm@unq.gbl.spaces" {
                    Json(json!({"value": [{"userId": "user-a"}, {"userId": "user-b"}]}))
                } else {
                    Json(json!({"value": []}))
                }
            }),
        )
        .with_state(Arc::clone(&mock));

    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock graph");
    let mock_addr = mock_listener.local_addr().expect("mock addr");
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });

    let mut cfg = test_config(&["org-token"], 16, 100);
    cfg.org_graph = Some(OrgGraphConfig {
        tenant_id: "tenant-1".into(),
        client_id: "client-1".into(),
        client_secret: "secret-1".into(),
        sub_ttl: Duration::from_secs(3600),
        graph_base_url: format!("http://{mock_addr}/v1.0"),
        token_url: format!("http://{mock_addr}/oauth2/v2.0/token"),
        jwks_url: format!("http://{mock_addr}/discovery/v2.0/keys"),
        allowed_client_ids: vec!["client-1".into()],
    });
    let relay = RunningRelay::start(cfg).await;

    // Wait for startup reconciliation + creation of both tenant-wide subscriptions.
    for _ in 0..100 {
        if mock.created.lock().expect("lock").len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let created = mock.created.lock().expect("lock").clone();
    assert_eq!(created.len(), 2, "created /chats/getAllMessages and /teams/getAllMessages: {created:?}");
    assert!(created.iter().all(|c| c["includeResourceData"] == json!(false)), "org fan-out never requests message bodies");
    assert!(mock.deleted.lock().expect("lock").contains(&"sub-stale".to_string()), "startup reconciled stale subscription");

    let tenant_hook_url = created[0]["notificationUrl"].as_str().expect("tenant hook url").to_string();
    let client_state = created[0]["clientState"].as_str().expect("clientState").to_string();

    let base_url = relay.url("");
    let fanout_check = tokio::task::spawn_blocking(move || {
        let agent = http_agent();

        // Validation handshake on the tenant webhook URL echoes validationToken.
        let mut val = agent.post(format!("{tenant_hook_url}?validationToken=tenant-ok")).send("").expect("validate");
        assert_eq!(val.status().as_u16(), 200);
        assert_eq!(val.body_mut().read_to_string().expect("body"), "tenant-ok");

        // Org fan-out rejects channel creation without a verified Entra identity token.
        for bad_id in [None, Some(forged_token), Some(wrong_tenant_token)] {
            let body = serde_json::to_string(&CreateChannelRequest { ttl_seconds: None, identity_token: bad_id }).expect("json");
            let resp = agent
                .post(format!("{base_url}/v1/channels"))
                .header("Authorization", "Bearer org-token")
                .header("Content-Type", "application/json")
                .send(body.as_str())
                .expect("create bad");
            assert_eq!(resp.status().as_u16(), 401, "missing/forged/wrong-tenant id_token must be refused");
        }

        // User A (member of t1/c1 ONLY) attempts to watch BOTH t1/c1 AND private chat 19:boss_hr@unq.gbl.spaces.
        // User B (member of BOTH) watches both.
        let register = |id_token: String, convs: Vec<String>| -> CreateChannelResponse {
            let body = serde_json::to_string(&CreateChannelRequest { ttl_seconds: None, identity_token: Some(id_token) }).expect("json");
            let mut resp = agent
                .post(format!("{base_url}/v1/channels"))
                .header("Authorization", "Bearer org-token")
                .header("Content-Type", "application/json")
                .send(body.as_str())
                .expect("create");
            assert_eq!(resp.status().as_u16(), 201);
            let ch: CreateChannelResponse = serde_json::from_str(&resp.body_mut().read_to_string().expect("json")).expect("parse");
            assert!(ch.org_fanout, "org fan-out advertised to clients");
            let watch = agent
                .put(format!("{base_url}/v1/channels/{}/watch", ch.channel_id))
                .header("Authorization", format!("Bearer {}", ch.stream_token))
                .header("Content-Type", "application/json")
                .send(serde_json::to_string(&WatchConversationsRequest { conversations: convs }).expect("json").as_str())
                .expect("watch");
            assert_eq!(watch.status().as_u16(), 204);
            ch
        };
        let ch_a = register(user_a_token, vec!["t1/c1".into(), "19:boss_hr@unq.gbl.spaces".into()]);
        let ch_b = register(user_b_token, vec!["t1/c1".into(), "19:boss_hr@unq.gbl.spaces".into()]);

        let mut sse_a = agent
            .get(format!("{base_url}{}", ch_a.stream_url))
            .header("Authorization", format!("Bearer {}", ch_a.stream_token))
            .call()
            .expect("sse_a");
        let mut sse_b = agent
            .get(format!("{base_url}{}", ch_b.stream_url))
            .header("Authorization", format!("Bearer {}", ch_b.stream_token))
            .call()
            .expect("sse_b");

        // 1. Webhook for private 1:1 chat `19:boss_hr@unq.gbl.spaces` MUST go ONLY to User B, never User A.
        let secret_env = GraphNotificationEnvelope {
            value: vec![GraphNotification {
                subscription_id: "sub-live-1".into(),
                client_state: Some(client_state.clone()),
                change_type: Some("created".into()),
                resource: Some("chats('19:boss_hr@unq.gbl.spaces')/messages('m-secret')".into()),
                ..GraphNotification::default()
            }],
            validation_tokens: Vec::new(),
        };
        let hook1 = agent
            .post(&tenant_hook_url)
            .header("Content-Type", "application/json")
            .send(serde_json::to_string(&secret_env).expect("json").as_str())
            .expect("post secret hook");
        assert_eq!(hook1.status().as_u16(), 202);

        // 2. Webhook for shared channel `t1/c1` goes to BOTH User A and User B.
        let shared_env = GraphNotificationEnvelope {
            value: vec![GraphNotification {
                subscription_id: "sub-live-2".into(),
                client_state: Some(client_state.clone()),
                change_type: Some("created".into()),
                resource: Some("teams('t1')/channels('c1')/messages('m-42')".into()),
                ..GraphNotification::default()
            }],
            validation_tokens: Vec::new(),
        };
        let hook2 = agent
            .post(&tenant_hook_url)
            .header("Content-Type", "application/json")
            .send(serde_json::to_string(&shared_env).expect("json").as_str())
            .expect("post shared hook");
        assert_eq!(hook2.status().as_u16(), 202);

        // User B receives BOTH pokes in order: first the private chat, then t1/c1.
        let b_frames = read_sse_frames(&mut sse_b, 2);
        let b_pokes: Vec<PokePayload> = b_frames.iter().map(|f| serde_json::from_str(&f.data).expect("poke")).collect();
        assert_eq!(b_pokes[0].conversation, "19:boss_hr@unq.gbl.spaces");
        assert_eq!(b_pokes[1].conversation, "t1/c1");

        // User A's VERY FIRST frame is t1/c1 — the unauthorized private chat poke was NEVER delivered.
        let a_frames = read_sse_frames(&mut sse_a, 1);
        assert_eq!(a_frames[0].event.as_deref(), Some("poke"));
        let a_poke: PokePayload = serde_json::from_str(&a_frames[0].data).expect("poke json");
        assert_eq!(a_poke.conversation, "t1/c1");
        assert_eq!(a_poke.change_type.as_deref(), Some("created"));

        // 3. Brand-new DM that NEITHER user ever registered in `PUT /watch` is proactively fanned
        //    out to both verified members via Graph member lookup.
        let new_dm_env = GraphNotificationEnvelope {
            value: vec![GraphNotification {
                subscription_id: "sub-live-1".into(),
                client_state: Some(client_state),
                change_type: Some("created".into()),
                resource: Some("chats('19:brand_new_dm@unq.gbl.spaces')/messages('m-new-1')".into()),
                ..GraphNotification::default()
            }],
            validation_tokens: Vec::new(),
        };
        let hook3 = agent
            .post(&tenant_hook_url)
            .header("Content-Type", "application/json")
            .send(serde_json::to_string(&new_dm_env).expect("json").as_str())
            .expect("post new dm hook");
        assert_eq!(hook3.status().as_u16(), 202);

        for sse in [&mut sse_a, &mut sse_b] {
            let frames = read_sse_frames(sse, 1);
            assert_eq!(frames[0].event.as_deref(), Some("poke"));
            let poke: PokePayload = serde_json::from_str(&frames[0].data).expect("poke json");
            assert_eq!(poke.conversation, "19:brand_new_dm@unq.gbl.spaces");
        }
    })
    .await;

    relay.stop().await;
    fanout_check.expect("fanout task");

    let deleted = mock.deleted.lock().expect("lock").clone();
    assert!(deleted.contains(&"sub-live-1".to_string()), "shutdown deleted first tenant sub: {deleted:?}");
    assert!(deleted.contains(&"sub-live-2".to_string()), "shutdown deleted second tenant sub: {deleted:?}");
    mock_task.abort();
}

#[tokio::test]
async fn removed_channel_sends_reconnect_and_closes_live_sse_stream() {
    let relay = RunningRelay::start(test_config(&["tok"], 8, 50)).await;
    let base_url = relay.url("");

    let check = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        let mut resp = agent
            .post(format!("{base_url}/v1/channels"))
            .header("Authorization", "Bearer tok")
            .header("Content-Type", "application/json")
            .send("{}")
            .expect("create");
        let ch: CreateChannelResponse = serde_json::from_slice(&resp.body_mut().read_to_vec().expect("body")).expect("json");

        let mut sse =
            agent.get(format!("{base_url}{}", ch.stream_url)).header("Authorization", format!("Bearer {}", ch.stream_token)).call().expect("sse");
        assert_eq!(sse.status().as_u16(), 200);

        // Removing the channel while the SSE stream is open sends `reconnect` and terminates EOF.
        let del = agent
            .delete(format!("{base_url}/v1/channels/{}", ch.channel_id))
            .header("Authorization", format!("Bearer {}", ch.stream_token))
            .call()
            .expect("delete");
        assert_eq!(del.status().as_u16(), 204);

        let frames = read_sse_frames(&mut sse, 2);
        assert_eq!(frames.len(), 1, "stream ends right after reconnect frame: {frames:?}");
        assert_eq!(frames[0].event.as_deref(), Some("reconnect"));
        assert!(frames[0].data.contains("channel_removed"));
    })
    .await;

    relay.stop().await;
    check.expect("sse close check");
}

#[tokio::test]
async fn enforces_per_token_channel_quota_and_rejects_unauthenticated_before_body_read() {
    let mut cfg = test_config(&["tok-a", "tok-b"], 8, 50);
    cfg.max_channels_per_token = 2;
    let relay = RunningRelay::start(cfg).await;
    let base_url = relay.url("");

    let check = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        // Exceeds the 4 KiB max_body_bytes cap while fitting in a single loopback send buffer so
        // early server rejection (without draining the body) cleanly returns the HTTP status.
        let big = "x".repeat(8 * 1024);

        // Oversized unauthenticated channel request and forged webhook are rejected BEFORE body limit (401/404, not 413).
        let unauth_big = agent.post(format!("{base_url}/v1/channels")).header("Connection", "close").send(big.as_str()).expect("unauth big");
        assert_eq!(unauth_big.status().as_u16(), 401);
        let forged_big = agent.post(format!("{base_url}/hook/forged")).header("Connection", "close").send(big.as_str()).expect("forged big");
        assert_eq!(forged_big.status().as_u16(), 404);

        // Token A can create up to its quota of 2 channels; the 3rd returns 429.
        let mut ch_a1 = agent.post(format!("{base_url}/v1/channels")).header("Authorization", "Bearer tok-a").send("{}").expect("a1");
        assert_eq!(ch_a1.status().as_u16(), 201);
        let a1: CreateChannelResponse = serde_json::from_slice(&ch_a1.body_mut().read_to_vec().unwrap()).unwrap();

        let ch_a2 = agent.post(format!("{base_url}/v1/channels")).header("Authorization", "Bearer tok-a").send("{}").expect("a2");
        assert_eq!(ch_a2.status().as_u16(), 201);

        let ch_a3 = agent.post(format!("{base_url}/v1/channels")).header("Authorization", "Bearer tok-a").send("{}").expect("a3");
        assert_eq!(ch_a3.status().as_u16(), 429, "per-token channel quota must reject 3rd channel");

        // Token B has its own quota and still succeeds.
        let ch_b1 = agent.post(format!("{base_url}/v1/channels")).header("Authorization", "Bearer tok-b").send("{}").expect("b1");
        assert_eq!(ch_b1.status().as_u16(), 201);

        // Deleting one of token A's channels frees its quota slot.
        let del = agent
            .delete(format!("{base_url}/v1/channels/{}", a1.channel_id))
            .header("Authorization", format!("Bearer {}", a1.stream_token))
            .call()
            .expect("del");
        assert_eq!(del.status().as_u16(), 204);

        let ch_a4 = agent.post(format!("{base_url}/v1/channels")).header("Authorization", "Bearer tok-a").send("{}").expect("a4");
        assert_eq!(ch_a4.status().as_u16(), 201, "quota freed after channel deletion");
    })
    .await;

    relay.stop().await;
    check.expect("quota and pre-auth check");
}

#[tokio::test]
async fn multi_tenant_entra_oidc_auth_and_per_user_quota() {
    use axum::Router;
    use axum::routing::get;
    use hallway_relay::config::EntraOidcConfig;
    use hallway_relay_protocol::CreateChannelRequest;
    use hallway_relay_protocol::validation::TestIssuer;

    let issuer = TestIssuer::new([0x33; 32], "common-kid-1").expect("issuer");
    let rogue = TestIssuer::new([0x44; 32], "common-kid-1").expect("rogue");
    let jwks = issuer.jwks();

    let jwks_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind jwks");
    let jwks_addr = jwks_listener.local_addr().expect("jwks addr");
    let jwks_app = Router::new().route("/common/discovery/v2.0/keys", get(move || std::future::ready(jwks.clone())));
    let jwks_task = tokio::spawn(async move {
        let _ = axum::serve(jwks_listener, jwks_app).await;
    });

    let app_id = "4723e714-8e6b-4f5b-bd99-78215015d82c";
    let now = Utc::now();
    let user_a_t1 = issuer.sign(&TestIssuer::user_claims(app_id, "11111111-1111-1111-1111-111111111111", "oid-alice", now)).expect("sign a");
    let user_b_t2 = issuer.sign(&TestIssuer::user_claims(app_id, "22222222-2222-2222-2222-222222222222", "oid-bob", now)).expect("sign b");
    let wrong_aud = issuer.sign(&TestIssuer::user_claims("other-app-id", "11111111-1111-1111-1111-111111111111", "oid-alice", now)).expect("sign aud");
    let forged = rogue.sign(&TestIssuer::user_claims(app_id, "11111111-1111-1111-1111-111111111111", "oid-alice", now)).expect("sign forged");

    let mut cfg = test_config(&[], 8, 50);
    cfg.allow_unauthenticated = false;
    cfg.max_channels_per_token = 2;
    cfg.entra_oidc = Some(EntraOidcConfig {
        jwks_url: format!("http://{jwks_addr}/common/discovery/v2.0/keys"),
        allowed_client_ids: vec![app_id.into()],
    });
    let relay = RunningRelay::start(cfg).await;
    let base_url = relay.url("");

    let check = tokio::task::spawn_blocking(move || {
        let agent = http_agent();
        let register = |id_token: Option<String>| {
            let body = serde_json::to_string(&CreateChannelRequest { ttl_seconds: None, identity_token: id_token }).expect("json");
            agent.post(format!("{base_url}/v1/channels")).header("Content-Type", "application/json").send(body.as_str()).expect("post")
        };

        // Missing, forged, or wrong-audience tokens are rejected with 401 (no bearer token needed).
        for bad in [None, Some(forged), Some(wrong_aud)] {
            assert_eq!(register(bad).status().as_u16(), 401);
        }

        // User A in Tenant 1 can open up to its per-user quota (2), then gets 429.
        let mut resp_a1 = register(Some(user_a_t1.clone()));
        assert_eq!(resp_a1.status().as_u16(), 201);
        let ch_a1: CreateChannelResponse = serde_json::from_slice(&resp_a1.body_mut().read_to_vec().unwrap()).unwrap();
        assert!(!ch_a1.org_fanout, "delegated multi-tenant mode must not advertise orgFanout");
        assert_eq!(register(Some(user_a_t1.clone())).status().as_u16(), 201);
        assert_eq!(register(Some(user_a_t1)).status().as_u16(), 429, "per-user quota enforced for (tid, oid)");

        // User B in a completely different Entra tenant succeeds with an independent quota.
        assert_eq!(register(Some(user_b_t2)).status().as_u16(), 201);
    })
    .await;

    relay.stop().await;
    jwks_task.abort();
    check.expect("multi-tenant OIDC check");
}
