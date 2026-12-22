//! Drawing the view.

use hallway_engine::{
    Avatar, BrowserView, ComposerView, Focus, MessageRow, QuickSwitcherView, SidebarRow, SidebarView, ThreadView, TimelineRow, TimelineView, View,
};
use hallway_model::Presence;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::graphics::{Badge, BadgeShape, ImageMode, NO_PHOTO, Pictures, Placement, blocks, cells_for, cells_for_preview};
use crate::mouse::Pane;
use crate::theme::{Tokens, pixels};
use crate::wrap::{truncate, wrap, wrap_runs};

/// Below this width the sidebar shows only while it has focus.
const NARROW: u16 = 70;
const SIDEBAR_WIDTH: u16 = 30;

/// Draw the whole screen, pictures as their descriptions.
pub fn draw(f: &mut Frame, view: &View, t: &Tokens) {
    draw_with(f, view, t, &Pictures::text());
}

/// Draw the whole screen, pictures as `pics` says; where they went is in `pics.placements`.
pub fn draw_with(f: &mut Frame, view: &View, t: &Tokens, pics: &Pictures) {
    draw_inner(f, view, t, pics);
    // Defense-in-depth: scrub any control character that survived into the terminal cell buffer
    // (e.g. from a persisted saved copy or test fixture) so crossterm, `render_text`, and OSC 8
    // hyperlink overlays can never emit injected terminal escape sequences.
    scrub_buffer(f.buffer_mut());
}

fn scrub_buffer(buf: &mut ratatui::buffer::Buffer) {
    for cell in &mut buf.content {
        if cell.symbol().chars().any(char::is_control) {
            let clean: String = cell.symbol().chars().filter(|c| !c.is_control()).collect();
            cell.set_symbol(if clean.is_empty() { " " } else { &clean });
        }
    }
}

fn draw_inner(f: &mut Frame, view: &View, t: &Tokens, pics: &Pictures) {
    pics.placements.borrow_mut().clear();
    let area = f.area();
    if let Some(screen) = t.screen {
        f.render_widget(Block::new().style(screen), area);
    }
    let [top, body, hints] = Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)]).areas(area);
    top_bar(f, top, view, t, pics);
    hint_bar(f, hints, view, t);

    if matches!(
        view.account.mode,
        hallway_engine::AccountMode::SignedOut
            | hallway_engine::AccountMode::SigningInBrowser { .. }
            | hallway_engine::AccountMode::SigningInDeviceCode { .. }
    ) {
        sign_in_screen(f, body, view, t, pics);
        if let Some(sv) = &view.settings {
            settings_overlay(f, area, view, sv, t, pics);
        }
        return;
    }

    let narrow = area.width < NARROW;
    let show_sidebar = !narrow || view.focus == Focus::Sidebar;
    let show_rail = show_sidebar && view.account.profiles.len() > 1;
    let show_main = !narrow || view.focus != Focus::Sidebar;
    let rail_w: u16 = if show_rail { 5 } else { 0 };
    let sidebar_w = if narrow { body.width.saturating_sub(rail_w) } else { SIDEBAR_WIDTH.min(body.width / 3) };
    let thread_open = view.thread.is_some() && show_main;
    let mut constraints = Vec::new();
    if show_rail {
        constraints.push(Constraint::Length(rail_w));
    }
    if show_sidebar {
        constraints.push(Constraint::Length(sidebar_w));
    }
    if show_main {
        if thread_open && narrow {
            // Narrow: the thread takes the main area's place.
        } else {
            constraints.push(Constraint::Min(20));
        }
        if thread_open {
            constraints.push(if narrow { Constraint::Min(20) } else { Constraint::Percentage(38) });
        }
    }
    let cols = Layout::horizontal(constraints).split(body);
    let mut i = 0;
    if show_rail {
        account_rail(f, cols[i], view, t, pics);
        i += 1;
    }
    if show_sidebar {
        sidebar(f, cols[i], &view.sidebar, view.focus == Focus::Sidebar, t, pics);
        i += 1;
    }
    if show_main {
        if !(thread_open && narrow) {
            if let Some(r) = &view.reader {
                reader(f, cols[i], r, view.focus == Focus::Reader, t, pics);
            } else if let (Some(tl), Some(c)) = (&view.timeline, &view.composer) {
                conversation(f, cols[i], tl, c, t, pics);
            } else {
                let p = Paragraph::new(Line::styled("No conversation open", t.dim())).alignment(Alignment::Center);
                f.render_widget(p, cols[i]);
            }
            i += 1;
        }
        if let Some(th) = view.thread.as_ref().filter(|_| thread_open)
            && let Some(rect) = cols.get(i)
        {
            thread(f, *rect, th, view.focus == Focus::Thread, t, pics);
        }
    }
    draw_dialogs(f, area, body, view, t, pics);
}

fn draw_dialogs(f: &mut Frame, area: Rect, body: Rect, view: &View, t: &Tokens, pics: &Pictures) {
    // A dialog over the middle of the screen: no picture goes over it, and the ones beside it
    // stay where they are.
    let under = pics.placements.borrow().clone();
    let mut dialogs = Vec::new();
    if let Some(sv) = &view.search {
        dialogs.push(search_panel(f, area, sv, t, pics));
    }
    if let Some(sw) = &view.quick_switcher {
        dialogs.push(switcher(f, area, sw, t, pics));
    }
    if let Some(b) = &view.browser {
        dialogs.push(browser(f, area, b, t, pics));
    }
    if let Some(ed) = &view.status_editor {
        dialogs.push(status_overlay(f, area, ed, view.picker.is_none(), t, pics));
    }
    if let Some(r) = &view.channel_rename {
        dialogs.push(channel_rename_overlay(f, area, r, t, pics));
    }
    if let Some(d) = &view.channel_details {
        dialogs.push(channel_details_overlay(f, area, d, t, pics));
    }
    if let Some(doc) = &view.document {
        dialogs.push(document_overlay(f, area, doc, t, pics));
    }
    if let Some(p) = &view.picker {
        dialogs.push(emoji_picker(f, area, p, view.status_editor.is_some(), t, pics));
    }
    if let Some(p) = &view.profile {
        dialogs.push(profile_overlay(f, area, p, t, pics));
    }
    if let Some(p) = &view.pinned {
        dialogs.push(pinned_overlay(f, area, p, t, pics));
    }
    if let Some(sv) = &view.settings {
        dialogs.push(settings_overlay(f, area, view, sv, t, pics));
    }
    if !view.call_alerts.is_empty() && area.width >= NARROW {
        dialogs.extend(call_alerts_overlay(f, area, &view.call_alerts, view.call_alerts_more, t, pics));
    }
    if !dialogs.is_empty() {
        *pics.placements.borrow_mut() = under.into_iter().filter(|p| !dialogs.iter().any(|d| covered(p, *d))).collect();
    }
    if let Some(image) = &view.viewer {
        pics.placements.borrow_mut().clear();
        viewer(f, body, image, t, pics);
    }
}

/// Calm floating top-right call and meeting alert cards in the terminal (zero layout shift,
/// drawn over overlays, clickable via mouse and actionable via Alt+J / Alt+D).
fn call_alerts_overlay(f: &mut Frame, area: Rect, alerts: &[hallway_engine::CallAlertView], more: usize, t: &Tokens, pics: &Pictures) -> Vec<Rect> {
    let mut rects = Vec::new();
    let w = area.width.saturating_sub(4).min(48);
    if w < 24 || area.height < 6 {
        return rects;
    }
    let mut y = area.y + 1;
    let x = area.x + area.width.saturating_sub(w + 1);
    for (idx, alert) in alerts.iter().enumerate() {
        let h = 4u16;
        if y + h > area.y + area.height.saturating_sub(1) {
            break;
        }
        let rect = Rect { x, y, width: w, height: h };
        f.render_widget(Clear, rect);
        pics.mouse.cover(rect);
        let heading = match alert.kind {
            hallway_engine::CallAlertKind::CalendarReminder => "Meeting reminder",
            hallway_engine::CallAlertKind::CallStarted => "Active call",
            hallway_engine::CallAlertKind::MeetingInvite => "Meeting invite",
        };
        let title = if idx + 1 == alerts.len() && more > 0 { format!("{heading} (+{more} more)") } else { heading.to_string() };
        let block = frame_block(&title, true, t);
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let iw = usize::from(inner.width);
        let join_txt = if alert.can_join { " Join (Alt+J) " } else { " Open " };
        let dismiss_txt = " Dismiss (Alt+D) ";
        let line1 = Line::from(vec![Span::styled(truncate(&alert.title, iw), t.bold())]);
        let detail_room = iw.saturating_sub(join_txt.width() + dismiss_txt.width() + 2);
        let mut line2_spans = Vec::new();
        if detail_room > 4 {
            line2_spans.push(Span::styled(format!("{} ", truncate(&alert.detail, detail_room)), t.dim()));
        }
        let join_x = inner.x + u16::try_from(line2_spans.iter().map(Span::width).sum::<usize>()).unwrap_or(0);
        line2_spans.push(Span::styled(join_txt, Style::new().fg(t.accent).add_modifier(Modifier::REVERSED | Modifier::BOLD)));
        line2_spans.push(Span::raw(" "));
        let dismiss_x = join_x + u16::try_from(join_txt.width() + 1).unwrap_or(0);
        line2_spans.push(Span::styled(dismiss_txt, t.dim()));
        let btn_y = inner.y + 1;
        if alert.can_join {
            pics.mouse.run(
                Rect { x: join_x, y: btn_y, width: u16::try_from(join_txt.width()).unwrap_or(6), height: 1 },
                "call.join",
                serde_json::json!({"alert": alert.id}),
            );
        } else {
            pics.mouse.run(
                Rect { x: join_x, y: btn_y, width: u16::try_from(join_txt.width()).unwrap_or(6), height: 1 },
                "nav.select",
                serde_json::json!({"conversation": alert.conversation}),
            );
        }
        pics.mouse.run(
            Rect { x: dismiss_x, y: btn_y, width: u16::try_from(dismiss_txt.width()).unwrap_or(9), height: 1 },
            "call.dismiss",
            serde_json::json!({"alert": alert.id}),
        );
        f.render_widget(Paragraph::new(vec![line1, Line::from(line2_spans)]), inner);
        rects.push(rect);
        y += h;
    }
    rects
}

/// Cells an emoji takes in the picker's grid, with the space after it.
const EMOJI_CELL: usize = 4;

