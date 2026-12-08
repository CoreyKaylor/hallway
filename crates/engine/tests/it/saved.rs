use hallway_engine::Session;
use hallway_fixtures::{FixtureProvider, Scenario};
use hallway_model::FixedClock;
use serde_json::json;

use crate::support::Harness;

/// A copy saved after reading a conversation and starting a draft.
fn copy() -> hallway_engine::saved::SavedCopy {
    let mut h = Harness::new("busy-org");
    h.run("nav.select", json!({"conversation": "t1c0"}));
    h.run("composer.setText", json!({"text": "half a thought"}));
    h.session.saved_copy().expect("the account is known")
}

#[test]
fn a_saved_copy_shows_at_once_and_gives_way_to_the_providers_answer() {
    let saved = copy();
    let scenario = Scenario::load("busy-org").unwrap();
    let mut session = Session::new(FixedClock(scenario.now));
    assert!(session.restore(saved));
    let v = session.view();
    assert!(v.saved.is_some(), "the screen says it is a saved copy");
    assert!(v.sidebar.sections.iter().any(|s| !s.rows.is_empty()), "the sidebar is there before any answer");
    let t = v.timeline.as_ref().expect("the conversation opens");
    assert!(!t.rows.is_empty() && !t.loading, "the open conversation's messages show, not a loading line");
    assert_eq!(v.composer.map(|c| c.draft).as_deref(), Some("half a thought"), "drafts come back");

    let mut provider = FixtureProvider::new(scenario);
    session.settle(&mut provider);
    assert!(session.view().saved.is_none(), "the provider's answer replaces it");
    session.execute("nav.select", &json!({"conversation": "t1c1"})).unwrap();
    session.settle(&mut provider);
    let next = session.saved_copy().unwrap();
    assert!(next.messages.iter().any(|m| m.conversation.as_str() == "t1c0"), "what was kept stays kept, opened this time or not");
}

#[test]
fn without_a_network_the_copy_stays_and_says_so() {
    let saved = copy();
    let mut scenario = Scenario::load("busy-org").unwrap();
    scenario.fail_once = vec!["snapshot".into()];
    let mut session = Session::new(FixedClock(scenario.now));
    session.restore(saved);
    let mut provider = FixtureProvider::new(scenario);
    session.settle(&mut provider);
    let v = session.view();
    assert!(v.saved.as_deref().is_some_and(|s| s.contains("offline")), "{:?}", v.saved);
    assert!(v.sidebar.sections.iter().any(|s| !s.rows.is_empty()));
    session.execute("app.sync", &json!({})).unwrap();
    session.settle(&mut provider);
    assert!(session.view().saved.is_none(), "a refresh that reaches the provider replaces it");
}

/// Records what was asked of the fixture provider.
struct Asked {
    inner: FixtureProvider,
    requests: Vec<hallway_provider::ProviderRequest>,
}

impl hallway_provider::Provider for Asked {
    fn info(&self) -> hallway_provider::ProviderInfo {
        self.inner.info()
    }
    fn handle(&mut self, request: &hallway_provider::ProviderRequest) -> Vec<hallway_provider::ProviderEvent> {
        self.requests.push(request.clone());
        self.inner.handle(request)
    }
    fn poll(&mut self) -> Vec<hallway_provider::ProviderEvent> {
        self.inner.poll()
    }
}

