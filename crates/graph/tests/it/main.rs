//! The Graph provider driven through a real session over a scripted transport.
//!
//! Provenance: every answer below is our own synthetic data, written to the shapes Microsoft
//! documents for Graph v1.0 (learn.microsoft.com/graph/api/resources/*). The people, teams and
//! messages are invented.

mod changes;
mod live;
mod relay;

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, TimeZone, Utc};
use hallway_auth::{Config, Tokens};
use hallway_engine::{Session, TimelineRow, View};
use hallway_graph::GraphProvider;
use hallway_http::{Method, Response, Scripted};
use hallway_model::Clock;
use hallway_provider::{DenyNetwork, Network, NetworkDenied};
use serde_json::json;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 24, 15, 30, 0).single().unwrap()
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<DateTime<Utc>>>);

impl TestClock {
    fn advance(&self, d: Duration) {
        *self.0.lock().unwrap() += d;
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

struct AllowAll;

impl Network for AllowAll {
    fn allow(&self, _host: &str) -> Result<(), NetworkDenied> {
        Ok(())
    }
}

const ME: &str = "u-me";

/// A small tenant: one team with two channels, a read 1:1 chat, an unread group chat and a
/// hidden chat.
fn tenant() -> Scripted {
    let chats_members = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "topic": null, "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}]},
        {"id": "c-group", "chatType": "group", "topic": "Kiln schedule", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"},
            {"userId": "u-ama", "displayName": "Ama Serwaa"}]},
        {"id": "c-hidden", "chatType": "oneOnOne", "members": [{"userId": "u-old", "displayName": "Former Colleague"}]}
    ]});
    let chats_previews = json!({"value": [
        {"id": "c-dm", "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z"},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}},
        {"id": "c-group", "lastMessagePreview": {"createdDateTime": "2026-11-24T15:00:00Z"},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T14:00:00Z"}},
        {"id": "c-hidden", "lastMessagePreview": {"createdDateTime": "2026-10-01T09:00:00Z"},
         "viewpoint": {"isHidden": true, "lastMessageReadDateTime": null}}
    ]});
    // Graph answers one list with members and last messages where it can (merged here).
    let mut both = chats_members.clone();
    for (chat, preview) in both["value"].as_array_mut().unwrap().iter_mut().zip(chats_previews["value"].as_array().unwrap()) {
        chat["lastMessagePreview"] = preview["lastMessagePreview"].clone();
        chat["viewpoint"] = preview["viewpoint"].clone();
    }
    let group_messages = json!({"value": [
        {"id": "g3", "messageType": "message", "createdDateTime": "2026-11-24T15:00:00Z",
         "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}},
         "body": {"contentType": "html", "content": "<p>Firing moved to <b>Thursday</b>, <at id=\"0\">Rosa</at></p><img src=\"https://graph.microsoft.com/v1.0/chats/c-group/messages/g3/hostedContents/h1/$value\" alt=\"kiln shelf\">"},
         "mentions": [{"id": 0, "mentionText": "Rosa", "mentioned": {"user": {"id": ME, "displayName": "Rosa Quill"}}}],
         "reactions": [{"reactionType": "like", "user": {"user": {"id": "u-bo"}}}]},
        {"id": "g2", "messageType": "systemEventMessage", "createdDateTime": "2026-11-24T14:30:00Z", "from": null,
         "body": {"contentType": "html", "content": "<systemEventMessage/>"}},
        {"id": "g1", "messageType": "message", "createdDateTime": "2026-11-24T13:00:00Z",
         "from": {"user": {"id": "u-new", "displayName": "Noor Haddad"}},
         "body": {"contentType": "text", "content": "Glaze order is in."}}
    ]});
    let channel_messages = json!({"value": [
        {"id": "r1", "createdDateTime": "2026-11-23T10:00:00Z", "messageType": "message", "subject": "Studio move",
         "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
         "body": {"contentType": "html", "content": "<p>Boxes arrive Monday.</p>"},
         "replies": [
            {"id": "r1a", "replyToId": "r1", "createdDateTime": "2026-11-23T11:00:00Z", "messageType": "message",
             "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}}, "body": {"contentType": "html", "content": "I can help."}},
            {"id": "r1b", "replyToId": "r1", "createdDateTime": "2026-11-23T12:00:00Z", "messageType": "message",
             "deletedDateTime": "2026-11-23T12:05:00Z", "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
             "body": {"contentType": "html", "content": ""}}
         ]}
    ], "@odata.nextLink": "https://graph.microsoft.com/v1.0/teams/t-1/channels/ch-gen/messages?$skiptoken=page2"});
    Scripted::new()
        .on(Method::Get, "/me?$select", 200, &json!({"id": ME, "displayName": "Rosa Quill"}).to_string())
        .on(Method::Get, "/organization", 200, &json!({"value": [{"id": "tenant-1"}]}).to_string())
        .on(
            Method::Get,
            "/me/joinedTeams",
            200,
            &json!({"value": [{"id": "t-1", "displayName": "Pottery Collective", "internalId": "ch-gen"}]}).to_string(),
        )
        .on(
            Method::Get,
            "/teams/t-1/channels?",
            200,
            &json!({"value": [{"id": "ch-gen", "displayName": "General"}, {"id": "ch-glaze", "displayName": "Glazes"}]}).to_string(),
        )
        .on(Method::Get, "/me/chats?$expand=members,lastMessagePreview", 200, &both.to_string())
        .on(Method::Get, "/me/chats?$expand=members", 200, &chats_members.to_string())
        .on(Method::Get, "/me/chats?$expand=lastMessagePreview", 200, &chats_previews.to_string())
        .on(
            Method::Post,
            "/communications/getPresencesByUserId",
            200,
            &json!({"value": [{"id": "u-bo", "availability": "Busy"}, {"id": "u-ama", "availability": "Available"}]}).to_string(),
        )
        .on(Method::Get, "/chats/c-group/messages", 200, &group_messages.to_string())
        .on(Method::Get, "/chats/c-dm/messages", 200, &json!({"value": []}).to_string())
        .on(Method::Get, "/channels/ch-gen/messages?$top", 200, &channel_messages.to_string())
        .on(Method::Get, "skiptoken=page2", 200, &json!({"value": []}).to_string())
        // The person kept the General channel in the sidebar on another device.
        .on(Method::Get, "/me/drive/special/approot:/settings.json:/content", 200, &json!({"version": 1, "sidebar": ["t-1/ch-gen"]}).to_string())
        .on(Method::Put, "/me/drive/special/approot:/settings.json:/content", 200, "{}")
        .on(Method::Get, "/channels/ch-glaze/messages?$top", 200, &json!({"value": []}).to_string())
}

fn tokens(expires_in_minutes: i64) -> Tokens {
    Tokens {
        access_token: "access-1".into(),
        refresh_token: Some("refresh-1".into()),
        id_token: None,
        expires_at: t0() + Duration::minutes(expires_in_minutes),
        scope: String::new(),
    }
}

struct Run {
    session: Session,
    provider: GraphProvider,
    clock: TestClock,
    seen: Arc<Mutex<Vec<hallway_http::Request>>>,
    saved: Arc<Mutex<Vec<Option<Tokens>>>>,
}

impl Run {
    fn new(transport: Scripted, tokens: Option<Tokens>) -> Self {
        Self::with_network(transport, tokens, Box::new(AllowAll))
    }

    fn with_network(transport: Scripted, tokens: Option<Tokens>, network: Box<dyn Network + Send>) -> Self {
        let clock = TestClock(Arc::new(Mutex::new(t0())));
        let seen = transport.seen.clone();
        let saved = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        let provider = GraphProvider::new(
            Config::new("client-1"),
            tokens,
            Box::new(move |t| sink.lock().unwrap().push(t.cloned())),
            Box::new(transport),
            network,
            Box::new(clock.clone()),
        );
        let mut run = Self { session: Session::new(clock.clone()), provider, clock, seen, saved };
        run.settle();
        run
    }

    /// A run that first shows `copy` (the saved copy), as the apps do before Graph answers.
    fn with_copy(transport: Scripted, tokens: Option<Tokens>, copy: hallway_engine::saved::SavedCopy) -> Self {
        let clock = TestClock(Arc::new(Mutex::new(t0())));
        let seen = transport.seen.clone();
        let saved = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        let provider = GraphProvider::new(
            Config::new("client-1"),
            tokens,
            Box::new(move |t| sink.lock().unwrap().push(t.cloned())),
            Box::new(transport),
            Box::new(AllowAll),
            Box::new(clock.clone()),
        );
        let mut session = Session::new(clock.clone());
        assert!(session.restore(copy), "the copy is shown");
        let mut run = Self { session, provider, clock, seen, saved };
        run.settle();
        run
    }

    fn settle(&mut self) {
        self.session.settle(&mut self.provider);
    }

    fn run(&mut self, id: &str, params: serde_json::Value) {
        self.session.execute(id, &params).unwrap_or_else(|e| panic!("{id}: {e}"));
        self.settle();
    }

    fn view(&self) -> View {
        self.session.view()
    }

    fn requests_to(&self, pattern: &str) -> Vec<hallway_http::Request> {
        self.seen.lock().unwrap().iter().filter(|r| r.url.contains(pattern)).cloned().collect()
    }
}

fn row<'a>(view: &'a View, conversation: &str) -> Option<&'a hallway_engine::SidebarRow> {
    view.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation.as_str() == conversation)
}

fn bodies(view: &View) -> Vec<String> {
    view.timeline
        .as_ref()
        .map(|t| t.rows.iter().filter_map(|r| if let TimelineRow::Message(m) = r { Some(m.body.clone()) } else { None }).collect())
        .unwrap_or_default()
}

#[test]
fn the_tenant_shows_up_with_unread_chats_loaded_and_read_ones_left_for_later() {
    let r = Run::new(tenant(), Some(tokens(60)));
    let v = r.view();
    assert!(row(&v, "t-1/ch-gen").is_some_and(|x| x.selected), "the kept channel shows, and opens first");
    assert!(row(&v, "t-1/ch-glaze").is_none(), "other channels wait in the browser until the person adds them");
    assert!(row(&v, "c-hidden").is_none(), "hidden chats stay hidden");
    assert!(row(&v, "c-dm").is_some_and(|x| x.label.contains("Bo")), "a 1:1 chat is named after the other person");
    assert!(row(&v, "c-group").is_some_and(|x| x.unread > 0 && x.mentions > 0), "the unread group chat counts its message and mention");
    assert!(r.requests_to("/chats/c-group/messages").len() == 1);
    assert!(r.requests_to("/chats/c-dm/messages").is_empty(), "a read chat is not loaded until opened");
    for req in r.seen.lock().unwrap().iter() {
        assert!(req.headers.iter().any(|(n, v)| n == "Authorization" && v == "Bearer access-1"), "{req:?} carries the token");
    }
}

#[test]
fn channels_are_listed_after_the_first_screen_and_found_in_the_browser() {
    let mut r = Run::new(tenant(), Some(tokens(60)));
    let first = r.requests_to("/me/chats").len();
    assert!(first >= 1 && r.requests_to("/teams/t-1/channels?").len() == 1, "the team's channels are listed once, after the snapshot");
    assert!(r.view().sidebar.status.is_none(), "the listing has finished");
    r.run("browse.open", json!({}));
    let names: Vec<String> = r.view().browser.unwrap().rows.iter().map(|b| b.label.clone()).collect();
    // The team's main channel (its thread id, internalId) goes by the team's slugified name.
    assert!(names.contains(&"pottery-collective".to_string()) && names.contains(&"glazes".to_string()), "{names:?}");
    r.run("browse.accept", json!({"index": 0}));
    assert!(r.view().sidebar.sections.iter().any(|s| s.id == "channels" && !s.rows.is_empty()), "opening a channel adds it");
}

#[test]
fn a_channel_kept_in_the_sidebar_opens_before_its_team_is_listed() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    let listed = r.requests_to("/teams/t-1/channels?").len();
    // A channel's id names its team: no listing is needed to read it.
    r.run("nav.select", json!({"conversation": "t-1/ch-glaze"}));
    assert_eq!(r.requests_to("/teams/t-1/channels/ch-glaze/messages").len(), 1);
    assert_eq!(r.requests_to("/teams/t-1/channels?").len(), listed, "no listing to open it");
}

#[test]
fn an_event_in_a_chat_doesnt_make_it_recent_or_unread_but_a_meetings_does() {
    // An old group chat whose last thing is an event (someone added, a call ended), not a message.
    let both = json!({"value": [
        {"id": "c-old", "chatType": "group", "topic": "Old planning", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T14:00:00Z", "messageType": "systemEventMessage", "body": {"contentType": "html", "content": "<systemEventMessage/>"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-01-10T09:00:00Z"}},
        {"id": "c-meet", "chatType": "meeting", "topic": "Kiln review", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T14:00:00Z", "messageType": "systemEventMessage", "body": {"contentType": "html", "content": "<systemEventMessage/>"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-20T09:00:00Z"}},
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z", "messageType": "message", "body": {"contentType": "text", "content": "see you"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}}
    ]});
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(
        Method::Get,
        "/me/chats?$expand=members,lastMessagePreview",
        Ok(Response::new(200, both.to_string())),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    // Meetings start collapsed.
    r.run("sidebar.toggleSection", json!({"section": "meetings"}));
    let v = r.view();
    assert!(row(&v, "c-old").is_none(), "an event isn't activity: the old chat stays in the history, not the sidebar");
    assert!(row(&v, "c-dm").is_some(), "a chat with a recent message shows");
    assert!(row(&v, "c-meet").is_some(), "a meeting's event is the meeting: it shows under Meetings");
}

