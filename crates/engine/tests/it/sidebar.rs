use serde_json::json;

use crate::support::{Harness, unread_of};

#[test]
fn custom_sections_take_conversations_out_of_their_default_section() {
    let mut h = Harness::new("busy-org");
    let section = h.run("sidebar.createSection", json!({"name": "Focus"}))["section"].as_str().unwrap().to_string();
    h.run("sidebar.moveTo", json!({"conversation": "t1c0", "section": section}));
    let v = h.view();
    let in_custom = v.sidebar.sections.iter().find(|s| s.id == section).unwrap().rows.iter().any(|r| r.conversation.as_str() == "t1c0");
    let in_channels = v.sidebar.sections.iter().find(|s| s.id == "channels").unwrap().rows.iter().any(|r| r.conversation.as_str() == "t1c0");
    assert!(in_custom && !in_channels);
}

#[test]
fn starred_leads_the_sections_once_nothing_is_unread() {
    let mut h = Harness::new("busy-org");
    // With something unread, Unreads leads (unread_conversations_gather_at_the_top…).
    h.run("chat.markAllRead", json!({}));
    h.run("sidebar.star", json!({"conversation": "d3"}));
    let v = h.view();
    assert_eq!(v.sidebar.sections[0].id, "starred");
    assert_eq!(v.sidebar.sections[0].rows[0].conversation.as_str(), "d3");
}

#[test]
fn collapsing_hides_rows_but_keeps_the_open_one_and_counts_unread() {
    let mut h = Harness::new("busy-org");
    let open = h.view().timeline.unwrap().conversation;
    let section = h.view().sidebar.sections.iter().find(|s| s.rows.iter().any(|r| r.conversation == open)).unwrap().id.clone();
    let total = h.view().sidebar.sections.iter().find(|s| s.id == section).unwrap().rows.len();
    h.run("sidebar.toggleSection", json!({"section": section}));
    let v = h.view();
    let ch = v.sidebar.sections.iter().find(|s| s.id == section).unwrap();
    assert!(ch.collapsed && ch.rows.len() < total);
    assert_eq!(ch.rows.len() + ch.hidden, total);
    assert!(!ch.rows.is_empty() && ch.rows.iter().all(|r| r.selected));
}

#[test]
fn direct_messages_are_ordered_by_recent_activity() {
    let h = Harness::new("busy-org");
    let v = h.view();
    let dms = &v.sidebar.sections.iter().find(|s| s.id == "direct").unwrap().rows;
    let order: Vec<&str> = dms.iter().map(|r| r.conversation.as_str()).collect();
    let s = h.provider.scenario();
    let latest = |id: &str| s.messages.iter().filter(|m| m.conversation.as_str() == id).map(|m| m.sent).max();
    for pair in order.windows(2) {
        assert!(latest(pair[0]) >= latest(pair[1]), "{pair:?}");
    }
}

fn in_sidebar(v: &hallway_engine::View, id: &str) -> bool {
    v.sidebar.sections.iter().flat_map(|s| &s.rows).any(|r| r.conversation.as_str() == id)
}

#[test]
fn channels_go_by_their_own_names_with_the_team_only_where_names_clash() {
    let h = Harness::new("busy-org");
    let v = h.view();
    assert!(!v.sidebar.sections.iter().any(|s| s.id.starts_with("team:")), "no section per team");
    let channels = v.sidebar.sections.iter().find(|s| s.id == "channels").unwrap();
    let teams: Vec<String> = h.provider.scenario().teams.iter().map(|t| t.name.to_lowercase()).collect();
    // A team's main channel goes by the team's slugified name, its whole name on hover.
    let main = channels.rows.iter().find(|r| teams.contains(&r.label)).expect("a main channel under its team's slug name");
    assert_eq!(main.full_name.to_lowercase(), format!("{} › general", main.label));
    // One kept channel shares its name with one of the person's own: those two read with their
    // team slug and a colon in front (`design:releases`, `platform:releases`), the rest stay short.
    let clashing: Vec<&str> = channels.rows.iter().filter(|r| r.label.ends_with(":releases")).map(|r| r.label.as_str()).collect();
    assert_eq!(clashing.len(), 2, "{clashing:?}");
    assert!(channels.rows.len() > clashing.len() + 2, "the others stay short");
    assert!(channels.rows.iter().all(|r| r.detail.is_none()), "no team beside each channel");
}