/// The emoji picker: what is typed, then a grid of emoji (recent ones first), the one under the
/// cursor named below. A click on one reacts with it.
fn emoji_picker(f: &mut Frame, area: Rect, p: &hallway_engine::PickerView, for_status: bool, t: &Tokens, pics: &Pictures) -> Rect {
    let cols = p.columns.max(1);
    let w = u16::try_from(cols * EMOJI_CELL + 4).unwrap_or(u16::MAX).min(area.width);
    let h = area.height.saturating_sub(4).min(14);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let title = if for_status { "Choose a status emoji" } else { "Add a reaction" };
    let block = frame_block(title, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let mut lines = vec![Line::from(vec![Span::styled("> ", Style::new().fg(t.accent)), Span::raw(p.query.clone()), Span::raw("▏")])];
    // The skin tones, the chosen one marked; a click chooses one.
    let mut tones = vec![Span::styled("Skin tone ", t.dim())];
    let mut x = inner.x + 10;
    for (i, hand) in p.tones.iter().enumerate() {
        let text = format!(" {hand} ");
        let width = u16::try_from(text.width()).unwrap_or(4);
        pics.mouse.run(Rect { x, y: inner.y + 1, width, height: 1 }, "emoji.skinTone", serde_json::json!({"tone": i}));
        tones.push(Span::styled(text, if usize::from(p.tone) == i { t.selection } else { Style::new() }));
        x += width;
    }
    lines.push(Line::from(tones));
    let selected = p.items.iter().position(|i| i.selected).unwrap_or(0);
    let heading = p.items.get(selected).map_or("", |i| i.group.as_str());
    lines.push(Line::styled(heading.to_string(), t.dim().add_modifier(Modifier::BOLD)));
    // Rows of the grid that fit, around the cursor's row; the name of the one under it below.
    let room = usize::from(inner.height).saturating_sub(lines.len() + 1).max(1);
    let rows = p.items.len().div_ceil(cols);
    let first = (selected / cols).saturating_sub(room / 2).min(rows.saturating_sub(room));
    if let Some(e) = &p.empty {
        lines.push(Line::styled(e.clone(), t.dim()));
    }
    for row in first..(first + room).min(rows) {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        let mut spans = Vec::new();
        for (c, (i, item)) in p.items.iter().enumerate().skip(row * cols).take(cols).enumerate() {
            let x = inner.x + u16::try_from(c * EMOJI_CELL).unwrap_or(0);
            pics.mouse.run(Rect { x, y, width: u16::try_from(EMOJI_CELL).unwrap_or(4), height: 1 }, "picker.accept", serde_json::json!({"index": i}));
            let pad = " ".repeat(EMOJI_CELL.saturating_sub(item.emoji.width() + 1));
            let style = if item.selected { t.selection } else { Style::new() };
            spans.push(Span::styled(format!(" {}{pad}", item.emoji), style));
        }
        lines.push(Line::from(spans));
    }
    let name = p.items.get(selected).map(|i| format!("{}  {}  {}", i.emoji, i.name, i.code.as_deref().unwrap_or_default())).unwrap_or_default();
    while lines.len() + 1 < usize::from(inner.height) {
        lines.push(Line::raw(""));
    }
    lines.push(Line::styled(truncate(&name, usize::from(inner.width)), t.dim()));
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn channel_rename_overlay(f: &mut Frame, area: Rect, r: &hallway_engine::ChannelRenameView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(62);
    let h = 6u16.min(area.height.saturating_sub(2));
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block("Rename channel locally", true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let text_room = iw.saturating_sub(4);
    let draft = if r.text.is_empty() {
        Span::styled(truncate("Blank restores Teams name", text_room), t.dim())
    } else {
        Span::raw(truncate(&r.text, text_room))
    };
    let lines = vec![
        Line::styled(truncate(&format!("Teams: {}", r.original), iw), t.dim()),
        Line::from(vec![Span::styled("# ", Style::new().fg(t.accent)), draft, Span::raw("▏")]),
        Line::styled(truncate("Local only (never changes Teams).", iw), t.dim()),
    ];
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn status_overlay(f: &mut Frame, area: Rect, ed: &hallway_engine::StatusEditorView, focused: bool, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(68);
    let h = area.height.saturating_sub(2).min(22);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block("Set a status", focused, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut lines: Vec<Line> = Vec::new();
    // Row 0: Emoji button + text input.
    let emoji_chip = format!("[{}]", ed.emoji.as_deref().unwrap_or("😊"));
    let emoji_w = u16::try_from(emoji_chip.width()).unwrap_or(4);
    pics.mouse.run(Rect { x: inner.x, y: inner.y, width: emoji_w, height: 1 }, "status.pickEmoji", serde_json::json!({}));
    let text_room = iw.saturating_sub(usize::from(emoji_w) + 5);
    let draft = if ed.text.is_empty() {
        Span::styled(truncate("What's your status? (:coffee: or pick below)", text_room), t.dim())
    } else {
        Span::raw(truncate(&ed.text, text_room))
    };
    let mut input_spans = vec![
        Span::styled(emoji_chip, Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled("> ", Style::new().fg(t.accent)),
        draft,
    ];
    if focused {
        input_spans.push(Span::raw("▏"));
    }
    lines.push(Line::from(input_spans));
    // Row 1: Expiry choices.
    let mut exp_spans = vec![Span::styled("Clear: ", t.dim())];
    let mut x = inner.x + 7;
    let exp_y = inner.y + 1;
    for c in &ed.expiries {
        let chip = format!(" {} ", c.short_label);
        let cw = u16::try_from(chip.width()).unwrap_or(4);
        if x.saturating_sub(inner.x) + cw <= inner.width {
            pics.mouse.run(Rect { x, y: exp_y, width: cw, height: 1 }, "status.setExpiry", serde_json::json!({"expiry": c.id}));
            exp_spans.push(Span::styled(chip, if c.selected { t.selection } else { t.dim() }));
            x += cw;
        }
    }
    lines.push(Line::from(exp_spans));
    // Row 2: Availability choices.
    let mut av_spans = vec![Span::styled("Show:  ", t.dim())];
    let mut x = inner.x + 7;
    let av_y = inner.y + 2;
    for c in &ed.availabilities {
        let chip = format!(" {} ", c.label);
        let cw = u16::try_from(chip.width()).unwrap_or(4);
        if x.saturating_sub(inner.x) + cw <= inner.width {
            pics.mouse.run(Rect { x, y: av_y, width: cw, height: 1 }, "status.setPresence", serde_json::json!({"availability": c.id}));
            let style = if c.selected {
                t.selection
            } else if c.presence.is_some() {
                Style::new().fg(presence_colour(c.presence, t))
            } else {
                t.dim()
            };
            av_spans.push(Span::styled(chip, style));
            x += cw;
        }
    }
    lines.push(Line::from(av_spans));
    lines.push(Line::raw(""));
    // Presets list.
    let selected = ed.presets.iter().position(|p| p.selected).unwrap_or(0);
    let room = usize::from(inner.height).saturating_sub(lines.len() + 2).max(1);
    let first = selected.saturating_sub(room / 2).min(ed.presets.len().saturating_sub(room));
    let mut last_group = String::new();
    for (i, preset) in ed.presets.iter().enumerate().skip(first) {
        if lines.len() + 2 >= usize::from(inner.height) {
            break;
        }
        if preset.group != last_group && lines.len() + 3 < usize::from(inner.height) {
            lines.push(Line::styled(preset.group.clone(), t.dim().add_modifier(Modifier::BOLD)));
            last_group.clone_from(&preset.group);
        }
        let row_y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        let style = if preset.selected { t.selection } else { Style::new() };
        let marker = if preset.selected { "› " } else { "  " };
        let mut detail = preset.expiry_label.clone();
        if let Some(pr) = &preset.presence_label {
            detail.push_str(&format!(" · {pr}"));
        }
        let title = if preset.emoji.is_empty() { preset.text.clone() } else { format!("{} {}", preset.emoji, preset.text) };
        let del_w = if preset.custom { 4 } else { 0 };
        let line_text = truncate(&format!("{marker}{title}  ({detail})"), iw.saturating_sub(del_w));
        let pad = " ".repeat(iw.saturating_sub(line_text.width() + del_w));
        let mut spans = vec![Span::styled(line_text, style), Span::styled(pad, style)];
        pics.mouse.run(
            Rect { x: inner.x, y: row_y, width: inner.width.saturating_sub(u16::try_from(del_w).unwrap_or(0)), height: 1 },
            "status.usePreset",
            serde_json::json!({"index": i}),
        );
        if preset.custom {
            let del_x = inner.x + inner.width.saturating_sub(4);
            pics.mouse.run(Rect { x: del_x, y: row_y, width: 4, height: 1 }, "status.deletePreset", serde_json::json!({"id": preset.id}));
            spans.push(Span::styled(" [x]", t.dim()));
        }
        lines.push(Line::from(spans));
    }
    while lines.len() + 1 < usize::from(inner.height) {
        lines.push(Line::raw(""));
    }
    // Footer row.
    let foot_y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
    let mut foot = Vec::new();
    let mut fx = inner.x;
    let save_lbl = " Save ";
    foot.push(Span::styled(save_lbl, Style::new().fg(t.accent).add_modifier(Modifier::REVERSED | Modifier::BOLD)));
    pics.mouse.run(Rect { x: fx, y: foot_y, width: 6, height: 1 }, "status.apply", serde_json::json!({}));
    fx += 6;
    if ed.has_active_status {
        foot.push(Span::raw("  "));
        fx += 2;
        let clr_lbl = " Clear ";
        foot.push(Span::styled(clr_lbl, Style::new().fg(t.error).add_modifier(Modifier::REVERSED)));
        pics.mouse.run(Rect { x: fx, y: foot_y, width: 7, height: 1 }, "status.clear", serde_json::json!({}));
        fx += 7;
    }
    if ed.can_save_preset {
        foot.push(Span::raw("  "));
        fx += 2;
        let pre_lbl = " Save preset ";
        foot.push(Span::styled(pre_lbl, t.dim()));
        pics.mouse.run(Rect { x: fx, y: foot_y, width: 13, height: 1 }, "status.savePreset", serde_json::json!({}));
        fx += 13;
    }
    foot.push(Span::raw("  "));
    fx += 2;
    foot.push(Span::styled(" Cancel (Esc) ", t.dim()));
    pics.mouse.run(Rect { x: fx, y: foot_y, width: 14, height: 1 }, "status.close", serde_json::json!({}));
    lines.push(Line::from(foot));
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn profile_overlay(f: &mut Frame, area: Rect, p: &hallway_engine::ProfileView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(56);
    let h = area.height.saturating_sub(4).min(12);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block("Profile", true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let presence_line = match &p.activity {
        Some(act) => format!("{} · {act}", p.presence_label),
        None => p.presence_label.clone(),
    };
    let mut lines = vec![Line::styled(truncate(&p.name, iw), t.bold()), Line::styled(truncate(&presence_line, iw), t.dim())];
    if let Some(st) = &p.status_text {
        let full = match &p.status_until {
            Some(u) => format!("{st} · {u}"),
            None => st.clone(),
        };
        lines.push(Line::raw(truncate(&full, iw)));
    }
    if p.loading {
        lines.push(Line::styled("Loading profile…", t.dim()));
    } else {
        for (k, v) in [
            ("Title", p.job_title.as_deref()),
            ("Department", p.department.as_deref()),
            ("Office", p.office_location.as_deref()),
            ("Email", p.email.as_deref()),
        ] {
            if let Some(val) = v {
                lines.push(Line::from(vec![Span::styled(format!("{k}: "), t.dim()), Span::raw(truncate(val, iw.saturating_sub(k.len() + 2)))]));
            }
        }
    }
    while lines.len() + 1 < usize::from(inner.height) {
        lines.push(Line::raw(""));
    }
    let foot_y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
    let mut foot_spans = Vec::new();
    let mut x = inner.x;
    if p.can_message {
        let lbl = " Message ";
        let w = u16::try_from(lbl.width()).unwrap_or(9);
        foot_spans.push(Span::styled(lbl, Style::new().fg(t.accent).add_modifier(Modifier::REVERSED | Modifier::BOLD)));
        pics.mouse.run(Rect { x, y: foot_y, width: w, height: 1 }, "chat.start", serde_json::json!({"people": [p.person]}));
        x += w;
        foot_spans.push(Span::raw("  "));
        x += 2;
    }
    if p.can_call {
        let lbl = " Call ";
        let w = u16::try_from(lbl.width()).unwrap_or(6);
        foot_spans.push(Span::styled(lbl, Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
        pics.mouse.run(Rect { x, y: foot_y, width: w, height: 1 }, "call.start", serde_json::json!({"people": [p.person]}));
        x += w;
        foot_spans.push(Span::raw("  "));
        x += 2;
    }
    let close_lbl = " Close (Esc) ";
    let close_w = u16::try_from(close_lbl.width()).unwrap_or(13);
    foot_spans.push(Span::styled(close_lbl, t.dim()));
    pics.mouse.run(Rect { x, y: foot_y, width: close_w, height: 1 }, "profile.close", serde_json::json!({}));
    lines.push(Line::from(foot_spans));
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn pinned_overlay(f: &mut Frame, area: Rect, p: &hallway_engine::PinnedView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(72);
    let h = area.height.saturating_sub(4).min(18);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    pics.mouse.scrolls(rect, Pane::List("pinned.move"));
    let block = frame_block(&p.title, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    if let Some(e) = &p.empty {
        f.render_widget(Paragraph::new(Line::styled(e.clone(), t.dim())).alignment(Alignment::Center), inner);
        return rect;
    }
    let mut lines = Vec::new();
    for (i, m) in p.items.iter().enumerate() {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        if y >= inner.y + inner.height.saturating_sub(1) {
            break;
        }
        let mark = if m.selected { "▌ " } else { "  " };
        let head = truncate(&format!("{}  {}", m.author, m.time), iw.saturating_sub(2));
        let style = if m.selected { t.selection } else { t.bold() };
        lines.push(Line::from(vec![Span::styled(mark, Style::new().fg(t.accent)), Span::styled(head, style)]));
        pics.mouse.run(Rect { x: inner.x, y, width: inner.width, height: 1 }, "pinned.go", serde_json::json!({"index": i}));
        let body_y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        if body_y < inner.y + inner.height.saturating_sub(1) {
            let plain = hallway_engine::markup::plain(&m.body).split_whitespace().collect::<Vec<_>>().join(" ");
            lines.push(Line::styled(format!("  {}", truncate(&plain, iw.saturating_sub(2))), if m.selected { t.selection } else { Style::new() }));
            pics.mouse.run(Rect { x: inner.x, y: body_y, width: inner.width, height: 1 }, "pinned.go", serde_json::json!({"index": i}));
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn document_overlay(f: &mut Frame, area: Rect, doc: &hallway_engine::DocumentView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(88);
    let h = area.height.saturating_sub(4).min(28);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block(&doc.title, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(sub) = &doc.subtitle {
        lines.push(Line::styled(truncate(sub, iw), t.dim()));
        lines.push(Line::raw(""));
    }
    if doc.loading {
        lines.push(Line::styled("Loading Markdown preview…", t.dim()));
    } else if let Some(md) = doc.markdown.as_deref() {
        for b in hallway_engine::markdown::parse(md) {
            render_md_block_tui(&b, iw, 0, t, &mut lines);
            if lines.len() >= usize::from(inner.height) {
                break;
            }
        }
    } else if let Some(err) = &doc.error {
        lines.push(Line::styled(truncate(err, iw), t.dim()));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn render_md_block_tui(block: &hallway_engine::markdown::Block, iw: usize, indent: usize, t: &Tokens, lines: &mut Vec<Line<'static>>) {
    use hallway_engine::markdown::Block;
    let pad = " ".repeat(indent);
    match block {
        Block::Heading { spans, .. } => {
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            lines.push(Line::styled(truncate(&format!("{pad}{text}"), iw), t.bold()));
            lines.push(Line::raw(""));
        }
        Block::Paragraph(spans) => {
            lines.push(render_md_spans_tui(&pad, spans, t));
            lines.push(Line::raw(""));
        }
        Block::CodeBlock { code, .. } => {
            for l in code.lines().take(12) {
                lines.push(Line::styled(truncate(&format!("{pad}  {l}"), iw), t.dim()));
            }
            lines.push(Line::raw(""));
        }
        Block::BlockQuote(children) => {
            for c in children {
                render_md_block_tui(c, iw, indent + 2, t, lines);
            }
        }
        Block::List { ordered, start, items } => {
            for (i, item) in items.iter().enumerate() {
                let bullet = match item.checked {
                    Some(true) => "[x] ".to_string(),
                    Some(false) => "[ ] ".to_string(),
                    None if *ordered => format!("{}. ", start.saturating_add(u32::try_from(i).unwrap_or(0))),
                    None => "• ".to_string(),
                };
                lines.push(render_md_spans_tui(&format!("{pad}{bullet}"), &item.spans, t));
                for c in &item.children {
                    render_md_block_tui(c, iw, indent + 2, t, lines);
                }
            }
            lines.push(Line::raw(""));
        }
        Block::Table { headers, rows } => {
            let head: Vec<String> = headers.iter().map(|c| c.iter().map(|s| s.text.as_str()).collect()).collect();
            lines.push(Line::styled(truncate(&format!("{pad}{}", head.join(" | ")), iw), t.bold()));
            for row in rows.iter().take(8) {
                let cols: Vec<String> = row.iter().map(|c| c.iter().map(|s| s.text.as_str()).collect()).collect();
                lines.push(Line::raw(truncate(&format!("{pad}{}", cols.join(" | ")), iw)));
            }
            lines.push(Line::raw(""));
        }
        Block::Rule => lines.push(Line::styled("─".repeat(iw.min(40)), t.dim())),
    }
}

fn render_md_spans_tui(prefix: &str, spans: &[hallway_engine::markdown::Span], t: &Tokens) -> Line<'static> {
    let mut out = Vec::new();
    if !prefix.is_empty() {
        out.push(Span::styled(prefix.to_string(), t.dim()));
    }
    for s in spans {
        let mut st = Style::new();
        if s.bold {
            st = st.add_modifier(Modifier::BOLD);
        }
        if s.italic {
            st = st.add_modifier(Modifier::ITALIC);
        }
        if s.strike {
            st = st.add_modifier(Modifier::CROSSED_OUT);
        }
        if s.code {
            st = t.dim();
        }
        if s.link.is_some() {
            st = st.fg(t.accent).add_modifier(Modifier::UNDERLINED);
        }
        out.push(Span::styled(s.text.clone(), st));
    }
    Line::from(out)
}

fn channel_details_overlay(f: &mut Frame, area: Rect, d: &hallway_engine::ChannelDetailsView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(72);
    let h = area.height.saturating_sub(4).min(22);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block(&d.title, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let meta: Vec<&str> = [d.team.as_deref(), d.membership.as_deref()].into_iter().flatten().collect();
    if !meta.is_empty() {
        lines.push(Line::styled(truncate(&meta.join(" · "), iw), t.dim()));
    }
    if d.loading {
        lines.push(Line::styled("Loading channel details…", t.dim()));
    }
    lines.push(Line::styled("Description", t.bold()));
    let desc = d.description.as_deref().unwrap_or("No description.");
    lines.push(Line::styled(truncate(desc, iw), if d.description.is_some() { Style::new() } else { t.dim() }));
    lines.push(Line::raw(""));
    lines.push(Line::styled(format!("Members ({})", d.members.len()), t.bold()));
    if let Some(note) = &d.members_note {
        lines.push(Line::styled(truncate(note, iw), t.dim()));
    }
    if d.members.is_empty() {
        lines.push(Line::styled("No members listed yet.", t.dim()));
    } else {
        for m in d.members.iter().take(6) {
            let icon = m.status_emoji.as_deref().map(|e| format!(" {e}")).unwrap_or_default();
            lines.push(Line::raw(truncate(&format!("{} {}{icon}", m.presence_dot, m.name), iw)));
        }
        if d.members.len() > 6 {
            lines.push(Line::styled(format!("… and {} more", d.members.len() - 6), t.dim()));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(format!("Files ({})", d.files.len()), t.bold()));
    if let Some(note) = &d.files_note {
        lines.push(Line::styled(truncate(note, iw), t.dim()));
    }
    if d.files.is_empty() && d.files_note.is_none() {
        lines.push(Line::styled("No files in this channel.", t.dim()));
    } else {
        for file in &d.files {
            let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
            if y >= inner.y + inner.height {
                break;
            }
            let prefix = if file.folder { "[dir] " } else { "" };
            let label = match file.size {
                Some(sz) => format!("{prefix}{} ({})", file.name, hallway_model::format_bytes(sz)),
                None => format!("{prefix}{}", file.name),
            };
            pics.mouse.run(Rect { x: inner.x, y, width: inner.width, height: 1 }, "link.open", serde_json::json!({"url": file.url}));
            lines.push(Line::styled(truncate(&label, iw), Style::new().fg(t.accent).add_modifier(Modifier::UNDERLINED)));
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

/// Whether any of the cells `p` shows its picture in are inside `rect`.
fn covered(p: &Placement, rect: Rect) -> bool {
    let (x, y) = (p.x, p.y);
    x < rect.x + rect.width && rect.x < x + p.cols && y < rect.y + rect.height && rect.y < y + p.rows
}

/// A picture shown big, over everything: fitted to the screen, its description above. A click
/// anywhere closes it; a right-click opens its file where it is kept.
fn viewer(f: &mut Frame, area: Rect, image: &hallway_engine::ImageView, t: &Tokens, pics: &Pictures) {
    f.render_widget(Clear, area);
    let hint = if image.link.is_some() { "Esc closes · O or right-click opens the file" } else { "Esc closes" };
    let block = frame_block(&image.alt, true, t);
    let inner = block.inner(area);
    f.render_widget(block, area);
    pics.mouse.cover(area);
    pics.mouse.run(area, "image.close", serde_json::json!({}));
    if let Some(url) = &image.link {
        pics.mouse.context(area, "link.open", serde_json::json!({"url": url}));
    }
    let [room, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    f.render_widget(Paragraph::new(Line::styled(hint, t.dim())).alignment(Alignment::Center), foot);
    let pixels = match (pics.mode, &image.state) {
        (ImageMode::Text, _) => None,
        (_, hallway_engine::ImageState::Ready { .. }) => (pics.get)(image.id.as_str()),
        _ => None,
    };
    let Some(p) = pixels else {
        f.render_widget(Paragraph::new(Line::styled(image.label(), t.dim())).alignment(Alignment::Center), room);
        return;
    };
    let (cols, rows) = crate::graphics::cells_to_fill(p.width, p.height, room.width, room.height, pics.cell);
    let at = Rect { x: room.x + (room.width - cols) / 2, y: room.y + (room.height - rows) / 2, width: cols, height: rows };
    f.render_widget(Paragraph::new(blocks(&p, cols, rows, [0, 0, 0])), at);
    pics.placements.borrow_mut().push(Placement { id: image.id.to_string(), x: at.x, y: at.y, cols, rows, skip: 0, total: rows, badge: None });
}

fn top_bar(f: &mut Frame, area: Rect, view: &View, t: &Tokens, pics: &Pictures) {
    let mut spans = vec![Span::styled(format!(" {}", view.workspace), t.bold())];
    let mut status_start = u16::try_from(spans[0].width()).unwrap_or(0);
    if let Some(me) = &view.me {
        let s = format!("  ·  {me}");
        status_start = status_start.saturating_add(u16::try_from(s.width()).unwrap_or(0));
        spans.push(Span::styled(s, t.dim()));
    }
    let mut status_w: u16 = 0;
    if let Some(p) = &view.my_presence {
        let label = match &view.my_activity {
            Some(a) => format!(" ({p} · {a})"),
            None => format!(" ({p})"),
        };
        status_w = status_w.saturating_add(u16::try_from(label.width()).unwrap_or(0));
        spans.push(Span::styled(label, Style::new().fg(presence_colour(view.my_presence_kind, t))));
    }
    if let Some(s) = &view.my_status {
        let full = match &view.my_status_until {
            Some(u) => format!("  {s} ({u})"),
            None => format!("  {s}"),
        };
        status_w = status_w.saturating_add(u16::try_from(full.width()).unwrap_or(0));
        spans.push(Span::styled(full, t.dim()));
    } else if view.can_set_status {
        let prompt = "  [Set status]";
        status_w = status_w.saturating_add(u16::try_from(prompt.width()).unwrap_or(0));
        spans.push(Span::styled(prompt, t.dim()));
    }
    if view.can_set_status && status_w > 0 && status_start < area.width {
        let click_w = status_w.min(area.width.saturating_sub(status_start));
        pics.mouse.run(Rect { x: area.x + status_start, width: click_w, ..area }, "status.open", serde_json::json!({}));
    }
    if let Some(s) = &view.saved {
        spans.push(Span::styled(format!("  ·  {s}"), Style::new().fg(t.notice)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    // A question waiting for Enter or Esc stands where notices do, and before them.
    // The answers are buttons, as on the desktop; Enter and Esc answer too.
    if let Some(q) = &view.confirm {
        let w = usize::from(area.width / 2);
        let question = format!("{}  ", truncate(&q.question, w));
        let line = Line::from(vec![
            Span::styled(question.clone(), Style::new().fg(t.error).add_modifier(Modifier::BOLD)),
            Span::styled("Delete", Style::new().fg(t.error).add_modifier(Modifier::REVERSED | Modifier::BOLD)),
            Span::raw("  "),
            Span::styled("Keep", Style::new().add_modifier(Modifier::REVERSED)),
            Span::raw(" "),
        ]);
        let x = area.x + area.width.saturating_sub(u16::try_from(line.width()).unwrap_or(0));
        let delete = x + u16::try_from(question.width()).unwrap_or(0);
        pics.mouse.run(Rect { x: delete, width: 6, ..area }, &q.yes, serde_json::json!({"message": q.message, "confirm": true}));
        pics.mouse.run(Rect { x: delete + 8, width: 4, ..area }, &q.no, serde_json::json!({}));
        f.render_widget(Paragraph::new(line).alignment(Alignment::Right), area);
    } else if area.width < NARROW
        && let Some(alert) = view.call_alerts.first()
    {
        let text = format!(" {} · Alt+J Join ", truncate(&alert.title, usize::from(area.width / 2)));
        let w = u16::try_from(text.width()).unwrap_or(0);
        let x = area.x + area.width.saturating_sub(w);
        pics.mouse.run(Rect { x, width: w, ..area }, "call.join", serde_json::json!({"alert": alert.id}));
        f.render_widget(
            Paragraph::new(Line::styled(text, Style::new().fg(t.accent).add_modifier(Modifier::REVERSED | Modifier::BOLD)))
                .alignment(Alignment::Right),
            area,
        );
    } else if let Some(n) = &view.notice {
        let w = usize::from(area.width / 2);
        let text = format!("{}  ✕ ", truncate(n, w));
        let tw = u16::try_from(text.width()).unwrap_or(0);
        // A click on it dismisses it, as the desktop's Dismiss.
        pics.mouse.run(
            Rect { x: area.x + area.width.saturating_sub(tw), width: tw.min(area.width), ..area },
            "notice.dismiss",
            serde_json::json!({}),
        );
        let p = Paragraph::new(Line::styled(text, Style::new().fg(t.notice))).alignment(Alignment::Right);
        f.render_widget(p, area);
    }
}

fn hint_bar(f: &mut Frame, area: Rect, view: &View, t: &Tokens) {
    let editing = view.composer.as_ref().is_some_and(|c| c.editing) || view.thread.as_ref().is_some_and(|th| th.composer.editing);
    let hints: &[(&str, &str)] = match view.focus {
        Focus::QuickSwitcher => &[("type", "filter"), ("↑↓", "choose"), ("Enter", "open"), ("Esc", "close")],
        Focus::Viewer => &[("Esc", "close"), ("O", "open the file where it's kept")],
        Focus::Document => &[("Esc", "close"), ("O", "open file in browser")],
        Focus::Picker if view.status_editor.is_some() => {
            &[("type", "find"), ("←↑↓→", "choose"), ("Enter", "pick emoji"), ("Ctrl+T", "skin tone"), ("Esc", "back")]
        }
        Focus::Picker => &[("type", "find"), ("←↑↓→", "choose"), ("Enter", "react"), ("Ctrl+T", "skin tone"), ("Esc", "close")],
        Focus::Status => &[
            ("type", "status"),
            ("↑↓", "presets"),
            ("Tab", "load"),
            ("Ctrl+E", "emoji"),
            ("Ctrl+S", "save preset"),
            ("Enter", "save"),
            ("Esc", "close"),
        ],
        Focus::ChannelRename => &[("type", "local name"), ("Ctrl+U", "clear"), ("Enter", "save"), ("Esc", "cancel")],
        Focus::ChannelDetails => &[("Esc", "close")],
        Focus::Settings => &[("←→/Tab", "tab"), ("↑↓", "item"), ("Enter", "toggle/run"), ("g", "guide"), ("Esc", "close")],
        Focus::SignIn => &[("b", "browser sign-in"), ("d", "device code"), ("s", "custom app / settings"), ("t", "demo"), ("q", "quit")],
        Focus::Profile => &[("Esc", "close")],
        Focus::Pinned => &[("↑↓", "choose"), ("Enter", "jump to message"), ("Esc", "close")],
        Focus::Reader => &[("↑↓", "move"), ("R", "mark read"), ("Enter", "open"), ("Esc", "close"), ("Shift+Esc", "mark all read"), ("F6", "pane")],
        Focus::Search => &[("Enter", "search, then open"), ("↑↓", "choose"), ("Esc", "close")],
        Focus::Browser => &[("type", "filter"), ("↑↓ PgUp PgDn", "choose"), ("Enter", "open"), ("Alt+Enter", "add/remove"), ("Esc", "close")],
        Focus::Composer | Focus::Thread if editing => {
            &[("Enter", "save"), ("Esc", "cancel edit"), ("Alt+Enter", "new line"), ("Shift+Tab", "messages")]
        }
        Focus::Composer => &[
            ("Enter", "send"),
            ("Alt+Enter", "new line"),
            ("Esc", "mark read"),
            ("Ctrl+K", "jump"),
            ("Alt+Shift+↓", "next unread"),
            ("↑", "edit last"),
            ("Shift+Tab", "messages"),
            ("F6", "pane"),
            ("Ctrl+Q", "quit"),
        ],
        Focus::Timeline => &[
            ("↑↓", "move"),
            ("Enter", "thread"),
            ("+", "react"),
            ("u", "unread"),
            ("e", "edit"),
            ("Del", "delete"),
            ("Esc", "mark read"),
            ("i", "write"),
            ("F6", "pane"),
        ],
        Focus::Sidebar => {
            &[("↑↓", "conversations"), ("Enter", "write"), ("Del", "remove"), ("Ctrl+K", "jump"), ("Ctrl+Shift+L", "channels"), ("F6", "pane")]
        }
        Focus::Thread => {
            &[("Enter", "reply"), ("Esc", "close thread"), ("Alt+Enter", "new line"), ("↑", "edit last"), ("Shift+Tab", "messages"), ("F6", "pane")]
        }
    };
    // Whole hints only, most useful first: a hint cut off mid-word helps no one.
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (k, what) in hints {
        let width = UnicodeWidthStr::width(*k) + UnicodeWidthStr::width(*what) + 1;
        if used + width > usize::from(area.width) {
            break;
        }
        used += width + 3;
        spans.push(Span::styled(*k, Style::new().fg(t.accent)));
        spans.push(Span::styled(format!(" {what}   "), t.dim()));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn frame_block(title: &str, focused: bool, t: &Tokens) -> Block<'static> {
    let block = Block::new().borders(Borders::ALL).border_type(BorderType::Rounded).border_style(Style::new().fg(if focused {
        t.border_focused
    } else {
        t.border
    }));
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(format!(" {title} "), if focused { Style::new().fg(t.border_focused) } else { t.dim() }))
    }
}

/// An author's avatar in messages: this many cells wide, two rows tall (about square), and the
/// columns message text starts after it.
const AVATAR_COLS: u16 = 4;
const AVATAR_INDENT: u16 = AVATAR_COLS + 1;

/// An author's avatar as two rows of four cells: their initials on a block, which their photo
/// covers where the terminal draws pictures.
fn avatar_block(a: &Avatar, t: &Tokens) -> [Span<'static>; 2] {
    let style = t.selection.add_modifier(Modifier::BOLD);
    let letters: String = a.initials.chars().take(2).collect();
    let top = format!(" {letters}{}", " ".repeat(3usize.saturating_sub(letters.width())));
    [Span::styled(top, style), Span::styled(" ".repeat(usize::from(AVATAR_COLS)), style)]
}

/// The picture to draw over an avatar's cells where the terminal draws pictures: their photo
/// once it is here, else the picture of someone with none ([`NO_PHOTO`]).
fn avatar_photo(a: &Avatar, pics: &Pictures) -> Option<String> {
    if !matches!(pics.mode, ImageMode::Kitty | ImageMode::Sixel) {
        return None;
    }
    let photo = a.photo.as_ref().map(ToString::to_string).filter(|p| (pics.get)(p).is_some());
    Some(photo.unwrap_or_else(|| NO_PHOTO.to_string()))
}

/// A person's availability as the colour of its mark.
fn presence_colour(p: Option<Presence>, t: &Tokens) -> Color {
    match p {
        Some(Presence::Available) => t.available,
        Some(Presence::Busy | Presence::DoNotDisturb) => t.error,
        Some(Presence::Away | Presence::BeRightBack) => t.mention,
        _ => t.dim,
    }
}

/// A person's availability as a badge on their photo's corner, as on the desktop.
fn presence_badge(p: Option<Presence>, t: &Tokens) -> Option<Badge> {
    let shape = match p? {
        Presence::Available | Presence::Busy => BadgeShape::Dot,
        Presence::DoNotDisturb => BadgeShape::Bar,
        Presence::Away | Presence::BeRightBack => BadgeShape::Clock,
        Presence::Offline => BadgeShape::Ring,
        Presence::Unknown => return None,
    };
    Some(Badge { shape, colour: pixels(presence_colour(p, t)), ring: pixels(t.sidebar.unwrap_or(Color::Black)) })
}

/// A row's mark: `#` or `+`; for a person, their first initial and availability, which
/// their photo, availability on its corner, covers where the terminal draws pictures. Under a
/// photo (`covered`) the availability mark is left out: a photo narrower than the two cells
/// would show its edge, and the badge says it.
fn row_mark(r: &SidebarRow, style: Style, t: &Tokens, covered: bool) -> Vec<Span<'static>> {
    let mark = if r.selected { style } else { Style::new().fg(presence_colour(r.presence, t)) };
    match &r.avatar {
        Some(a) => {
            let initial: String = a.initials.chars().next().filter(|c| c.to_string().width() == 1).unwrap_or(' ').into();
            let presence = if covered { Span::styled(" ".repeat(r.prefix.width()), style) } else { Span::styled(r.prefix.clone(), mark) };
            vec![Span::styled(initial, t.selection.add_modifier(Modifier::BOLD)), presence]
        }
        None => {
            // "# general": the mark where a person's initial is, one space before the name.
            vec![Span::styled(r.prefix.clone(), if r.selected { style } else { t.dim() })]
        }
    }
}

fn sidebar_badge(r: &SidebarRow) -> String {
    if r.active_call {
        if r.meeting { " [Join]".to_string() } else { " [Call]".to_string() }
    } else if r.mentions > 0 {
        format!(" {} ", r.mentions)
    } else if r.unread > 0 && !r.muted {
        " •".to_string()
    } else if r.has_draft {
        " ✎".to_string()
    } else {
        String::new()
    }
}

fn sidebar(f: &mut Frame, area: Rect, sb: &SidebarView, focused: bool, t: &Tokens, pics: &Pictures) {
    let mut block = Block::new().borders(Borders::RIGHT).border_style(Style::new().fg(if focused { t.border_focused } else { t.border }));
    if let Some(bg) = t.sidebar {
        block = block.style(Style::new().bg(bg));
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    let w = usize::from(inner.width);
    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    // Photos over avatars: the line they are on, and the picture.
    let mut photos: Vec<(usize, String, Option<Badge>)> = Vec::new();
    // What a click on a line runs: `(line, x_offset, width_opt, command, params)`.
    let mut clicks: Vec<(usize, u16, Option<u16>, String, serde_json::Value)> = Vec::new();
    let has_selected = sb.sections.iter().flat_map(|s| &s.rows).any(|r| r.selected);
    clicks.push((lines.len(), 0, None, "nav.quickSwitch".into(), serde_json::json!({})));
    lines.push(Line::styled(truncate("  Jump to…  Ctrl+K", w), t.dim()));
    for s in &sb.shortcuts {
        let mark = if s.selected { "› " } else { "  " };
        let text = if s.new > 0 { format!("{mark}{}  {}", s.label, s.new) } else { format!("{mark}{}", s.label) };
        clicks.push((lines.len(), 0, None, s.command.clone(), s.params.clone()));
        let style = if s.selected {
            t.selection
        } else if s.new > 0 {
            t.bold()
        } else {
            t.dim()
        };
        lines.push(Line::styled(truncate(&text, w), style));
    }
    for s in &sb.sections {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        let arrow = if s.collapsed { "▸" } else { "▾" };
        let mut title = format!("{arrow} {}", s.title);
        if s.collapsed && s.unread > 0 {
            title.push_str(&format!("  {} unread", s.unread));
        }
        let header_line = lines.len();
        clicks.push((header_line, 0, None, "sidebar.toggleSection".into(), serde_json::json!({"section": s.id})));
        if let Some(a) = &s.action {
            let tag = "Find";
            let tag_w = tag.width();
            let title_room = w.saturating_sub(tag_w + 2);
            let shown_title = truncate(&title, title_room);
            let pad = w.saturating_sub(shown_title.width() + tag_w + 1);
            let tag_x = u16::try_from(shown_title.width() + pad).unwrap_or(0);
            clicks.push((header_line, tag_x, Some(u16::try_from(tag_w).unwrap_or(0)), a.command.clone(), a.params.clone()));
            lines.push(Line::from(vec![
                Span::styled(shown_title, t.dim().add_modifier(Modifier::BOLD)),
                Span::raw(" ".repeat(pad)),
                Span::styled(tag, Style::new().fg(t.accent)),
            ]));
        } else {
            lines.push(Line::styled(truncate(&title, w), t.dim().add_modifier(Modifier::BOLD)));
        }
        if let Some(e) = &s.empty {
            lines.push(Line::styled(format!("  {}", truncate(e, w.saturating_sub(2))), t.dim().add_modifier(Modifier::ITALIC)));
        }
        for r in &s.rows {
            // Unread and selection also show as marks, not only as bold or colour (AGENTS.md rule 21).
            let badge = sidebar_badge(r);
            let status_emoji = r.status_emoji.as_deref().map(|e| format!(" {e}")).unwrap_or_default();
            let room = w.saturating_sub(5 + badge.width() + status_emoji.width());
            let label = truncate(&r.label, room);
            let detail_room = room.saturating_sub(label.width() + 2);
            let detail = r.detail.as_deref().filter(|_| detail_room > 4).map(|d| format!("  {}", truncate(d, detail_room))).unwrap_or_default();
            let mut style = if r.unread > 0 && !r.muted {
                t.bold()
            } else if r.muted {
                t.dim()
            } else {
                Style::new()
            };
            if r.selected {
                style = style.patch(t.selection);
                selected_line = lines.len();
            }
            let photo = r.avatar.as_ref().and_then(|a| avatar_photo(a, pics));
            let covered = photo.is_some();
            if let Some(p) = photo {
                photos.push((lines.len(), p, presence_badge(r.presence, t)));
            }
            let row_line = lines.len();
            clicks.push((row_line, 0, None, "nav.select".into(), serde_json::json!({"conversation": r.conversation})));
            let mark = row_mark(r, style, t, covered);
            let marked: usize = mark.iter().map(Span::width).sum();
            let used = 2 + marked + 1 + label.width() + status_emoji.width() + detail.width() + badge.width();
            let pad = " ".repeat(w.saturating_sub(used));
            if r.active_call && r.active_call_can_join && !badge.is_empty() {
                let badge_w = badge.trim_start().width();
                let badge_x = w.saturating_sub(badge_w);
                clicks.push((
                    row_line,
                    u16::try_from(badge_x).unwrap_or(0),
                    Some(u16::try_from(badge_w).unwrap_or(0)),
                    "call.join".into(),
                    serde_json::json!({"conversation": r.conversation}),
                ));
            }
            let mut spans = vec![Span::styled(if r.selected { "› " } else { "  " }, style)];
            spans.extend(mark);
            spans.extend([
                Span::styled(" ", style),
                Span::styled(label, style),
                Span::styled(status_emoji, style),
                Span::styled(detail, if r.selected { style } else { t.dim() }),
                Span::styled(pad, style),
            ]);
            if r.mentions > 0 {
                spans.push(Span::styled(badge, Style::new().fg(t.mention).add_modifier(Modifier::REVERSED | Modifier::BOLD)));
            } else if !badge.is_empty() {
                spans.push(Span::styled(badge, t.bold()));
            }
            lines.push(Line::from(spans));
        }
    }
    if let Some(status) = &sb.status {
        lines.push(Line::raw(""));
        lines.push(Line::styled(truncate(status, w), t.dim().add_modifier(Modifier::ITALIC)));
    }
    let h = usize::from(inner.height);
    let most = lines.len().saturating_sub(h);
    let follow = selected_line.saturating_sub(h.saturating_sub(3)).min(most);
    // Where the wheel left it, unless the selection moved out of view.
    let start = match pics.mouse.scroll.sidebar {
        Some(top) if !(pics.mouse.scroll.follow.sidebar && has_selected && !(top..top + h).contains(&selected_line)) => top.min(most),
        _ => follow,
    };
    pics.mouse.room.borrow_mut().sidebar = (start, most);
    pics.mouse.scrolls(inner, Pane::Sidebar);
    let hovered_line = pics.mouse.scroll.hover.and_then(|(hx, hy)| {
        (hx >= inner.x && hx < inner.x + inner.width && hy >= inner.y && hy < inner.y + inner.height).then(|| start + usize::from(hy - inner.y))
    });
    let clickable_lines: std::collections::HashSet<usize> = clicks.iter().map(|(l, _, _, _, _)| *l).collect();
    for (line, x_off, width_opt, command, params) in clicks.into_iter().filter(|(line, _, _, _, _)| (start..start + h).contains(line)) {
        let y = inner.y + u16::try_from(line - start).unwrap_or(0);
        let x = inner.x.saturating_add(x_off);
        let width = width_opt.unwrap_or_else(|| inner.width.saturating_sub(x_off));
        pics.mouse.run(Rect { x, y, width, height: 1 }, &command, params);
    }
    let visible: Vec<Line> = lines
        .into_iter()
        .enumerate()
        .skip(start)
        .take(h)
        .map(|(idx, line)| {
            if hovered_line == Some(idx) && clickable_lines.contains(&idx) && !(has_selected && idx == selected_line) {
                line.patch_style(t.hover)
            } else {
                line
            }
        })
        .collect();
    f.render_widget(Paragraph::new(visible), inner);
    let placements = photos.into_iter().filter(|(line, _, _)| (start..start + h).contains(line)).map(|(line, id, badge)| Placement {
        id,
        x: inner.x + 2,
        y: inner.y + u16::try_from(line - start).unwrap_or(0),
        cols: 2,
        rows: 1,
        skip: 0,
        total: 1,
        badge,
    });
    pics.placements.borrow_mut().extend(placements);
}

/// Lines of one message. A two-cell gutter carries the marks: `▌` for the selected message, `▎`
/// for one that mentions me.
/// A body in the engine's markup as styled lines `w` cells wide: bold, italic, struck and code
/// runs, mentions, links (underlined), quotes and code blocks behind a bar. Each line comes with
/// its links: from and to which column (from the body's left), and the address.
fn body_lines(body: &str, w: usize, base: Style, names: &[String], t: &Tokens) -> Vec<BodyLine> {
    use hallway_engine::markup::{LineKind, inline, lines};
    let mut out = Vec::new();
    for (kind, text) in lines(body) {
        match kind {
            LineKind::Fence => {}
            LineKind::Rule => {
                out.push((vec![Span::styled("────────", t.dim())], Vec::new()));
            }
            LineKind::Code => {
                for l in wrap(text, w.saturating_sub(2)) {
                    out.push((vec![Span::styled("│ ", t.dim()), Span::styled(l, base.fg(t.accent))], Vec::new()));
                }
            }
            LineKind::Heading(_) | LineKind::Quote | LineKind::Plain => {
                let quote = kind == LineKind::Quote;
                let heading = matches!(kind, LineKind::Heading(_));
                let (indent, style) = if quote {
                    (2, base.patch(t.dim()).add_modifier(Modifier::ITALIC))
                } else if heading {
                    (0, base.add_modifier(Modifier::BOLD))
                } else {
                    (0, base)
                };
                for row in wrap_runs(&inline(text, names), w.saturating_sub(indent)) {
                    let mut spans = if quote { vec![Span::styled("│ ", t.dim())] } else { Vec::new() };
                    let mut links = Vec::new();
                    let mut x = indent;
                    for run in row {
                        let width = run.text.width();
                        if let Some(url) = run.link.as_deref().filter(|u| u.starts_with("https://")) {
                            links.push((u16::try_from(x).unwrap_or(u16::MAX), u16::try_from(x + width).unwrap_or(u16::MAX), url.to_string()));
                        }
                        x += width;
                        spans.push(Span::styled(run.text.clone(), run_style(&run, style, t)));
                    }
                    out.push((spans, links));
                }
            }
        }
    }
    out
}

/// A line of a body, and its links: from and to which column, and the address.
type BodyLine = (Vec<Span<'static>>, Vec<(u16, u16, String)>);

/// `m`'s text, `w` cells wide, after `out`'s lines: a click on a link opens it; elsewhere on
/// its line it selects the message.
fn push_body(m: &MessageRow, w: usize, t: &Tokens, out: &mut Vec<Vec<Span<'static>>>, taps: &mut Taps) {
    let style = if m.pending { t.dim() } else { Style::new() };
    for (spans, links) in body_lines(&m.body, w, style, &m.mentions, t) {
        if !links.is_empty() {
            let mut line_taps = whole("timeline.select", serde_json::json!({"message": m.id}));
            let x = 2 + AVATAR_INDENT;
            line_taps.extend(links.into_iter().map(|(from, to, url)| (x + from, x + to, "link.open", serde_json::json!({"url": url}), false)));
            taps.push((out.len(), line_taps));
        }
        out.push(spans);
    }
}

/// How a run of a body is drawn over `style`.
fn run_style(run: &hallway_engine::markup::Run, style: Style, t: &Tokens) -> Style {
    let mut s = style;
    if run.bold {
        s = s.add_modifier(Modifier::BOLD);
    }
    if run.italic {
        s = s.add_modifier(Modifier::ITALIC);
    }
    if run.strike {
        s = s.add_modifier(Modifier::CROSSED_OUT);
    }
    if run.code {
        s = s.fg(t.accent);
    }
    if run.mention {
        s = s.fg(t.mention).add_modifier(Modifier::BOLD);
    }
    // Underlined as well as coloured, so a link isn't told by colour alone.
    if run.link.as_deref().is_some_and(|u| u.starts_with("https://")) {
        s = if run.mention { s.add_modifier(Modifier::UNDERLINED) } else { s.fg(t.accent).add_modifier(Modifier::UNDERLINED) };
    }
    s
}

/// The selected message's buttons (add a reaction, reply, edit, mark unread, delete), as on the
/// desktop: at the right of its author line where they fit, else on a line of their own.
fn push_actions(m: &MessageRow, hovered: bool, w: usize, t: &Tokens, out: &mut Vec<Vec<Span<'static>>>, taps: &mut Taps) {
    if (!m.selected && !hovered) || m.actions.is_empty() {
        return;
    }
    let mut strip: Vec<Span<'static>> = Vec::new();
    let mut places: Vec<(usize, usize, &hallway_engine::MessageAction)> = Vec::new();
    let mut x = 0;
    for (i, a) in m.actions.iter().enumerate() {
        if i > 0 {
            strip.push(Span::styled(" · ", t.dim()));
            x += 3;
        }
        let label = a.label.clone();
        let lw = label.width();
        places.push((x, x + lw, a));
        strip.push(Span::styled(label, Style::new().fg(t.accent)));
        x += lw;
    }
    let width = x;
    let author: usize = out.first().map_or(0, |l| l.iter().map(Span::width).sum());
    let (line, start) = if !m.continuation && author + 2 + width <= w {
        let start = w - width;
        if let Some(first) = out.first_mut() {
            first.push(Span::raw(" ".repeat(start - author)));
            first.extend(strip);
        }
        (0, start)
    } else {
        out.push(strip);
        (out.len() - 1, 0)
    };
    let left = 2 + AVATAR_INDENT;
    let mut line_taps = whole("timeline.select", serde_json::json!({"message": m.id}));
    for (from, to, a) in places {
        let at = |c: usize| left + u16::try_from(start + c).unwrap_or(u16::MAX);
        line_taps.push((at(from), at(to), command_name(&a.command), a.params.clone(), false));
    }
    taps.push((line, line_taps));
}

/// A message action's command as the tap list keeps commands (it holds them for the frame).
fn command_name(command: &str) -> &'static str {
    match command {
        "react.pick" => "react.pick",
        "thread.open" => "thread.open",
        "chat.edit" => "chat.edit",
        "chat.markUnread" => "chat.markUnread",
        "chat.delete" => "chat.delete",
        _ => "timeline.select",
    }
}

/// "(edited)" and "Saving…": on the author line, or after the text of a message under another.
fn state_spans(m: &MessageRow, t: &Tokens) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if m.edited {
        spans.push(Span::styled(" (edited)", t.dim()));
    }
    if let Some(c) = &m.change {
        spans.push(Span::styled(format!("  {c}"), t.dim()));
    }
    spans
}

/// A picture drawn in a message: the line it starts on, its id, its size in cells, and the
/// column it starts at.
type Mark = (usize, String, u16, u16, u16);

/// What clicking part of a line runs: from and to which column, the command, its parameters,
/// and whether it is the right button's.
type Tap = (u16, u16, &'static str, serde_json::Value, bool);

/// A line's taps, by the line; a line with none selects its message.
type Taps = Vec<(usize, Vec<Tap>)>;

/// The whole line runs `command`.
fn whole(command: &'static str, params: serde_json::Value) -> Vec<Tap> {
    vec![(0, u16::MAX, command, params, false)]
}

/// A picture's lines over columns `from..to`: a click shows it big; a right-click opens its file.
fn picture_taps_range(image: &hallway_engine::ImageView, from: u16, to: u16) -> Vec<Tap> {
    let mut taps = vec![(from, to, "image.open", serde_json::json!({"image": image.id}), false)];
    if let Some(url) = &image.link {
        taps.push((from, to, "link.open", serde_json::json!({"url": url}), true));
    }
    taps
}

/// A picture's whole line (text description or file link).
fn picture_taps(image: &hallway_engine::ImageView) -> Vec<Tap> {
    picture_taps_range(image, 0, u16::MAX)
}

/// Default 16:9 size (in pixels) reserved for a loading picture in graphical modes when the
/// sender did not give dimensions, matching the desktop placeholder aspect ratio.
const PLACEHOLDER_PIXELS: (u32, u32) = (480, 270);

/// A framed placeholder box of `cols` × `rows` cells while an inline picture is loading, so the
/// timeline does not jump when its pixels arrive.
fn loading_box(label: &str, cols: u16, rows: u16, t: &Tokens) -> Vec<Vec<Span<'static>>> {
    let style = t.dim();
    let cols = usize::from(cols.max(1));
    let rows = usize::from(rows.max(1));
    if rows < 3 || cols < 4 {
        let mut lines = Vec::with_capacity(rows);
        lines.push(vec![Span::styled(truncate(label, cols), style)]);
        for _ in 1..rows {
            lines.push(Vec::new());
        }
        return lines;
    }
    let inner = cols - 2;
    let mid = rows / 2;
    let text = truncate(label, inner);
    let pad = inner.saturating_sub(text.width());
    let left_pad = pad / 2;
    let right_pad = pad - left_pad;
    let mut lines = Vec::with_capacity(rows);
    lines.push(vec![Span::styled(format!("┌{}┐", "─".repeat(inner)), style)]);
    for row in 1..rows - 1 {
        if row == mid {
            lines.push(vec![Span::styled(format!("│{}{text}{}│", " ".repeat(left_pad), " ".repeat(right_pad)), style)]);
        } else {
            lines.push(vec![Span::styled(format!("│{}│", " ".repeat(inner)), style)]);
        }
    }
    lines.push(vec![Span::styled(format!("└{}┘", "─".repeat(inner)), style)]);
    lines
}

/// One picture in a message: drawn where the terminal can, a box of the same size while it loads
/// (so nothing jumps), else one line in words (omitted for document previews, where the file's
/// own line already names it).
fn push_picture(
    image: &hallway_engine::ImageView,
    w: usize,
    t: &Tokens,
    pics: &Pictures,
    out: &mut Vec<Vec<Span<'static>>>,
    marks: &mut Vec<Mark>,
    taps: &mut Taps,
) {
    let pixels = match (pics.mode, &image.state) {
        (ImageMode::Text, _) => None,
        (_, hallway_engine::ImageState::Ready { .. }) => (pics.get)(image.id.as_str()),
        _ => None,
    };
    if image.preview && pixels.is_none() {
        return;
    }
    let room = u16::try_from(w).unwrap_or(u16::MAX);
    let left = 2 + AVATAR_INDENT;
    match pixels {
        Some(p) => {
            let (cols, rows) =
                if image.preview { cells_for_preview(p.width, p.height, room, pics.cell) } else { cells_for(p.width, p.height, room, pics.cell) };
            marks.push((out.len(), image.id.to_string(), cols, rows, left));
            let row_taps = picture_taps_range(image, left, left.saturating_add(cols));
            for row in 0..usize::from(rows) {
                taps.push((out.len() + row, row_taps.clone()));
            }
            out.extend(blocks(&p, cols, rows, [0, 0, 0]).into_iter().map(|l| l.spans));
        }
        None if pics.mode != ImageMode::Text && matches!(image.state, hallway_engine::ImageState::Loading) => {
            let (pw, ph) = image.width.zip(image.height).unwrap_or(PLACEHOLDER_PIXELS);
            let (cols, rows) = cells_for(pw, ph, room, pics.cell);
            let row_taps = picture_taps_range(image, left, left.saturating_add(cols));
            for row in 0..usize::from(rows) {
                taps.push((out.len() + row, row_taps.clone()));
            }
            out.extend(loading_box(&format!("[{}]", image.label()), cols, rows, t));
        }
        None => {
            taps.push((out.len(), picture_taps(image)));
            out.push(vec![Span::styled(truncate(&format!("[{}]", image.label()), w), t.dim())]);
        }
    }
}

/// Output buffers accumulated while laying out one message's lines.
struct MessageOut<'a> {
    out: &'a mut Vec<Vec<Span<'static>>>,
    marks: &'a mut Vec<Mark>,
    taps: &'a mut Taps,
}

fn push_attachments(m: &MessageRow, w: usize, t: &Tokens, pics: &Pictures, dst: &mut MessageOut<'_>) {
    use serde_json::json;
    for a in &m.attachments {
        match a {
            hallway_model::Attachment::File { name, url, size } => {
                // A document's first page right above its own file line.
                if let Some(preview) = m.images.iter().find(|i| i.preview && i.link.as_ref() == Some(url)) {
                    push_picture(preview, w, t, pics, dst.out, dst.marks, dst.taps);
                }
                // A picture's file shows the picture, as clicking the picture does.
                let tap = match m.images.iter().find(|i| !i.preview && i.link.as_ref() == Some(url)) {
                    Some(image) => picture_taps(image),
                    None => whole("link.open", json!({"url": url})),
                };
                dst.taps.push((dst.out.len(), tap));
                let hint = if m.selected { "  o opens" } else { "" };
                let size_text = size.map(|b| format!(" · {}", hallway_model::format_bytes(b))).unwrap_or_default();
                let mut spans = vec![
                    Span::styled("▤ ", Style::new().fg(t.accent)),
                    Span::styled(truncate(name, w.saturating_sub(12 + size_text.len())), t.bold()),
                ];
                if !size_text.is_empty() {
                    spans.push(Span::styled(size_text, t.dim()));
                }
                spans.push(Span::styled(hint, t.dim()));
                dst.out.push(spans);
            }
            hallway_model::Attachment::Card { title, text, actions } => {
                if let Some(title) = title {
                    dst.out.push(vec![Span::styled("┃ ", Style::new().fg(t.accent)), Span::styled(truncate(title, w.saturating_sub(2)), t.bold())]);
                }
                for (spans, links) in body_lines(text, w.saturating_sub(2), Style::new(), &[], t) {
                    if !links.is_empty() {
                        let mut line_taps = whole("timeline.select", json!({"message": m.id}));
                        let x = 2 + AVATAR_INDENT + 2;
                        line_taps.extend(links.into_iter().map(|(from, to, url)| (x + from, x + to, "link.open", json!({"url": url}), false)));
                        dst.taps.push((dst.out.len(), line_taps));
                    }
                    let mut row = vec![Span::styled("┃ ", Style::new().fg(t.accent))];
                    row.extend(spans);
                    dst.out.push(row);
                }
                for (i, act) in actions.iter().enumerate() {
                    dst.taps.push((dst.out.len(), whole("link.open", json!({"url": act.url}))));
                    let key = if m.selected && i == 0 { "  o opens" } else { "" };
                    dst.out.push(vec![
                        Span::styled("┃ ↗ ", Style::new().fg(t.accent)),
                        Span::styled(truncate(&act.title, w.saturating_sub(14)), Style::new().fg(t.accent)),
                        Span::styled(key, t.dim()),
                    ]);
                }
            }
        }
    }
}

fn push_previews(m: &MessageRow, w: usize, t: &Tokens, pics: &Pictures, dst: &mut MessageOut<'_>) {
    use serde_json::json;
    for p in &m.previews {
        if let Some(img) = &p.image {
            push_picture(img, w, t, pics, dst.out, dst.marks, dst.taps);
        }
        dst.taps.push((dst.out.len(), whole("link.open", json!({"url": p.url}))));
        dst.out.push(vec![Span::styled("┃ ", Style::new().fg(t.accent)), Span::styled(truncate(&p.title, w.saturating_sub(2)), t.bold())]);
        let meta = match (&p.subtitle, &p.site) {
            (Some(sub), Some(site)) => Some(format!("{sub} · {site}")),
            (Some(sub), None) => Some(sub.clone()),
            (None, Some(site)) => Some(site.clone()),
            (None, None) => None,
        };
        if let Some(meta) = meta {
            for l in wrap(&meta, w.saturating_sub(2)) {
                dst.out.push(vec![Span::styled("┃ ", Style::new().fg(t.accent)), Span::styled(l, t.dim())]);
            }
        }
    }
}

fn message_lines(m: &MessageRow, width: usize, t: &Tokens, pics: &Pictures, marks: &mut Vec<Mark>, taps: &mut Taps) -> Vec<Line<'static>> {
    use serde_json::json;
    if let Some(ev) = &m.call_event {
        let mut spans = vec![Span::raw("  "), Span::styled("▶ ", Style::new().fg(t.accent)), Span::styled(ev.text.clone(), t.bold())];
        if let Some(detail) = &ev.detail {
            spans.push(Span::styled(format!(" · {detail}"), t.dim()));
        }
        spans.push(Span::styled(format!("  {}", m.time), t.dim()));
        if let (Some(label), Some(url)) = (&ev.action_label, &ev.action_url) {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(format!("[{label}]"), Style::new().fg(t.accent).add_modifier(Modifier::UNDERLINED)));
            taps.push((0, whole("link.open", json!({"url": url}))));
        }
        return vec![Line::from(spans)];
    }
    let mut out: Vec<Vec<Span<'static>>> = Vec::new();
    // Text starts right of the avatar (two rows tall, beside the name and the first line).
    let w = width.saturating_sub(2 + usize::from(AVATAR_INDENT));
    if !m.continuation {
        let mut spans = vec![Span::styled(m.author.clone(), t.bold())];
        if let Some(emoji) = &m.author_status_emoji {
            spans.push(Span::raw(format!(" {emoji}")));
        }
        spans.push(Span::styled(format!("  {}", m.time), t.dim()));
        if let Some(photo) = avatar_photo(&m.avatar, pics) {
            // After the two-cell gutter every line starts with.
            marks.push((0, photo, AVATAR_COLS, 2, 2));
        }
        spans.extend(state_spans(m, t));
        out.push(spans);
    }
    if let Some(q) = &m.quote {
        out.push(vec![Span::styled(format!("│ {}", truncate(q, w.saturating_sub(2))), t.dim().add_modifier(Modifier::ITALIC))]);
    }
    push_body(m, w, t, &mut out, taps);
    // A message under the one before it has no author line to carry these: they follow its text.
    if m.continuation
        && let Some(last) = out.last_mut()
    {
        last.extend(state_spans(m, t));
    }
    for image in m.images.iter().filter(|i| !i.preview) {
        push_picture(image, w, t, pics, &mut out, marks, taps);
    }
    if let Some(card) = &m.meeting_card {
        taps.push((out.len(), whole("meeting.join", json!({"message": m.id}))));
        let key = if m.selected { "  [Join meeting · j]" } else { "  [Join meeting]" };
        out.push(vec![
            Span::styled(format!("▶ {} ", truncate(&card.subject, w.saturating_sub(24))), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
            Span::styled(key, Style::new().fg(t.accent)),
        ]);
    } else if m.meeting.is_some() {
        taps.push((out.len(), whole("meeting.join", json!({"message": m.id}))));
        let key = if m.selected { "  j joins" } else { "" };
        out.push(vec![Span::styled("▶ Meeting", Style::new().fg(t.accent).add_modifier(Modifier::BOLD)), Span::styled(key, t.dim())]);
    }
    {
        let mut dst = MessageOut { out: &mut out, marks, taps };
        push_attachments(m, w, t, pics, &mut dst);
        push_previews(m, w, t, pics, &mut dst);
    }
    if let Some(reason) = &m.failed {
        out.push(vec![Span::styled(format!("! Not sent: {reason}"), Style::new().fg(t.error))]);
        // As buttons, as on the desktop; the keys work once it is selected.
        let keys = if m.selected { "  (r, x)" } else { "" };
        taps.push((
            out.len(),
            vec![
                (2 + AVATAR_INDENT, 12 + AVATAR_INDENT, "chat.retry", json!({"message": m.id}), false),
                (15 + AVATAR_INDENT, 22 + AVATAR_INDENT, "chat.discard", json!({"message": m.id}), false),
            ],
        ));
        out.push(vec![
            Span::styled("Send again", Style::new().fg(t.accent)),
            Span::styled(" · ", t.dim()),
            Span::styled("Discard", Style::new().fg(t.accent)),
            Span::styled(keys, t.dim()),
        ]);
    } else if m.pending {
        out.push(vec![Span::styled("sending…", t.dim())]);
    }
    if !m.reactions.is_empty() {
        let mut spans = Vec::new();
        let mut line_taps = Vec::new();
        // After the two-cell gutter and the avatar's column.
        let mut x = 2u16 + AVATAR_INDENT;
        for r in &m.reactions {
            let s = if r.mine { Style::new().fg(t.accent).add_modifier(Modifier::BOLD) } else { t.dim() };
            // The organisation's own emoji go by name here (a click says why it can't be added).
            let s = if r.custom { s.add_modifier(Modifier::ITALIC) } else { s };
            let text = format!("{} {}", r.display_emoji(), r.count);
            let w = u16::try_from(text.width()).unwrap_or(0);
            line_taps.push((x, x + w, "chat.react", json!({"message": m.id, "emoji": r.emoji, "useTone": !r.mine}), false));
            x += w + 2;
            spans.push(Span::styled(text, s));
            spans.push(Span::raw("  "));
        }
        taps.push((out.len(), line_taps));
        out.push(spans);
    }
    if let Some(th) = &m.thread {
        // The time comes before the names, so a narrow column cuts names first.
        let text = format!("↳ {} · last {} · {}", th.label, th.last_reply, th.people.join(", "));
        taps.push((out.len(), whole("thread.open", json!({"message": m.id}))));
        out.push(vec![Span::styled(truncate(&text, w), Style::new().fg(t.accent))]);
    }
    let hovered = !m.selected && pics.mouse.scroll.hovered_message.as_deref() == Some(m.id.as_str());
    push_actions(m, hovered, w, t, &mut out, taps);
    let gutter = if m.selected {
        Span::styled("▌ ", Style::new().fg(t.accent))
    } else if m.mentions_me {
        Span::styled("▎ ", Style::new().fg(t.mention))
    } else {
        Span::raw("  ")
    };
    // The avatar beside the first two lines (a message of one line gets a second for it).
    if !m.continuation && out.len() < 2 {
        out.push(Vec::new());
    }
    let face = (!m.continuation).then(|| avatar_block(&m.avatar, t));
    out.into_iter()
        .enumerate()
        .map(|(i, mut spans)| {
            let side = match (&face, i) {
                (Some(f), 0 | 1) => f[i].clone(),
                _ => Span::raw(" ".repeat(usize::from(AVATAR_COLS))),
            };
            spans.splice(0..0, [gutter.clone(), side, Span::raw(" ")]);
            let line = Line::from(spans);
            if m.selected {
                line.patch_style(t.selection)
            } else if hovered {
                line.patch_style(t.hover)
            } else {
                line
            }
        })
        .collect()
}

fn divider(label: &str, width: usize, style: Style) -> Line<'static> {
    let side = width.saturating_sub(label.width() + 2) / 2;
    Line::styled(format!("{} {label} {}", "─".repeat(side), "─".repeat(side)), style)
}

/// Where a pane of messages is scrolled: lines up from its newest, and whether to bring the
/// selected message into view (it moved since the last frame).
#[derive(Clone, Copy)]
struct At {
    up: usize,
    follow: bool,
}

/// A pane of messages as drawn: its lines, pictures, what clicks on its lines run (row, from
/// and to column, command, parameters), and where it is scrolled (lines up, the most up).
struct Drawn {
    lines: Vec<Line<'static>>,
    placements: Vec<Placement>,
    taps: Vec<(u16, Tap)>,
    messages: Vec<(u16, u16, String)>,
    room: (usize, usize),
    total: usize,
}

/// Rows as lines, `height` of them: scrolled `at.up` lines up from the newest, keeping the
/// selected message in view when it moved. Pictures that show are recorded as placements, and
/// clicks as taps, relative to the first line.
fn rows_lines(rows: &[TimelineRow], width: usize, height: usize, t: &Tokens, pics: &Pictures, at: At) -> Drawn {
    use serde_json::json;
    let mut lines: Vec<Line> = Vec::new();
    let mut marks: Vec<Mark> = Vec::new();
    let mut taps: Vec<(usize, Vec<Tap>)> = Vec::new();
    let mut msg_spans: Vec<(usize, usize, String)> = Vec::new();
    let mut selected: Option<(usize, usize)> = None;
    for r in rows {
        match r {
            TimelineRow::Day { label, new } => lines.push(divider(label, width, if *new { Style::new().fg(t.new_line) } else { t.dim() })),
            TimelineRow::New { label } => lines.push(divider(label, width, Style::new().fg(t.new_line))),
            TimelineRow::Message(m) => {
                if !m.continuation && !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                let start = lines.len();
                let mut own = Vec::new();
                let mut own_taps = Vec::new();
                let message = message_lines(m, width, t, pics, &mut own, &mut own_taps);
                // A line without taps of its own selects the message.
                for i in 0..message.len() {
                    let line_taps = own_taps.iter().find(|(l, _)| *l == i).map(|(_, x)| x.clone());
                    taps.push((start + i, line_taps.unwrap_or_else(|| whole("timeline.select", json!({"message": m.id})))));
                }
                lines.extend(message);
                msg_spans.push((start, lines.len(), m.id.to_string()));
                marks.extend(own.into_iter().map(|(l, id, c, r, x)| (start + l, id, c, r, x)));
                if m.selected {
                    selected = Some((start, lines.len()));
                }
            }
        }
    }
    let most = lines.len().saturating_sub(height);
    let mut end = lines.len() - at.up.min(most);
    if at.follow
        && let Some((s, e)) = selected
        && (e > end || s < end.saturating_sub(height))
    {
        end = (s + height).min(lines.len()).max(e.min(lines.len()));
    }
    let start = end.saturating_sub(height);
    let placements = marks
        .into_iter()
        .filter_map(|(line, id, cols, total, x)| {
            let first = line.max(start);
            let last = (line + usize::from(total)).min(end);
            (first < last).then(|| Placement {
                id,
                x,
                y: u16::try_from(first - start).unwrap_or(0),
                cols,
                rows: u16::try_from(last - first).unwrap_or(0),
                skip: u16::try_from(first - line).unwrap_or(0),
                total,
                badge: None,
            })
        })
        .collect();
    let taps = taps
        .into_iter()
        .filter(|(line, _)| (start..end).contains(line))
        .flat_map(|(line, line_taps)| {
            let y = u16::try_from(line - start).unwrap_or(0);
            line_taps.into_iter().map(move |tap| (y, tap))
        })
        .collect();
    let messages = msg_spans
        .into_iter()
        .filter_map(|(s, e, id)| {
            let first = s.max(start);
            let last = e.min(end);
            (first < last).then(|| (u16::try_from(first - start).unwrap_or(0), u16::try_from(last - first).unwrap_or(0), id))
        })
        .collect();
    let total = lines.len();
    let up = total - end;
    Drawn { lines: lines.into_iter().skip(start).take(end - start).collect(), placements, taps, messages, room: (up, most), total }
}

/// Placements relative to `area`, recorded on screen.
fn place(pics: &Pictures, area: Rect, placements: Vec<Placement>) {
    pics.placements.borrow_mut().extend(placements.into_iter().map(|p| Placement { x: area.x + p.x, y: area.y + p.y, ..p }));
}

/// A message box. A click in it puts the keyboard there (`pane`); one on the line saying an edit
/// or a reply is under way cancels it, as the desktop's Cancel does.
fn composer(f: &mut Frame, area: Rect, c: &ComposerView, t: &Tokens, pics: &Pictures, pane: &str) {
    let block = frame_block(if c.focused { "Write" } else { "" }, c.focused, t);
    let inner = block.inner(area);
    f.render_widget(block, area);
    pics.mouse.run(area, "focus.set", serde_json::json!({"pane": pane}));
    let w = usize::from(inner.width);
    let mut lines = Vec::new();
    let row = |n: usize| Rect { y: inner.y + u16::try_from(n).unwrap_or(0), height: 1, ..inner };
    if c.editing {
        pics.mouse.run(row(lines.len()), "composer.cancelEdit", serde_json::json!({}));
        lines.push(Line::styled(truncate("✎ Editing your message (Enter saves, Esc cancels)", w), t.dim().add_modifier(Modifier::ITALIC)));
    }
    if let Some(q) = &c.quoting {
        pics.mouse.run(row(lines.len()), "composer.cancelQuote", serde_json::json!({}));
        lines.push(Line::styled(truncate(&format!("↪ {q}  (Esc cancels)"), w), t.dim().add_modifier(Modifier::ITALIC)));
    }
    if !c.attachments.is_empty() {
        let names: Vec<String> = c.attachments.iter().map(|a| format!("{} ({})", a.name, a.size)).collect();
        lines.push(Line::styled(truncate(&format!("Attached: {}", names.join(", ")), w), t.dim()));
    }
    if !c.can_send {
        lines.push(Line::styled(truncate(c.reason.as_deref().unwrap_or(""), w), Style::new().fg(t.error)));
    } else if c.draft.is_empty() {
        let cursor = if c.focused { "▏" } else { "" };
        lines.push(Line::from(vec![Span::raw(cursor), Span::styled(c.target.clone(), t.dim())]));
    } else {
        let shown = if c.focused {
            let mut at = c.cursor.min(c.draft.len());
            while at > 0 && !c.draft.is_char_boundary(at) {
                at -= 1;
            }
            format!("{}▏{}", &c.draft[..at], &c.draft[at..])
        } else {
            c.draft.clone()
        };
        let wrapped = wrap(&shown, w.saturating_sub(1));
        let below = usize::from(c.hint.is_some())
            + usize::from(!c.suggestions.is_empty() || !c.mention_suggestions.is_empty() || !c.channel_suggestions.is_empty());
        let keep = usize::from(inner.height).saturating_sub(lines.len() + below).max(1);
        let skip = wrapped.len().saturating_sub(keep);
        lines.extend(wrapped.into_iter().skip(skip).map(|line| draft_line(&line, &c.mentions, t)));
    }
    if let Some(h) = &c.hint {
        lines.push(Line::styled(truncate(h, w), t.dim()));
    }
    if !c.suggestions.is_empty() {
        let y = row(lines.len());
        lines.push(suggestions(&c.suggestions, y, t, pics));
    } else if !c.mention_suggestions.is_empty() {
        let y = row(lines.len());
        lines.push(mention_suggestions(&c.mention_suggestions, y, t, pics));
    } else if !c.channel_suggestions.is_empty() {
        let y = row(lines.len());
        lines.push(channel_suggestions(&c.channel_suggestions, y, t, pics));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// A line of the composer's draft, highlighting accepted `@mentions` and `#channels` without hiding
/// markup markers.
fn draft_line(line: &str, mentions: &[String], t: &Tokens) -> Line<'static> {
    if mentions.is_empty() {
        return Line::raw(line.to_string());
    }
    let mention_style = Style::new().fg(t.mention).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.find(['@', '#']) {
        let sigil = rest.as_bytes()[pos] as char;
        let before = &rest[..pos];
        let after = &rest[pos + 1..];
        let boundary = before.chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let matched = boundary
            .then(|| {
                mentions
                    .iter()
                    .filter_map(|m| if sigil == '#' { m.strip_prefix('#') } else { (!m.starts_with('#')).then_some(m.as_str()) })
                    .filter(|m| !m.is_empty() && after.starts_with(m))
                    .max_by_key(|m| m.len())
            })
            .flatten();
        if let Some(name) = matched {
            if !before.is_empty() {
                spans.push(Span::raw(before.to_string()));
            }
            spans.push(Span::styled(format!("{sigil}{name}"), mention_style));
            rest = &after[name.len()..];
        } else {
            spans.push(Span::raw(rest[..pos + 1].to_string()));
            rest = after;
        }
    }
    if !rest.is_empty() {
        spans.push(Span::raw(rest.to_string()));
    }
    Line::from(spans)
}

/// The emoji suggested for the `:name` being typed, on one line: each takes its place on a click.
fn suggestions(list: &[hallway_engine::EmojiSuggestion], row: Rect, t: &Tokens, pics: &Pictures) -> Line<'static> {
    let mut spans = vec![Span::styled("Tab ", t.dim())];
    let mut x = row.x + 4;
    for (i, s) in list.iter().enumerate() {
        let text = format!(" {} {} ", s.emoji, s.code);
        let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
        if x + width > row.x + row.width {
            break;
        }
        pics.mouse.run(Rect { x, width, ..row }, "composer.complete", serde_json::json!({"index": i}));
        spans.push(Span::styled(text, if s.selected { t.selection } else { Style::new() }));
        x += width;
    }
    Line::from(spans)
}

/// People suggested for the `@name` being typed, on one line: each takes its place on a click.
fn mention_suggestions(list: &[hallway_engine::MentionSuggestion], row: Rect, t: &Tokens, pics: &Pictures) -> Line<'static> {
    let mut spans = vec![Span::styled("Tab ", t.dim())];
    let mut x = row.x + 4;
    for (i, s) in list.iter().enumerate() {
        let text = format!(" @{} ", s.name);
        let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
        if x + width > row.x + row.width {
            break;
        }
        pics.mouse.run(Rect { x, width, ..row }, "composer.complete", serde_json::json!({"index": i}));
        spans.push(Span::styled(text, if s.selected { t.selection } else { Style::new() }));
        x += width;
    }
    Line::from(spans)
}

/// Channels suggested for the `#name` being typed, on one line: each takes its place on a click.
fn channel_suggestions(list: &[hallway_engine::ChannelSuggestion], row: Rect, t: &Tokens, pics: &Pictures) -> Line<'static> {
    let mut spans = vec![Span::styled("Tab ", t.dim())];
    let mut x = row.x + 4;
    for (i, s) in list.iter().enumerate() {
        let text = if s.notify { format!(" #{} (notify) ", s.name) } else { format!(" #{} ", s.name) };
        let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
        if x + width > row.x + row.width {
            break;
        }
        pics.mouse.run(Rect { x, width, ..row }, "composer.complete", serde_json::json!({"index": i}));
        spans.push(Span::styled(text, if s.selected { t.selection } else { Style::new() }));
        x += width;
    }
    Line::from(spans)
}

fn composer_height(c: &ComposerView) -> u16 {
    let extra = u16::from(c.quoting.is_some())
        + u16::from(!c.attachments.is_empty())
        + u16::from(c.hint.is_some())
        + u16::from(c.editing)
        + u16::from(!c.suggestions.is_empty() || !c.mention_suggestions.is_empty() || !c.channel_suggestions.is_empty());
    3 + extra
}

fn header(f: &mut Frame, area: Rect, title: &str, subtitle: Option<&str>, t: &Tokens) {
    let w = usize::from(area.width);
    let mut lines = vec![Line::styled(truncate(title, w), t.bold())];
    if let Some(s) = subtitle {
        lines.push(Line::styled(truncate(s, w), t.dim()));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn conversation(f: &mut Frame, area: Rect, tl: &TimelineView, c: &ComposerView, t: &Tokens, pics: &Pictures) {
    let area = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
    let [head, msgs, comp] = Layout::vertical([Constraint::Length(3), Constraint::Min(1), Constraint::Length(composer_height(c))]).areas(area);
    let mut subtitle = match (&tl.subtitle, &tl.meeting, &tl.active_call) {
        (_, _, Some(ac)) => Some(if ac.can_join { format!("{} · j joins", ac.label) } else { ac.label.clone() }),
        (Some(s), Some(_), None) => Some(format!("{s} · meeting chat: j joins")),
        (None, Some(_), None) => Some("Meeting chat: j joins".to_string()),
        (s, None, None) => s.clone(),
    };
    if tl.muted {
        subtitle = Some(match subtitle {
            Some(s) => format!("{s} · muted"),
            None => "Muted".to_string(),
        });
    }
    if tl.pinned_count > 0 {
        let pin = format!("Pinned ({})", tl.pinned_count);
        subtitle = Some(match subtitle {
            Some(s) => format!("{s} · {pin}"),
            None => pin,
        });
    }
    let call_lbl = (head.width > 36 && !tl.call_label.is_empty() && tl.can_call).then(|| format!("[{}]", tl.call_label));
    let meet_lbl = (head.width > 36 && tl.can_meet).then(|| "[Meet]".to_string());
    let mut right_spans = Vec::new();
    let mut total_w: u16 = 0;
    if let Some(ref c) = call_lbl {
        total_w += u16::try_from(c.width()).unwrap_or(0);
        right_spans.push(Span::styled(c.clone(), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
    }
    if let Some(ref m) = meet_lbl {
        if !right_spans.is_empty() {
            right_spans.push(Span::raw(" "));
            total_w += 1;
        }
        total_w += u16::try_from(m.width()).unwrap_or(0);
        right_spans.push(Span::styled(m.clone(), t.dim()));
    }
    let title = if total_w > 0 { truncate(&tl.title, usize::from(head.width.saturating_sub(total_w + 2))) } else { tl.title.clone() };
    header(f, head, &title, subtitle.as_deref(), t);
    // Right-aligned clickable Call / Meet buttons in the header row when room allows.
    if !right_spans.is_empty() {
        let start_x = head.x + head.width.saturating_sub(total_w);
        f.render_widget(Paragraph::new(Line::from(right_spans)).alignment(Alignment::Right), Rect { y: head.y, height: 1, ..head });
        let mut bx = start_x;
        if let Some(ref c) = call_lbl {
            let cw = u16::try_from(c.width()).unwrap_or(0);
            pics.mouse.run(Rect { x: bx, y: head.y, width: cw, height: 1 }, "call.start", serde_json::json!({"conversation": tl.conversation}));
            bx += cw + 1;
        }
        if let Some(ref m) = meet_lbl {
            let mw = u16::try_from(m.width()).unwrap_or(0);
            pics.mouse.run(Rect { x: bx, y: head.y, width: mw, height: 1 }, "meeting.create", serde_json::json!({"conversation": tl.conversation}));
        }
    }
    if tl.meeting.is_some() || tl.active_call.as_ref().is_some_and(|a| a.can_join) {
        pics.mouse.run(Rect { y: head.y + 1, height: 1, ..head }, "meeting.join", serde_json::json!({"conversation": tl.conversation}));
    } else if tl.pinned_count > 0 {
        pics.mouse.run(Rect { y: head.y + 1, height: 1, ..head }, "pinned.open", serde_json::json!({"conversation": tl.conversation}));
    } else if !tl.is_chat {
        pics.mouse.run(Rect { y: head.y + 1, height: 1, ..head }, "channel.details", serde_json::json!({"conversation": tl.conversation}));
    }
    if tl.loading {
        f.render_widget(Paragraph::new(Line::styled("Loading…", t.dim())).alignment(Alignment::Center), msgs);
    } else if let Some(e) = &tl.empty {
        f.render_widget(Paragraph::new(Line::styled(e.clone(), t.dim())).alignment(Alignment::Center), msgs);
    } else {
        let unseen = pics.mouse.scroll.unseen_below;
        let show_bar = unseen > 0 && pics.mouse.scroll.timeline > 0 && msgs.height > 2;
        let (list_area, bar_area) = if show_bar {
            let [list, bar] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(msgs);
            (list, Some(bar))
        } else {
            (msgs, None)
        };
        let at = At { up: pics.mouse.scroll.timeline, follow: pics.mouse.scroll.follow.timeline };
        let drawn = rows_lines(&tl.rows, usize::from(list_area.width), usize::from(list_area.height), t, pics, at);
        {
            let mut room = pics.mouse.room.borrow_mut();
            room.timeline = drawn.room;
            room.timeline_total = drawn.total;
        }
        show_drawn(f, pics, list_area, drawn, Pane::Timeline);
        if let Some(bar) = bar_area {
            let label = if unseen == 1 {
                " 1 new message below · click to jump ".to_string()
            } else {
                format!(" {unseen} new messages below · click to jump ")
            };
            f.render_widget(
                Paragraph::new(Line::styled(label, Style::new().fg(t.accent).add_modifier(Modifier::REVERSED | Modifier::BOLD)))
                    .alignment(Alignment::Center),
                bar,
            );
            pics.mouse.jump_bottom(bar);
        }
    }
    composer(f, comp, c, t, pics, "composer");
}

/// The reader in the main pane: a heading, then each conversation's unread messages (or each
/// thread) under a line naming it, with Mark read and Open beside it. The current one is
/// marked and kept in view; the wheel moves between them.
fn reader(f: &mut Frame, area: Rect, r: &hallway_engine::ReaderView, focused: bool, t: &Tokens, pics: &Pictures) {
    use serde_json::json;
    let area = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
    let [head, body] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
    let drafts = r.kind == hallway_engine::ReaderKind::Drafts;
    let keys = if drafts {
        "↑↓ move · R discard · Enter open · Esc close · Shift+Esc discard all"
    } else {
        "↑↓ move · R mark read · Enter open · Esc close · Shift+Esc all read"
    };
    header(f, head, &r.title, Some(r.note.as_deref().map_or(keys.to_string(), |n| format!("{keys} · {n}")).as_str()), t);
    pics.mouse.scrolls(body, Pane::List("reader.move"));
    if let Some(e) = &r.empty {
        f.render_widget(Paragraph::new(Line::styled(e.clone(), t.dim())).alignment(Alignment::Center), body);
        return;
    }
    let w = usize::from(body.width);
    // Every block's lines, one after another; where each starts, and what clicks do there.
    let mut lines: Vec<Line> = Vec::new();
    let mut placements: Vec<Placement> = Vec::new();
    let mut taps: Vec<(usize, u16, u16, &'static str, serde_json::Value)> = Vec::new();
    let mut current = 0usize;
    let clear_word = if drafts { "Discard" } else { "Mark read" };
    let clear_w = u16::try_from(clear_word.width()).unwrap_or(0);
    for (i, b) in r.blocks.iter().enumerate() {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        let top = lines.len();
        if b.selected {
            current = top;
        }
        let buttons = format!("  {clear_word}  Open ");
        let bw = u16::try_from(buttons.width()).unwrap_or(0);
        let mark = if b.selected { "▌ " } else { "  " };
        let title = truncate(&format!("{}  {}", b.title, b.detail), w.saturating_sub(usize::from(bw) + 2));
        let pad = w.saturating_sub(2 + title.width() + usize::from(bw));
        let style = if b.selected && focused { t.selection.add_modifier(Modifier::BOLD) } else { t.bold() };
        lines.push(Line::from(vec![
            Span::styled(mark, Style::new().fg(t.accent)),
            Span::styled(title, style),
            Span::raw(" ".repeat(pad)),
            Span::styled("  ", Style::new()),
            Span::styled(clear_word, Style::new().fg(t.accent)),
            Span::raw("  "),
            Span::styled("Open", Style::new().fg(t.accent)),
            Span::raw(" "),
        ]));
        let x0 = body.width.saturating_sub(bw) + 2;
        taps.push((top, x0, x0 + clear_w, "reader.markRead", json!({"index": i})));
        taps.push((top, x0 + clear_w + 2, x0 + clear_w + 6, "reader.go", json!({"index": i})));
        if let Some(draft) = &b.draft {
            for line in draft.lines() {
                let text = format!("  {}", truncate(line, w.saturating_sub(2)));
                let y = lines.len();
                lines.push(Line::raw(text));
                taps.push((y, 0, body.width, "reader.go", json!({"index": i})));
            }
            continue;
        }
        if b.loading && b.rows.is_empty() {
            lines.push(Line::styled("  Loading…", t.dim()));
            continue;
        }
        // The messages as in a conversation; links and pictures open directly, else a click opens
        // the conversation there.
        let drawn = rows_lines(&b.rows, w, usize::MAX / 4, t, pics, At { up: 0, follow: false });
        let start = lines.len();
        for (y, (from, to, cmd, params, right)) in drawn.taps {
            if right {
                continue;
            }
            if cmd == "link.open" || cmd == "image.open" {
                let mut params = params;
                if cmd == "image.open"
                    && let Some(obj) = params.as_object_mut()
                {
                    obj.entry("conversation").or_insert_with(|| json!(b.conversation));
                }
                taps.push((start + usize::from(y), from, to, cmd, params));
            } else {
                taps.push((start + usize::from(y), 0, u16::MAX, "reader.go", json!({"index": i})));
            }
        }
        placements.extend(drawn.placements.into_iter().map(|p| Placement { y: p.y + u16::try_from(start).unwrap_or(0), ..p }));
        lines.extend(drawn.lines);
    }
    // Keep the current one's heading near the top.
    let h = usize::from(body.height);
    let first = current.saturating_sub(1).min(lines.len().saturating_sub(h));
    let end = (first + h).min(lines.len());
    f.render_widget(Paragraph::new(lines[first..end].to_vec()), body);
    for (line, from, to, command, params) in taps.into_iter().filter(|(l, ..)| (first..end).contains(l)) {
        let y = body.y + u16::try_from(line - first).unwrap_or(0);
        let x = body.x.saturating_add(from).min(body.x + body.width);
        let width = to.min(body.width).saturating_sub(from.min(body.width));
        pics.mouse.run(Rect { x, y, width, height: 1 }, command, params);
    }
    let shown = placements.into_iter().filter_map(|p| {
        let top = usize::from(p.y);
        let bottom = top + usize::from(p.rows);
        (top >= first && bottom <= end).then(|| Placement { y: u16::try_from(top - first).unwrap_or(0), ..p })
    });
    place(pics, body, shown.collect());
}

/// A pane of messages on screen: its lines, pictures, and what the mouse can do there.
fn show_drawn(f: &mut Frame, pics: &Pictures, area: Rect, drawn: Drawn, pane: Pane) {
    f.render_widget(Paragraph::new(drawn.lines), area);
    place(pics, area, drawn.placements);
    pics.mouse.scrolls(area, pane);
    for (y, h, id) in drawn.messages {
        pics.mouse.message_row(Rect { x: area.x, y: area.y + y, width: area.width, height: h }, id);
    }
    for (y, (from, to, command, params, right)) in drawn.taps {
        let x = area.x.saturating_add(from).min(area.x + area.width);
        let width = to.min(area.width).saturating_sub(from.min(area.width));
        let at = Rect { x, y: area.y + y, width, height: 1 };
        if right {
            pics.mouse.context(at, command, params);
        } else {
            pics.mouse.run(at, command, params);
        }
    }
}

fn thread(f: &mut Frame, area: Rect, th: &ThreadView, focused: bool, t: &Tokens, pics: &Pictures) {
    let block = Block::new().borders(Borders::LEFT).border_style(Style::new().fg(if focused { t.border_focused } else { t.border }));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
    let [head, msgs, comp] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(1), Constraint::Length(composer_height(&th.composer))]).areas(inner);
    header(f, head, &th.title, Some(&th.subtitle), t);
    // A button, as on the desktop.
    let close = "Close ✕";
    let cw = u16::try_from(close.width()).unwrap_or(0);
    if head.width > cw + 10 {
        let at = Rect { x: head.x + head.width - cw, y: head.y, width: cw, height: 1 };
        f.render_widget(Paragraph::new(Line::styled(close, Style::new().fg(t.accent))), at);
        pics.mouse.run(at, "thread.close", serde_json::json!({}));
    }
    let mut rows = vec![TimelineRow::Message(Box::new(MessageRow { thread: None, ..th.root.clone() }))];
    let replies = th.replies.iter().filter(|r| matches!(r, TimelineRow::Message(_))).count();
    let label = match replies {
        0 => "No replies yet".to_string(),
        1 => "1 reply".to_string(),
        n => format!("{n} replies"),
    };
    rows.push(TimelineRow::Day { label, new: false });
    rows.extend(th.replies.iter().filter(|r| !matches!(r, TimelineRow::Day { .. })).cloned());
    let at = At { up: pics.mouse.scroll.thread, follow: pics.mouse.scroll.follow.thread };
    let drawn = rows_lines(&rows, usize::from(msgs.width), usize::from(msgs.height), t, pics, at);
    pics.mouse.room.borrow_mut().thread = drawn.room;
    show_drawn(f, pics, msgs, drawn, Pane::Thread);
    composer(f, comp, &th.composer, t, pics, "thread");
}

/// Search over the screen: the query, how to narrow it, then two lines per result.
fn search_panel(f: &mut Frame, area: Rect, sv: &hallway_engine::SearchView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(100);
    let h = area.height.saturating_sub(4);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    pics.mouse.scrolls(rect, Pane::List("search.move"));
    let block = frame_block(&sv.placeholder, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut head = vec![
        Line::from(vec![Span::styled("> ", Style::new().fg(t.accent)), Span::raw(sv.query.clone()), Span::raw("▏")]),
        Line::styled(truncate(&sv.hint, iw), t.dim()),
    ];
    if let Some(n) = &sv.note {
        head.push(Line::styled(truncate(n, iw), Style::new().fg(t.mention)));
    }
    if sv.loading {
        head.push(Line::styled("Searching…", t.dim()));
    }
    if let Some(e) = &sv.empty {
        head.push(Line::styled(e.clone(), t.dim()));
    }
    head.push(Line::raw(""));
    let room = usize::from(inner.height).saturating_sub(head.len()) / 2;
    let selected = sv.results.iter().position(|r| r.selected).unwrap_or(0);
    let skip = selected.saturating_sub(room.saturating_sub(1));
    let mut lines = head;
    for (i, r) in sv.results.iter().enumerate().skip(skip).take(room) {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        pics.mouse.run(Rect { y, height: 2, ..inner }, "search.accept", serde_json::json!({"index": i}));
        let base = if r.selected { t.selection } else { Style::new() };
        let top = format!("{}  {} · {}", r.place, r.author, r.when);
        lines.push(Line::from(vec![
            Span::styled(if r.selected { "› " } else { "  " }, base),
            Span::styled(truncate(&top, iw.saturating_sub(2)), base.add_modifier(Modifier::BOLD)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  ", base),
            Span::styled(truncate(&r.text, iw.saturating_sub(2)), if r.selected { base } else { t.dim() }),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

fn switcher(f: &mut Frame, area: Rect, sw: &QuickSwitcherView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(64);
    // Room for the results, a heading for each group, and the line of groups.
    let h = area.height.saturating_sub(4).min(20);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    pics.mouse.scrolls(rect, Pane::List("quickSwitch.move"));
    let block = frame_block(&sw.placeholder, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut lines = vec![Line::from(vec![Span::styled("> ", Style::new().fg(t.accent)), Span::raw(sw.query.clone()), Span::raw("▏")])];
    if !sw.picked.is_empty() {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        let names: String = sw.picked.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
        let start = if sw.picked.len() > 1 { "[Start group chat]" } else { "[Start chat]" };
        let prefix = "To: ";
        let avail = iw.saturating_sub(prefix.width() + start.width() + 2);
        let shown = truncate(&names, avail);
        let start_x = inner.x + u16::try_from(prefix.width() + shown.width() + 2).unwrap_or(0);
        pics.mouse.run(
            Rect { x: start_x, y, width: u16::try_from(start.width()).unwrap_or(0), height: 1 },
            "quickSwitch.startChat",
            serde_json::json!({}),
        );
        lines.push(Line::from(vec![
            Span::styled(prefix, t.dim()),
            Span::raw(shown),
            Span::raw("  "),
            Span::styled(start, Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
        ]));
    } else if sw.groups.is_empty() {
        lines.push(Line::raw(""));
    } else {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        lines.push(group_strip(&sw.groups, inner, y, "quickSwitch.group", t, pics));
    }
    if let Some(e) = &sw.empty {
        lines.push(Line::styled(e.clone(), t.dim()));
    }
    for (i, r) in sw.results.iter().enumerate() {
        if let Some(g) = &r.group {
            lines.push(Line::styled(truncate(g, iw), t.dim().add_modifier(Modifier::BOLD)));
        }
        if lines.len() < usize::from(inner.height) {
            let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
            pics.mouse.run(Rect { y, height: 1, ..inner }, "quickSwitch.accept", serde_json::json!({"index": i}));
        }
        let base = if r.unread > 0 { t.bold() } else { Style::new() };
        let style = if r.selected { base.patch(t.selection) } else { base };
        let badge = if r.mentions > 0 { format!(" {} ", r.mentions) } else { String::new() };
        let label = truncate(&r.label, iw.saturating_sub(6 + badge.width()));
        let detail_room = iw.saturating_sub(4 + label.width() + badge.width() + 2);
        let detail = r.detail.as_deref().filter(|_| detail_room > 4).map(|d| format!("  {}", truncate(d, detail_room))).unwrap_or_default();
        let used = 2 + r.prefix.width() + 1 + label.width() + detail.width() + badge.width();
        let mut spans = vec![
            Span::styled(format!(" {} ", r.prefix), style),
            Span::styled(label, style),
            Span::styled(detail, if r.selected { style } else { t.dim() }),
            Span::styled(" ".repeat(iw.saturating_sub(used)), style),
        ];
        if !badge.is_empty() {
            spans.push(Span::styled(badge, Style::new().fg(t.mention).add_modifier(Modifier::REVERSED | Modifier::BOLD)));
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

/// The groups of results in a line, "People 1 · Group chats 4 · Tab jumps", the one the cursor
/// is in marked; a click on one jumps there (`command` with its index).
fn group_strip(groups: &[hallway_engine::ResultGroup], inner: Rect, y: u16, command: &str, t: &Tokens, pics: &Pictures) -> Line<'static> {
    let mut spans = Vec::new();
    let mut x = inner.x;
    for (i, g) in groups.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", t.dim()));
            x += 3;
        }
        let text = format!("{} {}", g.label, g.count);
        let w = u16::try_from(text.width()).unwrap_or(0);
        if x + w <= inner.x + inner.width {
            pics.mouse.run(Rect { x, y, width: w, height: 1 }, command, serde_json::json!({"index": i}));
        }
        x += w;
        // The current one in reverse, and bold: not colour alone (AGENTS.md rule 21).
        spans.push(Span::styled(
            text,
            if g.current { Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD) } else { Style::new().fg(t.accent) },
        ));
    }
    spans.push(Span::styled("  Tab jumps", t.dim()));
    Line::from(spans)
}

fn browser(f: &mut Frame, area: Rect, b: &BrowserView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(4).min(72);
    let h = area.height.saturating_sub(4);
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    pics.mouse.scrolls(rect, Pane::List("browse.move"));
    let block = frame_block(&b.title, true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width);
    let mut lines = vec![
        Line::from(vec![Span::styled("> ", Style::new().fg(t.accent)), Span::raw(b.query.clone()), Span::raw("▏")]),
        Line::styled(truncate(&[b.position.as_str(), b.note.as_deref().unwrap_or("")].join("  "), iw), t.dim()),
    ];
    if let Some(e) = &b.empty {
        lines.push(Line::styled(e.clone(), t.dim()));
    }
    if !b.groups.is_empty() {
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        lines.push(group_strip(&b.groups, inner, y, "browse.group", t, pics));
    }
    // The view holds a window around the cursor; show the part of it that fits, cursor inside
    // (a group's heading takes a line of its own).
    let headings = b.rows.iter().filter(|r| r.group.is_some()).count();
    let footer = usize::from(b.older.is_some());
    let room = usize::from(inner.height).saturating_sub(lines.len() + headings.min(2) + footer);
    let at = b.rows.iter().position(|r| r.selected).unwrap_or(0);
    let first = at.saturating_sub(room / 2).min(b.rows.len().saturating_sub(room));
    for (i, r) in b.rows.iter().enumerate().skip(first).take(room) {
        if let Some(g) = &r.group {
            lines.push(Line::styled(truncate(g, iw), t.dim().add_modifier(Modifier::BOLD)));
        }
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        // The row opens; its mark (✓ in the sidebar) adds or removes it, as the desktop's button.
        let index = b.start + i;
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        pics.mouse.run(Rect { y, height: 1, ..inner }, "browse.accept", serde_json::json!({"index": index}));
        if r.thread.is_none() && r.person.is_none() {
            pics.mouse.run(Rect { y, height: 1, width: 2, ..inner }, "browse.toggle", serde_json::json!({"index": index}));
        }
        let base = if r.unread { t.bold() } else { Style::new() };
        let style = if r.selected { base.patch(t.selection) } else { base };
        let mark = if r.in_sidebar { "✓ " } else { "  " };
        if b.kind.chat_like() {
            // One line a chat: who, when, then the newest message.
            let when = r.when.clone().map(|w| format!("  {w}")).unwrap_or_default();
            let label = truncate(&r.label, (iw / 3).max(8));
            let used = 2 + r.prefix.width() + 1 + label.width() + when.width();
            let rest = r.preview.clone().or(r.detail.clone()).map(|p| format!("  {}", truncate(&p, iw.saturating_sub(used + 3)))).unwrap_or_default();
            let pad = iw.saturating_sub(used + rest.width());
            lines.push(Line::from(vec![
                Span::styled(mark, if r.selected { style } else { Style::new().fg(t.accent) }),
                Span::styled(format!("{} ", r.prefix), if r.selected { style } else { t.dim() }),
                Span::styled(label, style),
                Span::styled(when, if r.selected { style } else { t.dim() }),
                Span::styled(rest, if r.selected { style } else { t.dim() }),
                Span::styled(" ".repeat(pad), style),
            ]));
            continue;
        }
        let label = truncate(&r.label, iw.saturating_sub(6));
        let detail_room = iw.saturating_sub(4 + label.width() + 2);
        let detail = r.detail.as_deref().filter(|_| detail_room > 4).map(|d| format!("  {}", truncate(d, detail_room))).unwrap_or_default();
        let used = 2 + 2 + label.width() + detail.width();
        lines.push(Line::from(vec![
            Span::styled(mark, if r.selected { style } else { Style::new().fg(t.accent) }),
            Span::styled("# ", if r.selected { style } else { t.dim() }),
            Span::styled(label, style),
            Span::styled(detail, if r.selected { style } else { t.dim() }),
            Span::styled(" ".repeat(iw.saturating_sub(used)), style),
        ]));
    }
    // Older chats: a click (or ↓ at the end) looks further back.
    if let Some(older) = &b.older {
        let y = inner.y + inner.height.saturating_sub(1);
        while lines.len() + 1 < usize::from(inner.height) {
            lines.push(Line::raw(""));
        }
        pics.mouse.run(Rect { y, height: 1, ..inner }, "browse.older", serde_json::json!({}));
        lines.push(Line::styled(truncate(older, iw), Style::new().fg(t.accent)));
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}

/// Compact 5-column account switcher rail on the far left when multiple accounts exist.
fn account_rail(f: &mut Frame, area: Rect, view: &View, t: &Tokens, pics: &Pictures) {
    let block = Block::new().borders(Borders::RIGHT).border_style(t.dim()).style(t.sidebar.map(|bg| Style::new().bg(bg)).unwrap_or_default());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, prof) in view.account.profiles.iter().enumerate() {
        let active = prof.id == view.account.active_profile;
        let words: Vec<&str> = prof.label.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let mono: String = match words.as_slice() {
            [] => "A".into(),
            [only] => only.chars().take(2).flat_map(char::to_uppercase).take(2).collect(),
            [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).flat_map(char::to_uppercase).take(2).collect(),
        };
        let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
        if y < inner.bottom() {
            pics.mouse.run(Rect { y, height: 1, ..inner }, "account.switch", serde_json::json!({"profile": prof.id}));
        }
        let style = if active { t.selection.add_modifier(Modifier::BOLD) } else { Style::new() };
        lines.push(Line::styled(format!(" {mono:<2} "), style));
        if idx < 9 {
            lines.push(Line::styled(format!(" ^{} ", idx + 1), t.dim()));
        }
        lines.push(Line::raw(""));
    }
    let plus_y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
    if plus_y < inner.bottom() {
        pics.mouse.run(Rect { y: plus_y, height: 1, ..inner }, "settings.open", serde_json::json!({"tab": "account", "addAccount": true}));
    }
    lines.push(Line::styled(" [+] ", t.dim()));
    f.render_widget(Paragraph::new(lines), inner);
}

/// Welcome / Sign-In screen in the terminal app.
fn sign_in_screen(f: &mut Frame, area: Rect, view: &View, t: &Tokens, pics: &Pictures) {
    let w = area.width.min(76).max(32.min(area.width));
    let h = area.height.min(22).max(10.min(area.height));
    let rect = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    let block = frame_block("Hallway — Sign in", true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width).max(1);
    let account = &view.account;
    let active = account.profiles.iter().find(|p| p.id == account.active_profile).or_else(|| account.profiles.first());

    let mut lines = vec![
        Line::styled("Welcome to Hallway", Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
        Line::styled("Fast, keyboard-first Microsoft Teams via official Microsoft Graph.", t.dim()),
        Line::raw(""),
    ];
    if let Some(prof) = active {
        let reg = if prof.is_custom_app() {
            format!("Registration: Custom ({}) · tenant {}", prof.effective_client_id(), prof.effective_tenant())
        } else {
            format!("Registration: Built-in Hallway app · tenant {}", prof.effective_tenant())
        };
        lines.push(Line::styled(truncate(&format!("Profile: {}", prof.label), iw), Style::new().add_modifier(Modifier::BOLD)));
        lines.push(Line::styled(truncate(&reg, iw), t.dim()));
        lines.push(Line::raw(""));
    }
    if let Some(err) = &account.error {
        for chunk in wrap(err, iw) {
            lines.push(Line::styled(chunk, Style::new().fg(t.error)));
        }
        lines.push(Line::raw(""));
    }
    match &account.mode {
        hallway_engine::AccountMode::SigningInBrowser { url, .. } => {
            lines.push(Line::styled("Waiting for sign-in in your browser…", Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
            if let Some(u) = url {
                for chunk in wrap(u, iw) {
                    lines.push(Line::styled(chunk, t.dim()));
                }
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled("[c / Esc] Cancel sign-in", Style::new().fg(t.error)));
        }
        hallway_engine::AccountMode::SigningInDeviceCode { user_code, verification_uri, message, .. } => {
            lines.push(Line::styled("Sign in with device code", Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
            if let Some(code) = user_code {
                let uri = verification_uri.as_deref().unwrap_or("https://microsoft.com/devicelogin");
                if let Some(m) = message {
                    for chunk in wrap(m, iw) {
                        lines.push(Line::styled(chunk, t.dim()));
                    }
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(vec![
                    Span::styled("Code: ", t.dim()),
                    Span::styled(code.clone(), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("   at {uri}"), t.dim()),
                ]));
            } else {
                lines.push(Line::styled("Requesting a device code from Microsoft…", t.dim()));
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled("[c / Esc] Cancel sign-in", Style::new().fg(t.error)));
        }
        _ => {
            let add_btn = |lines: &mut Vec<Line<'static>>, label: &str, cmd: &str, params: serde_json::Value| {
                let y = inner.y + u16::try_from(lines.len()).unwrap_or(0);
                if y < inner.bottom() {
                    pics.mouse.run(Rect { y, height: 1, ..inner }, cmd, params);
                }
                lines.push(Line::styled(label.to_string(), Style::new().fg(t.accent)));
            };
            add_btn(&mut lines, "[b / Enter] Sign in with Microsoft (browser)", "account.signIn", serde_json::json!({"method": "browser"}));
            add_btn(&mut lines, "[d]         Sign in with device code", "account.signIn", serde_json::json!({"method": "deviceCode"}));
            add_btn(
                &mut lines,
                "[s]         Custom app registration & settings",
                "settings.open",
                serde_json::json!({"tab": "account", "guide": true}),
            );
            add_btn(&mut lines, "[t]         Try demo workspace (busy-org)", "account.tryDemo", serde_json::json!({}));
            lines.push(Line::styled("[q]         Quit", t.dim()));
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// Tabbed Settings overlay in the terminal app (`settings.open`).
fn settings_overlay(f: &mut Frame, area: Rect, view: &View, s: &hallway_engine::SettingsView, t: &Tokens, pics: &Pictures) -> Rect {
    let w = area.width.saturating_sub(6).min(96).max(40.min(area.width));
    let h = area.height.saturating_sub(4).min(28).max(12.min(area.height));
    let rect = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    f.render_widget(Clear, rect);
    pics.mouse.cover(rect);
    let block = frame_block("Settings  (Ctrl+,)", true, t);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    let iw = usize::from(inner.width).max(1);

    let mut lines: Vec<Line<'static>> = Vec::new();
    // Tab strip.
    let mut tab_spans: Vec<Span<'static>> = Vec::new();
    let mut x = inner.x;
    for (idx, (id, label)) in s.tabs.iter().enumerate() {
        let active = s.tab.id() == *id;
        let text = format!(" {}:{} ", idx + 1, label);
        let tw = u16::try_from(text.width()).unwrap_or(8);
        pics.mouse.run(Rect { x, y: inner.y, width: tw, height: 1 }, "settings.setTab", serde_json::json!({"tab": id}));
        tab_spans.push(Span::styled(text, if active { t.selection.add_modifier(Modifier::BOLD) } else { t.dim() }));
        x = x.saturating_add(tw + 1);
        tab_spans.push(Span::raw(" "));
    }
    lines.push(Line::from(tab_spans));
    lines.push(Line::styled("─".repeat(iw), t.dim()));

    let row = |lines: &mut Vec<Line<'static>>, idx: usize, text: String| {
        let sel = s.cursor == idx;
        let style = if sel { t.selection } else { Style::new() };
        let prefix = if sel { "▸ " } else { "  " };
        let padded = format!("{prefix}{}", truncate(&text, iw.saturating_sub(2)));
        let pad = iw.saturating_sub(padded.width());
        lines.push(Line::styled(format!("{padded}{}", " ".repeat(pad)), style));
    };

    match s.tab {
        hallway_engine::SettingsTab::Account => {
            if let Some(pid) = &s.confirm_sign_out {
                lines.push(Line::styled(
                    format!("Confirm sign out of `{pid}`? Press Enter to confirm, Esc to cancel."),
                    Style::new().fg(t.error).add_modifier(Modifier::BOLD),
                ));
                lines.push(Line::raw(""));
            }
            if let Some(pid) = &s.confirm_remove {
                lines.push(Line::styled(
                    format!("Confirm removing profile `{pid}`? Press Enter to confirm, Esc to cancel."),
                    Style::new().fg(t.error).add_modifier(Modifier::BOLD),
                ));
                lines.push(Line::raw(""));
            }
            row(&mut lines, 0, "Sign in with browser".into());
            row(&mut lines, 1, "Sign in with device code".into());
            row(&mut lines, 2, "Sign out of active account".into());
            row(
                &mut lines,
                3,
                if s.show_guide { "Hide Entra app registration guide [g]".into() } else { "Show Entra app registration guide [g]".into() },
            );
            lines.push(Line::raw(""));
            lines.push(Line::styled("Configured account profiles (Enter switches):", t.dim()));
            for (i, p) in view.account.profiles.iter().enumerate() {
                let mark = if p.id == view.account.active_profile { "*" } else { " " };
                let state = if p.signed_in {
                    p.user_name.as_deref().map_or_else(|| "signed in".to_string(), |u| format!("signed in as {u}"))
                } else {
                    "not signed in".to_string()
                };
                let app = if p.is_custom_app() { "custom app" } else { "built-in app" };
                row(&mut lines, 4 + i, format!("[{mark}] {} ({state} · {app} · tenant {})", p.label, p.effective_tenant()));
            }
            if s.show_guide {
                lines.push(Line::raw(""));
                lines.push(Line::styled("Custom Microsoft Entra App Registration:", Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
                lines.push(Line::styled("1. Entra admin center -> App registrations -> New registration.", t.dim()));
                lines.push(Line::styled(
                    format!("2. Authentication -> Mobile & desktop -> Redirect URI: {} + Allow public client flows.", s.redirect_uri),
                    t.dim(),
                ));
                lines.push(Line::styled("3. API permissions -> Microsoft Graph (Delegated); admin consent for ChannelMessage.Read.All.", t.dim()));
                lines.push(Line::styled("4. Set client_id in config.toml under [[accounts.profiles]] or via Desktop Settings -> Account.", t.dim()));
            }
        }
        hallway_engine::SettingsTab::Appearance => {
            row(&mut lines, 0, format!("[{}] Normalize channel names (#channel-slug)", if s.slug_names { "x" } else { " " }));
            row(&mut lines, 1, format!("[{}] Convert typed emoticons (:), <3) into emoji", if s.emoticons { "x" } else { " " }));
            row(&mut lines, 2, format!("Emoji skin tone: {} (Enter cycles)", s.skin_tone));
            row(&mut lines, 3, format!("[{}] Theme: Auto (terminal default)", if view.appearance.theme.is_none() { "*" } else { " " }));
            for (i, theme) in view.appearance.themes.iter().enumerate() {
                let on = view.appearance.theme.as_deref() == Some(theme.id);
                row(&mut lines, 4 + i, format!("[{}] Theme: {}", if on { "*" } else { " " }, theme.label));
            }
        }
        hallway_engine::SettingsTab::Notifications => {
            let p = &view.notifications.prefs;
            row(&mut lines, 0, format!("[{}] Enable notifications", if p.enabled { "x" } else { " " }));
            row(&mut lines, 1, format!("[{}] Direct messages", if p.direct { "x" } else { " " }));
            row(&mut lines, 2, format!("[{}] @Mentions", if p.mentions { "x" } else { " " }));
            row(&mut lines, 3, format!("[{}] Show message preview", if p.preview { "x" } else { " " }));
            row(&mut lines, 4, format!("[{}] Play sound", if p.sound { "x" } else { " " }));
        }
        hallway_engine::SettingsTab::Time => {
            let hours = match view.time.chosen.hours {
                None => "Auto",
                Some(hallway_engine::time::Hours::H12) => "12-hour",
                Some(hallway_engine::time::Hours::H24) => "24-hour",
            };
            let dates = match view.time.chosen.dates {
                None => "Auto",
                Some(hallway_engine::time::Dates::MonthDay) => "Month Day",
                Some(hallway_engine::time::Dates::DayMonth) => "Day Month",
            };
            row(&mut lines, 0, format!("Clock format: {hours} (Enter cycles)"));
            row(&mut lines, 1, format!("Date order:   {dates} (Enter cycles)"));
            row(&mut lines, 2, format!("Time zone:    {} (Enter resets to Auto)", view.time.zone));
        }
        hallway_engine::SettingsTab::Privacy => {
            row(&mut lines, 0, format!("[{}] External https:// link previews", if s.external_previews { "x" } else { " " }));
            row(&mut lines, 1, format!("[{}] Keep private local offline cache", if view.account.keep_saved { "x" } else { " " }));
            row(&mut lines, 2, "Clear local offline cache now".into());
            if let Some(dir) = &view.account.cache_dir {
                lines.push(Line::raw(""));
                lines.push(Line::styled(truncate(&format!("Cache folder: {dir}"), iw), t.dim()));
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled(truncate("Privacy & data deletion: github.com/CoreyKaylor/hallway/blob/main/PRIVACY.md", iw), t.dim()));
        }
    }

    let max_lines = usize::from(inner.height);
    if lines.len() > max_lines {
        lines.truncate(max_lines);
    }
    f.render_widget(Paragraph::new(lines), inner);
    rect
}