#[test]
fn an_old_chat_with_nothing_left_to_read_doesnt_hang_around_as_unread() {
    let chat = |id: &str, at: &str, read: &str, from: &str| {
        json!({"id": id, "chatType": "group", "topic": id, "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": at, "messageType": "message", "body": {"contentType": "text", "content": "hi"},
            "from": {"user": {"id": from, "displayName": "x"}}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": read}})
    };
    let both = json!({"value": [
        // Three weeks ago: older than the recent chats, so only being unread could show them.
        // My own message last, after Teams last saw me read it.
        chat("c-mine", "2026-11-04T10:00:00Z", "2026-11-03T10:00:00Z", ME),
        // Someone else's, but the history has been deleted since.
        chat("c-gone", "2026-11-04T10:00:00Z", "2026-11-03T10:00:00Z", "u-bo"),
        // Someone else's, but Graph won't give the messages.
        chat("c-shut", "2026-11-04T10:00:00Z", "2026-11-03T10:00:00Z", "u-bo"),
        // Someone else's, still there: unread.
        chat("c-new", "2026-11-04T10:00:00Z", "2026-11-03T10:00:00Z", "u-bo"),
        // Someone else's, months ago: the summary alone doesn't bring it back.
        chat("c-ancient", "2026-03-02T10:00:00Z", "2026-03-01T10:00:00Z", "u-bo"),
    ]});
    let mine = json!({"value": [{"id": "x1", "messageType": "message", "createdDateTime": "2026-11-04T10:00:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "text", "content": "done"}}]});
    let fresh = json!({"value": [{"id": "y1", "messageType": "message", "createdDateTime": "2026-11-04T10:00:00Z",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}}, "body": {"contentType": "text", "content": "still there?"}}]});
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/me/chats?$expand=members,lastMessagePreview", Ok(Response::new(200, both.to_string())))
        .on(Method::Get, "/chats/c-mine/messages", 200, &mine.to_string())
        .on(Method::Get, "/chats/c-gone/messages", 200, &json!({"value": []}).to_string())
        .on(Method::Get, "/chats/c-new/messages", 200, &fresh.to_string())
        .on(Method::Get, "/chats/c-shut/messages", 403, r#"{"error":{"code":"Forbidden","message":"no access"}}"#)
        .on(Method::Get, "/chats/c-ancient/messages", 200, &fresh.to_string());
    let r = Run::new(transport, Some(tokens(60)));
    let v = r.view();
    assert!(row(&v, "c-mine").is_none(), "my own message isn't something to read");
    assert!(row(&v, "c-gone").is_none(), "nothing left to read");
    assert!(row(&v, "c-shut").is_none(), "nothing that can be read");
    assert!(row(&v, "c-ancient").is_none(), "an unread from months ago stays in the history");
    assert!(row(&v, "c-new").is_some_and(|x| x.unread > 0), "a message from someone else still is");
}

#[test]
fn someone_found_in_the_directory_gets_a_chat_made_with_them() {
    let found = json!({"value": [{"id": "u-cy", "displayName": "Cyrus Ombati"}]});
    let made = json!({"id": "c-cy", "chatType": "oneOnOne", "topic": null});
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/users?$search=", 200, &found.to_string())
        .on(Method::Post, "/v1.0/chats", 201, &made.to_string())
        .on(Method::Get, "/chats/c-cy/messages", 200, &json!({"value": []}).to_string());
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.quickSwitch", json!({}));
    r.run("quickSwitch.setQuery", json!({"query": "cyr"}));
    let asked = r.requests_to("/users?$search=");
    assert_eq!(asked.len(), 1, "the directory is asked once for what was typed");
    assert!(asked[0].url.contains("displayName%3Acyr"), "{}", asked[0].url);
    assert!(asked[0].headers.iter().any(|(n, v)| n == "ConsistencyLevel" && v == "eventual"), "Graph searches the directory only with this");
    let sw = r.view().quick_switcher.unwrap();
    let i = sw.results.iter().position(|x| x.label == "Cyrus Ombati").expect("offered");

    r.run("quickSwitch.accept", json!({"index": i}));
    let made =
        r.requests_to("/v1.0/chats").into_iter().find(|q| q.method == Method::Post && q.url.ends_with("/v1.0/chats")).expect("the chat is made");
    let body: serde_json::Value = serde_json::from_str(&made.body_text()).unwrap();
    assert_eq!(body["chatType"], "oneOnOne");
    let binds: Vec<&str> = body["members"].as_array().unwrap().iter().filter_map(|m| m["user@odata.bind"].as_str()).collect();
    assert!(binds.iter().any(|b| b.ends_with("users('u-me')")) && binds.iter().any(|b| b.ends_with("users('u-cy')")), "{binds:?}");
    assert_eq!(r.view().timeline.map(|t| t.conversation.to_string()), Some("c-cy".into()), "and opens");
}

#[test]
fn chats_are_listed_back_a_month_and_older_ones_when_the_person_looks_further_back() {
    let page = |id: &str, at: &str, next: Option<&str>| {
        let mut p = json!({"value": [{"id": id, "chatType": "group", "topic": id, "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
            "lastMessagePreview": {"createdDateTime": at, "messageType": "message", "body": {"contentType": "text", "content": "hi"}},
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": at}}]});
        if let Some(n) = next {
            p["@odata.nextLink"] = json!(format!("https://graph.microsoft.com/v1.0/me/chats?$skiptoken={n}"));
        }
        p.to_string()
    };
    let mut first: serde_json::Value = serde_json::from_str(&page("c-new", "2026-11-24T09:00:00Z", Some("p2"))).unwrap();
    first["@odata.nextLink"] = json!("https://graph.microsoft.com/v1.0/me/chats?$skiptoken=p2");
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/me/chats?$expand=members,lastMessagePreview", Ok(Response::new(200, first.to_string())))
        // Two weeks ago: within the month, read on.
        .on(Method::Get, "skiptoken=p2", 200, &page("c-two-weeks", "2026-11-10T09:00:00Z", Some("p3")))
        // Five weeks ago: past the month, the listing stops after it.
        .on(Method::Get, "skiptoken=p3", 200, &page("c-five-weeks", "2026-10-20T09:00:00Z", Some("p4")))
        .on(Method::Get, "skiptoken=p4", 200, &page("c-june", "2026-06-01T09:00:00Z", None));
    let mut r = Run::new(transport, Some(tokens(60)));
    assert!(r.view().sidebar.status.is_none(), "the listing is done at once");
    assert_eq!(r.requests_to("skiptoken=p3").len(), 1);
    assert!(r.requests_to("skiptoken=p4").is_empty(), "nothing older than a month until asked");

    r.run("browse.open", json!({"kind": "chats"}));
    let listed = |r: &Run| r.view().browser.unwrap().rows.iter().map(|x| x.conversation.to_string()).collect::<Vec<_>>();
    assert!(listed(&r).contains(&"c-five-weeks".to_string()) && !listed(&r).contains(&"c-june".to_string()));
    assert!(r.view().browser.unwrap().older.is_some(), "it says older chats can be listed");
    r.run("browse.older", json!({}));
    assert_eq!(r.requests_to("skiptoken=p4").len(), 1);
    assert!(listed(&r).contains(&"c-june".to_string()), "looking further back lists them");
    assert!(r.view().browser.unwrap().older.is_none(), "and that was all of them");
}

#[test]
fn the_chat_open_last_time_loads_before_the_chat_list_arrives() {
    use hallway_provider::{Provider as _, ProviderEvent, ProviderRequest};
    let transport = tenant();
    let seen = transport.seen.clone();
    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(60)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(TestClock(Arc::new(Mutex::new(t0())))),
    );
    // Asked first thing, as the saved copy's open conversation is.
    let mut events =
        provider.handle(&ProviderRequest::LoadMessages { conversation: hallway_model::ConversationId::new("c-group"), before: None, limit: 50 });
    events.extend(provider.poll());
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Failed { .. })), "{events:?}");
    assert!(seen.lock().unwrap().iter().any(|r| r.url.contains("/chats/c-group/messages")), "asked Graph for the chat's messages");
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Messages { conversation, .. } if conversation.as_str() == "c-group")));
}

#[test]
fn where_graph_refuses_one_chat_list_two_are_read() {
    let transport = tenant().once(
        Method::Get,
        "$expand=members,lastMessagePreview",
        Ok(Response::new(400, r#"{"error":{"code":"BadRequest","message":"one expand only"}}"#)),
    );
    let r = Run::new(transport, Some(tokens(60)));
    assert!(row(&r.view(), "c-group").is_some_and(|x| x.unread > 0), "the chats still arrive, with their last message");
    assert!(r.view().notice.is_none(), "{:?}", r.view().notice);
}

#[test]
fn messages_read_as_markup_with_people_learned_and_system_events_left_out() {
    let mut r = Run::new(tenant(), Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    let v = r.view();
    let b = bodies(&v);
    assert_eq!(b.len(), 2, "the system event is not a message: {b:?}");
    assert!(b.iter().any(|x| x.contains("*Thursday*") && x.contains("@Rosa")));
    let json = serde_json::to_string(&v).unwrap();
    assert!(json.contains("Noor Haddad"), "an author outside the chat's members is named, not shown as an id");
    assert!(!json.contains("u-new"));
}

#[test]
fn channel_replies_become_threads_and_pages_go_back_through_graph_links() {
    let mut r = Run::new(tenant(), Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    let v = r.view();
    let summary = v.timeline.as_ref().and_then(|t| t.rows.iter().find_map(|x| if let TimelineRow::Message(m) = x { m.thread.clone() } else { None }));
    assert!(summary.is_some_and(|s| s.replies >= 1), "the root shows its replies as a thread");
    assert!(bodies(&v).iter().any(|b| b.starts_with("*Studio move*")), "a channel post's subject leads its body");
}

#[test]
fn sending_posts_escaped_html_and_confirms_the_pending_message() {
    let posted = json!({"id": "new-1", "messageType": "message", "createdDateTime": "2026-11-24T15:31:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": "1 &lt; 2"}});
    let mut r = Run::new(tenant().on(Method::Post, "/chats/c-dm/messages", 201, &posted.to_string()), Some(tokens(60)));
    r.run("chat.send", json!({"conversation": "c-dm", "text": "1 < 2"}));
    let sent = r.requests_to("/chats/c-dm/messages").into_iter().find(|q| q.method == Method::Post).unwrap();
    assert!(sent.body_text().contains("1 &lt; 2"));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let v = r.view();
    let rows: Vec<_> = v.timeline.unwrap().rows.into_iter().filter_map(|x| if let TimelineRow::Message(m) = x { Some(m) } else { None }).collect();
    assert!(rows.iter().any(|m| m.body == "1 < 2" && !m.pending && m.failed.is_none()), "{rows:?}");
}

#[test]
fn an_expired_token_is_renewed_once_and_the_new_one_is_kept() {
    let renewed = json!({"access_token": "access-2", "refresh_token": "refresh-2", "expires_in": 3600, "scope": "User.Read"});
    let transport = tenant().on(Method::Post, "/oauth2/v2.0/token", 200, &renewed.to_string());
    let r = Run::new(transport, Some(tokens(-1)));
    assert_eq!(r.requests_to("/oauth2/v2.0/token").len(), 1, "one renewal for all the waiting requests");
    let graph: Vec<_> = r.requests_to("graph.microsoft.com");
    assert!(!graph.is_empty() && graph.iter().all(|q| q.headers.iter().any(|(_, v)| v == "Bearer access-2")));
    assert!(r.saved.lock().unwrap().iter().any(|t| t.as_ref().is_some_and(|t| t.refresh_token.as_deref() == Some("refresh-2"))));
    assert!(row(&r.view(), "c-group").is_some());
}

#[test]
fn a_refused_renewal_asks_the_person_to_sign_in_again() {
    let refused = json!({"error": "invalid_grant", "error_description": "AADSTS70008: expired\r\nTrace ID: 1"});
    let transport = tenant().on(Method::Post, "/oauth2/v2.0/token", 400, &refused.to_string());
    let r = Run::new(transport, Some(tokens(-1)));
    assert!(r.view().notice.unwrap_or_default().contains("sign in again"));
    assert!(r.saved.lock().unwrap().iter().any(Option::is_none), "the dead tokens are forgotten");
    assert!(r.requests_to("graph.microsoft.com").is_empty());
}

#[test]
fn throttling_waits_for_retry_after_then_tries_again() {
    let transport = tenant().once(
        Method::Get,
        "/chats/c-group/messages",
        Ok(Response::new(429, r#"{"error":{"code":"TooManyRequests","message":"slow"}}"#).with_header("Retry-After", "7")),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    let urls: Vec<String> = r.requests_to("/chats/c-group/messages").iter().map(|q| q.url.clone()).collect();
    assert_eq!(urls.len(), 1, "{urls:?}");
    assert!(r.view().notice.is_none(), "a wait is not a failure");
    r.clock.advance(Duration::seconds(3));
    r.settle();
    assert_eq!(r.requests_to("/chats/c-group/messages").len(), 1, "not before Retry-After");
    r.clock.advance(Duration::seconds(5));
    r.settle();
    assert_eq!(r.requests_to("/chats/c-group/messages").len(), 2);
    assert!(row(&r.view(), "c-group").is_some_and(|x| x.unread > 0));
}

#[test]
fn a_permission_refusal_says_consent_may_be_needed() {
    let transport =
        tenant().once(Method::Get, "/me/joinedTeams", Ok(Response::new(403, r#"{"error":{"code":"Forbidden","message":"Missing scope"}}"#)));
    let r = Run::new(transport, Some(tokens(60)));
    let notice = r.view().notice.unwrap_or_default();
    assert!(notice.contains("consent") && notice.contains("Missing scope"), "{notice}");
}

#[test]
fn chats_mark_read_through_graph_and_channels_stay_on_this_device() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    let marks = r.requests_to("markChatReadForUser");
    assert_eq!(marks.len(), 1);
    assert!(marks[0].body_text().contains("tenant-1"));
    r.run("nav.select", json!({"conversation": "t-1/ch-glaze"}));
    assert_eq!(r.requests_to("markChatReadForUser").len(), 1);
    assert!(r.view().notice.is_none(), "{:?}", r.view().notice);
}

#[test]
fn reactions_go_to_the_reply_path_for_thread_replies() {
    let transport = tenant().on(Method::Post, "/setReaction", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    r.run("chat.react", json!({"conversation": "t-1/ch-gen", "message": "r1a", "emoji": "🎉", "on": true}));
    let req = r.requests_to("/setReaction");
    assert!(req.len() == 1 && req[0].url.contains("/messages/r1/replies/r1a/setReaction"), "{req:?}");
    r.run("thread.open", json!({"message": "r1"}));
    let thread = serde_json::to_string(&r.view().thread).unwrap();
    assert!(thread.contains("🎉"), "the reply shows the reaction: {thread}");
}

#[test]
fn without_network_nothing_is_sent_and_the_person_is_told() {
    let deny = DenyNetwork::default();
    let r = Run::with_network(tenant(), Some(tokens(60)), Box::new(deny));
    assert!(r.seen.lock().unwrap().is_empty());
    assert!(r.view().notice.unwrap_or_default().contains("network"));
}

#[test]
fn signed_out_runs_say_how_to_sign_in() {
    let r = Run::new(tenant(), None);
    assert!(r.seen.lock().unwrap().is_empty());
    assert!(r.view().notice.unwrap_or_default().contains("login"));
}

#[test]
fn refreshing_reloads_an_opened_channel_and_keeps_what_was_read() {
    let mut r = Run::new(tenant(), Some(tokens(60)));
    r.run("sidebar.add", json!({"conversation": "t-1/ch-glaze"}));
    assert!(row(&r.view(), "t-1/ch-glaze").is_some_and(|x| !x.unread_known), "an unopened channel's unread count is not known");
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    assert!(row(&r.view(), "t-1/ch-gen").is_some_and(|x| x.selected));
    let loads = r.requests_to("/channels/ch-gen/messages?$top").len();
    assert!(row(&r.view(), "t-1/ch-gen").is_some_and(|x| x.unread_known && x.unread == 0));
    r.run("app.sync", json!({}));
    assert!(r.requests_to("/channels/ch-gen/messages?$top").len() > loads, "the opened channel loads again");
    assert!(row(&r.view(), "t-1/ch-gen").is_some_and(|x| x.unread == 0), "what was read stays read");
}

#[test]
fn a_send_without_a_clear_answer_is_not_posted_again() {
    let transport = tenant().on(Method::Post, "/chats/c-group/messages", 504, r#"{"error":{"code":"GatewayTimeout","message":"late"}}"#);
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.send", json!({"text": "Kiln is hot"}));
    for _ in 0..5 {
        r.clock.advance(Duration::seconds(130));
        r.settle();
    }
    let posts = r.seen.lock().unwrap().iter().filter(|q| q.method == Method::Post && q.url.contains("/chats/c-group/messages")).count();
    assert_eq!(posts, 1, "a 504 may hide a message that arrived");
    let failed =
        r.view().timeline.unwrap().rows.iter().any(|x| matches!(x, TimelineRow::Message(m) if m.body == "Kiln is hot" && m.failed.is_some()));
    assert!(failed, "the person is told");
}

#[test]
fn non_idempotent_creates_do_not_retry_on_503_or_transport_error_but_still_retry_on_429() {
    // 1. Online meeting create: 503 must NOT retry.
    let transport = tenant().instead(Method::Post, "/me/onlineMeetings", 503, r#"{"error":{"code":"ServiceUnavailable","message":"busy"}}"#);
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("meeting.create", json!({"subject": "Sync"}));
    for _ in 0..4 {
        r.clock.advance(Duration::seconds(30));
        r.settle();
    }
    let meeting_posts = r.seen.lock().unwrap().iter().filter(|q| q.method == Method::Post && q.url.contains("/me/onlineMeetings")).count();
    assert_eq!(meeting_posts, 1, "503 on onlineMeetings must not auto-retry");

    // 2. Start chat: transport error must NOT retry.
    let transport = tenant().once(Method::Post, "/chats", Err("connection reset".into()));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("chat.start", json!({"people": ["u-ada"]}));
    for _ in 0..4 {
        r.clock.advance(Duration::seconds(30));
        r.settle();
    }
    let chat_posts = r.seen.lock().unwrap().iter().filter(|q| q.method == Method::Post && q.url.ends_with("/chats")).count();
    assert_eq!(chat_posts, 1, "transport error on POST /chats must not auto-retry");

    // 3. Reminder task: 504 must NOT retry, while 429 MUST still retry.
    let transport = tenant().instead(Method::Get, "/me/todo/lists", 200, r#"{"value":[{"id":"list-1","wellknownListName":"defaultList"}]}"#).instead(
        Method::Post,
        "/me/todo/lists/list-1/tasks",
        504,
        r#"{"error":{"code":"GatewayTimeout","message":"late"}}"#,
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("reminder.create", json!({"text": "Call Ada", "at": "2026-11-25T16:00:00Z"}));
    for _ in 0..4 {
        r.clock.advance(Duration::seconds(30));
        r.settle();
    }
    let task_posts = r.seen.lock().unwrap().iter().filter(|q| q.method == Method::Post && q.url.contains("/todo/lists/list-1/tasks")).count();
    assert_eq!(task_posts, 1, "504 on task creation must not auto-retry");

    let transport = tenant()
        .instead(Method::Get, "/me/todo/lists", 200, r#"{"value":[{"id":"list-1","wellknownListName":"defaultList"}]}"#)
        .instead(Method::Post, "/me/todo/lists/list-1/tasks", 201, r#"{"id":"task-1"}"#)
        .once(Method::Post, "/me/todo/lists/list-1/tasks", Ok(Response::new(429, "{}").with_header("Retry-After", "2")));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("reminder.create", json!({"text": "Call Ada", "at": "2026-11-25T16:00:00Z"}));
    r.clock.advance(Duration::seconds(5));
    r.settle();
    let task_posts = r.seen.lock().unwrap().iter().filter(|q| q.method == Method::Post && q.url.contains("/todo/lists/list-1/tasks")).count();
    assert_eq!(task_posts, 2, "429 on task creation must still retry after Retry-After");
}

#[test]
fn one_teams_channels_failing_leaves_the_rest_of_the_account() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(
        Method::Get,
        "/teams/t-1/channels?",
        Ok(Response::new(404, r#"{"error":{"code":"NotFound","message":"No such team"}}"#)),
    );
    let r = Run::new(transport, Some(tokens(60)));
    assert!(row(&r.view(), "c-group").is_some(), "chats still load");
    let notice = r.view().notice.unwrap_or_default();
    assert!(notice.contains("channels"), "{notice}");
}

fn pictures(view: &View) -> Vec<hallway_engine::ImageView> {
    view.timeline
        .iter()
        .flat_map(|t| &t.rows)
        .filter_map(|r| if let TimelineRow::Message(m) = r { Some(m.images.clone()) } else { None })
        .flatten()
        .collect()
}

#[test]
fn a_picture_graph_hosts_is_fetched_with_the_token_and_shown_at_its_size() {
    let mut png = Vec::new();
    craft_png::write_8bit(&mut png, 8, 4, craft_png::Layout::Rgb, &[90; 8 * 4 * 3]).unwrap();
    let hosted = "/chats/c-group/messages/g3/hostedContents/h1/$value";
    // Ahead of the routes for the chat's messages, whose address this one starts with.
    let picture = Response::new(200, png).with_header("Content-Type", "image/png");
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(Method::Get, hosted, Ok(picture));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    let shown = pictures(&r.view());
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].alt, "kiln shelf");
    assert!(matches!(shown[0].state, hallway_engine::ImageState::Ready { pixels: [8, 4] }), "{:?}", shown[0].state);
    let asked = r.requests_to(hosted);
    assert_eq!(asked.len(), 1, "fetched once");
    assert!(asked[0].url.starts_with("https://graph.microsoft.com/v1.0/chats/"));
    assert!(asked[0].headers.iter().any(|(n, _)| n == "Authorization"));
}

#[test]
fn profile_photos_are_asked_for_together_and_each_answer_lands_on_its_person() {
    use base64::Engine as _;
    use hallway_provider::{Provider as _, ProviderEvent, ProviderRequest};
    let mut png = Vec::new();
    craft_png::write_8bit(&mut png, 4, 4, craft_png::Layout::Rgb, &[90; 4 * 4 * 3]).unwrap();
    let answer = json!({"responses": [
        {"id": "1", "status": 404, "body": {"error": {"code": "ImageNotFound"}}},
        {"id": "0", "status": 200, "headers": {"Content-Type": "image/png"}, "body": base64::engine::general_purpose::STANDARD.encode(&png)},
        {"id": "2", "status": 404, "body": {"error": {"code": "ImageNotFound"}}}
    ]});
    let transport = tenant().on(Method::Post, "/$batch", 200, &answer.to_string());
    let mut r = Run::new(transport, Some(tokens(60)));
    let before = r.requests_to("/$batch").len();
    let ids: Vec<hallway_model::ImageId> =
        ["u-p1", "u-p2", "u-p3"].iter().map(|u| hallway_model::ImageId::new(format!("users/{u}/photos/48x48/$value"))).collect();
    let mut events = Vec::new();
    for id in &ids {
        events.extend(r.provider.handle(&ProviderRequest::LoadImage { id: id.clone() }));
    }
    events.extend(r.provider.poll());
    let batches = r.requests_to("/$batch");
    assert_eq!(batches.len(), before + 1, "one call for the three");
    let body: serde_json::Value = serde_json::from_str(&batches[before].body_text()).unwrap();
    let urls: Vec<&str> = body["requests"].as_array().unwrap().iter().map(|q| q["url"].as_str().unwrap()).collect();
    assert_eq!(urls, ["/users/u-p1/photos/48x48/$value", "/users/u-p2/photos/48x48/$value", "/users/u-p3/photos/48x48/$value"]);
    assert!(r.requests_to("/photos/48x48").is_empty(), "no call of its own for a photo");
    // Answers come in any order: each lands on the photo its id names.
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Image { id, bytes, .. } if *id == ids[0] && *bytes == png)));
    for id in &ids[1..] {
        assert!(events.iter().any(|e| matches!(e, ProviderEvent::ImageFailed { id: failed, .. } if failed == id)), "{id:?} has none");
    }
}

#[test]
fn settings_kept_in_onedrive_are_fetched_where_graph_sends_them_without_the_token() {
    let kept = json!({"version": 1, "sections": [{"id": "s1", "name": "Studio", "members": ["c-dm"]}], "starred": [], "collapsed": []});
    let download = "https://contoso-my.sharepoint.com/personal/rosa/_layouts/15/download.aspx?UniqueId=abc&tempauth=xyz";
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/me/drive/special/approot:/settings.json:/content", Ok(Response::new(302, "").with_header("Location", download)))
        .on(Method::Get, "contoso-my.sharepoint.com", 200, &kept.to_string());
    let r = Run::new(transport, Some(tokens(60)));
    assert!(r.view().sidebar.sections.iter().any(|s| s.title == "Studio"), "the kept settings apply: {:?}", r.view().notice);
    let fetched = r.requests_to("contoso-my.sharepoint.com");
    assert_eq!(fetched.len(), 1, "followed once");
    assert!(!fetched[0].headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("Authorization")), "the token stays with Graph");
}

#[test]
fn a_redirect_anywhere_but_a_microsoft_file_host_is_not_followed() {
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(
            Method::Get,
            "/me/drive/special/approot:/settings.json:/content",
            Ok(Response::new(302, "").with_header("Location", "https://files.example/settings.json")),
        )
        .on(Method::Get, "files.example", 200, "{}");
    let r = Run::new(transport, Some(tokens(60)));
    assert!(r.requests_to("files.example").is_empty(), "nothing goes there");
    assert!(r.view().notice.is_some_and(|n| n.contains("file host")), "and it says why");
}

#[test]
fn a_picture_attached_as_a_file_shows_as_its_preview() {
    let mut png = Vec::new();
    craft_png::write_8bit(&mut png, 6, 4, craft_png::Layout::Rgb, &[120; 6 * 4 * 3]).unwrap();
    let file = "https://contoso-my.sharepoint.com/personal/rosa/Documents/Microsoft%20Teams%20Chat%20Files/kiln.png";
    let messages = json!({"value": [{"id": "d1", "createdDateTime": "2026-11-24T15:00:00Z", "messageType": "message",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": "<attachment id=\"a1\"></attachment>"},
        "attachments": [{"id": "a1", "contentType": "reference", "contentUrl": file, "name": "kiln.png"}]}]});
    let preview = "https://eastus1-mediap.svc.ms/transform/thumbnail?provider=spo&tempauth=xyz";
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/chats/c-dm/messages", Ok(Response::new(200, messages.to_string())))
        .once(Method::Get, "/shares/u!", Ok(Response::new(302, "").with_header("Location", preview)))
        .once(Method::Get, "mediap.svc.ms", Ok(Response::new(200, png.clone()).with_header("Content-Type", "image/png")));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let shown = pictures(&r.view());
    assert_eq!(shown.len(), 1, "the file is a picture too");
    assert!(matches!(shown[0].state, hallway_engine::ImageState::Ready { pixels: [6, 4] }), "{:?}", shown[0].state);
    assert_eq!(shown[0].alt, "kiln.png");
    let asked = r.requests_to("/shares/u!");
    assert!(asked[0].url.ends_with("/driveItem/thumbnails/0/large/content") && asked[0].headers.iter().any(|(n, _)| n == "Authorization"));
    assert!(!r.requests_to("mediap.svc.ms")[0].headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("Authorization")));
}

#[test]
fn a_picture_graph_refuses_says_why() {
    let gone = Response::new(404, r#"{"error":{"code":"NotFound","message":"The picture was removed"}}"#);
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(Method::Get, "/hostedContents/h1/$value", Ok(gone));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    let shown = pictures(&r.view());
    assert!(matches!(&shown[0].state, hallway_engine::ImageState::Failed { reason } if reason.contains("removed")), "{:?}", shown[0].state);
}

#[test]
fn a_mention_and_formatting_go_out_the_way_graph_documents_them() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(
        Method::Post,
        "/chats/c-group/messages",
        201,
        &json!({"id": "g9", "messageType": "message", "createdDateTime": "2026-11-24T15:31:00Z",
            "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": "ok"}})
        .to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.send", json!({"text": "@Bo Lindqvist the kiln is *hot*"}));
    let sent = r.requests_to("/chats/c-group/messages").into_iter().find(|q| q.method == Method::Post).unwrap();
    let body: serde_json::Value = serde_json::from_str(&sent.body_text()).unwrap();
    let html = body["body"]["content"].as_str().unwrap();
    assert!(html.contains("<at id=\"0\">Bo Lindqvist</at>") && html.contains("<b>hot</b>"), "{html}");
    assert_eq!(body["mentions"][0]["mentioned"]["user"]["id"], "u-bo");
}

#[test]
fn a_shortened_first_name_mention_goes_out_with_first_name_text_and_full_user_identity() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(
        Method::Post,
        "/chats/c-group/messages",
        201,
        &json!({"id": "g10", "messageType": "message", "createdDateTime": "2026-11-24T15:32:00Z",
            "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": "ok"}})
        .to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("focus.set", json!({"pane": "composer"}));
    for c in "@bo".chars() {
        r.run("composer.insert", json!({"text": c.to_string()}));
    }
    r.run("composer.complete", json!({}));
    // Backspace after `@Bo Lindqvist ` shortens to `@Bo ` while keeping Bo's user id.
    r.run("composer.backspace", json!({}));
    r.run("composer.insert", json!({"text": "check the kiln"}));
    r.run("composer.send", json!({}));
    let sent = r.requests_to("/chats/c-group/messages").into_iter().find(|q| q.method == Method::Post).unwrap();
    let body: serde_json::Value = serde_json::from_str(&sent.body_text()).unwrap();
    let html = body["body"]["content"].as_str().unwrap();
    assert_eq!(html, "<at id=\"0\">Bo</at> check the kiln");
    assert_eq!(body["mentions"][0]["mentionText"], "Bo");
    assert_eq!(body["mentions"][0]["mentioned"]["user"]["id"], "u-bo");
    assert_eq!(body["mentions"][0]["mentioned"]["user"]["displayName"], "Bo Lindqvist");
}

#[test]
fn channel_mentions_read_as_hash_slugs_and_send_as_notify_for_current_or_link_for_other() {
    let channel_msg = json!({
        "id": "ch-m1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:30:00Z",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "html", "content": "<p><at id=\"0\">Glazes</at> check the kiln</p>"},
        "mentions": [{
            "id": 0,
            "mentionText": "Glazes",
            "mentioned": {"conversation": {"id": "ch-glaze", "displayName": "Glazes", "conversationIdentityType": "channel"}}
        }]
    });
    let posted = json!({
        "id": "ch-m2",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:35:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
        "body": {
            "contentType": "html",
            "content": "<p><at id=\"0\">Glazes</at> see <a href=\"https://teams.microsoft.com/l/channel/ch-gen/General?groupId=t-1\">Pottery Collective - General</a></p>"
        },
        "mentions": [{
            "id": 0,
            "mentionText": "Glazes",
            "mentioned": {"conversation": {"id": "ch-glaze", "displayName": "Glazes", "conversationIdentityType": "channel"}}
        }]
    });
    let transport = tenant()
        .instead(Method::Get, "/channels/ch-glaze/messages?$top", 200, &json!({"value": [channel_msg]}).to_string())
        .on(Method::Post, "/teams/t-1/channels/ch-glaze/messages", 201, &posted.to_string())
        .on(Method::Patch, "/teams/t-1/channels/ch-glaze/messages/ch-m2", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-glaze"}));

    // Incoming Graph channel mention renders as `#glazes` and highlights in full.
    let row = r
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "ch-m1" => Some(*m),
            _ => None,
        })
        .unwrap();
    assert_eq!(row.body, "#glazes check the kiln");
    assert!(row.mentions.contains(&"#glazes".to_string()));

    // Sending `#glazes` (current channel) notifies via `mentioned.conversation`, while
    // `#pottery-collective` (another channel) becomes a Teams-native HTML link (no `#` or slug).
    r.run("focus.set", json!({"pane": "composer"}));
    for c in "#gl".chars() {
        r.run("composer.insert", json!({"text": c.to_string()}));
    }
    r.run("composer.complete", json!({}));
    for c in "see #pot".chars() {
        r.run("composer.insert", json!({"text": c.to_string()}));
    }
    r.run("composer.complete", json!({}));
    r.run("composer.send", json!({}));

    let sent = r.requests_to("/teams/t-1/channels/ch-glaze/messages").into_iter().find(|q| q.method == Method::Post).unwrap();
    let body: serde_json::Value = serde_json::from_str(&sent.body_text()).unwrap();
    let html = body["body"]["content"].as_str().unwrap();
    assert!(html.contains("<at id=\"0\">Glazes</at>"), "current channel notifies with native Teams name: {html}");
    assert!(html.contains("<a href=\"https://teams.microsoft.com/l/channel/ch-gen/"), "other channel links: {html}");
    assert!(html.contains(">Pottery Collective - General</a>"), "Teams receives native link label without # or slug: {html}");
    assert!(!html.contains("#pottery-collective") && !html.contains("#glazes"), "local #slug stays out of Teams HTML: {html}");
    assert_eq!(body["mentions"].as_array().unwrap().len(), 1, "only current channel is in mentions");
    assert_eq!(body["mentions"][0]["mentioned"]["conversation"]["id"], "ch-glaze");
    assert_eq!(body["mentions"][0]["mentioned"]["conversation"]["conversationIdentityType"], "channel");

    // Back inside hallway, the echoed message still renders `#glazes` and `#pottery-collective`.
    let sent_row = r
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "ch-m2" => Some(*m),
            _ => None,
        })
        .unwrap();
    let runs = hallway_engine::markup::inline(&sent_row.body, &sent_row.mentions);
    assert!(runs.iter().any(|run| run.mention && run.link.is_none() && run.text == "#glazes"), "{runs:?}");
    assert!(runs.iter().any(|run| run.mention && run.link.is_some() && run.text == "#pottery-collective"), "{runs:?}");

    // Editing a message with `#glazes` and `#pottery-collective` sends native Teams HTML in PATCH
    // and keeps `#slug` rendering locally after the 204 response.
    r.run("chat.edit", json!({"message": "ch-m2"}));
    r.run("composer.setText", json!({"text": "updated #glazes see #pottery-collective"}));
    r.run("composer.send", json!({}));
    let edited = r.requests_to("/teams/t-1/channels/ch-glaze/messages/ch-m2").into_iter().find(|q| q.method == Method::Patch).unwrap();
    let edit_body: serde_json::Value = serde_json::from_str(&edited.body_text()).unwrap();
    let edit_html = edit_body["body"]["content"].as_str().unwrap();
    assert!(edit_html.contains("<at id=\"0\">Glazes</at>"), "{edit_body}");
    assert!(edit_html.contains(">Pottery Collective - General</a>"), "{edit_body}");
    assert!(!edit_html.contains('#'), "PATCH HTML stays Teams-native: {edit_html}");
    assert_eq!(edit_body["mentions"][0]["mentioned"]["conversation"]["id"], "ch-glaze");
    let edited_row = r
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "ch-m2" => Some(*m),
            _ => None,
        })
        .unwrap();
    let edited_runs = hallway_engine::markup::inline(&edited_row.body, &edited_row.mentions);
    assert!(edited_runs.iter().any(|run| run.mention && run.link.is_none() && run.text == "#glazes"), "{edited_runs:?}");
    assert!(edited_runs.iter().any(|run| run.mention && run.link.is_some() && run.text == "#pottery-collective"), "{edited_runs:?}");
}

fn uploaded(name: &str) -> String {
    json!({"id": "item-1", "name": name, "webUrl": format!("https://contoso-my.example/personal/rosa/Documents/{name}"), "eTag": "\"{5A2D9C3E-1111-2222-3333-444455556666},1\""}).to_string()
}

#[test]
fn a_file_shared_in_a_chat_is_uploaded_shared_with_the_members_and_attached() {
    use base64::Engine as _;
    let posted = json!({"id": "g10", "messageType": "message", "createdDateTime": "2026-11-24T15:32:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": "glaze"}})
    .to_string();
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Put, "Microsoft%20Teams%20Chat%20Files/glaze.txt:/content", 201, &uploaded("glaze.txt"))
        .on(Method::Post, "/me/drive/items/item-1/invite", 200, r#"{"value":[]}"#)
        .on(Method::Post, "/chats/c-group/messages", 201, &posted);
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.sendFile", json!({"name": "glaze.txt", "data": base64::engine::general_purpose::STANDARD.encode(b"cone 6"), "text": "glaze"}));
    let put = r.requests_to(":/content").pop().expect("uploaded");
    assert_eq!(put.body.as_deref(), Some(&b"cone 6"[..]));
    let invite = r.requests_to("/invite").pop().expect("shared with the chat");
    let invite: serde_json::Value = serde_json::from_str(&invite.body_text()).unwrap();
    let ids: Vec<&str> = invite["recipients"].as_array().unwrap().iter().filter_map(|x| x["objectId"].as_str()).collect();
    assert!(ids.contains(&"u-bo") && ids.contains(&"u-ama") && !ids.contains(&ME), "{ids:?}");
    let post = r.requests_to("/chats/c-group/messages").into_iter().rfind(|q| q.method == Method::Post).unwrap();
    let body: serde_json::Value = serde_json::from_str(&post.body_text()).unwrap();
    assert_eq!(body["attachments"][0]["contentType"], "reference");
    assert_eq!(body["attachments"][0]["id"], "5A2D9C3E-1111-2222-3333-444455556666");
    assert!(body["body"]["content"].as_str().unwrap().contains("<attachment id=\"5A2D9C3E-1111-2222-3333-444455556666\">"));
}

#[test]
fn a_file_shared_in_a_channel_goes_to_its_files_folder() {
    use base64::Engine as _;
    let posted = json!({"id": "r9", "messageType": "message", "createdDateTime": "2026-11-24T15:32:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}}, "body": {"contentType": "html", "content": ""}})
    .to_string();
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/channels/ch-glaze/filesFolder", 200, &json!({"id": "folder-9", "parentReference": {"driveId": "drive-7"}}).to_string())
        .on(Method::Put, "/drives/drive-7/items/folder-9:/kiln.png:/content", 201, &uploaded("kiln.png"))
        .on(Method::Post, "/channels/ch-glaze/messages", 201, &posted);
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-glaze"}));
    r.run("chat.sendFile", json!({"name": "kiln.png", "data": base64::engine::general_purpose::STANDARD.encode(b"png")}));
    assert_eq!(r.requests_to("/drives/drive-7/items/folder-9:/kiln.png:/content").len(), 1);
    assert!(r.requests_to("/invite").is_empty(), "a channel's members already see its files");
    assert!(r.requests_to("/channels/ch-glaze/messages").iter().any(|q| q.method == Method::Post && q.body_text().contains("reference")));
}

#[test]
fn search_asks_microsoft_search_and_reads_its_hits_as_messages() {
    let answer = json!({"value": [{"hitsContainers": [{"hits": [{"hitId": "h1", "summary": "Firing moved to <c0>Thursday</c0><ddd/>please confirm",
        "resource": {"@odata.type": "#microsoft.graph.chatMessage", "id": "AAMkSearchStubId", "createdDateTime": "2026-11-24T15:00:00Z",
            "chatId": "",
            "channelIdentity": {"teamId": "t-1", "channelId": "ch-glaze"},
            "from": {"emailAddress": {"name": "Ama Serwaa", "address": "ama@contoso.example"}}}}]}]}]});
    let real_messages = json!({"value": [
        {"id": "g-real-1", "createdDateTime": "2026-11-24T15:00:00Z", "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}},
            "body": {"contentType": "html", "content": "<p>Firing moved to <strong>Thursday</strong> afternoon, please confirm!</p>"}}
    ]});
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/search/query", 200, &answer.to_string()).instead(
        Method::Get,
        "/teams/t-1/channels/ch-glaze/messages",
        200,
        &real_messages.to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("search.open", json!({"query": "thursday from:@Ama"}));
    let asked = r.requests_to("/search/query").pop().expect("searched");
    let body: serde_json::Value = serde_json::from_str(&asked.body_text()).unwrap();
    assert_eq!(body["requests"][0]["entityTypes"][0], "chatMessage");
    assert_eq!(body["requests"][0]["query"]["queryString"], r#"thursday from:"ama""#);
    let sv = r.view().search.unwrap();
    let hit_idx = sv.results.iter().position(|x| x.message.as_str() == "AAMkSearchStubId").expect("the unloaded hit is listed");
    let hit = &sv.results[hit_idx];
    assert_eq!(hit.author, "Ama Serwaa");
    assert!(
        hit.text.contains("Thursday") && hit.text.contains('…') && !hit.text.contains("c0") && !hit.text.contains("ddd"),
        "clean snippet: {}",
        hit.text
    );

    // Accepting the search hit opens the channel, replaces the search stub with the real
    // message once loaded (despite the different Exchange id), and selects the real message.
    r.run("search.accept", json!({"index": hit_idx}));
    let tl = r.view().timeline.expect("conversation opened");
    let msgs: Vec<_> = tl
        .rows
        .iter()
        .filter_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(msgs.len(), 1, "search stub replaced by real message, no duplicate: {msgs:?}");
    assert_eq!(msgs[0].id.as_str(), "g-real-1");
    assert!(msgs[0].selected, "cursor retargeted to real message");
    assert!(msgs[0].body.contains("*Thursday* afternoon"), "real rich body shown: {}", msgs[0].body);

    // Searching again now that the channel is loaded deduplicates the Exchange-id search hit
    // against the real message rather than showing a duplicate stub.
    r.run("search.open", json!({"query": "thursday from:@Ama"}));
    let sv = r.view().search.unwrap();
    assert!(!sv.results.iter().any(|x| x.message.as_str() == "AAMkSearchStubId"), "Exchange-id stub deduplicated: {:?}", sv.results);
    assert!(sv.results.iter().any(|x| x.message.as_str() == "g-real-1"), "real loaded message kept: {:?}", sv.results);
}

#[test]
fn accepting_a_search_hit_from_an_unlisted_older_chat_opens_its_timeline() {
    let answer = json!({"value": [{"hitsContainers": [{"hits": [{"hitId": "h2", "summary": "Old <c0>invoice</c0> link",
        "resource": {"@odata.type": "#microsoft.graph.chatMessage", "id": "old-msg-1", "createdDateTime": "2026-09-01T10:00:00Z",
            "chatId": "c-older-unlisted",
            "from": {"emailAddress": {"name": "Ama Serwaa", "address": "ama@contoso.example"}}}}]}]}]});
    let chat_meta = json!({
        "id": "c-older-unlisted",
        "chatType": "group",
        "topic": "Vendor invoices",
        "viewpoint": {"lastMessageReadDateTime": "2026-09-02T10:00:00Z"},
        "members": [
            {"userId": "u-me", "displayName": "Rosa Diaz"},
            {"userId": "u-ama", "displayName": "Ama Serwaa"},
            {"userId": "u-bo", "displayName": "Bo Chen"}
        ]
    });
    let chat_msgs = json!({"value": [
        {"id": "old-msg-1", "createdDateTime": "2026-09-01T10:00:00Z", "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}},
            "body": {"contentType": "text", "content": "Old invoice link attached"}}
    ]});
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, "/search/query", 200, &answer.to_string())
        .on(Method::Get, "/chats/c-older-unlisted?$expand=members", 200, &chat_meta.to_string())
        .on(Method::Get, "/chats/c-older-unlisted/messages", 200, &chat_msgs.to_string());
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("search.open", json!({"query": "invoice"}));
    let sv = r.view().search.unwrap();
    let idx = sv.results.iter().position(|x| x.message.as_str() == "old-msg-1").expect("unlisted chat hit found");
    r.run("search.accept", json!({"index": idx}));
    let view = r.view();
    let tl = view.timeline.expect("unlisted older chat opens a timeline, never 'No conversation is open'");
    assert_eq!(tl.conversation.as_str(), "c-older-unlisted");
    assert_eq!(tl.title, "Vendor invoices", "real group chat topic fetched from Graph, never 'Just you'");
    assert!(
        !view.sidebar.sections.iter().flat_map(|s| &s.rows).any(|row| row.label == "Just you"),
        "never spawns a fake 'Just you' DM row in the sidebar"
    );
    assert!(
        tl.rows.iter().any(|row| matches!(row, hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "old-msg-1" && m.selected)),
        "jumped to the loaded message"
    );
}

#[test]
fn availability_and_status_go_to_the_presence_endpoints() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/me/presence/setUserPreferredPresence", 200, "").on(
        Method::Post,
        "/me/presence/setStatusMessage",
        200,
        "",
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("presence.set", json!({"availability": "busy", "minutes": 30}));
    r.run("status.set", json!({"text": "At the kiln", "minutes": 90}));
    let p: serde_json::Value = serde_json::from_str(&r.requests_to("setUserPreferredPresence")[0].body_text()).unwrap();
    assert_eq!((p["availability"].as_str(), p["expirationDuration"].as_str()), (Some("Busy"), Some("PT30M")));
    let s: serde_json::Value = serde_json::from_str(&r.requests_to("setStatusMessage")[0].body_text()).unwrap();
    assert_eq!(s["statusMessage"]["message"]["content"], "At the kiln");
    assert!(s["statusMessage"]["expiryDateTime"]["dateTime"].is_string());
    let v = r.view();
    assert_eq!(v.my_presence.as_deref(), Some("Busy"));
    assert_eq!(v.my_status.as_deref(), Some("At the kiln"));
}

#[test]
fn marking_a_chat_unread_from_a_message_reads_it_up_to_just_before() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "markChatUnreadForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("chat.markUnread", json!({"message": "g3"}));
    let sent: serde_json::Value = serde_json::from_str(&r.requests_to("/chats/c-group/markChatUnreadForUser")[0].body_text()).unwrap();
    assert_eq!(sent["user"]["id"], ME);
    let until = sent["lastMessageReadDateTime"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).expect("a time");
    let g3 = chrono::DateTime::parse_from_rfc3339("2026-11-24T15:00:00Z").unwrap();
    assert!(until < g3 && g3 - until < chrono::Duration::seconds(1), "read up to just before it: {until}");
}

#[test]
fn a_reminder_becomes_a_task_with_a_reminder_in_the_default_list() {
    let lists = json!({"value": [{"id": "list-other", "wellknownListName": "none"}, {"id": "list-tasks", "wellknownListName": "defaultList"}]});
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Get, "/me/todo/lists", 200, &lists.to_string()).on(
        Method::Post,
        "/me/todo/lists/list-tasks/tasks",
        201,
        r#"{"id":"t1"}"#,
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("reminder.create", json!({"text": "Unload the kiln", "at": "2026-11-24T18:00:00Z"}));
    let task: serde_json::Value = serde_json::from_str(&r.requests_to("/tasks")[0].body_text()).unwrap();
    assert_eq!(task["title"], "Unload the kiln");
    assert_eq!(task["isReminderOn"], true);
    assert_eq!(task["reminderDateTime"]["dateTime"], "2026-11-24T18:00:00");
    assert!(r.view().notice.is_some_and(|n| n.contains("Unload the kiln")));
}

#[test]
fn the_sidebar_is_kept_in_the_apps_own_onedrive_folder() {
    let kept = json!({"version": 1, "sections": [{"id": "s1", "name": "Studio", "members": ["c-dm"]}], "starred": ["t-1/ch-gen"], "collapsed": []});
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").once(
        Method::Get,
        "/me/drive/special/approot:/settings.json:/content",
        Ok(Response::new(200, kept.to_string())),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    assert!(r.view().sidebar.sections.iter().any(|s| s.title == "Studio"), "kept settings apply at start");
    r.run("sidebar.star", json!({"conversation": "c-group"}));
    // The last save: the first start also saves when threads began to be followed.
    let put = r.requests_to("approot:/settings.json:/content").into_iter().rfind(|q| q.method == Method::Put).expect("saved after a change");
    let saved: serde_json::Value = serde_json::from_str(&put.body_text()).unwrap();
    assert!(saved["starred"].as_array().unwrap().iter().any(|s| s == "c-group"));
    assert_eq!(saved["sections"][0]["name"], "Studio", "what was kept stays");
}

#[test]
fn a_meeting_is_made_through_online_meetings_and_posted_without_auto_joining() {
    let made = json!({"id": "om1", "joinWebUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0"});
    let posted = json!({
        "id": "m-meet-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:30:05Z",
        "from": {"user": {"id": "u-me", "displayName": "Me"}},
        "body": {"contentType": "html", "content": "Glaze test: https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0"}
    });
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/me/onlineMeetings", 201, &made.to_string()).on(
        Method::Post,
        "/chats/c-group/messages",
        201,
        &posted.to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    r.run("meeting.create", json!({"subject": "Glaze test"}));
    let body: serde_json::Value = serde_json::from_str(&r.requests_to("/me/onlineMeetings")[0].body_text()).unwrap();
    assert_eq!(body["subject"], "Glaze test");
    assert_eq!(body["lobbyBypassSettings"]["scope"], "organization");
    assert!(body["startDateTime"].as_str().is_some_and(|s| s.starts_with("2026-11-24T15:30")));
    assert!(r.session.take_opened().is_empty(), "/meet posts the card without auto-joining");
    assert!(!r.requests_to("/chats/c-group/messages").is_empty(), "meeting link is posted automatically");
}

#[test]
fn availability_of_the_people_on_screen_is_fetched_once_and_refreshed_on_sync() {
    let mut r = Run::new(tenant(), Some(tokens(600)));
    assert_eq!(row(&r.view(), "c-dm").and_then(|x| x.presence), Some(hallway_engine::Presence::Busy), "Bo shows as Graph says");
    let asked = r.requests_to("getPresencesByUserId").len();
    let body = r.requests_to("getPresencesByUserId").last().unwrap().body_text();
    assert!(body.contains("u-bo") && body.contains("u-ama"), "the people in the sidebar's chats: {body}");
    // No periodic timer polls presence while idle.
    r.clock.advance(Duration::minutes(10));
    r.settle();
    assert_eq!(r.requests_to("getPresencesByUserId").len(), asked, "no periodic timer polls presence");
    // Manual F5 (`app.sync`) refreshes presence on demand.
    r.run("app.sync", json!({}));
    assert!(r.requests_to("getPresencesByUserId").len() > asked, "F5 refreshes presence on demand");
}

#[test]
fn the_organisations_own_emoji_show_by_name_and_picture_and_are_not_reacted_with() {
    let mut png = Vec::new();
    craft_png::write_8bit(&mut png, 4, 4, craft_png::Layout::Rgb, &[200; 4 * 4 * 3]).unwrap();
    let parrot = "https://graph.microsoft.com/v1.0/chats/c-group/messages/g3/hostedContents/e1/$value";
    let custom = |user: &str, name: &str, url: &str| json!({"reactionType": "custom", "displayName": name, "reactionContentUrl": url, "user": {"user": {"id": user}}});
    let messages = json!({"value": [
        {"id": "g3", "messageType": "message", "createdDateTime": "2026-11-24T15:00:00Z",
         "from": {"user": {"id": "u-ama", "displayName": "Ama Serwaa"}},
         "body": {"contentType": "text", "content": "Kiln is fixed"},
         "reactions": [
            {"reactionType": "like", "user": {"user": {"id": "u-bo"}}},
            custom("u-bo", "party parrot", parrot),
            custom(ME, "party parrot", parrot),
            custom("u-ama", "elsewhere", "https://example.test/emoji.png")
         ]}
    ]});
    let picture = Response::new(200, png).with_header("Content-Type", "image/png");
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .instead(Method::Get, "/chats/c-group/messages?", 200, &messages.to_string())
        .once(Method::Get, "/chats/c-group/messages/g3/hostedContents/e1/$value", Ok(picture));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    let view = r.view();
    let m = view
        .timeline
        .iter()
        .flat_map(|t| &t.rows)
        .find_map(|row| match row {
            TimelineRow::Message(m) if m.id.as_str() == "g3" => Some(m.clone()),
            _ => None,
        })
        .expect("the message");
    let party = m.reactions.iter().find(|x| x.emoji == ":party_parrot:").unwrap_or_else(|| panic!("by its name: {} {:?}", m.body, m.reactions));
    assert!(party.custom && party.count == 2 && party.mine, "one reaction, two people: {party:?}");
    assert!(party.picture.is_some(), "with its picture, fetched from Microsoft Graph");
    let away = m.reactions.iter().find(|x| x.emoji == ":elsewhere:").expect("one whose picture is elsewhere still shows");
    assert!(away.picture.is_none(), "a picture outside Microsoft Graph isn't fetched");
    assert!(m.reactions.iter().any(|x| x.emoji == "👍" && !x.custom), "standard ones as before");
    let err = r.session.execute("chat.react", &json!({"message": "g3", "emoji": ":party_parrot:"})).expect_err("can't be taken back here");
    assert!(err.to_string().contains("standard emoji"), "{err}");
}

#[test]
fn pasted_sharepoint_links_resolve_metadata_and_thumbnails_and_enrich_file_sizes() {
    let mut png = Vec::new();
    craft_png::write_8bit(&mut png, 8, 10, craft_png::Layout::Rgb, &[140; 8 * 10 * 3]).unwrap();
    let doc_link = "https://contoso.sharepoint.com/:b:/s/eng/EeX8a";
    let attached = "https://contoso-my.sharepoint.com/personal/rosa/Documents/spec.pdf";
    let messages = json!({"value": [
        {"id": "p1", "createdDateTime": "2026-11-24T15:00:00Z", "messageType": "message",
         "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
         "body": {"contentType": "html", "content": format!("<p>Read <a href=\"{doc_link}\">this doc</a></p>")},
         "attachments": [{"id": "a1", "contentType": "reference", "contentUrl": attached, "name": "spec.pdf"}]}
    ]});
    let doc_item = json!({
        "id": "i1",
        "name": "Architecture Plan.pdf",
        "size": 1_572_864,
        "lastModifiedBy": {"user": {"displayName": "Ada Lovelace"}},
        "thumbnails": [{"large": {"width": 612, "height": 792}}]
    });
    let file_item = json!({
        "id": "i2",
        "name": "spec.pdf",
        "size": 430_080,
        "thumbnails": []
    });
    let thumb_redirect = "https://eastus1-mediap.svc.ms/transform/thumbnail?tempauth=ok";
    let redirect = Response::new(302, "").with_header("Location", thumb_redirect);
    let image = Response::new(200, png).with_header("Content-Type", "image/png");
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/chats/c-dm/messages", Ok(Response::new(200, messages.to_string())))
        .on(Method::Get, "driveItem?$select=", 200, &doc_item.to_string())
        .once(Method::Get, "/driveItem/thumbnails/0/large/content", Ok(redirect.clone()))
        .once(Method::Get, "/driveItem/thumbnails/0/large/content", Ok(redirect))
        .once(Method::Get, "mediap.svc.ms", Ok(image.clone()))
        .once(Method::Get, "mediap.svc.ms", Ok(image));
    let _ = file_item;
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let m = r
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            TimelineRow::Message(m) if m.id.as_str() == "p1" => Some(m),
            _ => None,
        })
        .expect("the message");
    assert_eq!(m.previews.len(), 1, "pasted SharePoint link resolves a preview card: {:?}", m.previews);
    let lp = &m.previews[0];
    assert_eq!(lp.title, "Architecture Plan.pdf");
    assert_eq!(lp.site.as_deref(), Some("SharePoint"));
    assert!(lp.subtitle.as_deref().is_some_and(|s| s.contains("1.5 MB") && s.contains("Ada Lovelace")), "{:?}", lp.subtitle);
    assert!(
        lp.image.as_ref().is_some_and(|i| matches!(i.state, hallway_engine::ImageState::Ready { pixels: [8, 10] })),
        "preview thumbnail fetched through Graph: {:?}",
        lp.image
    );
    assert!(
        m.attachments.iter().any(|a| matches!(a, hallway_model::Attachment::File { name, size: Some(1_572_864), .. } if name == "spec.pdf")),
        "file attachment size enriched from driveItem: {:?}",
        m.attachments
    );
}