#[test]
fn faces_kept_in_the_copy_show_before_any_answer_and_are_asked_for_again_quietly() {
    let saved = copy();
    assert!(saved.photos.iter().any(|p| p.data.is_some()), "the photos that came are kept");
    let scenario = Scenario::load("busy-org").unwrap();
    let mut session = Session::new(FixedClock(scenario.now));
    assert!(session.restore(saved));
    let faces = |s: &Session| -> Vec<String> {
        s.view().sidebar.sections.iter().flat_map(|x| &x.rows).filter_map(|r| r.avatar.as_ref()?.photo.as_ref().map(ToString::to_string)).collect()
    };
    let before = faces(&session);
    assert!(!before.is_empty(), "faces show from the copy, before the provider has said anything");

    let mut provider = Asked { inner: FixtureProvider::new(scenario), requests: Vec::new() };
    session.settle(&mut provider);
    let asked: Vec<String> = provider
        .requests
        .iter()
        .filter_map(|r| if let hallway_provider::ProviderRequest::LoadImage { id } = r { Some(id.to_string()) } else { None })
        .collect();
    assert!(before.iter().all(|f| asked.contains(f)), "each is asked for again, in case it changed");
    assert!(before.iter().all(|f| faces(&session).contains(f)), "and shows throughout");
}

#[test]
fn a_copy_is_only_read_before_the_provider_answers() {
    let saved = copy();
    let mut h = Harness::new("new-user");
    assert!(!h.session.restore(saved), "the live account wins");
    assert!(h.session.view().saved.is_none());
}

#[test]
fn the_conversation_open_last_time_opens_again_after_the_providers_answer() {
    let mut h = Harness::new("busy-org");
    // Something other than what would open first by itself.
    let first = h.view().timeline.map(|t| t.conversation.to_string()).unwrap();
    let other = h.view().sidebar.sections.iter().flat_map(|s| &s.rows).map(|r| r.conversation.to_string()).find(|c| *c != first).unwrap();
    h.run("nav.select", json!({"conversation": other}));
    let saved = h.session.saved_copy().unwrap();

    let scenario = Scenario::load("busy-org").unwrap();
    let mut session = Session::new(FixedClock(scenario.now));
    assert!(session.restore(saved));
    let mut provider = FixtureProvider::new(scenario);
    session.settle(&mut provider);
    assert_eq!(session.view().timeline.map(|t| t.conversation.to_string()), Some(other), "it opens where the person left off");

    // A meeting's chat too (its section starts collapsed).
    let mut h = Harness::new("busy-org");
    let meeting = h.provider.scenario().conversations.iter().find(|c| c.meeting).unwrap().id.to_string();
    h.run("nav.select", json!({"conversation": meeting}));
    let saved = h.session.saved_copy().unwrap();
    let scenario = Scenario::load("busy-org").unwrap();
    let mut session = Session::new(FixedClock(scenario.now));
    assert!(session.restore(saved));
    session.settle(&mut FixtureProvider::new(scenario));
    assert_eq!(session.view().timeline.map(|t| t.conversation.to_string()), Some(meeting));
}

