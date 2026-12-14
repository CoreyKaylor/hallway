//! The desktop front-end driven as a person would, through egui's accessibility tree: what a
//! screen reader hears is what these tests find. No GPU: nothing is rendered to pixels here.

use egui::{Key, Modifiers, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use hallway_automation::Host;
use hallway_engine::{Focus, TimelineRow};
use hallway_ui_egui::ChatApp;

fn harness(persona: &str, size: (f32, f32)) -> Harness<'static, ChatApp> {
    let app = ChatApp::new(Host::fixture(persona).unwrap());
    let mut h = Harness::builder().with_size(egui::vec2(size.0, size.1)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    // The app's font stack, without the installed fonts: every glyph must come from it.
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    h.run_steps(3);
    h
}

fn title(h: &Harness<'_, ChatApp>) -> String {
    h.state().host.session.view().timeline.map(|t| t.title).unwrap_or_default()
}

#[test]
fn sidebar_rows_tell_a_screen_reader_what_is_unread() {
    let h = harness("busy-org", (1280.0, 800.0));
    let unread = h.get_all_by_label_contains("unread").count();
    let view = h.state().host.session.view();
    let counted = view.sidebar.sections.iter().flat_map(|s| &s.rows).filter(|r| r.unread > 0).count();
    assert!(unread >= counted && counted > 0, "every unread row says so: {unread} of {counted}");
}

#[test]
fn ctrl_k_typing_and_enter_open_a_conversation() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let before = title(&h);
    h.key_press_modifiers(Modifiers::CTRL, Key::K);
    h.run_steps(2);
    assert_eq!(h.state().host.session.view().focus, Focus::QuickSwitcher);
    let target = h.state().host.session.view().quick_switcher.and_then(|s| s.results.into_iter().find(|r| !r.selected).map(|r| r.label));
    let target = target.unwrap_or_default();
    h.event(egui::Event::Text(target.chars().take(4).collect()));
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    let after = title(&h);
    assert!(h.state().host.session.view().quick_switcher.is_none(), "the switcher closes");
    assert_ne!(after, before, "another conversation is open");
}

#[test]
fn clicking_a_sidebar_row_opens_it() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let view = h.state().host.session.view();
    let rows: Vec<_> = view.sidebar.sections.iter().flat_map(|s| s.rows.clone()).collect();
    // A label only one row has, so the click lands on that row.
    let row =
        rows.iter().find(|r| !r.selected && rows.iter().filter(|o| o.label == r.label).count() == 1).expect("a uniquely named conversation").clone();
    let label = row.label.clone();
    // As a screen reader does: the row may be below the fold.
    // The name starts with the label, and the label ends there ("Design", not "Design › releases").
    let named =
        move |l: &str| l.strip_prefix(label.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with([',', ' ']) && !rest.starts_with(" ›"));
    h.get_by(move |n| n.role() == Role::Button && n.label().is_some_and(|l| named(&l))).click_accesskit();
    h.run_steps(3);
    let now = h.state().host.session.view();
    assert!(now.sidebar.sections.iter().flat_map(|s| &s.rows).any(|r| r.conversation == row.conversation && r.selected));
}

#[test]
fn typed_text_and_enter_send_from_the_composer() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(2);
    h.event(egui::Event::Text("Hello from the desktop".into()));
    h.run_steps(2);
    let composer = h.get_by_role(Role::TextInput);
    assert_eq!(composer.value().as_deref(), Some("Hello from the desktop"), "the composer reads back what was typed");
    assert!(composer.is_focused(), "the focused pane holds egui's focus");
    h.key_press(Key::Enter);
    h.run_steps(3);
    let view = h.state().host.session.view();
    let sent = view.timeline.unwrap().rows.iter().any(|r| matches!(r, TimelineRow::Message(m) if m.body == "Hello from the desktop"));
    assert!(sent);
}

#[test]
fn narrow_windows_show_the_sidebar_only_when_it_has_focus() {
    let mut h = harness("busy-org", (520.0, 760.0));
    let selected = h.state().host.session.view().sidebar.sections.iter().flat_map(|s| s.rows.clone()).find(|r| r.selected).unwrap();
    let row_button = |h: &Harness<'_, ChatApp>, label: &str| {
        let label = label.to_string();
        h.query_all_by(move |n| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with(&label))).count()
    };
    assert_eq!(row_button(&h, &selected.label), 0, "the timeline has the room; the sidebar waits");
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "sidebar"})).unwrap();
    h.run_steps(3);
    assert!(row_button(&h, &selected.label) >= 1, "the sidebar shows when it has focus");
}

#[test]
fn a_picture_tells_a_screen_reader_what_it_shows() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let ids: Vec<String> =
        h.state().host.session.view().sidebar.sections.iter().flat_map(|s| s.rows.iter().map(|r| r.conversation.to_string())).collect();
    let with_picture = ids.into_iter().find(|id| {
        let rows = hallway_automation::dispatch(&mut h.state_mut().host, "data.messages", &serde_json::json!({"conversation": id})).unwrap();
        rows.as_array().is_some_and(|ms| ms.iter().any(|m| m["images"].as_array().is_some_and(|i| i.iter().any(|i| i["alt"].is_string()))))
    });
    let conversation = with_picture.expect("busy-org has a conversation with a described picture");
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": conversation})).unwrap();
    h.run_steps(3);
    let images = h.query_all_by(|n| n.role() == Role::Image).count();
    let described = h.query_all_by(|n| n.role() == Role::Image && n.label().is_some_and(|l| l.starts_with("Image: "))).count();
    assert!(images > 0, "the picture is in the accessibility tree");
    assert!(described > 0, "a described picture says what it shows");
    let tallest = h.query_all_by(|n| n.role() == Role::Image).map(|n| n.rect().height()).fold(0.0, f32::max);
    assert!(tallest > 3.0 * 14.5, "a loaded picture is drawn, not a line of text ({tallest} points tall)");
}

#[test]
fn a_file_is_a_link_that_opens_it() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let m = scenario.messages.iter().find(|m| m.attachments.iter().any(|a| matches!(a, hallway_model::Attachment::File { .. }))).unwrap();
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": m.conversation})).unwrap();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Link && n.label().is_some_and(|l| l.starts_with("File: "))).click_accesskit();
    h.run_steps(2);
    assert!(ran(&h, "link.open"), "the file opens through the command, so agents can do the same");
}

#[test]
fn editing_and_the_delete_question_are_named_for_a_screen_reader() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let mine = scenario.messages.iter().rev().find(|m| m.author == scenario.me && m.reply_to.is_none() && !m.deleted).unwrap().clone();
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": mine.conversation})).unwrap();
    h.state_mut().host.execute("chat.edit", &serde_json::json!({"message": mine.id})).unwrap();
    h.run_steps(3);
    let editing = h.query_by(|n| n.role() == Role::TextInput && n.label().is_some_and(|l| l.starts_with("Editing message")));
    assert!(editing.is_some(), "the message box says it is editing");
    h.state_mut().host.execute("composer.cancelEdit", &serde_json::json!({})).unwrap();
    h.state_mut().host.execute("chat.delete", &serde_json::json!({"message": mine.id})).unwrap();
    h.run_steps(3);
    assert!(
        h.query_by(|n| n.role() == Role::Alert && n.label().is_some_and(|l| l.starts_with("Delete this message?"))).is_some(),
        "the question is announced"
    );
}

fn ran(h: &Harness<'_, ChatApp>, command: &str) -> bool {
    h.state().host.session.journal(false).iter().any(|e| e.command == command)
}