#[test]
fn teams_message_deep_links_resolve_inline_message_previews() {
    let deep = "https://teams.microsoft.com/l/message/19%3Achan%40thread.tacv2/m-target?tenantId=t1&groupId=team-1";
    let messages = json!({"value": [
        {"id": "p2", "createdDateTime": "2026-11-24T15:00:00Z", "messageType": "message",
         "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
         "body": {"contentType": "html", "content": format!("<p>See <a href=\"{deep}\">earlier note</a></p>")}}
    ]});
    let target = json!({
        "id": "m-target",
        "messageType": "message",
        "subject": "Deploy checklist",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Chen"}},
        "body": {"contentType": "html", "content": "<p>All <b>green</b> on staging.</p>"}
    });
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/chats/c-dm/messages", Ok(Response::new(200, messages.to_string())))
        .once(Method::Get, "/teams/team-1/channels/19:chan@thread.tacv2/messages/m-target", Ok(Response::new(200, target.to_string())));
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let m = r
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|row| match row {
            TimelineRow::Message(m) if m.id.as_str() == "p2" => Some(m),
            _ => None,
        })
        .expect("the message");
    assert_eq!(m.previews.len(), 1, "Teams message link resolved: {:?}", m.previews);
    assert_eq!(m.previews[0].title, "Bo Chen: Deploy checklist");
    assert_eq!(m.previews[0].subtitle.as_deref(), Some("All green on staging."));
    assert_eq!(m.previews[0].site.as_deref(), Some("Teams message"));
}