#[test]
fn duplicate_channels_disambiguate_as_team_colon_channel_and_support_local_rename() {
    let mut s = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let teams = [("t-app", "Application Support"), ("t-ops", "Platform Ops"), ("t-sec", "Security Desk")];
    for (tid, tname) in teams {
        let team = hallway_model::TeamId::new(tid);
        s.teams.push(hallway_model::Team { id: team.clone(), name: tname.into() });
        s.conversations.push(hallway_model::Conversation {
            id: hallway_model::ConversationId::new(format!("{tid}-crit")),
            kind: hallway_model::ConversationKind::Channel { team },
            name: Some("Critical Incidents".into()),
            members: vec![s.me.clone()],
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
    }
    let mut h = Harness::with(s);

    // Multi-word query across team + channel finds the exact channel.
    h.run("nav.quickSwitch", json!({"query": "Application Support - Critical Incidents"}));
    let sw = h.view().quick_switcher.unwrap();
    assert_eq!(sw.results.first().map(|r| r.conversation.as_str()), Some("t-app-crit"));
    h.run("quickSwitch.setQuery", json!({"query": "app crit"}));
    assert!(h.view().quick_switcher.unwrap().results.iter().any(|r| r.conversation.as_str() == "t-app-crit"));

    // Searching "critical" returns all three disambiguated as lowercase `#team:channel-name`.
    h.run("quickSwitch.setQuery", json!({"query": "critical"}));
    let labels: Vec<String> = h.view().quick_switcher.unwrap().results.into_iter().map(|r| r.label).collect();
    assert!(labels.contains(&"application-support:critical-incidents".to_string()), "{labels:?}");
    assert!(labels.contains(&"platform-ops:critical-incidents".to_string()), "{labels:?}");
    assert!(labels.contains(&"security-desk:critical-incidents".to_string()), "{labels:?}");
    h.run("quickSwitch.close", json!({}));

    // Opening two in the sidebar disambiguates both as `team:channel-name` lowercase.
    h.open("t-app-crit");
    h.open("t-ops-crit");
    let channels = h.view().sidebar.sections.iter().find(|sec| sec.id == "channels").unwrap().rows.clone();
    assert!(channels.iter().any(|r| r.conversation.as_str() == "t-app-crit" && r.label == "application-support:critical-incidents"));
    assert!(channels.iter().any(|r| r.conversation.as_str() == "t-ops-crit" && r.label == "platform-ops:critical-incidents"));

    // Local channel rename modal updates sidebar, header, and switcher while keeping original Teams name searchable.
    h.run("channel.renameOpen", json!({"conversation": "t-app-crit"}));
    assert_eq!(h.view().focus, hallway_engine::Focus::ChannelRename);
    assert_eq!(h.view().channel_rename.as_ref().unwrap().original, "Application Support › Critical Incidents");
    h.run("channel.renameSetText", json!({"text": "#app-p1"}));
    h.run("channel.renameSave", json!({}));
    assert!(h.view().channel_rename.is_none());
    let v = h.view();
    let renamed_row = v.sidebar.sections.iter().flat_map(|sec| &sec.rows).find(|r| r.conversation.as_str() == "t-app-crit").unwrap();
    assert_eq!(renamed_row.label, "app-p1");
    assert!(renamed_row.custom_name);
    assert_eq!(renamed_row.full_name, "Application Support › Critical Incidents");

    // Quick switcher matches both the new local name and the original Teams name.
    h.run("nav.quickSwitch", json!({"query": "app-p1"}));
    assert_eq!(h.view().quick_switcher.unwrap().results.first().map(|r| r.conversation.as_str()), Some("t-app-crit"));
    h.run("quickSwitch.setQuery", json!({"query": "Application Support Critical"}));
    assert_eq!(h.view().quick_switcher.unwrap().results.first().map(|r| r.conversation.as_str()), Some("t-app-crit"));
    h.run("quickSwitch.close", json!({}));

    // Resetting restores the original name.
    h.run("channel.renameOpen", json!({"conversation": "t-app-crit"}));
    h.run("channel.renameReset", json!({}));
    let restored_row = h.view().sidebar.sections.iter().flat_map(|sec| &sec.rows).find(|r| r.conversation.as_str() == "t-app-crit").unwrap().clone();
    assert!(!restored_row.custom_name);
    assert_eq!(restored_row.label, "application-support:critical-incidents");
}

#[test]
fn channel_slug_naming_collapses_spaces_and_dashes_and_can_be_opted_out() {
    let mut s = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let team_id = hallway_model::TeamId::new("t-tech");
    s.teams.push(hallway_model::Team { id: team_id.clone(), name: "Technology - Leadership".into() });
    let primary = hallway_model::Conversation {
        id: hallway_model::ConversationId::new("c-tech-gen"),
        kind: hallway_model::ConversationKind::Channel { team: team_id.clone() },
        name: Some("General".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: None,
        meeting_at: None,
        primary: true,
        meeting: false,
        last_message: None,
    };
    let sub = hallway_model::Conversation {
        id: hallway_model::ConversationId::new("c-tech-sub"),
        kind: hallway_model::ConversationKind::Channel { team: team_id.clone() },
        name: Some("Technology - Leadership & Ops".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: None,
        meeting_at: None,
        primary: false,
        meeting: false,
        last_message: None,
    };
    let snake = hallway_model::Conversation {
        id: hallway_model::ConversationId::new("c-tech-snake"),
        kind: hallway_model::ConversationKind::Channel { team: team_id },
        name: Some("channel_name__v2".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: None,
        meeting_at: None,
        primary: false,
        meeting: false,
        last_message: None,
    };
    s.conversations.push(primary);
    s.conversations.push(sub);
    s.conversations.push(snake);
    let mut h = Harness::with(s);

    // Default ON: collapses spaces, dashes, underscores and punctuation into lowercase `#slug-name`.
    h.open("c-tech-gen");
    let v = h.view();
    assert_eq!(v.timeline.as_ref().unwrap().title, "#technology-leadership");
    assert_eq!(v.composer.as_ref().unwrap().target, "Message #technology-leadership");
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation.as_str() == "c-tech-gen").unwrap();
    assert_eq!(row.label, "technology-leadership");
    assert_eq!(row.full_name, "Technology - Leadership › General");

    h.open("c-tech-snake");
    assert_eq!(h.view().timeline.as_ref().unwrap().title, "#channel-name-v2");

    h.open("c-tech-sub");
    let v = h.view();
    assert_eq!(v.timeline.as_ref().unwrap().title, "#technology-leadership-ops");

    // Quick switcher matches both the slug and the original Teams name.
    h.run("nav.quickSwitch", json!({"query": "technology-leadership-ops"}));
    assert!(h.view().quick_switcher.unwrap().results.iter().any(|r| r.conversation.as_str() == "c-tech-sub"));
    h.run("quickSwitch.setQuery", json!({"query": "Technology - Leadership"}));
    assert!(h.view().quick_switcher.unwrap().results.iter().any(|r| r.conversation.as_str() == "c-tech-gen"));
    h.run("quickSwitch.close", json!({}));

    // Opting out restores original Teams names and `Team › channel` clash disambiguation.
    h.run("channels.slugNames", json!({"on": false}));
    let v = h.view();
    assert_eq!(v.timeline.as_ref().unwrap().title, "#Technology - Leadership & Ops");
    let channels = v.sidebar.sections.iter().find(|s| s.id == "channels").unwrap();
    assert!(channels.rows.iter().any(|r| r.label == "Technology - Leadership"));
    assert!(channels.rows.iter().filter(|r| r.label.contains(" › ")).count() == 2);
}

#[test]
fn a_name_no_other_channel_has_stays_short() {
    let mut h = Harness::new("big-org");
    h.open("t3c4");
    let v = h.view();
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation.as_str() == "t3c4").unwrap();
    assert!(!row.label.contains('›') && row.full_name.contains('›'), "{} / {}", row.label, row.full_name);
    let t = v.timeline.unwrap();
    assert!(t.subtitle.unwrap_or_default().contains(&row.full_name), "the header gives the whole name");
}

#[test]
fn the_sidebar_keeps_a_short_list_of_current_chats_and_the_history_has_the_rest() {
    let mut h = Harness::new("busy-org");
    let chats = h.provider.scenario().conversations.iter().filter(|c| !c.is_channel()).count();
    let direct = h.view().sidebar.sections.iter().find(|s| s.id == "direct").unwrap().rows.len();
    assert!(direct > 0 && direct < chats, "{direct} of {chats} chats in the sidebar");
    h.run("browse.open", json!({"kind": "chats"}));
    let b = h.view().browser.unwrap();
    assert_eq!(b.total, chats, "the history has every chat");
    assert!(b.rows.iter().all(|r| r.when.is_some() && r.preview.is_some()), "each with when and what was said last");
    h.run("browse.setQuery", json!({"query": b.rows[0].label.split_whitespace().next().unwrap()}));
    assert!(h.view().browser.unwrap().total >= 1);
}
#[test]
fn a_channel_shows_only_once_kept_and_opening_one_keeps_it() {
    let mut h = Harness::new("busy-org");
    assert!(!in_sidebar(&h.view(), "t7c3"), "a channel of a team the person doesn't keep");
    h.open("t7c3");
    assert!(in_sidebar(&h.view(), "t7c3"));
    h.open("t0c0");
    assert!(in_sidebar(&h.view(), "t7c3"), "it stays after moving on");
    h.run("sidebar.remove", json!({"conversation": "t7c3"}));
    assert!(!in_sidebar(&h.view(), "t7c3"));
}

#[test]
fn taking_out_the_open_conversation_opens_the_next_one() {
    let mut h = Harness::new("busy-org");
    h.open("t0c1");
    h.run("sidebar.remove", json!({}));
    let v = h.view();
    assert!(!in_sidebar(&v, "t0c1"));
    assert!(v.timeline.is_some_and(|t| t.conversation.as_str() != "t0c1"));
}

#[test]
fn a_chat_taken_out_comes_back_with_a_new_message() {
    let mut h = Harness::new("busy-org");
    h.run("sidebar.remove", json!({"conversation": "d4"}));
    assert!(!in_sidebar(&h.view(), "d4"));
    let mut m = h.provider.scenario().messages.iter().find(|m| m.conversation.as_str() == "d4").unwrap().clone();
    m.id = hallway_model::MessageId::new("new-in-d4");
    m.sent = h.provider.scenario().now + chrono::Duration::minutes(1);
    m.author = hallway_model::PersonId::new("p9");
    h.provider.arrive(m);
    h.session.settle(&mut h.provider);
    assert!(in_sidebar(&h.view(), "d4"));
}

#[test]
fn every_meeting_is_in_the_meetings_history_newest_first_searchable_and_going_further_back() {
    let mut h = Harness::new("busy-org");
    let meetings = h.view().sidebar.sections.into_iter().find(|s| s.id == "meetings").expect("a Meetings section");
    let action = meetings.action.expect("the section offers every meeting");
    h.run(&action.command, action.params);
    let b = h.view().browser.expect("the meetings history");
    let listed: Vec<&str> = b.rows.iter().map(|r| r.conversation.as_str()).collect();
    assert!(listed.iter().all(|id| id.starts_with("mt")), "only meetings: {listed:?}");
    assert!(listed.contains(&"mt4"), "the weeks-old meeting the sidebar leaves out is here");
    assert_eq!(listed.first(), Some(&"mt0"), "newest first: {listed:?}");

    h.run("browse.setQuery", json!({"query": "quarterly"}));
    let found: Vec<String> = h.view().browser.unwrap().rows.iter().map(|r| r.label.clone()).collect();
    assert_eq!(found, ["Quarterly planning"], "found by its name");

    // The chat list goes further back: past the end, the next page is asked for.
    h.run("browse.setQuery", json!({"query": ""}));
    h.session.apply(hallway_provider::ProviderEvent::ChatHistory { more: true });
    assert!(h.view().browser.unwrap().older.is_some_and(|o| o.contains("meetings")), "it says older meetings can be looked for");
    let total = h.view().browser.unwrap().total;
    for _ in 0..total {
        h.run("browse.move", json!({"delta": 1}));
    }
    h.session.settle(&mut h.provider);
    assert!(h.view().browser.unwrap().older.is_none(), "looked further back, and nothing older is left");
}

#[test]
fn meeting_chats_sit_apart_collapsed_and_surface_unread_comments_unless_muted() {
    let mut h = Harness::new("busy-org");
    let meeting = |id: &str| id.starts_with("mt");
    // Unread unmuted meeting chats appear in Unreads even without an @mention.
    h.run("reader.open", json!({"kind": "unreads"}));
    let unread: Vec<String> = h.view().reader.unwrap().blocks.iter().map(|b| b.conversation.to_string()).collect();
    assert!(unread.contains(&"mt0".to_string()) && unread.contains(&"mt2".to_string()), "{unread:?}");
    h.run("reader.close", json!({}));

    let v = h.view();
    let section = |v: &hallway_engine::View, id: &str| v.sidebar.sections.iter().find(|s| s.id == id).cloned();
    let direct = section(&v, "direct").unwrap();
    assert!(direct.rows.iter().all(|r| !meeting(r.conversation.as_str())), "no meeting chats among direct messages");
    let meetings = section(&v, "meetings").expect("a Meetings section");
    assert!(meetings.collapsed, "it starts collapsed");
    let shown: Vec<&str> = meetings.rows.iter().map(|r| r.conversation.as_str()).collect();
    assert!(shown.contains(&"mt0") && shown.contains(&"mt2"), "collapsed, unread meetings pop up even without a mention: {shown:?}");
    assert!(meetings.rows.iter().all(|r| r.unread > 0 && !r.muted));

    // Explicitly muting a meeting chat hides it from collapsed Meetings and Unreads.
    h.run("sidebar.mute", json!({"conversation": "mt0", "muted": true}));
    let after_mute = section(&h.view(), "meetings").unwrap();
    assert!(!after_mute.rows.iter().any(|r| r.conversation.as_str() == "mt0"), "muted meeting stays tucked away when collapsed");

    // Marking the weeks-old meeting read removes it from the sidebar (kept in All meetings history).
    h.run("chat.markRead", json!({"conversation": "mt4"}));
    h.run("sidebar.toggleSection", json!({"section": "meetings"}));
    let open = section(&h.view(), "meetings").unwrap();
    assert!(!open.collapsed && open.rows.len() > 1);
    assert!(!open.rows.iter().any(|r| r.conversation.as_str() == "mt4"), "weeks-old read meetings are left to the history");
    let mt0 = open.rows.iter().find(|r| r.conversation.as_str() == "mt0").expect("muted meeting still visible when expanded");
    assert!(mt0.muted, "explicitly muted meeting is drawn dim");
}

#[test]
fn unread_messages_are_read_in_the_unreads_reader_mentions_first_and_marked_read_there() {
    let mut h = Harness::new("busy-org");
    let v = h.view();
    assert!(v.sidebar.sections.iter().all(|s| s.id != "unreads"), "conversations stay in their own sections");
    let entry = v.sidebar.shortcuts.iter().find(|s| s.label == "Unreads").expect("Unreads leads the sidebar");
    assert!(entry.new > 0, "it counts what asks for attention");
    let start = v.timeline.map(|t| t.conversation.to_string());

    h.run("reader.open", json!({"kind": "unreads"}));
    let r = h.view().reader.expect("the main pane reads them");
    assert_eq!(r.blocks.len(), entry.new);
    assert!(r.blocks.iter().all(|b| b.rows.iter().any(|x| matches!(x, hallway_engine::TimelineRow::Message(_)))), "each with its unread messages");
    let mentions = |b: &hallway_engine::ReaderBlock| b.detail.contains("mention");
    let first_plain = r.blocks.iter().position(|b| !mentions(b)).unwrap_or(r.blocks.len());
    assert!(r.blocks.iter().skip(first_plain).all(|b| !mentions(b)), "mentions come first");
    assert_eq!(h.view().timeline.map(|t| t.conversation.to_string()), start, "reading here opens nothing");

    // Marked read here, it is read (and the service hears of it); the next one moves up.
    let target = r.blocks[0].conversation.to_string();
    h.run("reader.markRead", json!({}));
    let r = h.view().reader.unwrap();
    assert!(r.blocks.iter().all(|b| b.conversation.as_str() != target));
    assert_eq!(unread_of(&h.view(), &target), 0);
    assert!(r.blocks[0].selected);

    // Going to one opens it, and the conversation takes the main pane back.
    let next = r.blocks[0].conversation.to_string();
    h.run("reader.go", json!({}));
    let v = h.view();
    assert!(v.reader.is_none());
    assert_eq!(v.timeline.map(|t| t.conversation.to_string()), Some(next));

    h.run("reader.open", json!({"kind": "unreads"}));
    h.run("reader.markAllRead", json!({}));
    assert!(h.view().reader.unwrap().empty.is_some(), "all caught up");
    assert_eq!(h.view().sidebar.shortcuts[0].new, 0);
}

#[test]
fn a_first_run_keeps_no_channels_and_offers_to_browse() {
    let h = Harness::new("big-org");
    let v = h.view();
    let channels = v.sidebar.sections.iter().find(|s| s.id == "channels").unwrap();
    assert!(channels.rows.is_empty() && channels.empty.is_some());
    assert_eq!(channels.action.as_ref().map(|a| a.command.as_str()), Some("browse.open"));
    let direct = v.sidebar.sections.iter().find(|s| s.id == "direct").unwrap();
    let chats = h.provider.scenario().conversations.iter().filter(|c| !c.is_channel()).count();
    assert!(!direct.rows.is_empty() && direct.rows.len() < chats, "recent chats only, not all {chats}");
}

#[test]
fn browsing_thousands_of_channels_shows_a_window_that_follows_the_cursor() {
    let mut h = Harness::new("big-org");
    h.run("browse.open", json!({}));
    let b = h.view().browser.unwrap();
    assert!(b.total > 1000 && b.rows.len() < b.total, "{} rows of {}", b.rows.len(), b.total);
    h.run("browse.move", json!({"delta": 900}));
    let b = h.view().browser.unwrap();
    let at = b.rows.iter().position(|r| r.selected).unwrap();
    assert!(b.start > 0 && b.start + at == 900, "the window moved with the cursor");
    h.run("browse.setQuery", json!({"query": "design 3"}));
    let narrowed = h.view().browser.unwrap();
    assert!(narrowed.total < b.total && narrowed.total > 0);
    let chosen = narrowed.rows[0].conversation.clone();
    h.run("browse.accept", json!({}));
    let v = h.view();
    assert!(v.browser.is_none() && in_sidebar(&v, chosen.as_str()));
    assert_eq!(v.timeline.unwrap().conversation, chosen);
}

#[test]
fn adding_from_the_browser_keeps_it_open() {
    let mut h = Harness::new("big-org");
    h.run("browse.open", json!({"query": "general"}));
    let first = h.view().browser.unwrap().rows[0].conversation.clone();
    h.run("browse.toggle", json!({"index": 0}));
    let v = h.view();
    assert!(v.browser.as_ref().is_some_and(|b| b.rows[0].in_sidebar), "still browsing");
    assert!(in_sidebar(&v, first.as_str()));
}

#[test]
fn the_switcher_reaches_channels_outside_the_sidebar_after_the_kept_ones() {
    let mut h = Harness::new("busy-org");
    h.run("nav.quickSwitch", json!({"query": "general"}));
    let results = h.view().quick_switcher.unwrap().results;
    assert!(results.len() > 1);
    let kept: Vec<bool> = results.iter().map(|r| r.in_sidebar).collect();
    assert!(kept.first() == Some(&true) && kept.contains(&false), "{kept:?}");
    assert!(kept.windows(2).all(|w| w[0] >= w[1]), "kept ones first among equal matches: {kept:?}");
}

#[test]
fn an_old_chat_opened_shows_with_the_recent_ones_and_ages_out_with_them_unless_starred() {
    use hallway_provider::ProviderEvent;
    let mut h = Harness::new("busy-org");
    let in_sidebar = |h: &Harness, id: &str| h.view().sidebar.sections.iter().flat_map(|s| &s.rows).any(|r| r.conversation.as_str() == id);
    // A chat not in the sidebar now: nothing recent in it.
    h.run("browse.open", json!({"kind": "chats"}));
    let old = h.view().browser.unwrap().rows.iter().find(|r| !r.in_sidebar).expect("an old chat in the history").conversation.to_string();
    h.run("browse.close", json!({}));
    let first = h.view().timeline.map(|t| t.conversation.to_string()).unwrap();

    // Kept by an earlier version of the app (opening used to keep a chat for good): no longer.
    h.session.apply(ProviderEvent::Settings { settings: Some(json!({"version": 1, "sidebar": [old]})) });
    assert!(!in_sidebar(&h, &old), "a chat stays only while it is recent, or starred");

    // Opened from the history: it shows with the recent chats, and stays after moving on.
    h.run("nav.select", json!({"conversation": old}));
    h.run("nav.select", json!({"conversation": first}));
    assert!(in_sidebar(&h, &old), "opening it is activity");

    // Opened a month ago, nothing since: aged out.
    let month_ago = (h.provider.scenario().now - chrono::Duration::days(30)).to_rfc3339();
    h.session.apply(ProviderEvent::Settings { settings: Some(json!({"version": 1, "opened": {old.clone(): month_ago}})) });
    assert!(!in_sidebar(&h, &old), "it ages out with the other chats");

    h.run("sidebar.star", json!({"conversation": old}));
    assert!(in_sidebar(&h, &old), "starred, it stays");
}

#[test]
fn drafts_show_in_sidebar_and_drafts_reader_and_messages_carry_full_timestamps() {
    let mut h = Harness::new("busy-org");
    let conv = h.view().timeline.unwrap().conversation;
    // Messages carry a full date+time string for hover tooltips.
    let first_msg = h
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|r| match r {
            hallway_engine::TimelineRow::Message(m) => Some(*m),
            _ => None,
        })
        .unwrap();
    assert!(first_msg.full_time.contains(" at ") && first_msg.full_time.contains(&first_msg.time), "{}", first_msg.full_time);

    // No Drafts shortcut until an unsent draft is left behind.
    assert!(h.view().sidebar.shortcuts.iter().all(|s| s.label != "Drafts"));

    h.run("composer.setText", json!({"text": "follow up tomorrow"}));
    let v = h.view();
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation == conv).unwrap();
    assert!(!row.has_draft, "typing in the active conversation does not badge it as a draft yet");
    assert!(v.sidebar.shortcuts.iter().all(|s| s.label != "Drafts"), "draft count stays 0 until leaving the conversation");

    // Switching away leaves the draft behind and increments the Drafts count.
    let other = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation != conv).unwrap().conversation.clone();
    h.run("nav.select", json!({"conversation": other}));
    let v = h.view();
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation == conv).unwrap();
    assert!(row.has_draft, "sidebar marks conversations with unsent drafts once left");
    let shortcut = v.sidebar.shortcuts.iter().find(|s| s.label == "Drafts").expect("Drafts shortcut appears");
    assert_eq!(shortcut.new, 1);

    // Returning to the conversation clears the sidebar draft notification while actively editing it.
    h.run("nav.select", json!({"conversation": conv}));
    assert!(h.view().sidebar.shortcuts.iter().all(|s| s.label != "Drafts"));

    // Leaving again and opening the Drafts reader lists the draft and lets the user discard it.
    h.run("nav.select", json!({"conversation": other}));
    h.run("reader.open", json!({"kind": "drafts"}));
    let reader = h.view().reader.unwrap();
    assert_eq!(reader.kind, hallway_engine::ReaderKind::Drafts);
    assert_eq!(reader.blocks.len(), 1);
    assert_eq!(reader.blocks[0].draft.as_deref(), Some("follow up tomorrow"));

    h.run("reader.markRead", json!({"index": 0}));
    let v = h.view();
    assert!(v.reader.unwrap().blocks.is_empty(), "discarding clears the draft");
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation == conv).unwrap();
    assert!(!row.has_draft);
}