#[test]
fn a_pointer_click_on_a_reaction_reacts_rather_than_selecting_the_message() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let ids: Vec<String> =
        h.state().host.session.view().sidebar.sections.iter().flat_map(|s| s.rows.iter().map(|r| r.conversation.to_string())).collect();
    let with_reactions = ids.into_iter().find(|id| {
        let rows = hallway_automation::dispatch(&mut h.state_mut().host, "data.messages", &serde_json::json!({"conversation": id})).unwrap();
        rows.as_array().is_some_and(|ms| ms.iter().any(|m| m["reactions"].as_array().is_some_and(|r| !r.is_empty())))
    });
    let conversation = with_reactions.expect("busy-org has a conversation with reactions");
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": conversation})).unwrap();
    h.run_steps(3);
    // The newest one: the timeline keeps it in view.
    let chips: Vec<_> = h.query_all_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.contains(" reaction"))).collect();
    let chip = chips.last().expect("a message with a reaction is in view");
    chip.click();
    h.run_steps(3);
    assert!(ran(&h, "chat.react"), "the chip under the pointer takes the click");
}

#[test]
fn pasting_goes_where_typing_would() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.key_press_modifiers(Modifiers::CTRL, Key::K);
    h.run_steps(2);
    h.event(egui::Event::Paste("kil".into()));
    h.run_steps(2);
    let view = h.state().host.session.view();
    assert_eq!(view.quick_switcher.map(|s| s.query).as_deref(), Some("kil"), "into the switcher's query");
    assert!(!ran(&h, "composer.insert"), "not into a hidden draft");
}

#[test]
fn space_on_a_focused_sidebar_row_does_not_also_open_it() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "sidebar"})).unwrap();
    h.run_steps(3);
    h.key_press(Key::Space);
    h.run_steps(3);
    assert!(!ran(&h, "nav.select"), "the keymap decides what Space does, as in the terminal");
}

#[test]
fn unreads_open_in_the_main_pane_and_a_block_is_marked_read_from_its_button() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    // From the sidebar's entry, as a click would.
    h.get_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with("Unreads"))).click_accesskit();
    h.run_steps(3);
    let r = h.state().host.session.view().reader.expect("the reader takes the main pane");
    let before = r.blocks.len();
    let first = r.blocks[0].title.clone();
    assert!(
        h.get_all_by(|n| n.role() == Role::Heading && n.label().is_some_and(|l| l.starts_with(first.as_str()))).count() > 0,
        "each block is named"
    );
    h.get_all_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Mark read")).next().expect("a Mark read button").click_accesskit();
    h.run_steps(3);
    assert_eq!(h.state().host.session.view().reader.unwrap().blocks.len(), before - 1, "that one is read");
}

#[test]
fn a_selected_messages_buttons_open_the_emoji_picker_and_an_emoji_reacts() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("timeline.move", &serde_json::json!({"delta": -1})).unwrap();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Add reaction")).click();
    h.run_steps(3);
    assert_eq!(h.state().host.session.focus(), Focus::Picker, "the picker opens");
    let first = h.state().host.session.view().picker.unwrap().items[0].emoji.clone();
    h.get_all_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with(first.as_str())))
        .next()
        .expect("emoji are named buttons")
        .click();
    h.run_steps(3);
    assert!(h.state().host.session.view().picker.is_none(), "it closes");
    assert!(ran(&h, "picker.accept"), "and reacts with the one clicked");
}

#[test]
fn a_messages_buttons_stay_while_the_pointer_moves_from_the_message_onto_them() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.run_steps(3);
    h.get_all_by(|n| n.role() == Role::ListItem && !n.is_selected().unwrap_or(false)).next().expect("an unselected message").hover();
    h.run_steps(3);
    // Over a button the pointer leaves the message's own layer for the buttons' one.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Add reaction")).hover();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Add reaction")).click();
    h.run_steps(3);
    assert_eq!(h.state().host.session.focus(), Focus::Picker, "the click on it opens the picker");
}

#[test]
fn clicking_a_message_selects_it() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.run_steps(3);
    h.get_all_by(|n| n.role() == Role::ListItem && !n.is_selected().unwrap_or(false)).next().expect("an unselected message").click();
    h.run_steps(3);
    assert!(ran(&h, "timeline.select"), "a pointer click on the row selects it, for the keys that act on it");
}

/// Opens "More actions" on one of the person's own messages, which offers Edit and Delete.
fn own_message_menu() -> Harness<'static, ChatApp> {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let mine = scenario.messages.iter().rev().find(|m| m.author == scenario.me && m.reply_to.is_none() && !m.deleted).unwrap().clone();
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": mine.conversation})).unwrap();
    h.state_mut().host.execute("timeline.select", &serde_json::json!({"message": mine.id})).unwrap();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("More actions")).click();
    h.run_steps(3);
    h
}

#[test]
fn the_more_actions_menu_names_each_button_by_its_label_and_runs_it() {
    let mut h = own_message_menu();
    // The key hint is its own text: the button's name is the label alone, and "Delete" isn't said twice.
    assert!(h.query_by(|n| n.label().as_deref() == Some("Delete    Delete")).is_none());
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Edit")).is_some(), "Edit waits in the menu");
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Delete")).click();
    h.run_steps(3);
    assert!(ran(&h, "chat.delete"), "the menu's button runs its command");
}

#[test]
fn esc_closes_the_more_actions_menu_without_reaching_the_keymap() {
    let mut h = own_message_menu();
    let before = h.state().host.session.journal(false).len();
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Edit")).is_none(), "Esc closes the menu");
    assert_eq!(h.state().host.session.journal(false).len(), before, "and the engine's Esc binding doesn't also run");
}

#[test]
fn a_conversations_pictures_leave_the_gpu_when_another_is_opened() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    let pictures = |h: &Harness<'_, ChatApp>| {
        let m = h.ctx.tex_manager();
        let names: Vec<String> = m.read().allocated().map(|(_, meta)| meta.name.clone()).filter(|n| n.starts_with("picture:fixture-image")).collect();
        names
    };
    let shown = pictures(&h);
    assert!(!shown.is_empty(), "the open channel shows a picture");
    let other = h.state().host.session.view().sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| !r.selected).unwrap().conversation.clone();
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": other})).unwrap();
    h.run_steps(3);
    let now = pictures(&h);
    assert!(shown.iter().all(|p| !now.contains(p)), "its pictures are freed: {now:?}");
}

#[test]
fn a_documents_preview_shows_with_it_and_enlarges_while_its_name_opens_the_file() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    // The channel whose newest post carries the PDF.
    let rows: Vec<String> = h.state().host.session.view().sidebar.sections.iter().flat_map(|s| &s.rows).map(|r| r.conversation.to_string()).collect();
    let has_pdf = |h: &Harness<'_, ChatApp>| {
        h.state().host.session.view().timeline.is_some_and(|t| {
            t.rows.iter().any(|r| matches!(r, TimelineRow::Message(m) if m.images.iter().any(|i| i.preview && i.alt == "release-plan.pdf")))
        })
    };
    for c in rows {
        h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": c})).unwrap();
        if has_pdf(&h) {
            break;
        }
    }
    h.run_steps(3);
    assert!(has_pdf(&h), "a channel shows the PDF");
    h.get_by(|n| n.role() == Role::Image && n.label().as_deref() == Some("Preview of release-plan.pdf")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().viewer.is_some(), "a click on the page shows it big");
    h.state_mut().host.execute("image.close", &serde_json::json!({})).unwrap();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Link && n.label().as_deref() == Some("File: release-plan.pdf")).click();
    h.run_steps(3);
    assert!(ran(&h, "link.open"), "its name opens the file");
}