#[test]
fn chat_hide_posts_hide_for_user_to_graph() {
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/chats/c-dm/hideForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    r.run("chat.hide", json!({"conversation": "c-dm"}));
    let req = r.requests_to("/chats/c-dm/hideForUser").into_iter().find(|q| q.method == Method::Post).expect("POST hideForUser");
    let body: serde_json::Value = serde_json::from_str(&req.body_text()).unwrap();
    assert_eq!(body["user"]["id"], ME);
    assert_eq!(body["user"]["tenantId"], "tenant-1");
}

#[test]
fn profile_card_and_pinned_messages_load_from_graph() {
    let profile = json!({
        "id": "u-bo",
        "displayName": "Bo Lindqvist",
        "jobTitle": "Kiln Engineer",
        "department": "Ceramics",
        "officeLocation": "Studio 4",
        "mail": "bo@pottery.example"
    });
    let pinned = json!({
        "value": [{
            "id": "pin-1",
            "message": {
                "id": "m-pinned",
                "messageType": "message",
                "createdDateTime": "2026-11-24T12:00:00Z",
                "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
                "body": {"contentType": "html", "content": "<p>Glaze recipe v3</p>"}
            }
        }]
    });
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Get, "/users/u-bo?$select=", 200, &profile.to_string()).on(
        Method::Get,
        "/chats/c-dm/pinnedMessages?$expand=message",
        200,
        &pinned.to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));

    // Pinned messages load automatically when a chat opens.
    assert_eq!(r.view().timeline.unwrap().pinned_count, 1);
    r.run("pinned.open", json!({}));
    let pv = r.view().pinned.expect("pinned view");
    assert_eq!(pv.items.len(), 1);
    assert_eq!(pv.items[0].body, "Glaze recipe v3");
    r.run("pinned.close", json!({}));

    // Opening Bo's profile fetches extended Graph directory fields.
    r.run("profile.open", json!({"person": "u-bo"}));
    let prof = r.view().profile.expect("profile view");
    assert_eq!(prof.name, "Bo Lindqvist");
    assert_eq!(prof.job_title.as_deref(), Some("Kiln Engineer"));
    assert_eq!(prof.department.as_deref(), Some("Ceramics"));
    assert_eq!(prof.office_location.as_deref(), Some("Studio 4"));
    assert_eq!(prof.email.as_deref(), Some("bo@pottery.example"));
}