#[test]
fn saved_copy_keeps_channel_roots_with_replies_and_restores_link_previews() {
    use chrono::Duration;
    use hallway_model::{Conversation, ConversationId, ConversationKind, ImageId, ImageRef, LinkPreview, Message, MessageId, PersonId, TeamId};
    use hallway_provider::ProviderEvent;

    let mut scenario = Scenario::load("new-user").unwrap();
    let chan = ConversationId::new("chan-busy");
    let me = scenario.me.clone();
    let team = scenario.teams.first().map(|t| t.id.clone()).unwrap_or_else(|| TeamId::new("t0"));
    scenario.conversations.push(Conversation {
        id: chan.clone(),
        kind: ConversationKind::Channel { team },
        name: Some("busy".into()),
        members: vec![me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: None,
        meeting_at: None,
        primary: false,
        meeting: false,
        last_message: None,
    });
    let base = scenario.now - Duration::hours(4);
    let url = "https://contoso.sharepoint.com/sites/eng/Shared%20Documents/spec.pdf";
    // 30 root posts, each with 3 replies (120 messages total): simulate Graph's `$top=50&$expand=replies`
    // response returning all 30 roots and their 90 replies at once. Older roots must not be
    // truncated by replies in SavedCopy.
    let mut channel_messages = Vec::new();
    for i in 0..30 {
        let root_id = MessageId::new(format!("root-{i}"));
        let body = if i == 29 { format!("See {url}") } else { format!("Root post {i}") };
        channel_messages.push(Message {
            id: root_id.clone(),
            conversation: chan.clone(),
            author: me.clone(),
            sent: base + Duration::minutes(i * 4),
            body,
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
        for r in 0..3 {
            channel_messages.push(Message {
                id: MessageId::new(format!("root-{i}-r{r}")),
                conversation: chan.clone(),
                author: PersonId::new(me.as_str()),
                sent: base + Duration::minutes(i * 4 + r + 1),
                body: format!("Reply {r} on {i}"),
                reply_to: Some(root_id.clone()),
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
        }
    }

    let mut session = Session::new(FixedClock(scenario.now));
    let mut provider = FixtureProvider::new(scenario.clone());
    session.settle(&mut provider);
    session.execute("nav.select", &json!({"conversation": "chan-busy"})).unwrap();
    session.settle(&mut provider);
    session.apply(ProviderEvent::Messages { conversation: chan.clone(), messages: channel_messages, complete: true });
    let thumb_id = ImageId::new("thumb-spec");
    session.apply(ProviderEvent::LinkPreview {
        preview: LinkPreview {
            url: url.into(),
            title: "spec.pdf".into(),
            subtitle: Some("PDF · 120 KB".into()),
            site: Some("SharePoint".into()),
            image: Some(ImageRef {
                id: thumb_id.clone(),
                alt: Some("spec.pdf".into()),
                width: None,
                height: None,
                link: Some(url.into()),
                preview: true,
            }),
            size: Some(120 * 1024),
            markdown: None,
            markdown_error: None,
        },
    });
    session.settle(&mut provider);
    let png = session.picture_bytes(&thumb_id).expect("fixture provider supplied thumbnail PNG").as_ref().clone();

    let saved = session.saved_copy().expect("saved copy");
    let kept_roots = saved.messages.iter().filter(|m| m.conversation == chan && m.reply_to.is_none()).count();
    assert_eq!(kept_roots, 30, "all 30 roots survive despite 90 replies");
    assert!(saved.previews.iter().any(|p| p.url == url), "resolved link preview is saved");
    assert!(saved.pictures.contains(&thumb_id), "link preview thumbnail is included in saved pictures");

    let mut restored = Session::new(FixedClock(scenario.now));
    assert!(restored.restore(saved));
    restored.restore_pictures(vec![(thumb_id, png)]);
    let v = restored.view();
    let tl = v.timeline.expect("restored timeline");
    let has_preview = tl.rows.iter().any(|r| {
        matches!(
            r,
            hallway_engine::TimelineRow::Message(m)
                if m.previews.iter().any(|p| p.url == url && p.image.as_ref().is_some_and(|i| matches!(i.state, hallway_engine::ImageState::Ready { .. })))
        )
    });
    assert!(has_preview, "restored timeline renders the link preview and its thumbnail immediately before any network answer");
}

#[test]
fn stale_saved_markdown_preview_without_content_refetches_on_open() {
    let url = "https://contoso.sharepoint.com/sites/eng/Shared%20Documents/notes.md";
    let mut h = Harness::new("new-user");
    h.run("chat.send", json!({"text": format!("See {url}")}));
    // Simulate an older saved copy that cached file metadata before Markdown content existed.
    let mut stale = h.session.saved_copy().expect("saved copy");
    for p in &mut stale.previews {
        if p.url == url {
            p.markdown = None;
        }
    }
    let scenario = Scenario::load("new-user").unwrap();
    let mut provider = FixtureProvider::new(scenario.clone());
    let mut reopened = Session::new(FixedClock(scenario.now));
    assert!(reopened.restore(stale));
    reopened.settle(&mut provider);
    reopened.execute("document.open", &json!({"url": url, "title": "notes.md"})).unwrap();
    reopened.settle(&mut provider);
    let doc = reopened.view().document.expect("document viewer open");
    assert!(doc.markdown.as_deref().is_some_and(|m| m.contains("notes")), "stale saved preview refetched Markdown: {doc:?}");
}

#[test]
fn cached_people_and_full_names_survive_snapshot_unknowns_and_short_mentions() {
    use chrono::Duration;
    use hallway_model::{Conversation, ConversationId, ConversationKind, Person, PersonId, Presence};
    use hallway_provider::ProviderEvent;

    let mut scenario = Scenario::load("new-user").unwrap();
    let me = scenario.me.clone();
    let now = scenario.now;
    let p_recent = PersonId::new("u-jane");
    let p_older = PersonId::new("u-alex");
    scenario.people.push(Person {
        id: p_recent.clone(),
        display_name: "Jane Doe".into(),
        presence: Presence::Available,
        activity: None,
        status_text: None,
        status_expires_at: None,
        photo: None,
        email: Some("jane@contoso.test".into()),
    });
    scenario.people.push(Person {
        id: p_older.clone(),
        display_name: "Alex Rivera".into(),
        presence: Presence::Away,
        activity: None,
        status_text: None,
        status_expires_at: None,
        photo: None,
        email: Some("alex@contoso.test".into()),
    });
    let dm_recent = Conversation {
        id: ConversationId::new("dm-jane"),
        kind: ConversationKind::Direct,
        name: None,
        members: vec![me.clone(), p_recent.clone()],
        last_read: None,
        muted: false,
        last_activity: Some(now - Duration::minutes(5)),
        last_read_at: Some(now - Duration::minutes(1)),
        meeting_url: None,
        meeting_at: None,
        primary: false,
        meeting: false,
        last_message: None,
    };
    let dm_older = Conversation {
        id: ConversationId::new("dm-alex"),
        kind: ConversationKind::Direct,
        name: None,
        members: vec![me.clone(), p_older.clone()],
        last_read: None,
        muted: false,
        last_activity: Some(now - Duration::hours(2)),
        last_read_at: Some(now - Duration::hours(1)),
        meeting_url: None,
        meeting_at: None,
        primary: false,
        meeting: false,
        last_message: None,
    };
    scenario.conversations.push(dm_recent.clone());
    scenario.conversations.push(dm_older);

    let mut session = Session::new(FixedClock(now));
    let mut provider = FixtureProvider::new(scenario.clone());
    session.settle(&mut provider);
    let saved = session.saved_copy().expect("saved copy");

    // Reopen from cache, then apply a Snapshot where Jane comes back as "Unknown" and Alex is not
    // in the first page of Snapshot yet.
    let mut reopened = Session::new(FixedClock(now));
    assert!(reopened.restore(saved));
    reopened.apply(ProviderEvent::Snapshot {
        me: me.clone(),
        people: vec![
            scenario.people.iter().find(|p| p.id == me).unwrap().clone(),
            Person {
                id: p_recent.clone(),
                display_name: "Unknown".into(),
                presence: Presence::Unknown,
                activity: None,
                status_text: None,
                status_expires_at: None,
                photo: None,
                email: None,
            },
        ],
        teams: scenario.teams.clone(),
        conversations: vec![dm_recent],
    });

    let label_of = |s: &Session, id: &str| {
        s.view().sidebar.sections.into_iter().flat_map(|sec| sec.rows).find(|r| r.conversation.as_str() == id).map(|r| r.label)
    };
    assert_eq!(label_of(&reopened, "dm-jane").as_deref(), Some("Jane Doe"), "cached full name survives Snapshot Unknown");
    assert_eq!(label_of(&reopened, "dm-alex").as_deref(), Some("Alex Rivera"), "cached person outside Snapshot page survives until listing");

    // A shortened first-name-only update must never downgrade a cached full name either.
    reopened.apply(ProviderEvent::People {
        people: vec![Person {
            id: p_recent,
            display_name: "Jane".into(),
            presence: Presence::Unknown,
            activity: None,
            status_text: None,
            status_expires_at: None,
            photo: None,
            email: None,
        }],
    });
    assert_eq!(label_of(&reopened, "dm-jane").as_deref(), Some("Jane Doe"), "shortened first name never overwrites full name");
}