#[test]
fn every_emoji_the_picker_offers_draws_from_the_apps_own_fonts() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("timeline.move", &serde_json::json!({"delta": -1})).unwrap();
    h.state_mut().host.execute("react.pick", &serde_json::json!({})).unwrap();
    h.run_steps(3);
    let items = h.state().host.session.view().picker.unwrap().items;
    assert!(items.len() > 1000, "the whole set, not a few");
    let font = egui::FontId::proportional(20.0);
    // Joiners and variation selectors only shape the emoji around them.
    let drawn = |e: &str| e.chars().filter(|c| !matches!(c, '\u{200d}' | '\u{fe0f}')).all(|c| h.ctx.fonts_mut(|f| f.has_glyph(&font, c)));
    let missing: Vec<&str> = items.iter().map(|i| i.emoji.as_str()).filter(|e| !drawn(e)).collect();
    assert!(missing.is_empty(), "no glyph for {missing:?}");
}

#[test]
fn typing_a_name_offers_emoji_as_buttons_and_tab_takes_one() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(2);
    h.event(egui::Event::Text(":tad".into()));
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("🎉 :tada:"));
    h.key_press(Key::Tab);
    h.run_steps(3);
    let draft = h.state().host.session.view().composer.map(|c| c.draft).unwrap_or_default();
    assert_eq!(draft, "🎉 ", "the emoji takes the name's place");
}

#[test]
fn reader_uploads_pictures_and_clicking_a_preview_there_opens_the_viewer() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    // Open Unreads reader: its unread blocks load pictures and upload their textures.
    h.state_mut().host.execute("reader.open", &serde_json::json!({"kind": "unreads"})).unwrap();
    h.run_steps(4);
    let r = h.state().host.session.view().reader.expect("unreads reader");
    let first_img = r.blocks.iter().flat_map(|b| &b.rows).find_map(|row| match row {
        TimelineRow::Message(m) => m.images.first().map(|i| (i.id.to_string(), i.label())),
        _ => None,
    });
    if let Some((id, label)) = first_img {
        let uploaded: Vec<String> = h
            .state()
            .host
            .session
            .view()
            .reader
            .iter()
            .flat_map(|r| &r.blocks)
            .flat_map(|b| &b.rows)
            .filter_map(|row| match row {
                TimelineRow::Message(m) => Some(m.images.iter().map(|i| i.id.to_string()).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(uploaded.contains(&id), "reader includes the picture");
        h.get_by(|n| n.role() == Role::Image && n.label().as_deref() == Some(label.as_str())).click();
        h.run_steps(3);
        assert!(h.state().host.session.view().viewer.is_some(), "clicking a picture in the reader opens it big");
    }
}

#[test]
fn a_pasted_sharepoint_link_renders_a_preview_card_with_enlargeable_thumbnail_and_link() {
    let mut h = harness("new-user", (1280.0, 800.0));
    let url = "https://contoso.sharepoint.com/sites/eng/Shared%20Documents/roadmap.pdf";
    h.state_mut().host.execute("chat.send", &serde_json::json!({"text": format!("Check {url}")})).unwrap();
    h.run_steps(5);
    h.get_by(|n| n.role() == Role::Image && n.label().as_deref() == Some("Preview of roadmap.pdf")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().viewer.is_some(), "clicking the link preview thumbnail opens it big");
    h.state_mut().host.execute("image.close", &serde_json::json!({})).unwrap();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Link && n.label().as_deref() == Some("roadmap.pdf")).click();
    h.run_steps(3);
    assert!(ran(&h, "link.open"), "clicking the preview title opens the document");
}

#[test]
fn retina_loading_placeholder_matches_loaded_picture_height_and_first_open_settles_at_bottom() {
    use hallway_engine::ImageState;
    use hallway_model::{ImageId, ImageRef, Message, MessageId};

    let mut scenario = hallway_fixtures::Scenario::load("new-user").unwrap();
    let conv = scenario.conversations[0].id.clone();
    let me = scenario.me.clone();
    let base = scenario.messages.last().map_or(scenario.now, |m| m.sent);
    // 40 messages so the timeline overflows vertically, with a sized image on the newest message.
    for i in 0..40 {
        let images = if i == 39 {
            vec![ImageRef {
                id: ImageId::new("retina-img"),
                alt: Some("retina diagram".into()),
                width: Some(400),
                height: Some(300),
                link: None,
                preview: false,
            }]
        } else {
            Vec::new()
        };
        scenario.messages.push(Message {
            id: MessageId::new(format!("long-{i}")),
            conversation: conv.clone(),
            author: me.clone(),
            sent: base,
            body: format!("Timeline message {i}"),
            reply_to: None,
            quotes: None,
            mentions: Vec::new(),
            channel_mentions: Vec::new(),
            reactions: Vec::new(),
            images,
            attachments: Vec::new(),
            edited: false,
            deleted: false,
            web_url: None,
            call_event: None,
        });
    }
    let host = Host::from_scenario(scenario);
    let ready_view = host.session.view();
    let mut loading_view = ready_view.clone();
    if let Some(tl) = loading_view.timeline.as_mut() {
        for row in &mut tl.rows {
            if let TimelineRow::Message(m) = row {
                for img in &mut m.images {
                    if img.id.as_str() == "retina-img" {
                        img.state = ImageState::Loading;
                    }
                }
            }
        }
    }

    // 1. Opening a long conversation settles at the bottom on frame 1 (via same-frame discard
    //    pass) without firing a spurious loadOlder.
    let app = ChatApp::new(host);
    let mut h = Harness::builder().with_pixels_per_point(2.0).with_size(egui::vec2(1280.0, 600.0)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    h.step();
    assert!(!ran(&h, "timeline.loadOlder"), "first open must not fire a spurious loadOlder before settling");
    let ready_rect = h.get_by(|n| n.role() == Role::Image && n.label().as_deref() == Some("Image: retina diagram")).rect();
    assert!(ready_rect.height() > 0.0, "newest message's image is visible at the bottom on frame 1");

    // 2. At 2x Retina scale, the Loading placeholder for a 400×300 image occupies the exact same
    //    width and height as the Ready image so nothing shifts when pixels arrive.
    let mut h_load = Harness::builder().with_pixels_per_point(2.0).with_size(egui::vec2(1280.0, 600.0)).build_ui_state(
        |ui, view: &mut hallway_engine::View| {
            let theme = hallway_ui_egui::Theme::from_palette(hallway_engine::appearance::Appearance::default().palette(false));
            let mut actions = hallway_ui_egui::Actions::new();
            hallway_ui_egui::draw(ui, view, &theme, &mut actions);
        },
        loading_view,
    );
    hallway_ui_egui::fonts::install(&h_load.ctx, hallway_ui_egui::fonts::Installed::Off);
    h_load.step();
    let loading_rect = h_load.get_by(|n| n.role() == Role::Image && n.label().is_some_and(|l| l.starts_with("Image: retina diagram"))).rect();
    assert!(
        (loading_rect.height() - ready_rect.height()).abs() < 1.0 && (loading_rect.width() - ready_rect.width()).abs() < 1.0,
        "loading box ({:?}) and loaded image ({:?}) match at 2x Retina so nothing shifts",
        loading_rect.size(),
        ready_rect.size()
    );
}

#[test]
fn typing_at_suggests_people_as_buttons_and_backspace_shortens_to_first_name() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(2);
    h.event(egui::Event::Text("hi @".into()));
    h.run_steps(2);
    let first = h.state().host.session.view().composer.unwrap().mention_suggestions.first().expect("a person suggested").clone();
    let expected_button = format!("@{}", first.name);
    assert!(h.query_by_label(&expected_button).is_some(), "suggestion button is exposed to screen readers: {expected_button}");

    h.key_press(Key::Tab);
    h.run_steps(2);
    let after_tab = h.state().host.session.view().composer.unwrap();
    assert_eq!(after_tab.draft, format!("hi @{} ", first.name));
    assert_eq!(after_tab.mentions, vec![first.name.clone()]);

    h.key_press(Key::Backspace);
    h.run_steps(2);
    let after_bs = h.state().host.session.view().composer.unwrap();
    let first_word = first.name.split_whitespace().next().unwrap().to_string();
    assert_eq!(after_bs.draft, format!("hi @{first_word} "));
    assert_eq!(after_bs.mentions, vec![first_word]);
}

#[test]
fn scrolling_the_channel_browser_does_not_snap_back_to_the_selected_row() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.state_mut().host.execute("browse.open", &serde_json::json!({"kind": "channels"})).unwrap();
    h.run_steps(3);
    let first_label = h.state().host.session.view().browser.unwrap().rows[0].label.clone();
    let row0_rect = |h: &Harness<'_, ChatApp>| {
        h.query_all_by(|n| n.role() == Role::ListBoxOption && n.label().is_some_and(|l| l.starts_with(&first_label)))
            .next()
            .expect("selected first browser row")
            .rect()
    };
    let before_rect = row0_rect(&h);
    let pointer = before_rect.center();

    h.hover_at(pointer);
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -240.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(5);

    let after_rect = row0_rect(&h);
    assert!(
        after_rect.top() < before_rect.top() - 100.0,
        "scrolling down stays scrolled instead of snapping back to row 0: before={:?}, after={:?}",
        before_rect,
        after_rect
    );
}