#[test]
fn graph_presence_reads_status_messages_and_activity_and_sends_native_utf8_status() {
    let presences = json!({
        "value": [
            {
                "id": ME,
                "availability": "Available",
                "activity": "Available",
                "statusMessage": {
                    "message": {"content": "🏡 Working from studio", "contentType": "text"},
                    "expiryDateTime": {"dateTime": "2026-11-24T23:59:00", "timeZone": "UTC"}
                }
            },
            {
                "id": "u-bo",
                "availability": "Busy",
                "activity": "InAMeeting",
                "statusMessage": {
                    "message": {"content": "<p>🎧 Mixing glazes</p>", "contentType": "html"},
                    "expiryDateTime": {"dateTime": "9999-12-30T23:59:59", "timeZone": "UTC"}
                }
            }
        ]
    });
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .instead(Method::Post, "/communications/getPresencesByUserId", 200, &presences.to_string())
        .on(Method::Post, "/me/presence/setUserPreferredPresence", 200, "")
        .on(Method::Post, "/me/presence/clearUserPreferredPresence", 200, "")
        .on(Method::Post, "/me/presence/setStatusMessage", 200, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    let v = r.view();
    // My existing status from Teams was read on startup.
    assert_eq!(v.my_status.as_deref(), Some("🏡 Working from studio"));
    assert_eq!(v.my_status_emoji.as_deref(), Some("🏡"));
    assert!(v.my_status_until.is_some());

    // Bo's HTML status was cleaned, emoji extracted for sidebar & authors, year-9999 expiry ignored.
    let bo_row = row(&v, "c-dm").expect("Bo DM row");
    assert_eq!(bo_row.status_emoji.as_deref(), Some("🎧"));
    assert_eq!(bo_row.status_text.as_deref(), Some("🎧 Mixing glazes"));

    // DM header shows both Graph activity and cleaned status.
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let tl = r.view().timeline.expect("DM timeline");
    assert_eq!(tl.subtitle.as_deref(), Some("In a meeting · 🎧 Mixing glazes"));

    // Message authors carry their status emoji badge in timelines too (Bo posted in General).
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    let ch_tl = r.view().timeline.expect("channel timeline");
    assert!(
        ch_tl
            .rows
            .iter()
            .any(|row| matches!(row, hallway_engine::TimelineRow::Message(m) if m.author == "Bo Lindqvist" && m.author_status_emoji.as_deref() == Some("🎧"))),
        "author line carries Bo's status emoji badge"
    );

    // Applying a paired preset sends clean UTF-8 to setStatusMessage AND BeRightBack to setUserPreferredPresence.
    r.run("status.open", json!({}));
    r.run("status.usePreset", json!({"id": "builtin-coffee"}));
    r.run("status.apply", json!({}));
    let sent_status: serde_json::Value = serde_json::from_str(&r.requests_to("setStatusMessage")[0].body_text()).unwrap();
    assert_eq!(sent_status["statusMessage"]["message"]["content"], "☕ Coffee break");
    assert_eq!(sent_status["statusMessage"]["message"]["contentType"], "text");
    let sent_pres: serde_json::Value = serde_json::from_str(&r.requests_to("setUserPreferredPresence")[0].body_text()).unwrap();
    assert_eq!(sent_pres["availability"], "BeRightBack");
    assert_eq!(sent_pres["activity"], "BeRightBack");
    assert_eq!(sent_pres["expirationDuration"], "PT30M");

    // Clearing status clears both statusMessage and user preferred presence (back to automatic).
    r.run("status.clear", json!({}));
    assert_eq!(r.requests_to("clearUserPreferredPresence").len(), 1);
    let cleared: serde_json::Value = serde_json::from_str(&r.requests_to("setStatusMessage")[1].body_text()).unwrap();
    assert_eq!(cleared["statusMessage"]["message"]["content"], "");
}

#[test]
fn open_channel_watches_presence_for_its_message_authors() {
    let ch_msgs = json!({"value": [{
        "id": "cm-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T14:00:00Z",
        "from": {"user": {"id": "u-chan-only", "displayName": "Tessa Kiln"}},
        "body": {"contentType": "html", "content": "<p>Glaze test ready.</p>"},
        "replies": []
    }]});
    let presences = json!({"value": [
        {
            "id": "u-chan-only",
            "availability": "DoNotDisturb",
            "activity": "Focusing",
            "statusMessage": {"message": {"content": "🎯 Deep work", "contentType": "text"}}
        }
    ]});
    let transport = tenant().instead(Method::Get, "/channels/ch-glaze/messages?$top", 200, &ch_msgs.to_string()).instead(
        Method::Post,
        "/communications/getPresencesByUserId",
        200,
        &presences.to_string(),
    );
    let mut r = Run::new(transport, Some(tokens(60)));
    // Before opening Glazes, its author is not watched.
    let before_bodies: String = r.requests_to("getPresencesByUserId").iter().map(hallway_http::Request::body_text).collect();
    assert!(!before_bodies.contains("u-chan-only"));

    // Opening the channel polls presence for its loaded authors and surfaces their status emoji.
    r.run("nav.select", json!({"conversation": "t-1/ch-glaze"}));
    let after_bodies: String = r.requests_to("getPresencesByUserId").iter().map(hallway_http::Request::body_text).collect();
    assert!(after_bodies.contains("u-chan-only"), "open channel author watched: {after_bodies}");
    let tl = r.view().timeline.expect("channel timeline");
    assert!(
        tl.rows.iter().any(
            |row| matches!(row, hallway_engine::TimelineRow::Message(m) if m.author == "Tessa Kiln" && m.author_status_emoji.as_deref() == Some("🎯"))
        ),
        "channel author gets status emoji badge"
    );

    // Switching away stops watching closed-channel authors: no background timer polls presence,
    // and the next explicit sync does not re-ask for `u-chan-only`.
    r.run("nav.select", json!({"conversation": "c-dm"}));
    let count_after_switch = r.requests_to("getPresencesByUserId").len();
    r.clock.advance(Duration::minutes(5));
    r.settle();
    assert_eq!(r.requests_to("getPresencesByUserId").len(), count_after_switch, "no background timer polls presence");
    r.run("app.sync", json!({}));
    let latest = r.requests_to("getPresencesByUserId").last().unwrap().body_text();
    assert!(!latest.contains("u-chan-only"), "closed channel author is no longer watched on sync: {latest}");
}

#[test]
fn associated_teams_and_incoming_shared_channels_are_listed_and_load_from_host_team() {
    let assoc = json!({"value": [
        {"id": "t-1", "displayName": "Pottery Collective"},
        {"id": "t-support", "displayName": "Application Support"}
    ]});
    let shared_channels = json!({"value": [
        {
            "id": "ch-crit",
            "displayName": "Critical Incidents",
            "webUrl": "https://teams.microsoft.com/l/channel/ch-crit/Critical%20Incidents?groupId=t-host&tenantId=tenant-1"
        }
    ]});
    let shared_msgs = json!({"value": [{
        "id": "sc-1",
        "createdDateTime": "2026-11-24T15:15:00Z",
        "messageType": "message",
        "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
        "body": {"contentType": "html", "content": "<p>Bridge is open.</p>"},
        "replies": []
    }]});
    let transport = tenant()
        .on(Method::Get, "/me/teamwork/associatedTeams", 200, &assoc.to_string())
        .on(Method::Get, "/teams/t-support/allChannels?", 200, &shared_channels.to_string())
        .on(Method::Get, "/teams/t-host/channels/ch-crit/messages?$top", 200, &shared_msgs.to_string());
    let mut r = Run::new(transport, Some(tokens(60)));

    // Multi-word team+channel search finds the shared channel from the associated team.
    r.run("nav.quickSwitch", json!({"query": "Application Support - Critical Incidents"}));
    let sw = r.view().quick_switcher.expect("switcher open");
    assert!(sw.results.iter().any(|row| row.conversation.as_str() == "t-support/ch-crit"), "shared channel appears in switcher: {:?}", sw.results);
    r.run("quickSwitch.accept", json!({}));

    // Opening the incoming shared channel fetches messages from its host team (`groupId`).
    assert_eq!(r.requests_to("/teams/t-host/channels/ch-crit/messages").len(), 1);
    let tl = r.view().timeline.expect("shared channel timeline");
    assert!(
        tl.rows.iter().any(|row| matches!(row, hallway_engine::TimelineRow::Message(m) if m.body.contains("Bridge is open."))),
        "shared channel message loaded"
    );
}

#[test]
fn channel_details_load_description_files_and_graceful_member_fallback() {
    let info = json!({
        "id": "ch-gen",
        "displayName": "General",
        "description": "Studio announcements and firing schedules.",
        "membershipType": "standard",
        "webUrl": "https://teams.microsoft.com/l/channel/ch-gen/General?groupId=t-1"
    });
    let folder = json!({
        "id": "folder-1",
        "parentReference": {"driveId": "drive-1"}
    });
    let files = json!({"value": [
        {
            "id": "f-dir",
            "name": "Kiln logs",
            "webUrl": "https://contoso.sharepoint.com/sites/studio/Shared Documents/General/Kiln logs",
            "folder": {"childCount": 3}
        },
        {
            "id": "f-1",
            "name": "Firing Schedule.pdf",
            "webUrl": "https://contoso.sharepoint.com/sites/studio/Shared Documents/General/Firing Schedule.pdf",
            "size": 204800,
            "lastModifiedBy": {"user": {"displayName": "Rosa Diaz"}}
        }
    ]});
    let transport = tenant()
        .on(Method::Get, "/teams/t-1/channels/ch-gen?$select=", 200, &info.to_string())
        .on(
            Method::Get,
            "/teams/t-1/channels/ch-gen/members?$top=50",
            403,
            &json!({"error": {"code": "Forbidden", "message": "Missing ChannelMember.Read.All"}}).to_string(),
        )
        .on(Method::Get, "/teams/t-1/channels/ch-gen/filesFolder", 200, &folder.to_string())
        .on(Method::Get, "/drives/drive-1/items/folder-1/children?$select=", 200, &files.to_string());
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));
    r.run("channel.details", json!({}));

    let v = r.view();
    assert_eq!(v.focus, hallway_engine::Focus::ChannelDetails);
    let d = v.channel_details.expect("channel details view");
    assert_eq!(d.description.as_deref(), Some("Studio announcements and firing schedules."));
    assert_eq!(d.membership.as_deref(), Some("Standard channel"));
    assert!(d.members_note.is_some(), "reports missing ChannelMember.Read.All clearly");
    assert!(!d.members.is_empty(), "falls back to recent channel participants");
    let tl_sub = v.timeline.as_ref().and_then(|t| t.subtitle.as_deref()).unwrap_or("");
    assert!(!tl_sub.contains("0 members"), "channel header must never show 0 members: {tl_sub:?}");
    let expected_count = if d.members.len() == 1 { "1 member".to_string() } else { format!("{} members", d.members.len()) };
    assert!(tl_sub.contains(&expected_count), "channel header count matches details ({expected_count}): {tl_sub:?}");
    assert_eq!(d.files.len(), 2);
    assert!(d.files[0].folder && d.files[0].name == "Kiln logs", "folders sort first");
    assert_eq!(d.files[1].name, "Firing Schedule.pdf");
    assert!(d.files[1].url.contains("Shared%20Documents"), "spaces in SharePoint URLs are percent-encoded");

    r.run("channel.detailsClose", json!({}));
    assert!(r.view().channel_details.is_none());
}