#[test]
fn copy_link_remind_me_mute_and_hide_chat_work_through_commands() {
    let mut h = Harness::new("busy-org");
    // Open a channel so messages have Teams deep links.
    let chan = h.provider.scenario().conversations.iter().find(|c| c.is_channel()).unwrap().id.clone();
    h.open(chan.as_str());
    let msg_id = h
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .find_map(|r| match r {
            hallway_engine::TimelineRow::Message(m) => Some(m.id),
            _ => None,
        })
        .unwrap();

    // Copy link puts the Teams message URL into `take_copied()` and sets a notice.
    h.run("chat.copyLink", json!({"message": msg_id}));
    let copied = h.session.take_copied();
    assert_eq!(copied.len(), 1);
    assert!(copied[0].starts_with("https://teams.microsoft.com/l/message/"), "{copied:?}");

    // Remind me about a message creates a reminder with the author, text, and message link.
    h.run("chat.remind", json!({"message": msg_id, "when": "in 30m"}));
    assert!(h.view().notice.as_deref().is_some_and(|n| n.contains("Reminder set:")), "{:?}", h.view().notice);

    // Muting marks the conversation muted in sidebar & timeline and persists in account settings.
    h.run("sidebar.mute", json!({"conversation": chan, "muted": true}));
    assert!(h.view().timeline.unwrap().muted);
    let v = h.view();
    let row = v.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation == chan).unwrap();
    assert!(row.muted);

    // Hiding a channel is refused clearly; hiding a chat removes it and confirms via provider.
    assert!(h.session.execute("chat.hide", &json!({"conversation": chan})).is_err());
    let dm = h.provider.scenario().conversations.iter().find(|c| !c.is_channel() && !c.meeting).unwrap().id.clone();
    h.open(dm.as_str());
    h.run("chat.hide", json!({"conversation": dm}));
    assert!(h.view().sidebar.sections.iter().flat_map(|s| &s.rows).all(|r| r.conversation != dm));
    assert!(h.view().notice.as_deref().is_some_and(|n| n.contains("hidden")), "{:?}", h.view().notice);
}