#[test]
fn typing_hash_suggests_channels_with_notify_on_current_channel() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(2);
    h.event(egui::Event::Text("ping #".into()));
    h.run_steps(2);
    let first = h.state().host.session.view().composer.unwrap().channel_suggestions.first().expect("a channel suggested").clone();
    assert!(first.notify, "current channel is offered first with notify");
    let expected_button = format!("#{} (notify)", first.name);
    assert!(h.query_by_label(&expected_button).is_some(), "channel suggestion button exposed: {expected_button}");

    h.key_press(Key::Tab);
    h.run_steps(2);
    let after_tab = h.state().host.session.view().composer.unwrap();
    assert_eq!(after_tab.draft, format!("ping #{} ", first.name));
    assert!(after_tab.mentions.contains(&format!("#{}", first.name)));
}

#[test]
fn typing_a_draft_does_not_expand_the_sidebar() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.run_steps(3);
    let jump_width = |h: &Harness<'_, ChatApp>| h.query_by_label("Jump to…  Ctrl+K").expect("Jump to button in sidebar").rect().width();
    let before = jump_width(&h);
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.event(egui::Event::Text("unsent draft text".into()));
    h.run_steps(8);
    let after = jump_width(&h);
    assert!((after - before).abs() < 1.0, "typing an unsent draft must not expand the sidebar width: before={before}, after={after}");
}

#[test]
fn status_modal_and_emoji_picker_render_cleanly_without_expanding_sidebar() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.run_steps(3);
    let jump_width = |h: &Harness<'_, ChatApp>| h.query_by_label("Jump to…  Ctrl+K").expect("Jump to button in sidebar").rect().width();
    let before = jump_width(&h);

    // Click "Set a status" chip in the sidebar to open the status modal.
    h.get_by_label("Set a status").click();
    h.run_steps(3);
    assert!(h.state().host.session.view().status_editor.is_some(), "status modal opened");
    assert!(h.query_by_label("Save").is_some(), "Save button exposed");
    assert!(h.query_by_label("Choose a status emoji").is_some(), "Emoji button exposed");

    // Open the shared emoji picker from the status modal and pick an emoji.
    h.get_by_label("Choose a status emoji").click();
    h.run_steps(3);
    assert!(h.state().host.session.view().picker.is_some(), "emoji picker opened for status");
    h.state_mut().host.execute("picker.accept", &serde_json::json!({"emoji": "☕"})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().host.session.view().status_editor.as_ref().and_then(|e| e.emoji.as_deref()), Some("☕"));

    // Type a status and save.
    h.event(egui::Event::Text("Coffee break".into()));
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(4);
    let v = h.state().host.session.view();
    assert!(v.status_editor.is_none());
    assert_eq!(v.my_status.as_deref(), Some("☕ Coffee break"));

    let after = jump_width(&h);
    assert!((after - before).abs() < 1.0, "setting a status must not expand the sidebar: before={before}, after={after}");
}

#[test]
fn channel_details_opens_in_right_sidebar_and_toggles_from_header() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Channel details")).click();
    h.run_steps(4);
    assert!(h.state().host.session.view().channel_details.is_some(), "channel details sidebar opened");
    let details_btn = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Channel details")).rect();
    let desc_rect = h.get_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Description")).rect();
    assert!(
        desc_rect.left() >= details_btn.right(),
        "channel details opens as a right sidebar beside the timeline: details_btn={details_btn:?}, desc={desc_rect:?}"
    );
    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().is_some_and(|l| l.starts_with("Members ("))).is_some());
    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().is_some_and(|l| l.starts_with("Files ("))).is_some());

    // Clicking the header Details button toggles the sidebar closed.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Channel details")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().channel_details.is_none(), "Details button toggles sidebar closed");

    // Opening again and using Close also closes it.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Channel details")).click();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Close")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().channel_details.is_none(), "Close button closes channel details sidebar");
}

#[test]
fn inline_message_links_expose_link_role_and_open_on_click() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("chat.send", &serde_json::json!({"text": "Read <https://example.com/handbook|the team handbook> please"})).unwrap();
    h.run_steps(4);
    h.get_by(|n| n.role() == Role::Link && n.label().as_deref() == Some("the team handbook")).click();
    h.run_steps(3);
    assert!(ran(&h, "link.open"), "clicking the accessible inline link runs link.open");
}

#[test]
fn sidebar_category_search_button_sits_inline_with_header() {
    let mut h = harness("busy-org", (1280.0, 800.0));
    h.run_steps(3);
    let header_rect = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Channels")).rect();
    let search_node = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Browse channels"));
    let search_rect = search_node.rect();
    assert!((header_rect.center().y - search_rect.center().y).abs() < 2.0, "search icon shares the category header row");
    assert!(search_rect.left() >= header_rect.right() - 1.0, "search icon sits to the right of the category name");
    search_node.click();
    h.run_steps(3);
    assert!(h.state().host.session.view().browser.is_some(), "clicking the inline search button opens the browser");
}