#[test]
fn channel_header_shows_real_member_count_from_graph_members() {
    let members = json!({"value": [
        {"id": "m-1", "userId": "u-me", "displayName": "Avery Chen"},
        {"id": "m-2", "userId": "u-rosa", "displayName": "Rosa Diaz"},
        {"id": "m-3", "userId": "u-omar", "displayName": "Omar Farooq"}
    ]});
    let transport = tenant()
        .on(Method::Get, "/teams/t-1/channels/ch-gen?$select=", 200, &json!({"id": "ch-gen", "displayName": "General"}).to_string())
        .on(Method::Get, "/teams/t-1/channels/ch-gen/members?$top=50", 200, &members.to_string())
        .on(Method::Get, "/teams/t-1/channels/ch-gen/filesFolder", 404, "{}");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));

    let v = r.view();
    let tl_sub = v.timeline.as_ref().and_then(|t| t.subtitle.as_deref()).unwrap_or("");
    assert!(tl_sub.contains("3 members"), "opening a channel populates real member count in header: {tl_sub:?}");

    r.run("channel.details", json!({}));
    let d = r.view().channel_details.expect("channel details");
    assert_eq!(d.members.len(), 3);
}

#[test]
fn markdown_file_attachment_fetches_content_and_opens_formatted_preview() {
    let md_url = "https://contoso.sharepoint.com/sites/studio/Shared%20Documents/RUNBOOK.md";
    let msgs = json!({"value": [{
        "id": "m-md",
        "createdDateTime": "2026-10-01T10:00:00Z",
        "from": {"user": {"id": "u-rosa", "displayName": "Rosa Diaz"}},
        "body": {"contentType": "html", "content": "<p>Updated the runbook</p>"},
        "attachments": [{
            "id": "att-md",
            "contentType": "reference",
            "contentUrl": md_url,
            "name": "RUNBOOK.md"
        }]
    }]});
    let item = json!({
        "id": "item-md-1",
        "name": "RUNBOOK.md",
        "size": 96,
        "file": {"mimeType": "text/markdown"},
        "parentReference": {"driveId": "drive-studio"},
        "lastModifiedBy": {"user": {"displayName": "Rosa Diaz"}}
    });
    let md_body = "# Kiln Runbook\n\nCheck **cone 6** before opening.\n";
    let transport = tenant()
        .once(Method::Get, "/teams/t-1/channels/ch-gen/messages", Ok(Response::new(200, msgs.to_string())))
        .on(Method::Get, "/driveItem?$select=id,name,size,file", 200, &item.to_string())
        .once(
            Method::Get,
            "/drives/drive-studio/items/item-md-1/content",
            Ok(Response::new(302, "").with_header("Location", "https://contoso.sharepoint.com/download/runbook.md")),
        )
        .on(Method::Get, "https://contoso.sharepoint.com/download/runbook.md", 200, md_body);

    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "t-1/ch-gen"}));

    let v = r.view();
    let msg = v
        .timeline
        .expect("timeline")
        .rows
        .into_iter()
        .find_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) if m.id.as_str() == "m-md" => Some(*m),
            _ => None,
        })
        .expect("markdown message");
    assert_eq!(msg.documents.len(), 1, "attached .md file resolves formatted Markdown preview");
    assert_eq!(msg.documents[0].title, "RUNBOOK.md");
    assert!(msg.documents[0].markdown.contains("# Kiln Runbook"));

    r.run("document.open", json!({"url": md_url, "title": "RUNBOOK.md"}));
    let v = r.view();
    assert_eq!(v.focus, hallway_engine::Focus::Document);
    let doc = v.document.expect("document viewer open");
    assert_eq!(doc.title, "RUNBOOK.md");
    assert_eq!(doc.markdown.as_deref(), Some("# Kiln Runbook\n\nCheck **cone 6** before opening."));

    r.run("document.close", json!({}));
    assert!(r.view().document.is_none());
}

#[test]
fn staged_inline_image_sends_as_graph_hosted_contents_with_caption() {
    use base64::Engine as _;
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload";
    let posted = json!({
        "id": "m-img-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T12:10:00Z",
        "from": {"user": {"id": ME, "displayName": "Me"}},
        "body": {
            "contentType": "html",
            "content": "<b>check</b> this<br><img src=\"https://graph.microsoft.com/v1.0/chats/c-dm/messages/m-img-1/hostedContents/hc-1/$value\" alt=\"shot.png\">"
        }
    });
    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "/chats/c-dm/messages", 201, &posted.to_string());
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));
    r.run("focus.set", json!({"pane": "composer"}));
    r.run("composer.attach", json!({"name": "shot.png", "data": base64::engine::general_purpose::STANDARD.encode(png_bytes)}));
    r.run("composer.setText", json!({"text": "*check* this"}));
    r.run("composer.send", json!({}));

    let req = r.requests_to("/chats/c-dm/messages").into_iter().find(|q| q.method == Method::Post).expect("POST chat message");
    let body: serde_json::Value = serde_json::from_str(&req.body_text()).unwrap();
    let html = body["body"]["content"].as_str().unwrap();
    assert!(html.contains("<b>check</b> this"), "formatted caption goes as HTML: {html}");
    assert!(html.contains(r#"<img src="../hostedContents/1/$value" alt="shot.png">"#), "inline hostedContents img tag: {html}");
    let hosted = body["hostedContents"].as_array().expect("hostedContents array");
    assert_eq!(hosted.len(), 1);
    assert_eq!(hosted[0]["@microsoft.graph.temporaryId"], "1");
    assert_eq!(hosted[0]["contentType"], "image/png");
    assert_eq!(hosted[0]["contentBytes"], base64::engine::general_purpose::STANDARD.encode(png_bytes));
}

#[test]
fn calendar_meetings_fill_in_unlisted_meetings_collapse_recurrences_and_enrich_chats() {
    let cal_past_id = "19:meeting_cal_past@thread.v2";
    let cal_standup_id = "19:meeting_standup@thread.v2";
    let existing_meet_id = "19:meeting_existing@thread.v2";
    let existing_join = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_existing%40thread.v2/0?context=%7b%7d";

    let both = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z", "messageType": "message", "body": {"contentType": "text", "content": "hi"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}},
        {"id": existing_meet_id, "chatType": "meeting", "topic": null, "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-23T12:00:00Z"}}
    ]});
    let cal_events = json!({"value": [
        // Past Teams meeting whose chat wasn't in /me/chats (never had a message).
        {"id": "ev-past", "subject": "Kiln safety check",
         "start": {"dateTime": "2026-11-22T14:00:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-22T15:00:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_cal_past%40thread.v2/0?context=%7b%7d"},
         "organizer": {"emailAddress": {"name": "Bo Lindqvist", "address": "bo@example.com"}},
         "attendees": [{"emailAddress": {"name": "Rosa Quill", "address": "rosa@example.com"}}]},
        // Recurring standup: yesterday, tomorrow, and next week — should collapse to tomorrow.
        {"id": "ev-rec-1", "subject": "Morning standup",
         "start": {"dateTime": "2026-11-23T09:30:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-23T09:45:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_standup%40thread.v2/0"}},
        {"id": "ev-rec-2", "subject": "Morning standup",
         "start": {"dateTime": "2026-11-25T09:30:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-25T09:45:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_standup%40thread.v2/0"}},
        {"id": "ev-rec-3", "subject": "Morning standup",
         "start": {"dateTime": "2026-12-01T09:30:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-12-01T09:45:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_standup%40thread.v2/0"}},
        // Enriches existing meeting chat that had no topic or meeting_url.
        {"id": "ev-existing", "subject": "Glaze retro",
         "start": {"dateTime": "2026-11-24T11:00:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-24T12:00:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": existing_join}},
        // Cancelled meeting and channel meeting must be skipped.
        {"id": "ev-cancel", "subject": "Cancelled sync",
         "start": {"dateTime": "2026-11-24T16:00:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-24T17:00:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": true,
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_cancelled%40thread.v2/0"}},
        {"id": "ev-chan", "subject": "Channel standup",
         "start": {"dateTime": "2026-11-24T16:00:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-24T17:00:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false,
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ach-gen%40thread.tacv2/0"}}
    ]});

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .once(Method::Get, "/me/chats?$expand=members,lastMessagePreview", Ok(Response::new(200, both.to_string())))
        .on(Method::Get, "/me/calendarView?", 200, &cal_events.to_string())
        .on(Method::Get, &format!("/chats/{cal_past_id}/messages"), 200, &json!({"value": []}).to_string())
        .on(
            Method::Get,
            &format!("/chats/{cal_past_id}?$expand=members"),
            200,
            &json!({"id": cal_past_id, "chatType": "meeting", "topic": "Kiln safety check", "members": []}).to_string(),
        );

    let mut r = Run::new(transport, Some(tokens(60)));
    let cal_req = r.requests_to("/me/calendarView?").into_iter().next().expect("calendarView requested");
    assert_eq!(cal_req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Prefer")).map(|(_, v)| v.as_str()), Some("outlook.timezone=\"UTC\""));

    // All three valid meetings appear in All meetings, newest first, and none falsely unread.
    r.run("browse.open", json!({"kind": "meetings"}));
    let b = r.view().browser.expect("meetings browser");
    let ids: Vec<&str> = b.rows.iter().map(|row| row.conversation.as_str()).collect();
    assert_eq!(ids, vec![cal_standup_id, existing_meet_id, cal_past_id], "recurring standup tomorrow, then today's retro, then past meeting");
    assert_eq!(b.rows[0].when.as_deref(), Some("Tomorrow"), "upcoming recurring occurrence picks tomorrow");
    assert_eq!(b.rows[1].label, "Glaze retro", "existing meeting chat gets calendar subject");
    assert!(b.rows.iter().all(|row| !row.unread), "messageless calendar meetings are not marked unread");
    r.run("browse.close", json!({}));

    // Opening the unlisted calendar meeting loads its chat messages and offers its join link.
    r.run("nav.select", json!({"conversation": cal_past_id}));
    let tl = r.view().timeline.expect("calendar meeting opens");
    assert_eq!(tl.title, "Kiln safety check");
    assert!(tl.meeting.as_deref().is_some_and(|u| u.contains("meeting_cal_past")));
    r.run("meeting.join", json!({}));
    assert!(r.session.take_opened()[0].contains("meeting_cal_past"));
}

#[test]
fn calendar_403_does_not_fail_listing() {
    let denied = json!({"error": {"code": "AccessDenied", "message": "Missing Calendars.Read"}});
    let transport = tenant().on(Method::Get, "/me/calendarView?", 403, &denied.to_string());
    let r = Run::new(transport, Some(tokens(60)));
    let v = r.view();
    assert!(v.notice.is_none(), "missing Calendars.Read stays quiet: {:?}", v.notice);
    assert!(row(&v, "c-dm").is_some(), "chats still load");
}

#[test]
fn graph_call_system_events_and_member_email_direct_ring_work() {
    let chats = json!({"value": [
        {
            "id": "c-dm",
            "chatType": "oneOnOne",
            "members": [
                {"userId": "u-me", "displayName": "Me", "email": "me@contoso.test"},
                {"userId": "u-bo", "displayName": "Bo Lindqvist", "email": "bo@contoso.test"}
            ],
            "viewpoint": {"lastMessageReadDateTime": "2026-11-24T15:00:00Z"}
        }
    ]});
    let dm_msgs = json!({"value": [
        {
            "id": "ev-start",
            "messageType": "systemEventMessage",
            "createdDateTime": "2026-11-24T15:20:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callStartedEventMessageDetail",
                "callId": "call-42",
                "callEventType": "call",
                "initiator": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}}
            }
        },
        {
            "id": "ev-end",
            "messageType": "systemEventMessage",
            "createdDateTime": "2026-11-24T15:25:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "call-42",
                "callEventType": "call",
                "callDuration": "PT5M12S",
                "callParticipants": [
                    {"participant": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}}},
                    {"participant": {"user": {"id": "u-me", "displayName": "Me"}}}
                ]
            }
        },
        {
            "id": "ev-rec",
            "messageType": "systemEventMessage",
            "createdDateTime": "2026-11-24T15:26:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callRecordingEventMessageDetail",
                "callId": "call-42",
                "callRecordingDisplayName": "Kiln sync recording",
                "callRecordingDuration": "PT5M12S",
                "callRecordingStatus": "success",
                "callRecordingUrl": "https://contoso.sharepoint.com/recordings/kiln.mp4"
            }
        }
    ]});
    let transport = tenant()
        .once(Method::Get, "/me/chats?$expand=members,lastMessagePreview", Ok(Response::new(200, chats.to_string())))
        .once(Method::Get, "/chats/c-dm/messages", Ok(Response::new(200, dm_msgs.to_string())))
        .on(Method::Post, "markChatReadForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-dm"}));

    // Call system events appear in the timeline and never cause false unread counts.
    assert_eq!(row(&r.view(), "c-dm").map(|x| x.unread), Some(0));
    let tl = r.view().timeline.unwrap();
    let events: Vec<_> = tl
        .rows
        .iter()
        .filter_map(|row| match row {
            hallway_engine::TimelineRow::Message(m) => m.call_event.as_ref(),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 3, "started, ended, and recording events rendered");
    assert_eq!(events[0].text, "Bo Lindqvist started a call");
    assert_eq!(events[1].detail.as_deref(), Some("5m 12s · 2 participants"));
    assert_eq!(events[2].action_url.as_deref(), Some("https://contoso.sharepoint.com/recordings/kiln.mp4"));

    // Calling in the DM uses Member.email directly without extra /users lookups.
    r.run("call.start", json!({}));
    let opened = r.session.take_opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0], "https://teams.microsoft.com/l/call/0/0?users=bo@contoso.test&source=hallway");
}