#[test]
fn profile_card_and_pinned_messages_open_navigate_and_close() {
    let mut h = Harness::new("busy-org");
    let dm = h.provider.scenario().conversations.iter().find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct)).unwrap().clone();
    let other = dm.members.iter().find(|p| **p != h.provider.scenario().me).unwrap().clone();
    h.open(dm.id.as_str());

    // Open profile card: fetches extended details and shows name, title, email, and Message action.
    h.run("profile.open", json!({"person": other}));
    let p = h.view().profile.expect("profile card opens");
    assert_eq!(p.person, other);
    assert!(!p.loading);
    assert!(p.job_title.is_some() && p.email.is_some() && p.can_message, "{p:?}");
    h.run("profile.close", json!({}));
    assert!(h.view().profile.is_none());

    // Apply pinned messages for the DM, open the pinned modal, and jump to the pinned message.
    let first_msg = h.provider.scenario().messages.iter().find(|m| m.conversation == dm.id).unwrap().clone();
    h.session.apply(hallway_provider::ProviderEvent::Pinned { conversation: dm.id.clone(), messages: vec![first_msg.clone()] });
    assert_eq!(h.view().timeline.unwrap().pinned_count, 1);
    h.run("pinned.open", json!({"conversation": dm.id}));
    let pinned = h.view().pinned.expect("pinned modal opens");
    assert_eq!(pinned.items.len(), 1);
    assert_eq!(pinned.items[0].id, first_msg.id);
    h.run("pinned.go", json!({"index": 0}));
    assert!(h.view().pinned.is_none());
    let selected = h.view().timeline.unwrap().rows.into_iter().find_map(|r| match r {
        hallway_engine::TimelineRow::Message(m) if m.selected => Some(m.id),
        _ => None,
    });
    assert_eq!(selected, Some(first_msg.id));
}