#[test]
fn dm_status_icon_stays_steady_on_hover_and_header_uses_icon_not_glyph() {
    let mut scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let dm = scenario.conversations.iter().find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct)).expect("busy-org has a direct chat");
    let dm_id = dm.id.clone();
    let other_id = dm.members.iter().find(|id| **id != scenario.me).expect("other person in DM").clone();
    let other = scenario.people.iter_mut().find(|p| p.id == other_id).expect("other person exists");
    other.presence = hallway_model::Presence::Busy;
    other.activity = Some("In a call".into());
    other.status_text = None;
    let other_name = other.display_name.clone();

    let app = ChatApp::new(Host::from_scenario(scenario));
    let mut h = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    // Ensure the DM is read so hovering it reveals the remove button (the exact hover bounce trigger).
    h.state_mut().host.execute("chat.markRead", &serde_json::json!({"conversation": dm_id})).unwrap();
    h.run_steps(3);

    let view = h.state().host.session.view();
    let dm_row = view.sidebar.sections.iter().flat_map(|s| &s.rows).find(|r| r.conversation == dm_id).expect("DM row in sidebar");
    assert_eq!(dm_row.status_icon.as_deref(), Some("call"));
    assert_eq!(dm_row.status_text.as_deref(), Some("In a call"));

    let row_rect = |h: &Harness<'_, ChatApp>| {
        h.get_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with(other_name.as_str()) && l.contains("status: In a call")))
            .rect()
    };
    let before = row_rect(&h);
    h.hover_at(before.center());
    h.run_steps(3);
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some(&format!("Remove {other_name} from sidebar"))).is_some(),
        "hovering a read DM row reveals the remove button"
    );
    let after = row_rect(&h);
    assert!((after.left() - before.left()).abs() < 0.5, "DM row left edge must not shift on hover");
    assert!(
        (after.width() - before.width()).abs() < 0.5,
        "DM row width must not shrink on hover (would bounce the status icon): before={before:?}, after={after:?}"
    );

    // Open the DM and verify the header shows the clean person name + compact status icon (no "⊘" or plain "In a call" subtitle).
    h.get_by(|n| n.role() == Role::Button && n.label().is_some_and(|l| l.starts_with(other_name.as_str()) && l.contains("status: In a call")))
        .click();
    h.run_steps(4);
    let tl = h.state().host.session.view().timeline.expect("DM timeline open");
    assert_eq!(tl.person_name.as_deref(), Some(other_name.as_str()));
    assert_eq!(tl.status_icon.as_deref(), Some("call"));
    assert_eq!(tl.custom_status, None);

    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().is_some_and(|l| l.contains('⊘'))).is_none(), "DM header must not draw the ⊘ glyph");
    let heading = h.get_by(|n| n.role() == Role::Heading && n.label().is_some_and(|l| l.starts_with(other_name.as_str())));
    let heading_rect = heading.rect();

    // No raw "In a call" text subtitle beside the header name — only the compact status icon.
    assert!(
        h.query_by(|n| n.role() == Role::Label && n.value().as_deref() == Some("In a call")).is_none(),
        "DM header must not render raw 'In a call' text instead of the icon"
    );
    let header_icon = h
        .get_all_by(|n| n.role() == Role::Image && n.label().as_deref() == Some("In a call"))
        .find(|n| (n.rect().center().y - heading_rect.center().y).abs() < 4.0)
        .expect("DM header shows the compact status icon beside the person's name");
    let icon_rect = header_icon.rect();
    assert!(icon_rect.left() >= heading_rect.right() - 2.0, "status icon sits right of the header name");
    assert!(icon_rect.width() <= 20.0, "header status badge is a compact icon, not raw text: width={}", icon_rect.width());
}

#[test]
fn sidebar_header_shows_hallway_icon_left_of_title_and_never_microsoft_graph() {
    let h = harness("busy-org", (1280.0, 800.0));
    let icon_rect = h.get_by(|n| n.role() == Role::Image && n.label().as_deref() == Some("Hallway icon")).rect();
    let title_rect = h.get_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Hallway")).rect();
    assert!((icon_rect.center().y - title_rect.center().y).abs() < 4.0, "brand icon aligns with Hallway title");
    assert!(icon_rect.right() <= title_rect.left() + 1.0, "brand icon sits to the left of Hallway title");
    assert!(
        h.query_by(|n| n.label().as_deref() == Some("Microsoft Graph") || n.value().as_deref() == Some("Microsoft Graph")).is_none(),
        "sidebar must not show 'Microsoft Graph'"
    );
    assert!(
        h.query_by(|n| n.value().is_some_and(|v| v.starts_with("Not available here"))).is_none(),
        "sidebar must not show limitation caveats at the bottom"
    );
}

#[test]
fn markdown_file_renders_formatted_inline_preview_and_opens_full_viewer() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut()
        .host
        .execute("chat.send", &serde_json::json!({"text": "Read https://contoso.sharepoint.com/sites/eng/Shared%20Documents/release-notes.md"}))
        .unwrap();
    h.run_steps(5);

    // Inline formatted Markdown preview stays compact and renders heading + clickable link.
    let preview_btn = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Preview release-notes.md")).rect();
    let show_full = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Show full preview of release-notes.md")).rect();
    let inline_height = show_full.top() - preview_btn.bottom();
    assert!(inline_height < 220.0, "inline Markdown preview must stay compact in the timeline, got height={inline_height}");
    assert!(
        h.query_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("release notes")).is_some(),
        "formatted Markdown heading renders in inline preview"
    );
    assert!(
        h.query_by(|n| n.role() == Role::Link && n.label().as_deref() == Some("a link")).is_some(),
        "inline Markdown link is exposed as Role::Link"
    );

    // Open full Markdown viewer modal via the Preview button.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Preview release-notes.md")).click();
    h.run_steps(4);
    assert_eq!(h.state().host.session.focus(), Focus::Document);
    assert!(h.state().host.session.view().document.as_ref().and_then(|d| d.markdown.as_deref()).is_some());
    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("release-notes.md")).is_some());

    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Close")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().document.is_none());
}

#[test]
fn composer_toolbar_expands_on_focus_formats_live_and_stages_pasted_images() {
    let mut h = harness("new-user", (1280.0, 800.0));

    // Unfocused & empty: formatting toolbar stays collapsed.
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "sidebar"})).unwrap();
    h.run_steps(3);
    assert!(!h.state().host.session.view().composer.unwrap().toolbar);
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Bold")).is_none());

    // Focusing the composer expands the formatting toolbar automatically.
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(3);
    assert!(h.state().host.session.view().composer.unwrap().toolbar);
    for label in [
        "Bold",
        "Italic",
        "Strikethrough",
        "Inline code",
        "Numbered list",
        "Bulleted list",
        "Blockquote",
        "Code block",
        "Link",
        "Insert emoji",
        "Send message",
    ] {
        assert!(
            h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some(label)).is_some(),
            "composer toolbar exposes accessible button `{label}`"
        );
    }

    // Paste text via egui::Event::Paste, select all, click Bold button.
    h.event(egui::Event::Paste("ship it".into()));
    h.run_steps(3);
    assert_eq!(h.state().host.session.view().composer.unwrap().draft, "ship it");
    h.state_mut().host.execute("composer.selectAll", &serde_json::json!({})).unwrap();
    h.run_steps(2);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Bold")).click();
    h.run_steps(3);
    assert_eq!(h.state().host.session.view().composer.unwrap().draft, "*ship it*");

    // Paste an image via egui::Event::PasteImage -> stages preview thumbnail with remove button.
    let img = std::sync::Arc::new(egui::ColorImage::filled([8, 8], egui::Color32::from_rgb(40, 120, 200)));
    h.event(egui::Event::PasteImage(img));
    h.run_steps(4);
    assert_eq!(h.state().host.session.view().composer.unwrap().attachments.len(), 1);
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Remove pasted-image-1.png")).is_some(),
        "staged pasted image shows remove control"
    );

    // Clicking Send posts the formatted caption + inline image together and clears the tray.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Send message")).click();
    h.run_steps(4);
    let c = h.state().host.session.view().composer.unwrap();
    assert!(c.draft.is_empty() && c.attachments.is_empty());
    let sent_with_img = h
        .state()
        .host
        .session
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .any(|r| matches!(r, hallway_engine::TimelineRow::Message(m) if m.body == "*ship it*" && m.images.len() == 1));
    assert!(sent_with_img, "formatted text and pasted inline image arrived together");
}