#[test]
fn hiding_an_upcoming_calendar_meeting_calls_hide_for_user_and_survives_calendar_refresh() {
    let meet_id = "19:meeting_standup@thread.v2";
    let both = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z", "messageType": "message", "body": {"contentType": "text", "content": "hi"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}},
        {"id": meet_id, "chatType": "meeting", "topic": "Morning standup", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "lastMessagePreview": {"createdDateTime": "2026-11-24T09:30:00Z", "messageType": "message", "body": {"contentType": "text", "content": "see you"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:35:00Z"}}
    ]});
    let cal_events = json!({"value": [
        {"id": "ev-standup", "subject": "Morning standup",
         "start": {"dateTime": "2026-11-25T09:30:00.0000000", "timeZone": "UTC"},
         "end": {"dateTime": "2026-11-25T09:45:00.0000000", "timeZone": "UTC"},
         "isOnlineMeeting": true, "isCancelled": false, "onlineMeetingProvider": "teamsForBusiness",
         "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_standup%40thread.v2/0"}}
    ]});
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Post, &format!("/chats/{meet_id}/hideForUser"), 204, "")
        .instead(Method::Get, "/me/chats?$expand=members,lastMessagePreview", 200, &both.to_string())
        .on(Method::Get, "/me/calendarView?", 200, &cal_events.to_string())
        .on(Method::Get, &format!("/chats/{meet_id}/messages"), 200, &json!({"value": []}).to_string());

    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("sidebar.toggleSection", json!({"section": "meetings"}));
    assert!(row(&r.view(), meet_id).is_some(), "upcoming recurring meeting shows in Meetings");

    r.run("nav.select", json!({"conversation": meet_id}));
    r.run("chat.hide", json!({"conversation": meet_id}));
    assert_eq!(r.requests_to("hideForUser").len(), 1, "hideForUser posted to Graph");
    assert!(row(&r.view(), meet_id).is_none(), "hidden meeting disappears from sidebar immediately");

    // Periodic calendar refresh 15 minutes later must not bring the hidden meeting back.
    r.clock.advance(Duration::seconds(901));
    r.settle();
    assert!(row(&r.view(), meet_id).is_none(), "hidden meeting stays hidden after calendar refresh");
}

#[test]
fn dm_names_resolve_unknown_members_and_never_regress_on_null_refresh_call_events_or_short_mentions() {
    let initial_chats = json!({"value": [
        {
            "id": "c-dm-null",
            "chatType": "oneOnOne",
            "members": [
                {"userId": ME, "displayName": "Rosa Quill"},
                {"userId": "u-sam", "displayName": null}
            ],
            "lastMessagePreview": {
                "createdDateTime": "2026-11-24T15:00:00Z",
                "messageType": "message",
                "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
                "body": {"contentType": "text", "content": "hey"}
            },
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}
        },
        {
            "id": "c-dm-preview",
            "chatType": "oneOnOne",
            "members": [
                {"userId": ME, "displayName": "Rosa Quill"},
                {"userId": "u-elin", "displayName": null}
            ],
            "lastMessagePreview": {
                "createdDateTime": "2026-11-24T15:01:00Z",
                "messageType": "message",
                "from": {"user": {"id": "u-elin", "displayName": "Elin Strand"}},
                "body": {"contentType": "text", "content": "hello"}
            },
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}
        }
    ]});
    let batch_users = json!({
        "responses": [
            {
                "id": "0",
                "status": 200,
                "body": {"id": "u-sam", "displayName": "Sam Rivera", "userPrincipalName": "sam@contoso.test"}
            }
        ]
    });
    // Subsequent chat refresh drops displayName back to null and omits members on c-dm-preview.
    let degraded_chats = json!({"value": [
        {
            "id": "c-dm-null",
            "chatType": "oneOnOne",
            "members": [
                {"userId": ME, "displayName": "Rosa Quill"},
                {"userId": "u-sam", "displayName": null}
            ],
            "lastMessagePreview": {
                "createdDateTime": "2026-11-24T15:31:00Z",
                "messageType": "message",
                "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
                "body": {"contentType": "text", "content": "ping"}
            },
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:31:00Z"}
        },
        {
            "id": "c-dm-preview",
            "chatType": "oneOnOne",
            "members": [],
            "lastMessagePreview": {
                "createdDateTime": "2026-11-24T15:31:00Z",
                "messageType": "message",
                "from": {"user": {"id": "u-elin", "displayName": null}},
                "body": {"contentType": "text", "content": "still here"}
            },
            "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:31:00Z"}
        }
    ]});
    // Messages carrying a shortened @Sam mention AND a callEnded event with null participant displayName.
    let messages_with_mention_and_call = json!({"value": [
        {
            "id": "m-call-end",
            "messageType": "systemEventMessage",
            "createdDateTime": "2026-11-24T15:20:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "call-1",
                "callEventType": "call",
                "callDuration": "PT1M",
                "initiator": {"user": {"id": "u-sam", "displayName": null}},
                "callParticipants": [
                    {"participant": {"user": {"id": "u-sam", "displayName": null}}},
                    {"participant": {"user": {"id": ME, "displayName": null}}}
                ]
            }
        },
        {
            "id": "m-short-mention",
            "messageType": "message",
            "createdDateTime": "2026-11-24T15:21:00Z",
            "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
            "body": {"contentType": "html", "content": "<p><at id=\"0\">Sam</at> check this</p>"},
            "mentions": [{
                "id": 0,
                "mentionText": "Sam",
                "mentioned": {"user": {"id": "u-sam", "displayName": "Sam"}}
            }]
        }
    ]});

    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/me/calendarView?", 200, &json!({"value": []}).to_string())
        .on(Method::Post, "/$batch", 200, &batch_users.to_string())
        .on(Method::Get, "/chats/c-dm-null/messages", 200, &messages_with_mention_and_call.to_string())
        .on(Method::Get, "/chats/c-dm-preview/messages", 200, &json!({"value": []}).to_string())
        .instead(Method::Get, "/me/chats?$expand=members,lastMessagePreview", 200, &degraded_chats.to_string())
        .once(Method::Get, "/me/chats?$expand=members,lastMessagePreview", Ok(Response::new(200, initial_chats.to_string())));

    let mut r = Run::new(transport, Some(tokens(60)));
    // Both DMs resolved their full names automatically without clicking either chat.
    assert_eq!(row(&r.view(), "c-dm-null").map(|x| x.label.clone()), Some("Sam Rivera".into()), "null member resolved via /$batch /users");
    assert_eq!(row(&r.view(), "c-dm-preview").map(|x| x.label.clone()), Some("Elin Strand".into()), "null member resolved from lastMessagePreview");

    // Trigger CheckChats via manual F5 sync (no background polling timers).
    r.run("app.sync", json!({}));
    assert_eq!(row(&r.view(), "c-dm-null").map(|x| x.label.clone()), Some("Sam Rivera".into()), "null refresh does not regress to Unknown");
    assert_eq!(row(&r.view(), "c-dm-preview").map(|x| x.label.clone()), Some("Elin Strand".into()), "memberless refresh keeps Elin Strand");

    // Open c-dm-null (loading the shortened @Sam mention and null-displayName callEnded event).
    r.run("nav.select", json!({"conversation": "c-dm-null"}));
    assert_eq!(row(&r.view(), "c-dm-null").map(|x| x.label.clone()), Some("Sam Rivera".into()), "short mention & call event never regress full name");
}

#[test]
fn two_lists_check_chats_fetches_members_for_newly_discovered_meeting_chat() {
    let meet_id = "19:meeting_live_two_lists@thread.v2";
    let initial_members = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne", "members": [
            {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}}
    ]});
    let initial_previews = json!({"value": [
        {"id": "c-dm", "chatType": "oneOnOne",
         "lastMessagePreview": {"createdDateTime": "2026-11-24T15:00:00Z", "messageType": "message",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "text", "content": "hi"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}}
    ]});
    let later_previews = json!({"value": [
        {"id": meet_id, "chatType": "meeting", "topic": "Incident triage",
         "lastMessagePreview": {"createdDateTime": "2026-11-24T15:31:00Z", "messageType": "message",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "text", "content": "Deploying hotfix now"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:00:00Z"}},
        {"id": "c-dm", "chatType": "oneOnOne",
         "lastMessagePreview": {"createdDateTime": "2026-11-24T15:00:00Z", "messageType": "message",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "text", "content": "hi"}},
         "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:05:00Z"}}
    ]});
    let meet_chat = json!({
        "id": meet_id,
        "chatType": "meeting",
        "topic": "Incident triage",
        "members": [
            {"userId": ME, "displayName": "Rosa Quill"},
            {"userId": "u-bo", "displayName": "Bo Lindqvist"}
        ],
        "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T15:00:00Z"}
    });
    let meet_messages = json!({"value": [
        {"id": "m-triage-1", "messageType": "message", "createdDateTime": "2026-11-24T15:31:00Z",
         "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
         "body": {"contentType": "text", "content": "Deploying hotfix now"}}
    ]});

    let feed = relay::ScriptedFeed::default();
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let transport = tenant()
        .on(Method::Post, "markChatReadForUser", 204, "")
        .on(Method::Get, "/me/calendarView?", 200, &json!({"value": []}).to_string())
        .on(Method::Post, "/v1.0/subscriptions", 201, &json!({"id": "sub-presence", "expirationDateTime": "2026-11-24T16:25:00Z"}).to_string())
        .instead(
            Method::Get,
            "/me/chats?$expand=members,lastMessagePreview",
            400,
            &json!({"error": {"code": "BadRequest", "message": "split"}}).to_string(),
        )
        .instead(Method::Get, "/me/chats?$expand=members&", 200, &initial_members.to_string())
        .instead(Method::Get, "/me/chats?$expand=lastMessagePreview", 200, &later_previews.to_string())
        .once(Method::Get, "/me/chats?$expand=lastMessagePreview", Ok(Response::new(200, initial_previews.to_string())))
        .on(Method::Get, &format!("/chats/{meet_id}?$expand=members"), 200, &meet_chat.to_string())
        .on(Method::Get, &format!("/chats/{meet_id}/messages"), 200, &meet_messages.to_string());

    let mut provider = GraphProvider::new(
        Config::new("client-1"),
        Some(tokens(60)),
        Box::new(|_| {}),
        Box::new(transport),
        Box::new(AllowAll),
        Box::new(clock.clone()),
    )
    .with_relay(Box::new(feed.clone()), [0x55; 32]);
    let mut session = Session::new(clock);
    session.settle(&mut provider);
    assert!(row(&session.view(), meet_id).is_none());

    // An org fan-out poke for the brand-new meeting chat triggers CheckChats (ChatList::Previews),
    // which fetches its members, loads its messages, and notifies.
    feed.push(hallway_graph::RelayInput::Poke { conversation: meet_id.into(), change_type: Some("created".into()) });
    session.settle(&mut provider);

    let v = session.view();
    let meet_row = row(&v, meet_id).expect("new meeting chat pops up in collapsed Meetings even under two_lists");
    assert_eq!(meet_row.label, "Incident triage");
    assert_eq!(meet_row.unread, 1);
    let notes = session.take_notifications();
    assert!(notes.iter().any(|n| n.conversation.as_str() == meet_id), "meeting comment triggered notification: {notes:?}");
}