#[test]
fn pasted_markdown_document_renders_formatted_in_composer_and_timeline() {
    let mut h = harness("new-user", (1280.0, 800.0));
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(2);

    let wide = "word ".repeat(50);
    let unbroken = "x".repeat(220);
    let md = format!(
        "## Deploy Plan\n\nCheck **API** in [the runbook](https://example.com/rb).\n\n{wide}\n\n`{unbroken}`\n\n| Service | Region | Owner | Tier | SLA | Notes | State |\n| --- | --- | --- | --- | --- | --- | --- |\n| API Gateway | us-east-1 | Platform Core Team | Tier-1 | 99.99% | Handles all external ingress traffic | Ready |"
    );
    h.event(egui::Event::Paste(md.clone()));
    h.run_steps(3);
    assert_eq!(h.state().host.session.view().composer.unwrap().draft, md);

    let send_rect = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Send message")).rect();
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Send message")).click();
    h.run_steps(4);
    let view = h.state().host.session.view();
    assert!(
        view.composer.as_ref().unwrap().draft.is_empty(),
        "Send message button should send the pasted draft; send_rect={send_rect:?}, notice={:?}, focus={:?}",
        view.notice,
        view.focus
    );

    // Add a reaction to the sent message and verify neither the row nor reactions overflow the viewport.
    let sent_id = h
        .state()
        .host
        .session
        .view()
        .timeline
        .unwrap()
        .rows
        .into_iter()
        .rev()
        .find_map(|r| match r {
            hallway_engine::TimelineRow::Message(m) if m.body.contains("Deploy Plan") => Some(m.id),
            _ => None,
        })
        .expect("sent markdown message");
    h.state_mut().host.execute("chat.react", &serde_json::json!({"message": sent_id, "emoji": "👍"})).unwrap();
    h.run_steps(4);

    let link = h.query_by(|n| n.role() == Role::Link && n.label().as_deref() == Some("the runbook"));
    assert!(link.is_some(), "pasted Markdown link renders as a clickable Role::Link in the timeline");
    let link_rect = link.unwrap().rect();
    assert!(link_rect.right() <= 1280.0, "formatted link must stay within readable width: {link_rect:?}");

    let reaction = h.get_by(|n| n.role() == Role::Button && n.label().as_deref().is_some_and(|l| l.contains("reaction"))).rect();
    assert!(reaction.right() <= 1280.0, "reactions must stay inside the readable area, got {reaction:?}");
}

#[test]
fn sign_in_screen_and_tabbed_settings_modal_render_accessibly_without_missing_glyphs() {
    let mut h = harness("new-user", (1280.0, 800.0));

    // 1. Switch into account-managed SignedOut state and verify the Welcome / Sign-In screen.
    let mut state = hallway_engine::AccountState {
        managed: true,
        mode: hallway_engine::AccountMode::SignedOut,
        active_profile: "default".into(),
        profiles: vec![hallway_engine::AccountProfileState::default()],
        error: None,
        keep_saved: true,
        cache_dir: Some("/tmp/hallway-cache".into()),
        needs_reauth: false,
        actions: Vec::new(),
        ..Default::default()
    };
    h.state_mut().host.session.set_account_state(state.clone());
    h.run_steps(3);
    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Welcome to Hallway")).is_some());
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Sign in with Microsoft")).is_some());
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Sign in with device code")).is_some());

    // Device code in-progress state renders the code and cancel button cleanly.
    h.state_mut().host.session.set_sign_in_device_code(
        "default".into(),
        "ABCD-1234".into(),
        "https://microsoft.com/devicelogin".into(),
        "Open the page and enter the code.".into(),
    );
    h.run_steps(2);
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Copy code")).is_some());

    // Return to signed-out and click "Configure custom app registration" -> opens Settings Account tab with guide.
    state.mode = hallway_engine::AccountMode::SignedOut;
    h.state_mut().host.session.set_account_state(state);
    h.run_steps(2);
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Configure custom app registration")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().settings.as_ref().is_some_and(|s| s.show_guide));
    assert!(h.query_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Settings")).is_some());
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Copy redirect URI")).is_some());

    // Walk every Settings tab to ensure all controls and glyphs render cleanly.
    for tab in ["appearance", "notifications", "time", "privacy", "account"] {
        h.state_mut().host.execute("settings.setTab", &serde_json::json!({"tab": tab})).unwrap();
        h.run_steps(2);
        assert_eq!(h.state().host.session.view().settings.as_ref().unwrap().tab.id(), tab);
        if tab == "notifications" {
            assert!(h.query_by(|n| n.role() == Role::TextInput && n.label().as_deref() == Some("Relay URL")).is_some());
            assert!(h.query_by(|n| n.role() == Role::TextInput && n.label().as_deref() == Some("Relay bearer token")).is_some());
            assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Save relay")).is_some());
        }
    }

    // Close Settings modal cleanly.
    let heading_rect = h.get_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Settings")).rect();
    let close_rect = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Close settings")).rect();
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Close settings")).click();
    h.run_steps(2);
    assert!(
        h.state().host.session.view().settings.is_none(),
        "Close settings did not close modal; heading_rect={heading_rect:?}, close_rect={close_rect:?}, notice={:?}, focus={:?}",
        h.state().host.session.view().notice,
        h.state().host.session.view().focus
    );
}

#[test]
fn left_account_rail_appears_only_when_multiple_accounts_exist() {
    let mut h = harness("busy-org", (1280.0, 800.0));

    // Single account: no left account rail, sidebar shows Hallway heading.
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Add account")).is_none(),
        "single-account mode must not show the left account rail"
    );

    // Add a second account -> left account rail appears to the left of the sidebar.
    let state = hallway_engine::AccountState {
        managed: true,
        mode: hallway_engine::AccountMode::Live,
        active_profile: "default".into(),
        profiles: vec![
            hallway_engine::AccountProfileState {
                id: "default".into(),
                label: "Northwind Corp".into(),
                client_id: None,
                tenant: None,
                channel_edits: false,
                user_name: Some("Sam Rivera".into()),
                signed_in: true,
                token_status: Some("Session active".into()),
            },
            hallway_engine::AccountProfileState {
                id: "client-org".into(),
                label: "Contoso Labs".into(),
                client_id: Some("11111111-2222-3333-4444-555555555555".into()),
                tenant: Some("contoso.com".into()),
                channel_edits: false,
                user_name: Some("Sam R.".into()),
                signed_in: true,
                token_status: Some("Session active".into()),
            },
        ],
        error: None,
        keep_saved: true,
        cache_dir: None,
        needs_reauth: false,
        actions: Vec::new(),
        ..Default::default()
    };
    h.state_mut().host.session.set_account_state(state);
    h.run_steps(3);

    let acc1 = h.get_by(|n| n.role() == Role::Button && n.label().as_deref().is_some_and(|l| l.starts_with("Account 1: Northwind Corp"))).rect();
    let acc2_node = h.get_by(|n| n.role() == Role::Button && n.label().as_deref().is_some_and(|l| l.starts_with("Account 2: Contoso Labs")));
    let acc2 = acc2_node.rect();
    let sidebar_heading = h.get_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("Northwind Corp")).rect();
    assert!(acc1.right() < sidebar_heading.left(), "account rail must sit to the left of the sidebar: rail={acc1:?}, heading={sidebar_heading:?}");
    assert!(acc2.top() > acc1.bottom(), "account tiles stack vertically: acc1={acc1:?}, acc2={acc2:?}");

    // Clicking Account 2 switches the active profile.
    acc2_node.click();
    h.run_steps(3);
    assert_eq!(h.state().host.session.view().account.active_profile, "client-org");

    // Clicking "+" (Add account) opens Settings -> Account in add-account mode.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Add account")).click();
    h.run_steps(3);
    let sv = h.state().host.session.view().settings.expect("Settings modal opened from rail +");
    assert_eq!(sv.tab, hallway_engine::SettingsTab::Account);
    assert!(sv.add_request > 0);
}

#[test]
fn desktop_picture_viewer_fits_viewport_and_exposes_accessible_controls() {
    let mut h = harness("busy-org", (1260.0, 800.0));
    let (conv, img_id) = {
        let s = hallway_fixtures::Scenario::load("busy-org").unwrap();
        s.messages
            .iter()
            .flat_map(|m| m.images.iter().map(move |i| (m.conversation.clone(), i.id.clone(), i.link.is_some())))
            .find(|(_, _, linked)| *linked)
            .map(|(c, id, _)| (c, id))
            .expect("busy-org has a linked preview image")
    };
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": conv})).unwrap();
    h.run_steps(4);
    h.state_mut().host.execute("image.open", &serde_json::json!({"image": img_id})).unwrap();
    h.run_steps(4);

    let screen = h.ctx.content_rect();
    let heading = h.get_by(|n| n.role() == Role::Heading && n.label().as_deref() == Some("release-plan.pdf")).rect();
    let images: Vec<egui::Rect> = h
        .query_all_by(|n| n.role() == Role::Image && n.label().as_deref().is_some_and(|l| l.contains("release-plan.pdf")))
        .map(|n| n.rect())
        .collect();
    assert!(images.len() >= 2, "both inline preview and full viewer image exist");
    let image = images.iter().copied().max_by(|a, b| a.height().total_cmp(&b.height())).unwrap();
    let open_btn = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Open file")).rect();
    let close_node = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Close"));
    let close_btn = close_node.rect();

    assert!(heading.top() > screen.top() && close_btn.bottom() < screen.bottom(), "viewer fits vertically inside viewport");
    assert!(image.left() > screen.left() && image.right() < screen.right(), "viewer image fits horizontally inside viewport");
    assert!(heading.bottom() <= image.top() && image.bottom() <= close_btn.top(), "title sits above image and actions below");
    assert!(open_btn.right() <= close_btn.left(), "Open file sits beside Close");

    close_node.click();
    h.run_steps(3);
    assert!(h.state().host.session.view().viewer.is_none(), "Close dismisses the picture viewer");
}

#[test]
fn grouped_quick_switcher_scrolls_inside_viewport_and_exposes_group_tabs() {
    let mut h = harness("busy-org", (1260.0, 800.0));
    h.state_mut().host.execute("nav.quickSwitch", &serde_json::json!({"query": "de"})).unwrap();
    h.run_steps(4);

    let screen = h.ctx.content_rect();
    let input_node = h.get_by(|n| n.role() == Role::TextInput && n.value().as_deref() == Some("de"));
    assert!(input_node.is_focused(), "quick switcher input holds keyboard focus");
    let input = input_node.rect();
    let people_tab = h.get_by(|n| n.role() == Role::Tab && n.label().as_deref().is_some_and(|l| l.starts_with("People "))).rect();
    let channels_node = h.get_by(|n| n.role() == Role::Tab && n.label().as_deref().is_some_and(|l| l.starts_with("Channels ")));
    let meetings_tab = h.get_by(|n| n.role() == Role::Tab && n.label().as_deref().is_some_and(|l| l.starts_with("Meetings "))).rect();

    // Modal must stay comfortably inside the viewport even with 20+ grouped hits.
    assert!(input.top() > screen.top() + 20.0, "quick switcher does not press against the top edge: {input:?}");
    assert!(people_tab.right() < meetings_tab.left(), "group tabs lay out left-to-right");

    // Clicking the Channels tab jumps selection into the Channels group.
    channels_node.click();
    h.run_steps(3);
    let sw = h.state().host.session.view().quick_switcher.expect("switcher stays open");
    assert!(sw.groups.iter().any(|g| g.label == "Channels" && g.current), "Channels group is now active: {:?}", sw.groups);
}