#[test]
fn explicit_null_fields_me_email_and_settings_etag_conflict_work_cleanly() {
    let msgs_with_nulls = json!({
        "value": [{
            "id": "g-null-1",
            "messageType": "message",
            "createdDateTime": "2026-11-24T15:00:00Z",
            "from": {"user": {"id": "u-bo", "displayName": "Bo Lindqvist"}},
            "body": {"contentType": "text", "content": "Null arrays survive"},
            "mentions": null,
            "reactions": null,
            "replies": null,
            "attachments": null
        }]
    });
    let settings_path = "/me/drive/special/approot:/settings.json:/content";
    let transport = tenant()
        .instead(
            Method::Get,
            "/me?$select=id,displayName,mail,userPrincipalName",
            200,
            &json!({"id": ME, "displayName": "Rosa Quill", "mail": "rosa@contoso.com", "userPrincipalName": "rosa@contoso.com"}).to_string(),
        )
        .instead(Method::Get, "/chats/c-group/messages", 200, &msgs_with_nulls.to_string())
        // First LoadSettings returns ETag v1; SaveSettings gets 412 and reloads remote v2.
        .once(
            Method::Get,
            settings_path,
            Ok(Response::new(200, json!({"version": 1, "sidebar": ["t-1/ch-gen"], "starred": ["c-dm"]}).to_string())
                .with_header("ETag", "\"etag-v2\"")),
        )
        .once(
            Method::Get,
            settings_path,
            Ok(Response::new(200, json!({"version": 1, "sidebar": ["t-1/ch-gen"]}).to_string()).with_header("ETag", "\"etag-v1\"")),
        )
        .once(Method::Put, settings_path, Ok(Response::new(412, r#"{"error":{"code":"preconditionFailed","message":"stale"}}"#)));

    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    assert!(bodies(&r.view()).iter().any(|b| b == "Null arrays survive"), "explicit null arrays must not blank page");

    // Verify /me requested mail,userPrincipalName.
    assert!(r.requests_to("/me?$select").iter().any(|q| q.url.contains("mail,userPrincipalName")), "/me should select mail and userPrincipalName");

    // Trigger SaveSettings (star c-group) -> sends If-Match: "etag-v1", receives 412, reloads settings.
    r.run("sidebar.star", json!({"conversation": "c-group"}));
    let put = r.requests_to(settings_path).into_iter().find(|q| q.method == Method::Put).expect("PUT settings");
    assert!(
        put.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("If-Match") && v == "\"etag-v1\""),
        "PUT settings should send If-Match from LoadSettings ETag: {:?}",
        put.headers
    );
    let gets = r.requests_to(settings_path).into_iter().filter(|q| q.method == Method::Get).count();
    assert_eq!(gets, 2, "412 Precondition Failed should trigger a settings reload");
}

#[test]
fn mark_unread_while_mark_read_is_in_flight_serializes_and_keeps_chat_unread() {
    use hallway_provider::{Provider, ProviderRequest};

    let transport = tenant().on(Method::Post, "markChatReadForUser", 204, "").on(Method::Post, "markChatUnreadForUser", 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    r.run("nav.select", json!({"conversation": "c-group"}));
    // Advance past READ_EVERY_SECONDS so a fresh MarkRead goes straight onto the wire.
    r.clock.advance(Duration::seconds(15));
    // Issue MarkRead directly (leaves it in-flight before poll), then MarkUnread before MarkRead completes.
    let conv = hallway_model::ConversationId::new("c-group");
    let msg = hallway_model::MessageId::new("g3");
    let from = chrono::DateTime::parse_from_rfc3339("2026-11-24T15:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let _ = r.provider.handle(&ProviderRequest::MarkRead { conversation: conv.clone(), message: msg });
    let _ = r.provider.handle(&ProviderRequest::MarkUnread { conversation: conv, from });
    // Before MarkRead settles, MarkUnread must NOT have been sent yet.
    assert!(r.requests_to("markChatUnreadForUser").is_empty(), "markUnread must wait for in-flight markRead so Graph applies them in order");
    // Drain events: MarkRead settles without emitting a stale ReadMarked, then MarkUnread goes out.
    let mut emitted_read_marked = false;
    for _ in 0..8 {
        for ev in r.provider.poll() {
            if matches!(ev, hallway_provider::ProviderEvent::ReadMarked { .. }) {
                emitted_read_marked = true;
            }
        }
    }
    assert!(!emitted_read_marked, "superseded MarkRead must not emit stale ReadMarked");
    assert_eq!(r.requests_to("markChatUnreadForUser").len(), 1, "deferred MarkUnread dispatches after MarkRead completes");
}

#[test]
fn file_caption_mentions_missing_chat_members_and_patch_edit_preserve_media() {
    use hallway_provider::Provider as _;

    // 1. File caption with @mention includes matching `mentions` array, and missing chat members
    //    are fetched before calling /invite.
    let chat_no_members = "19:unlisted_chat@thread.v2";
    let uploaded = json!({
        "id": "item-99",
        "name": "spec.pdf",
        "webUrl": "https://contoso.sharepoint.com/personal/rosa/Documents/Microsoft%20Teams%20Chat%20Files/spec.pdf",
        "eTag": "\"{11111111-2222-3333-4444-555555555555},1\""
    });
    let posted_file_msg = json!({
        "id": "m-file-1",
        "messageType": "message",
        "createdDateTime": "2026-11-24T15:35:00Z",
        "from": {"user": {"id": ME, "displayName": "Rosa Quill"}},
        "body": {
            "contentType": "html",
            "content": "<at id=\"0\">Bo Lindqvist</at> review this<br><img src=\"https://graph.microsoft.com/v1.0/chats/c-group/messages/m-file-1/hostedContents/h1/$value\" alt=\"chart.png\"><attachment id=\"11111111-2222-3333-4444-555555555555\"></attachment>"
        },
        "attachments": [{
            "id": "11111111-2222-3333-4444-555555555555",
            "contentType": "reference",
            "contentUrl": "https://contoso.sharepoint.com/personal/rosa/Documents/Microsoft%20Teams%20Chat%20Files/spec.pdf",
            "name": "spec.pdf"
        }]
    });
    let members_page = json!({
        "value": [
            {"userId": ME, "displayName": "Rosa Quill"},
            {"userId": "u-bo", "displayName": "Bo Lindqvist"}
        ]
    });
    let transport = tenant()
        .instead(Method::Put, "/Microsoft%20Teams%20Chat%20Files/spec.pdf:/content", 201, &uploaded.to_string())
        .instead(Method::Get, &format!("/chats/{chat_no_members}/members"), 200, &members_page.to_string())
        .instead(Method::Post, "/me/drive/items/item-99/invite", 200, r#"{"value":[]}"#)
        .instead(Method::Post, &format!("/chats/{chat_no_members}/messages"), 201, &posted_file_msg.to_string())
        .instead(Method::Patch, &format!("/chats/{chat_no_members}/messages/m-file-1"), 204, "");
    let mut r = Run::new(transport, Some(tokens(60)));
    // Open an unlisted chat (not in `members` yet) and send a file with an @mention caption.
    let _ = r.provider.handle(&hallway_provider::ProviderRequest::SendFile {
        conversation: hallway_model::ConversationId::new(chat_no_members),
        name: "spec.pdf".into(),
        bytes: b"%PDF-1.4".to_vec(),
        text: "@Bo Lindqvist review this".into(),
        reply_to: None,
        client_ref: "ref-1".into(),
    });
    r.settle();
    assert_eq!(r.requests_to("/members").len(), 1, "missing chat members must be fetched before invite");
    assert_eq!(r.requests_to("/me/drive/items/item-99/invite").len(), 1, "uploaded chat file must be shared via /invite");
    let send_req = r
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|q| q.method == Method::Post && q.url.contains(&format!("/chats/{chat_no_members}/messages")))
        .cloned()
        .expect("file message posted");
    let sent_json: serde_json::Value = serde_json::from_slice(send_req.body.as_deref().unwrap_or_default()).unwrap();
    assert!(
        sent_json["body"]["content"].as_str().unwrap_or_default().contains("<at id=\"0\">Bo Lindqvist</at>"),
        "caption should contain mention tag: {sent_json}"
    );
    assert_eq!(sent_json["mentions"][0]["mentioned"]["user"]["id"], "u-bo", "file caption mention must include mentions array: {sent_json}");

    // 2. Editing that message via PATCH preserves both its hosted inline image and its file attachment.
    let _ = r.provider.handle(&hallway_provider::ProviderRequest::EditMessage {
        conversation: hallway_model::ConversationId::new(chat_no_members),
        message: hallway_model::MessageId::new("m-file-1"),
        root: None,
        body: "Updated caption".into(),
        mentions: Vec::new(),
        channel_mentions: Vec::new(),
    });
    r.settle();
    let patch_req =
        r.seen.lock().unwrap().iter().find(|q| q.method == Method::Patch && q.url.contains("m-file-1")).cloned().expect("PATCH edit sent");
    let patch_json: serde_json::Value = serde_json::from_slice(patch_req.body.as_deref().unwrap_or_default()).unwrap();
    let patch_html = patch_json["body"]["content"].as_str().unwrap_or_default();
    assert!(patch_html.contains("Updated caption"), "new caption present: {patch_html}");
    assert!(patch_html.contains("hostedContents/h1/$value"), "hosted image preserved on PATCH: {patch_html}");
    assert!(
        patch_html.contains("<attachment id=\"11111111-2222-3333-4444-555555555555\"></attachment>"),
        "attachment tag preserved on PATCH: {patch_html}"
    );
    assert_eq!(patch_json["attachments"][0]["name"], "spec.pdf", "attachments array preserved on PATCH: {patch_json}");
}

#[test]
fn retry_after_supports_http_date_longer_caps_and_photo_batch_throttle() {
    // 1. HTTP-date Retry-After (>120s, e.g. 180s from t0 = 2026-11-24T15:30:00Z -> 15:33:00 GMT).
    let transport = tenant().once(
        Method::Get,
        "/chats/c-group/messages",
        Ok(Response::new(429, r#"{"error":{"code":"TooManyRequests","message":"slow"}}"#)
            .with_header("Retry-After", "Tue, 24 Nov 2026 15:33:00 GMT")),
    );
    let mut r = Run::new(transport, Some(tokens(600)));
    assert_eq!(r.requests_to("/chats/c-group/messages").len(), 1);
    r.clock.advance(Duration::seconds(130));
    r.settle();
    assert_eq!(r.requests_to("/chats/c-group/messages").len(), 1, "HTTP-date >120s must not retry at old 120s cap");
    r.clock.advance(Duration::seconds(55));
    r.settle();
    assert_eq!(r.requests_to("/chats/c-group/messages").len(), 2, "retried once HTTP-date passed");

    // 2. Photo $batch item 429 honors per-item Retry-After instead of hardcoded 2s.
    let batch_429 = json!({
        "responses": [
            {"id": "0", "status": 429, "headers": {"Retry-After": "15"}, "body": {}}
        ]
    });
    let transport = tenant().instead(Method::Post, "/$batch", 200, &batch_429.to_string()).instead(Method::Get, "/photos/48x48/$value", 200, "");
    let mut r = Run::new(transport, Some(tokens(600)));
    r.clock.advance(Duration::seconds(5));
    r.settle();
    assert_eq!(r.requests_to("/photos/48x48/$value").len(), 0, "photo batch 429 must honor Retry-After: 15 (not 2s)");
    r.clock.advance(Duration::seconds(12));
    r.settle();
    assert!(!r.requests_to("/photos/48x48/$value").is_empty(), "photo retried once per-item Retry-After elapsed");
}

#[test]
fn paging_loops_stop_older_chats_recovers_after_failure_and_calendar_500_is_not_permanent_denial() {
    use hallway_provider::Provider as _;

    // 1. Repeating @odata.nextLink on /me/joinedTeams stops cleanly instead of looping forever.
    let loop_url = "https://graph.microsoft.com/v1.0/me/joinedTeams?$skiptoken=loop";
    let teams_loop = json!({
        "value": [{"id": "t-1", "displayName": "Pottery", "internalId": "ch-gen"}],
        "@odata.nextLink": loop_url
    });
    let transport = tenant()
        .instead(Method::Get, "/me/joinedTeams", 200, &teams_loop.to_string())
        // Transient 500 on first /me/calendarView must NOT permanently disable periodic calendar refresh.
        .instead(Method::Get, "/me/calendarView?", 200, r#"{"value":[]}"#)
        .once(Method::Get, "/me/calendarView?", Ok(Response::new(500, r#"{"error":{"code":"InternalServerError","message":"boom"}}"#)));
    let mut r = Run::new(transport, Some(tokens(3600)));
    assert_eq!(r.requests_to("$skiptoken=loop").len(), 1, "repeating nextLink followed at most once");
    let cal_before = r.requests_to("/me/calendarView?").len();
    assert_eq!(cal_before, 1);
    // Advance past CALENDAR_EVERY_SECONDS (900s) -> calendarView retries because 500 did not set calendar_denied.
    r.clock.advance(Duration::seconds(910));
    r.settle();
    assert!(r.requests_to("/me/calendarView?").len() > cal_before, "transient calendar 500 must not permanently set calendar_denied");

    // 2. OlderChats failure preserves the nextLink so retrying `moreChats` loads the page.
    let page2_url = "https://graph.microsoft.com/v1.0/me/chats?$skiptoken=page-2";
    let older_url = "https://graph.microsoft.com/v1.0/me/chats?$skiptoken=older-p2";
    let first_chats = json!({
        "value": [
            {"id": "c-dm", "chatType": "oneOnOne", "members": [
                {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
             "lastMessagePreview": {"createdDateTime": "2026-11-24T09:00:00Z"},
             "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-11-24T09:05:00Z"}}
        ],
        "@odata.nextLink": page2_url
    });
    let page2_chats = json!({
        "value": [
            {"id": "c-mid", "chatType": "group", "topic": "Last month", "members": [
                {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
             "lastMessagePreview": {"createdDateTime": "2026-10-01T09:00:00Z"},
             "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-10-01T09:05:00Z"}}
        ],
        "@odata.nextLink": older_url
    });
    let older_page = json!({
        "value": [
            {"id": "c-old", "chatType": "group", "topic": "Archive", "members": [
                {"userId": ME, "displayName": "Rosa Quill"}, {"userId": "u-bo", "displayName": "Bo Lindqvist"}],
             "lastMessagePreview": {"createdDateTime": "2026-09-01T09:00:00Z"},
             "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-09-01T09:05:00Z"}}
        ]
    });
    let transport = tenant()
        .instead(Method::Get, "/me/chats?$expand=members,lastMessagePreview", 200, &first_chats.to_string())
        .instead(Method::Get, "$skiptoken=page-2", 200, &page2_chats.to_string())
        .instead(Method::Get, "$skiptoken=older-p2", 200, &older_page.to_string())
        .once(Method::Get, "$skiptoken=older-p2", Ok(Response::new(500, r#"{"error":{"code":"InternalServerError","message":"transient"}}"#)));
    let mut r = Run::new(transport, Some(tokens(600)));
    // First MoreChats hits 500 -> link must be preserved in self.listing.older.
    let _ = r.provider.handle(&hallway_provider::ProviderRequest::MoreChats);
    r.settle();
    assert_eq!(r.requests_to("$skiptoken=older-p2").len(), 1);
    // Retry MoreChats -> preserved link succeeds and fetches older-p2 a second time.
    let _ = r.provider.handle(&hallway_provider::ProviderRequest::MoreChats);
    r.settle();
    assert_eq!(r.requests_to("$skiptoken=older-p2").len(), 2, "failed OlderChats link preserved for retry");
}