#[test]
fn call_controls_and_floating_top_right_alert_render_accessibly_without_stealing_focus() {
    let mut s = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let cal_id = hallway_model::ConversationId::new("19:meeting_alert@thread.v2");
    s.conversations.push(hallway_model::Conversation {
        id: cal_id,
        kind: hallway_model::ConversationKind::Group,
        name: Some("Studio sync".into()),
        members: vec![s.me.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: Some("https://teams.microsoft.com/l/meetup-join/19%3astudio_sync/0".into()),
        meeting_at: Some(s.now),
        primary: false,
        meeting: true,
        last_message: None,
    });
    let app = ChatApp::new(Host::from_scenario(s));
    let mut h = Harness::builder().with_size(egui::vec2(1260.0, 800.0)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    h.state_mut().host.execute("focus.set", &serde_json::json!({"pane": "composer"})).unwrap();
    h.run_steps(4);

    let screen = h.ctx.content_rect();
    // Floating alert sits top-right inside viewport and exposes Alert role + Join & Dismiss buttons.
    let alert_node = h.get_by(|n| n.role() == Role::Alert && n.label().as_deref().is_some_and(|l| l.contains("Studio sync")));
    let alert_rect = alert_node.rect();
    assert!(alert_rect.left() > screen.center().x, "floating alert anchors to top-right: {alert_rect:?}");
    assert!(alert_rect.top() < screen.top() + 120.0, "floating alert stays near top edge: {alert_rect:?}");

    // Header exposes Meet button and Call/Meet now button; composer retains keyboard focus.
    assert!(h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Meet")).is_some(), "header Meet button present");
    assert_eq!(h.state().host.session.view().focus, hallway_engine::Focus::Composer, "floating alert does not steal focus");

    // Clicking Dismiss clears the floating alert cleanly.
    h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Dismiss Studio sync")).click();
    h.run_steps(3);
    assert!(h.state().host.session.view().call_alerts.is_empty(), "Dismiss clears floating alert");
}

#[test]
fn desktop_slash_call_invokes_native_url_opener() {
    let s = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let dm = s.conversations.iter().find(|c| matches!(c.kind, hallway_model::ConversationKind::Direct) && !c.meeting).unwrap().id.clone();
    let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let opened_log = opened.clone();
    let mut app = ChatApp::new(Host::from_scenario(s));
    app.set_url_opener(move |url| {
        opened_log.lock().unwrap().push(url.to_string());
        Ok(())
    });
    let mut h = Harness::builder().with_size(egui::vec2(1260.0, 800.0)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": dm})).unwrap();
    h.state_mut().host.execute("composer.setText", &serde_json::json!({"text": "/call"})).unwrap();
    h.state_mut().host.execute("composer.send", &serde_json::json!({})).unwrap();
    h.run_steps(3);
    let urls = opened.lock().unwrap().clone();
    assert_eq!(urls.len(), 1, "desktop URL opener receives the Teams call URL: {urls:?}");
    assert!(urls[0].contains("teams.microsoft.com/l/call/0/0?users="), "{}", urls[0]);
}

#[test]
fn desktop_app_icon_badge_reflects_unreads_and_notifications() {
    let mut h = harness("busy-org", (1260.0, 800.0));
    // busy-org starts with unread DMs/mentions, so the desktop icon shows a numbered count.
    let initial = h.state().icon_badge();
    let initial_view = h.state().host.session.view();
    assert_eq!(initial, hallway_ui_egui::IconBadge::Count(initial_view.badge));
    assert!(initial_view.badge > 0);

    // Clearing all unreads resets both the title badge and the icon badge to None.
    h.state_mut().host.execute("chat.markAllRead", &serde_json::json!({})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().badge(), 0);
    assert_eq!(h.state().icon_badge(), hallway_ui_egui::IconBadge::None);

    // Marking a non-muted channel's newest message unread (with no mention) switches the icon badge to Dot.
    let scenario = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let (chan_id, msg_id) = scenario
        .conversations
        .iter()
        .filter(|c| matches!(c.kind, hallway_model::ConversationKind::Channel { .. }) && !c.muted)
        .find_map(|c| {
            let newest = scenario.messages.iter().filter(|m| m.conversation == c.id && m.reply_to.is_none() && !m.deleted).max_by_key(|m| m.sent)?;
            (newest.author != scenario.me && !newest.mentions.contains(&scenario.me)).then(|| (c.id.clone(), newest.id.clone()))
        })
        .expect("a non-muted channel whose newest message is a non-mention from someone else");
    let other_id = scenario.conversations.iter().find(|c| c.id != chan_id).expect("another conversation").id.clone();
    // Open the channel to ensure it is loaded & in the sidebar, then switch away before marking unread.
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": chan_id})).unwrap();
    h.run_steps(2);
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": other_id})).unwrap();
    h.state_mut().host.execute("chat.markUnread", &serde_json::json!({"conversation": chan_id, "message": msg_id})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().badge(), 0, "non-mention channel unread does not add a number to the title");
    assert_eq!(h.state().icon_badge(), hallway_ui_egui::IconBadge::Dot, "non-mention channel unread shows subtle dot on app icon");
}

#[test]
fn active_meeting_in_sidebar_shows_join_without_widening_sidebar() {
    let mut s = hallway_fixtures::Scenario::load("busy-org").unwrap();
    let other = s.people.iter().find(|p| p.id != s.me).unwrap().id.clone();
    let meet_id = hallway_model::ConversationId::new("19:meeting_sidebar_width@thread.v2");
    let join_url = "https://teams.microsoft.com/l/meetup-join/19%3asidebar_width/0";
    let now = s.now;
    s.conversations.push(hallway_model::Conversation {
        id: meet_id.clone(),
        kind: hallway_model::ConversationKind::Group,
        name: Some("Quarterly design sync".into()),
        members: vec![s.me.clone(), other.clone()],
        last_read: None,
        muted: false,
        last_activity: None,
        last_read_at: None,
        meeting_url: Some(join_url.into()),
        meeting_at: Some(now),
        primary: false,
        meeting: true,
        last_message: None,
    });
    s.messages.push(hallway_model::Message {
        id: hallway_model::MessageId::new("sys-meet-start"),
        conversation: meet_id.clone(),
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
        call_event: Some(hallway_model::CallEvent::Started {
            call_id: Some("meet-call-1".into()),
            call_type: Some("meeting".into()),
            initiator: Some(other),
        }),
    });
    let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let opened_log = opened.clone();
    let mut app = ChatApp::new(Host::from_scenario(s));
    app.set_url_opener(move |url| {
        opened_log.lock().unwrap().push(url.to_string());
        Ok(())
    });
    let mut h = Harness::builder().with_size(egui::vec2(1260.0, 800.0)).build_ui_state(
        |ui, app: &mut ChatApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        app,
    );
    hallway_ui_egui::fonts::install(&h.ctx, hallway_ui_egui::fonts::Installed::Off);
    // Dismiss the calendar reminder floating alert so only the sidebar Join button is under test.
    let _ = h.state_mut().host.execute("call.dismiss", &serde_json::json!({}));
    // Collapse channels/direct and expand Meetings so the upcoming meeting is visible in the sidebar viewport.
    h.state_mut().host.execute("sidebar.toggleSection", &serde_json::json!({"section": "channels"})).unwrap();
    h.state_mut().host.execute("sidebar.toggleSection", &serde_json::json!({"section": "direct"})).unwrap();
    h.state_mut().host.execute("sidebar.toggleSection", &serde_json::json!({"section": "meetings"})).unwrap();
    h.run_steps(4);

    let sidebar_width_before = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Jump to…  Ctrl+K")).rect().width();

    // Selecting the meeting loads its messages (including callStarted), lighting up the sidebar Join pill.
    h.state_mut().host.execute("nav.select", &serde_json::json!({"conversation": meet_id})).unwrap();
    // Run many frames: before the fix, the sidebar grew every frame until it hit max width.
    h.run_steps(16);

    let sidebar_width_after = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Jump to…  Ctrl+K")).rect().width();
    assert!(
        (sidebar_width_after - sidebar_width_before).abs() < 1.0,
        "active meeting Join pill must not widen the sidebar: before={sidebar_width_before}, after={sidebar_width_after}"
    );

    // Sidebar row exposes a Join button (not Call), and clicking it launches the meeting link.
    let join_btn = h.get_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Join Quarterly design sync"));
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref().is_some_and(|l| l.starts_with("Call") && l.contains("Quarterly design sync")))
            .is_none(),
        "meetings show Join rather than Call in the sidebar"
    );
    join_btn.click();
    h.run_steps(3);
    let urls = opened.lock().unwrap().clone();
    assert_eq!(urls.len(), 1, "clicking sidebar Join launches the meeting: {urls:?}");
    assert!(urls[0].contains("meetup-join"), "{}", urls[0]);

    // The open meeting's active-meeting banner says "Join meeting" (not "Join call").
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Join meeting")).is_some(),
        "active meeting timeline banner uses 'Join meeting'"
    );
    assert!(
        h.query_by(|n| n.role() == Role::Button && n.label().as_deref() == Some("Join call")).is_none(),
        "active meeting timeline banner does not say 'Join call'"
    );
}

#[test]
fn explicit_theme_syncs_egui_theme_preference_and_populates_both_style_slots() {
    let mut h = harness("busy-org", (1260.0, 800.0));
    h.state_mut().follow_system = true;
    h.state_mut().host.execute("appearance.set", &serde_json::json!({"theme": "nord"})).unwrap();
    h.run_steps(3);

    let expected_surface = h.state().theme().surface;
    assert_eq!(h.ctx.options(|o| o.theme_preference), egui::ThemePreference::Dark, "explicit dark theme pins egui ThemePreference::Dark");
    assert_eq!(h.ctx.style_of(egui::Theme::Dark).visuals.panel_fill, expected_surface);
    assert_eq!(h.ctx.style_of(egui::Theme::Light).visuals.panel_fill, expected_surface);

    // Returning to Auto hands window-theme tracking back to the OS.
    h.state_mut().host.execute("appearance.set", &serde_json::json!({"theme": "auto"})).unwrap();
    h.run_steps(3);
    assert_eq!(h.ctx.options(|o| o.theme_preference), egui::ThemePreference::System);
}
