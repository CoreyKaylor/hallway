//! The view, drawn. Clicks become commands (collected in `Actions`); nothing here changes state.

use egui::{Align, Color32, Frame, Layout, Margin, RichText, Role, ScrollArea, Sense, Stroke, Ui, WidgetInfo};
use hallway_engine::{
    BrowserView, ComposerView, Focus, MessageRow, Presence, QuickSwitcherView, SidebarSection, ThreadView, TimelineRow, TimelineView, View,
};
use serde_json::{Value, json};

use crate::Theme;
use crate::markup::layout;

/// Commands the person asked for with the pointer this frame.
pub type Actions = Vec<(String, Value)>;

/// Where the uploaded pictures are kept for drawing: image id to texture and size.
pub(crate) const PICTURES: &str = "hallway-pictures";
pub(crate) type Pictures = std::sync::Arc<std::collections::HashMap<String, (egui::TextureId, egui::Vec2)>>;

/// Widest and tallest a picture is drawn in a message, in points.
const PICTURE_MAX: egui::Vec2 = egui::vec2(360.0, 280.0);
/// A file's preview: a page small enough to tell files apart, not to read.
const PREVIEW_MAX: egui::Vec2 = egui::vec2(200.0, 200.0);
/// A link preview's banner/thumbnail: wide enough for OpenGraph banners while staying compact.
const LINK_PREVIEW_MAX: egui::Vec2 = egui::vec2(280.0, 160.0);

/// Every message the view shows (timeline, thread and reader).
pub(crate) fn messages_of(view: &View) -> Vec<&MessageRow> {
    let mut out: Vec<&MessageRow> = view.timeline.iter().flat_map(|t| &t.rows).filter_map(only).collect();
    if let Some(t) = &view.thread {
        out.push(&t.root);
        out.extend(t.replies.iter().filter_map(only));
    }
    if let Some(r) = &view.reader {
        out.extend(r.blocks.iter().flat_map(|b| &b.rows).filter_map(only));
    }
    out
}

fn only(r: &TimelineRow) -> Option<&MessageRow> {
    if let TimelineRow::Message(m) = r { Some(m) } else { None }
}

/// `size` scaled down (never up) to fit `max`.
fn fit(size: egui::Vec2, max: egui::Vec2) -> egui::Vec2 {
    let s = (max.x / size.x.max(1.0)).min(max.y / size.y.max(1.0)).min(1.0);
    size * s
}

/// A file (a button that opens it, plus an inline formatted preview for Markdown files or first
/// page thumbnail for documents) or a card (its title, text and links), framed.
fn attachment(
    ui: &mut Ui,
    a: &hallway_model::Attachment,
    images: &[hallway_engine::ImageView],
    documents: &[hallway_engine::DocumentPreviewView],
    theme: &Theme,
    actions: &mut Actions,
) {
    use hallway_model::Attachment;
    Frame::new().stroke(Stroke::new(1.0, theme.control_border)).corner_radius(4).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| match a {
        Attachment::File { name, url, size } => {
            // A document's first page above its name once ready (never a loading box that flashes
            // away if Graph can't render it); a click on it shows it big.
            if let Some(p) =
                images.iter().find(|i| i.preview && i.link.as_ref() == Some(url) && matches!(i.state, hallway_engine::ImageState::Ready { .. }))
            {
                picture(ui, p, PREVIEW_MAX, theme, actions);
            }
            let doc = documents.iter().find(|d| d.url == *url);
            let label = match size {
                Some(bytes) => format!("File: {name} · {}", hallway_model::format_bytes(*bytes)),
                None => format!("File: {name}"),
            };
            ui.horizontal(|ui| {
                let r = ui.add(egui::Button::new(RichText::new(&label).size(SMALL).color(theme.accent)).frame(false));
                r.widget_info(|| WidgetInfo::labeled(Role::Link, true, &label));
                // A picture's file shows the picture, as clicking the picture does; a document opens.
                match images.iter().find(|i| !i.preview && i.link.as_ref() == Some(url)) {
                    Some(image) => picture_clicks(&r, image, actions),
                    None => {
                        let r = r.on_hover_text(url);
                        if r.clicked() {
                            act(actions, "link.open", json!({"url": url}));
                        }
                    }
                }
                if doc.is_some() || hallway_model::is_markdown_name(name) {
                    let pb = ui.add(egui::Button::new(RichText::new("Preview").size(SMALL).color(theme.muted)).frame(false));
                    pb.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Preview {name}")));
                    if pb.on_hover_text("Open formatted Markdown preview").clicked() {
                        act(actions, "document.open", json!({"url": url, "title": name}));
                    }
                }
            });
            if let Some(doc) = doc {
                markdown_inline_preview(ui, &doc.url, &doc.title, &doc.markdown, theme, actions);
            }
        }
        Attachment::Card { title, text, actions: links } => {
            ui.set_max_width(PICTURE_MAX.x * 1.4);
            if let Some(t) = title {
                ui.label(strong(ui, RichText::new(t).size(BODY)).color(theme.text));
            }
            if !text.is_empty() {
                linked_text(ui, text, SMALL, &[], theme, actions);
            }
            ui.horizontal_wrapped(|ui| {
                for l in links {
                    let r = ui.add(egui::Button::new(RichText::new(&l.title).size(SMALL).color(theme.accent)));
                    r.widget_info(|| WidgetInfo::labeled(Role::Link, true, &l.title));
                    if r.clicked() {
                        act(actions, "link.open", json!({"url": l.url}));
                    }
                }
            });
        }
    });
}

/// Maximum size (points) for a compact inline Markdown preview inside a message card.
const INLINE_MD_MAX_WIDTH: f32 = 360.0;
const INLINE_MD_MAX_HEIGHT: f32 = 120.0;

/// Compact formatted Markdown preview block shown inside a file attachment or SharePoint link card.
fn markdown_inline_preview(ui: &mut Ui, url: &str, title: &str, source: &str, theme: &Theme, actions: &mut Actions) {
    ui.add_space(4.0);
    let card_w = INLINE_MD_MAX_WIDTH.min(ui.available_width()).max(200.0);
    ui.set_max_width(card_w);
    let (truncated, clipped) = Frame::new()
        .fill(theme.surface)
        .stroke(Stroke::new(1.0, theme.rule))
        .corner_radius(4)
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let inner_w = (card_w - 18.0).max(160.0);
            ui.set_max_width(inner_w);
            let out = ScrollArea::neither().id_salt(("md-inline", url)).max_height(INLINE_MD_MAX_HEIGHT).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_max_width(inner_w);
                crate::markdown::render(ui, source, true, theme, actions)
            });
            let clipped = out.content_size.y > out.inner_rect.height() + 1.0;
            (out.inner, clipped)
        })
        .inner;
    if truncated || clipped {
        ui.add_space(2.0);
        let more = ui.add(egui::Button::new(RichText::new("Show full preview").size(SMALL).color(theme.accent)).frame(false));
        more.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Show full preview of {title}")));
        if more.clicked() {
            act(actions, "document.open", json!({"url": url, "title": title}));
        }
    }
}

/// A resolved preview card for a Microsoft link pasted in a message body (OneDrive/SharePoint
/// document or folder, or a linked Teams message).
fn link_preview(ui: &mut Ui, p: &hallway_engine::LinkPreviewView, theme: &Theme, actions: &mut Actions) {
    Frame::new().stroke(Stroke::new(1.0, theme.control_border)).corner_radius(4).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        let max_w = if p.markdown.is_some() { INLINE_MD_MAX_WIDTH } else { PICTURE_MAX.x * 1.4 };
        ui.set_max_width(max_w);
        if let Some(img) = p.image.as_ref().filter(|i| matches!(i.state, hallway_engine::ImageState::Ready { .. })) {
            picture(ui, img, LINK_PREVIEW_MAX, theme, actions);
        }
        ui.horizontal(|ui| {
            let r = ui.add(egui::Button::new(strong(ui, RichText::new(&p.title).size(SMALL)).color(theme.accent)).frame(false)).on_hover_text(&p.url);
            r.widget_info(|| WidgetInfo::labeled(Role::Link, true, &p.title));
            if r.clicked() {
                act(actions, "link.open", json!({"url": p.url}));
            }
            if p.markdown.is_some() {
                let pb = ui.add(egui::Button::new(RichText::new("Preview").size(SMALL).color(theme.muted)).frame(false));
                pb.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Preview {}", p.title)));
                if pb.on_hover_text("Open formatted Markdown preview").clicked() {
                    act(actions, "document.open", json!({"url": p.url, "title": p.title}));
                }
            }
        });
        let meta = match (&p.subtitle, &p.site) {
            (Some(sub), Some(site)) => Some(format!("{sub} · {site}")),
            (Some(sub), None) => Some(sub.clone()),
            (None, Some(site)) => Some(site.clone()),
            (None, None) => None,
        };
        if let Some(meta) = meta {
            ui.add(egui::Label::new(RichText::new(meta).size(SMALL).color(theme.muted)).wrap());
        }
        if let Some(md) = p.markdown.as_deref() {
            markdown_inline_preview(ui, &p.url, &p.title, md, theme, actions);
        }
    });
}

/// Avatar sizes, in points: beside an author, in a sidebar row, in the chat history.
const AVATAR: f32 = 36.0;
const AVATAR_SMALL: f32 = 22.0;
const AVATAR_LIST: f32 = 32.0;

fn paint_avatar(ui: &mut Ui, rect: egui::Rect, photo: Option<&str>, theme: &Theme) {
    let pictures: Option<Pictures> = ui.ctx().data(|d| d.get_temp(egui::Id::unique(PICTURES)));
    let radius = (rect.width() * 0.22).round();
    match photo.and_then(|id| pictures.as_ref().and_then(|p| p.get(id))) {
        Some((texture, _)) => {
            egui::Image::new((*texture, rect.size())).corner_radius(radius).paint_at(ui, rect);
        }
        None => no_photo(ui, rect, radius, theme),
    }
}

/// A photo on a rounded square, or the initials on one when there is none. Decoration only: the
/// name beside it is what a screen reader reads.
fn avatar(ui: &mut Ui, photo: Option<&str>, size: f32, theme: &Theme) -> egui::Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    paint_avatar(ui, rect, photo, theme);
    rect
}

/// The picture of someone with no photo (or whose photo hasn't come yet): a plain head and
/// shoulders, as in the terminal, so they look like everyone else.
fn no_photo(ui: &Ui, rect: egui::Rect, radius: f32, theme: &Theme) {
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let size = rect.width();
    painter.rect_filled(rect, radius, theme.control_border);
    let fore = theme.surface;
    painter.circle_filled(egui::pos2(rect.center().x, rect.top() + size * 0.38), size * 0.19, fore);
    painter.circle_filled(egui::pos2(rect.center().x, rect.top() + size * 1.02), size * 0.4, fore);
}

/// Paint a presence dot at `c` with radius `r`, using distinct shapes as well as colour
/// (AGENTS.md rule 21).
fn paint_presence_dot(painter: &egui::Painter, c: egui::Pos2, r: f32, p: Presence, ring: Color32, theme: &Theme) {
    match p {
        Presence::Available => {
            painter.circle_filled(c, r, theme.available);
        }
        Presence::Busy => {
            painter.circle_filled(c, r, theme.error);
        }
        Presence::DoNotDisturb => {
            painter.circle_filled(c, r, theme.error);
            painter.line_segment([c - egui::vec2(r * 0.55, 0.0), c + egui::vec2(r * 0.55, 0.0)], Stroke::new((r * 0.4).max(1.2), ring));
        }
        Presence::BeRightBack => {
            painter.circle_filled(c, r, theme.mention);
            painter.line_segment([c, c + egui::vec2(0.0, -r * 0.55)], Stroke::new((r * 0.35).max(1.1), ring));
            painter.line_segment([c, c + egui::vec2(r * 0.45, 0.0)], Stroke::new((r * 0.35).max(1.1), ring));
        }
        Presence::Away => {
            painter.circle_stroke(c, r - 0.8, Stroke::new(1.8, theme.mention));
        }
        Presence::Offline | Presence::Unknown => {
            painter.circle_stroke(c, r - 0.8, Stroke::new(1.4, theme.muted));
        }
    }
}

fn paint_person(ui: &mut Ui, rect: egui::Rect, a: &hallway_engine::Avatar, presence: Option<Presence>, ring: Color32, theme: &Theme) {
    paint_avatar(ui, rect, a.photo.as_ref().map(|p| p.as_str()), theme);
    let Some(p) = presence.filter(|p| *p != Presence::Unknown) else { return };
    let r = (rect.width() * 0.2).max(3.5);
    let c = rect.right_bottom() - egui::vec2(r * 0.7, r * 0.7);
    let painter = ui.painter();
    painter.circle_filled(c, r + 1.5, ring);
    paint_presence_dot(painter, c, r, p, ring, theme);
}

/// A person's picture with their availability as a badge on its lower-right corner, ringed in
/// `ring` (the colour behind it) so it reads against the picture. No badge when it isn't known.
fn person(ui: &mut Ui, a: &hallway_engine::Avatar, presence: Option<Presence>, size: f32, ring: Color32, theme: &Theme) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    paint_person(ui, rect, a, presence, ring, theme);
    r
}

/// Paint a compact (~10 px) monochrome vector icon representing a live Teams activity or inferred
/// plain-text status so desktop never relies on bulky colour emoji bitmaps.
fn paint_status_icon(p: &egui::Painter, c: egui::Pos2, kind: &str, color: Color32) {
    let s = Stroke::new(1.25, color);
    let thin = Stroke::new(1.1, color);
    match kind {
        // Monitor with upward share arrow inside.
        "presenting" => {
            let screen = egui::Rect::from_center_size(c - egui::vec2(0.0, 1.0), egui::vec2(10.0, 7.0));
            p.rect_stroke(screen, 1.5, s, egui::StrokeKind::Middle);
            p.line_segment([c + egui::vec2(-3.2, 4.4), c + egui::vec2(3.2, 4.4)], s);
            p.line_segment([c + egui::vec2(0.0, 1.0), c + egui::vec2(0.0, -2.6)], thin);
            p.line_segment([c + egui::vec2(-1.8, -0.8), c + egui::vec2(0.0, -2.6)], thin);
            p.line_segment([c + egui::vec2(1.8, -0.8), c + egui::vec2(0.0, -2.6)], thin);
        }
        // Classic phone handset silhouette.
        "call" => {
            let pts = vec![
                c + egui::vec2(-3.8, -2.4),
                c + egui::vec2(-4.2, -0.4),
                c + egui::vec2(-2.1, 2.1),
                c + egui::vec2(0.4, 4.2),
                c + egui::vec2(2.4, 3.8),
                c + egui::vec2(3.9, 2.3),
                c + egui::vec2(2.4, 1.0),
                c + egui::vec2(1.3, 2.0),
                c + egui::vec2(-2.0, -1.3),
                c + egui::vec2(-1.0, -2.4),
                c + egui::vec2(-2.3, -3.9),
            ];
            p.add(egui::Shape::closed_line(pts, s));
        }
        // Mini calendar with binding rings and two event dots.
        "meeting" => {
            let box_rect = egui::Rect::from_center_size(c + egui::vec2(0.0, 0.7), egui::vec2(9.2, 8.2));
            p.rect_stroke(box_rect, 1.5, s, egui::StrokeKind::Middle);
            p.line_segment([c + egui::vec2(-4.5, -1.0), c + egui::vec2(4.5, -1.0)], thin);
            p.line_segment([c + egui::vec2(-2.2, -4.8), c + egui::vec2(-2.2, -2.8)], s);
            p.line_segment([c + egui::vec2(2.2, -4.8), c + egui::vec2(2.2, -2.8)], s);
            p.circle_filled(c + egui::vec2(-1.6, 1.8), 1.0, color);
            p.circle_filled(c + egui::vec2(1.6, 1.8), 1.0, color);
        }
        // Mini headphones for focus time.
        "focus" => {
            let arc = vec![
                c + egui::vec2(-3.9, 0.5),
                c + egui::vec2(-3.4, -2.6),
                c + egui::vec2(0.0, -4.3),
                c + egui::vec2(3.4, -2.6),
                c + egui::vec2(3.9, 0.5),
            ];
            p.add(egui::Shape::line(arc, s));
            let left_cup = egui::Rect::from_min_max(c + egui::vec2(-4.6, 0.2), c + egui::vec2(-2.3, 4.1));
            let right_cup = egui::Rect::from_min_max(c + egui::vec2(2.3, 0.2), c + egui::vec2(4.6, 4.1));
            p.rect_stroke(left_cup, 1.2, s, egui::StrokeKind::Middle);
            p.rect_stroke(right_cup, 1.2, s, egui::StrokeKind::Middle);
        }
        // Mini bell for urgent interruptions only.
        "urgent" => {
            let dome = vec![
                c + egui::vec2(-3.3, 2.2),
                c + egui::vec2(-2.7, -1.7),
                c + egui::vec2(0.0, -4.0),
                c + egui::vec2(2.7, -1.7),
                c + egui::vec2(3.3, 2.2),
            ];
            p.add(egui::Shape::line(dome, s));
            p.line_segment([c + egui::vec2(-4.2, 2.2), c + egui::vec2(4.2, 2.2)], s);
            p.circle_filled(c + egui::vec2(0.0, 3.8), 1.0, color);
        }
        // Out-of-office exit arrow inside a circle.
        "ooo" => {
            p.circle_stroke(c, 4.5, s);
            p.line_segment([c + egui::vec2(-2.2, 0.0), c + egui::vec2(2.2, 0.0)], s);
            p.line_segment([c + egui::vec2(0.3, -1.9), c + egui::vec2(2.2, 0.0)], s);
            p.line_segment([c + egui::vec2(0.3, 1.9), c + egui::vec2(2.2, 0.0)], s);
        }
        // Plate for lunch/meal status.
        "lunch" => {
            p.circle_stroke(c, 4.3, s);
            p.circle_stroke(c, 2.1, thin);
        }
        // Mini coffee mug.
        "coffee" => {
            let cup = egui::Rect::from_min_max(c + egui::vec2(-4.2, -2.8), c + egui::vec2(1.8, 3.6));
            p.rect_stroke(cup, 1.4, s, egui::StrokeKind::Middle);
            let handle = vec![c + egui::vec2(1.8, -1.4), c + egui::vec2(3.9, -1.4), c + egui::vec2(3.9, 1.5), c + egui::vec2(1.8, 1.5)];
            p.add(egui::Shape::line(handle, thin));
            p.line_segment([c + egui::vec2(-4.5, 4.6), c + egui::vec2(2.4, 4.6)], thin);
        }
        // Mini house for remote / work from home.
        "remote" => {
            let roof = vec![c + egui::vec2(-4.5, -0.2), c + egui::vec2(0.0, -4.3), c + egui::vec2(4.5, -0.2)];
            p.add(egui::Shape::line(roof, s));
            let walls = vec![c + egui::vec2(-3.1, -0.8), c + egui::vec2(-3.1, 4.0), c + egui::vec2(3.1, 4.0), c + egui::vec2(3.1, -0.8)];
            p.add(egui::Shape::line(walls, s));
        }
        // Medical cross inside a circle.
        "sick" => {
            p.circle_stroke(c, 4.5, s);
            p.line_segment([c + egui::vec2(-2.2, 0.0), c + egui::vec2(2.2, 0.0)], s);
            p.line_segment([c + egui::vec2(0.0, -2.2), c + egui::vec2(0.0, 2.2)], s);
        }
        // Mini car for commuting / travel.
        "commuting" => {
            let roof = vec![c + egui::vec2(-2.9, -0.3), c + egui::vec2(-1.7, -3.1), c + egui::vec2(1.7, -3.1), c + egui::vec2(2.9, -0.3)];
            p.add(egui::Shape::line(roof, s));
            let body = egui::Rect::from_min_max(c + egui::vec2(-4.3, -0.3), c + egui::vec2(4.3, 2.5));
            p.rect_stroke(body, 1.0, s, egui::StrokeKind::Middle);
            p.circle_filled(c + egui::vec2(-2.3, 3.4), 1.05, color);
            p.circle_filled(c + egui::vec2(2.3, 3.4), 1.05, color);
        }
        // Mini clock for "be right back".
        "brb" => {
            p.circle_stroke(c, 4.4, s);
            p.line_segment([c, c + egui::vec2(0.0, -2.5)], s);
            p.line_segment([c, c + egui::vec2(2.1, 0.6)], s);
        }
        // Speech bubble for general plain-text status notes.
        _ => {
            let bubble = egui::Rect::from_min_max(c + egui::vec2(-4.3, -3.7), c + egui::vec2(4.3, 2.1));
            p.rect_stroke(bubble, 1.8, s, egui::StrokeKind::Middle);
            let tail = vec![c + egui::vec2(-2.0, 2.1), c + egui::vec2(-2.9, 4.2), c + egui::vec2(0.0, 2.1)];
            p.add(egui::Shape::line(tail, thin));
        }
    }
}

/// Paint a compact status/activity badge centred at `c`: either a monochrome vector icon (for
/// built-in activities and inferred plain-text statuses) or a subtly scaled custom emoji.
fn paint_status_badge(p: &egui::Painter, c: egui::Pos2, icon: Option<&str>, emoji: Option<&str>, color: Color32) {
    if let Some(kind) = icon {
        paint_status_icon(p, c, kind, color);
    } else if let Some(e) = emoji {
        p.text(c, egui::Align2::CENTER_CENTER, e, egui::FontId::proportional(11.5), color);
    }
}

/// A compact hoverable status/activity badge placed directly beside a person's name.
fn status_badge_widget(ui: &mut Ui, icon: Option<&str>, emoji: Option<&str>, tip: Option<&str>, theme: &Theme) {
    if icon.is_none() && emoji.is_none() {
        return;
    }
    let (rect, r) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), Sense::hover());
    paint_status_badge(ui.painter(), rect.center(), icon, emoji, theme.muted);
    if let Some(t) = tip.or(emoji) {
        r.widget_info(|| WidgetInfo::labeled(Role::Image, true, t));
        r.on_hover_text(t);
    }
}

/// How a person shows, in words, for screen readers and hover.
fn presence_words(p: Presence) -> &'static str {
    match p {
        Presence::Available => "available",
        Presence::Busy => "busy",
        Presence::DoNotDisturb => "do not disturb",
        Presence::BeRightBack => "be right back",
        Presence::Away => "away",
        Presence::Offline => "offline",
        Presence::Unknown => "availability unknown",
    }
}

/// A picture in a message: the picture when it is ready, a box of the same size while it loads
/// (so nothing jumps), and its description with the reason when it can't be shown.
fn picture(ui: &mut Ui, image: &hallway_engine::ImageView, max: egui::Vec2, theme: &Theme, actions: &mut Actions) {
    use hallway_engine::ImageState;
    let label = image.label();
    let max = egui::vec2(max.x.min(ui.available_width()), max.y);
    let pictures: Option<Pictures> = ui.ctx().data(|d| d.get_temp(egui::Id::unique(PICTURES)));
    let (r, clickable) = match (&image.state, pictures.as_ref().and_then(|p| p.get(image.id.as_str()))) {
        (ImageState::Ready { .. }, Some((texture, size))) => {
            let shown = fit(*size / ui.ctx().pixels_per_point(), max);
            (ui.add(egui::Image::new((*texture, shown)).corner_radius(4).sense(Sense::click())), true)
        }
        (ImageState::Loading | ImageState::Ready { .. }, _) => {
            let ppp = ui.ctx().pixels_per_point();
            let given = image.width.zip(image.height).map(|(w, h)| egui::vec2(w as f32, h as f32) / ppp);
            let size = fit(given.unwrap_or(egui::vec2(240.0, 135.0)), max);
            let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
            let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            painter.rect(rect, 4, theme.chip, Stroke::new(1.0, theme.control_border), egui::StrokeKind::Inside);
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if image.preview { "Loading preview…" } else { "Loading image…" },
                egui::FontId::proportional(SMALL),
                theme.muted,
            );
            (r, false)
        }
        _ => (
            Frame::new()
                .stroke(Stroke::new(1.0, theme.control_border))
                .corner_radius(4)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| ui.add(egui::Label::new(RichText::new(&label).size(SMALL).color(theme.muted)).wrap()))
                .response,
            false,
        ),
    };
    r.widget_info(|| WidgetInfo::labeled(Role::Image, true, &label));
    if clickable {
        picture_clicks(&r, image, actions);
    }
}

/// A click on a picture shows it big; a right-click opens its file where it is kept.
fn picture_clicks(r: &egui::Response, image: &hallway_engine::ImageView, actions: &mut Actions) {
    let r = r.clone().on_hover_text(if image.link.is_some() { "Click to enlarge · right-click opens the file" } else { "Click to enlarge" });
    if r.clicked() {
        act(actions, "image.open", json!({"image": image.id}));
    }
    if r.secondary_clicked()
        && let Some(url) = &image.link
    {
        act(actions, "link.open", json!({"url": url}));
    }
}

/// A picture shown big over everything, fitted to the window; a click outside or Esc closes it.
fn viewer(ui: &mut Ui, image: &hallway_engine::ImageView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect().size();
    let max = egui::vec2((screen.x * 0.88 - 32.0).max(260.0), (screen.y * 0.82 - 96.0).max(160.0));
    let pictures: Option<Pictures> = ctx.data(|d| d.get_temp(egui::Id::unique(PICTURES)));
    let drawn = pictures.as_ref().and_then(|p| p.get(image.id.as_str())).map(|(texture, size)| {
        // Fit comfortably inside the viewport; upscale modest previews gently without blowing up tiny icons.
        let s = (max.x / size.x.max(1.0)).min(max.y / size.y.max(1.0)).min(2.5);
        (*texture, *size * s)
    });
    let modal_w = drawn.map_or(360.0_f32.min(max.x), |(_, sz)| sz.x.max(300.0).min(max.x));
    let modal = egui::Modal::new(egui::Id::unique("picture-viewer")).show(&ctx, |ui| {
        ui.set_width(modal_w);
        let title = if image.alt.trim().is_empty() { image.label() } else { image.alt.clone() };
        let heading = ui.add(egui::Label::new(strong(ui, RichText::new(&title).size(16.0)).color(theme.text)).truncate());
        heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &title));
        ui.add_space(6.0);
        match drawn {
            Some((texture, size)) => {
                ui.vertical_centered(|ui| {
                    let r = ui.add(egui::Image::new((texture, size)).corner_radius(4).sense(Sense::click()));
                    r.widget_info(|| WidgetInfo::labeled(Role::Image, true, image.label()));
                    if r.secondary_clicked()
                        && let Some(url) = &image.link
                    {
                        act(actions, "link.open", json!({"url": url}));
                    }
                });
            }
            None => {
                ui.label(RichText::new(image.label()).color(theme.muted));
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if let Some(url) = &image.link {
                let open = ui.button("Open file");
                open.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open file"));
                if open.clicked() {
                    act(actions, "link.open", json!({"url": url}));
                }
            }
            let close = ui.button("Close");
            close.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
            if close.clicked() {
                act(actions, "image.close", json!({}));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let hint = if image.link.is_some() { "O opens · Esc closes" } else { "Esc closes" };
                ui.label(RichText::new(hint).size(SMALL).color(theme.muted));
            });
        });
    });
    if modal.should_close() {
        act(actions, "image.close", json!({}));
    }
}

/// A formatted Markdown document viewer modal (`document.open`; Esc or clicking outside closes it).
fn document_viewer(ui: &mut Ui, doc: &hallway_engine::DocumentView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect().size();
    let width = (screen.x * 0.88).clamp(480.0, 960.0);
    let max_h = (screen.y * 0.78).max(260.0);
    let modal = egui::Modal::new(egui::Id::unique("document-viewer")).show(&ctx, |ui| {
        ui.set_width(width);
        ui.horizontal(|ui| {
            let heading = ui.add(egui::Label::new(strong(ui, RichText::new(&doc.title).size(17.0)).color(theme.text)).truncate());
            heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &doc.title));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = ui.button("Close");
                close.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
                if close.clicked() {
                    act(actions, "document.close", json!({}));
                }
                let open = ui.add(egui::Button::new(RichText::new("Open file").size(SMALL).color(theme.accent)).frame(false));
                open.widget_info(|| WidgetInfo::labeled(Role::Link, true, "Open file"));
                if open.on_hover_text(&doc.url).clicked() {
                    act(actions, "link.open", json!({"url": doc.url}));
                }
            });
        });
        if let Some(sub) = &doc.subtitle {
            ui.label(RichText::new(sub).size(SMALL).color(theme.muted));
        }
        ui.add_space(4.0);
        let rect = ui.available_rect_before_wrap();
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, theme.rule));
        ui.add_space(6.0);
        ScrollArea::vertical().id_salt("document-viewer-scroll").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            ui.set_width(width - 16.0);
            if doc.loading {
                ui.label(RichText::new("Loading Markdown preview…").size(BODY).color(theme.muted));
            } else if let Some(md) = doc.markdown.as_deref() {
                crate::markdown::render(ui, md, false, theme, actions);
            } else if let Some(err) = &doc.error {
                ui.label(RichText::new(err).size(BODY).color(theme.muted));
            }
        });
    });
    if modal.should_close() {
        act(actions, "document.close", json!({}));
    }
}

pub(crate) const BODY: f32 = 15.0;
pub(crate) const SMALL: f32 = 13.0;

pub(crate) fn act(actions: &mut Actions, id: &str, params: Value) {
    actions.push((id.to_string(), params));
}

fn notice_bar(ui: &mut Ui, view: &View, notice: &str, theme: &Theme, actions: &mut Actions) {
    egui::Panel::bottom("notice").frame(Frame::new().fill(theme.sidebar).inner_margin(Margin::symmetric(12, 6))).show(ui, |ui| {
        ui.horizontal(|ui| {
            let r = ui.label(RichText::new(notice).color(theme.text).size(SMALL));
            r.widget_info(|| WidgetInfo::labeled(Role::Status, true, notice));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Dismiss").clicked() {
                    act(actions, "notice.dismiss", json!({}));
                }
                if view.account.needs_reauth && view.account.managed {
                    let btn = ui.add(
                        egui::Button::new(RichText::new("Sign in again").size(SMALL).color(theme.on_accent)).fill(theme.accent).corner_radius(4),
                    );
                    if btn.clicked() {
                        act(actions, "account.signIn", json!({"method": "browser", "selectAccount": false}));
                    }
                }
            });
        });
    });
}

/// Draw everything. The sidebar hides below `narrow` points of width, as the terminal does.
pub fn draw(ui: &mut Ui, view: &View, theme: &Theme, actions: &mut Actions) {
    let narrow = ui.available_width() < 640.0;
    let multi_account = view.account.profiles.len() > 1;
    if matches!(
        view.account.mode,
        hallway_engine::AccountMode::SignedOut
            | hallway_engine::AccountMode::SigningInBrowser { .. }
            | hallway_engine::AccountMode::SigningInDeviceCode { .. }
    ) {
        if let Some(notice) = &view.notice {
            notice_bar(ui, view, notice, theme, actions);
        }
        if multi_account {
            egui::Panel::left("account-rail")
                .exact_size(58.0)
                .frame(Frame::new().fill(crate::settings::rail_fill(theme)).inner_margin(Margin::symmetric(0, 6)))
                .show(ui, |ui| crate::settings::account_rail(ui, view, theme, actions));
        }
        crate::settings::sign_in_screen(ui, view, theme, actions);
        if let Some(sv) = &view.settings {
            crate::settings::settings_modal(ui, view, sv, theme, actions);
        }
        return;
    }
    if let Some(q) = &view.confirm {
        // The question is answered here or by Enter and Esc, which go to it first.
        egui::Panel::bottom("confirm").frame(Frame::new().fill(theme.sidebar).inner_margin(Margin::symmetric(12, 8))).show(ui, |ui| {
            ui.horizontal(|ui| {
                let text = if q.detail.is_empty() { q.question.clone() } else { format!("{} \u{201c}{}\u{201d}", q.question, q.detail) };
                let r = ui.label(RichText::new(&text).color(theme.text));
                r.widget_info(|| WidgetInfo::labeled(Role::Alert, true, &text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Keep").clicked() {
                        act(actions, &q.no, json!({}));
                    }
                    if ui.button(RichText::new("Delete").color(theme.error)).clicked() {
                        act(actions, &q.yes, json!({"message": q.message, "confirm": true}));
                    }
                });
            });
        });
    }
    if let Some(notice) = &view.notice {
        notice_bar(ui, view, notice, theme, actions);
    }
    let show_sidebar = !narrow || view.focus == Focus::Sidebar;
    if show_sidebar && multi_account {
        egui::Panel::left("account-rail")
            .exact_size(58.0)
            .frame(Frame::new().fill(crate::settings::rail_fill(theme)).inner_margin(Margin::symmetric(0, 6)))
            .show(ui, |ui| crate::settings::account_rail(ui, view, theme, actions));
    }
    if show_sidebar {
        let panel = egui::Panel::left("sidebar").frame(Frame::new().fill(theme.sidebar).inner_margin(Margin::symmetric(8, 10)));
        let panel = if narrow { panel.exact_size(ui.available_width()) } else { panel.default_size(260.0).size_range(180.0..=420.0) };
        panel.show(ui, |ui| sidebar(ui, view, theme, actions));
    }
    if narrow && view.focus == Focus::Sidebar {
        return;
    }
    if let Some(thread) = &view.thread {
        let panel = egui::Panel::right("thread").frame(Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(12, 10)));
        let panel = if narrow { panel.exact_size(ui.available_width()) } else { panel.default_size(380.0).size_range(280.0..=640.0) };
        panel.show(ui, |ui| thread_panel(ui, thread, view.focus == Focus::Thread, theme, actions));
        if narrow {
            return;
        }
    } else if let Some(d) = &view.channel_details {
        let panel = egui::Panel::right("channel-details").frame(Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(12, 10)));
        let panel = if narrow { panel.exact_size(ui.available_width()) } else { panel.default_size(340.0).size_range(260.0..=520.0) };
        panel.show(ui, |ui| channel_details_panel(ui, d, theme, actions));
        if narrow {
            return;
        }
    }
    egui::CentralPanel::no_frame().show(ui, |ui| {
        Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            match (&view.reader, &view.timeline) {
                (Some(r), _) => reader(ui, r, view.focus == Focus::Reader, theme, actions),
                (None, Some(t)) => {
                    let details_open = view.channel_details.as_ref().is_some_and(|d| d.conversation == t.conversation);
                    timeline(ui, t, view.composer.as_ref(), view.focus, details_open, theme, actions);
                }
                (None, None) => {
                    ui.label(RichText::new("No conversation is open").color(theme.muted));
                }
            }
        });
    });
    if let Some(sv) = &view.search {
        search_panel(ui, sv, theme, actions);
    } else {
        ui.ctx().data_mut(|d| d.remove_temp::<(usize, String)>(egui::Id::unique("search-cursor")));
    }
    if let Some(sw) = &view.quick_switcher {
        switcher(ui, sw, theme, actions);
    }
    if let Some(b) = &view.browser {
        browser(ui, b, theme, actions);
    } else {
        ui.ctx().data_mut(|d| d.remove_temp::<(u8, usize, String)>(egui::Id::unique("browser-cursor")));
    }
    if view.reader.is_none() {
        ui.ctx().data_mut(|d| d.remove_temp::<(usize, usize)>(egui::Id::unique("reader-cursor")));
    }
    if let Some(image) = &view.viewer {
        viewer(ui, image, theme, actions);
    }
    if let Some(doc) = &view.document {
        document_viewer(ui, doc, theme, actions);
    }
    if let Some(ed) = &view.status_editor {
        status_modal(ui, ed, view.picker.is_none(), theme, actions);
    }
    if let Some(r) = &view.channel_rename {
        channel_rename_modal(ui, r, theme, actions);
    }
    if let Some(sv) = &view.settings {
        crate::settings::settings_modal(ui, view, sv, theme, actions);
    }
    if let Some(p) = &view.picker {
        emoji_picker(ui, p, view.status_editor.is_some(), theme, actions);
    }
    if let Some(p) = &view.profile {
        profile_card(ui, p, view.can_set_status, theme, actions);
    }
    if let Some(p) = &view.pinned {
        pinned_modal(ui, p, theme, actions);
    }
    if !view.call_alerts.is_empty() {
        call_alerts_overlay(ui, &view.call_alerts, view.call_alerts_more, theme, actions);
    }
}

/// Calm floating top-right call and meeting alerts (`Order::Foreground`): zero layout shift,
/// never steals keyboard focus, visible regardless of which view or modal is open.
fn call_alerts_overlay(ui: &mut Ui, alerts: &[hallway_engine::CallAlertView], more: usize, theme: &Theme, actions: &mut Actions) {
    let max_w = (ui.ctx().content_rect().width() - 32.0).clamp(240.0, 340.0);
    egui::Area::new(egui::Id::unique("call-alerts"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-16.0, 12.0))
        .interactable(true)
        .show(ui.ctx(), |ui| {
            ui.set_max_width(max_w);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for alert in alerts {
                    let frame = Frame::new()
                        .fill(theme.surface)
                        .stroke(Stroke::new(1.0, theme.rule))
                        .corner_radius(8)
                        .shadow(egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(48) })
                        .inner_margin(Margin { left: 12, right: 10, top: 8, bottom: 8 });
                    let resp = frame.show(ui, |ui| {
                        ui.set_width((max_w - 22.0).max(200.0));
                        ui.horizontal_top(|ui| {
                            let icon_kind = match alert.kind {
                                hallway_engine::CallAlertKind::CalendarReminder => "meeting",
                                hallway_engine::CallAlertKind::CallStarted | hallway_engine::CallAlertKind::MeetingInvite => "call",
                            };
                            let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 18.0), Sense::hover());
                            paint_status_icon(ui.painter(), icon_rect.center(), icon_kind, theme.accent);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                let summary = format!("{}: {}", alert.title, alert.detail);
                                let title_r = ui.add(egui::Label::new(strong(ui, RichText::new(&alert.title).size(BODY)).color(theme.text)).wrap());
                                title_r.widget_info(|| WidgetInfo::labeled(Role::Alert, true, &summary));
                                ui.add(egui::Label::new(RichText::new(&alert.detail).size(SMALL).color(theme.muted)).wrap());
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if alert.can_join {
                                        let join = ui.add(
                                            egui::Button::new(RichText::new("Join").size(SMALL).color(theme.on_accent))
                                                .fill(theme.accent)
                                                .corner_radius(4),
                                        );
                                        let join_label = format!("Join {}", alert.title);
                                        join.widget_info(|| WidgetInfo::labeled(Role::Button, true, &join_label));
                                        if join.on_hover_text("Join in Microsoft Teams (Alt+J)").clicked() {
                                            act(actions, "call.join", json!({"alert": alert.id}));
                                        }
                                    } else {
                                        let open = ui.add(
                                            egui::Button::new(RichText::new("Open").size(SMALL).color(theme.on_accent))
                                                .fill(theme.accent)
                                                .corner_radius(4),
                                        );
                                        if open.clicked() {
                                            act(actions, "nav.select", json!({"conversation": alert.conversation}));
                                            act(actions, "call.dismiss", json!({"alert": alert.id}));
                                        }
                                    }
                                    let dismiss = ui.add(egui::Button::new(RichText::new("Dismiss").size(SMALL).color(theme.muted)).frame(false));
                                    let dismiss_label = format!("Dismiss {}", alert.title);
                                    dismiss.widget_info(|| WidgetInfo::labeled(Role::Button, true, &dismiss_label));
                                    if dismiss.on_hover_text("Dismiss alert (Alt+D)").clicked() {
                                        act(actions, "call.dismiss", json!({"alert": alert.id}));
                                    }
                                });
                            });
                        });
                    });
                    // Left accent bar (4px) inside the card edge.
                    let card_rect = resp.response.rect;
                    let bar = egui::Rect::from_min_max(card_rect.left_top(), egui::pos2(card_rect.left() + 4.0, card_rect.bottom()));
                    ui.painter().rect_filled(bar, egui::CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 }, theme.accent);
                }
                if more > 0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if more == 1 { "+1 more alert".to_string() } else { format!("+{more} more alerts") };
                        ui.label(RichText::new(label).size(SMALL).color(theme.muted));
                    });
                }
            });
        });
}

fn status_modal(ui: &mut Ui, ed: &hallway_engine::StatusEditorView, focused: bool, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(egui::Id::unique("status-editor")).show(&ctx, |ui| {
        ui.set_width(440.0);
        ui.horizontal(|ui| {
            let h = ui.label(strong(ui, RichText::new("Set a status").size(16.0)).color(theme.text));
            h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, "Set a status"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ed.has_active_status {
                    let b = egui::Button::new(RichText::new("Clear status").size(SMALL).color(theme.error));
                    let r = ui.add(b).on_hover_text("Clear your status message (Ctrl+X)");
                    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Clear status"));
                    if pointed(ui, &r) {
                        act(actions, "status.clear", json!({}));
                    }
                }
            });
        });
        ui.add_space(6.0);
        // Emoji button + status text input.
        ui.horizontal(|ui| {
            let emoji_shown = ed.emoji.as_deref().unwrap_or("😊");
            let emoji_btn = egui::Button::new(RichText::new(emoji_shown).size(20.0)).min_size(egui::vec2(38.0, 32.0));
            let er = ui.add(emoji_btn).on_hover_text("Choose a status emoji (Ctrl+E)");
            let elabel = match &ed.emoji {
                Some(e) => format!("Status emoji {e}, change"),
                None => "Choose a status emoji".to_string(),
            };
            er.widget_info(|| WidgetInfo::labeled(Role::Button, true, &elabel));
            if pointed(ui, &er) {
                act(actions, "status.pickEmoji", json!({}));
            }
            if ed.emoji.is_some() {
                let clr = ui
                    .add(egui::Button::new(RichText::new("x").size(SMALL).color(theme.muted)).min_size(egui::vec2(22.0, 32.0)))
                    .on_hover_text("Remove status emoji");
                clr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Remove status emoji"));
                if pointed(ui, &clr) {
                    act(actions, "status.setEmoji", json!({"emoji": ""}));
                }
            }
            let box_r = Frame::new()
                .stroke(Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { theme.accent } else { theme.control_border }))
                .corner_radius(6)
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if ed.text.is_empty() {
                        ui.label(RichText::new("What's your status? (try :coffee: or pick below)").size(BODY).color(theme.muted));
                    } else if focused {
                        ui.label(with_caret(layout(&ed.text, theme, BODY), theme));
                    } else {
                        ui.label(layout(&ed.text, theme, BODY));
                    }
                });
            let r = box_r.response.interact(Sense::focusable_noninteractive());
            r.widget_info(|| WidgetInfo::text_edit(true, &ed.text, &ed.text, "Status message"));
            if focused {
                r.request_focus();
                keep_keys(ui, r.id);
            }
        });
        if ed.chars > 200 {
            let color = if ed.chars > ed.max_chars { theme.error } else { theme.muted };
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.label(RichText::new(format!("{}/{}", ed.chars, ed.max_chars)).size(SMALL).color(color));
            });
        }
        ui.add_space(8.0);
        // Expiry selector row.
        ui.label(strong(ui, RichText::new("Clear after").size(SMALL)).color(theme.muted));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            for choice in &ed.expiries {
                let b = egui::Button::new(RichText::new(&choice.short_label).size(SMALL).color(if choice.selected {
                    theme.on_accent
                } else {
                    theme.text
                }))
                .fill(if choice.selected { theme.accent } else { theme.surface })
                .corner_radius(6);
                let r = ui.add(b).on_hover_text(&choice.label);
                r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, choice.selected, &choice.label));
                if pointed(ui, &r) {
                    act(actions, "status.setExpiry", json!({"expiry": choice.id}));
                }
            }
        });
        ui.add_space(8.0);
        // Availability selector row (paired with Teams presence).
        ui.label(strong(ui, RichText::new("Teams availability").size(SMALL)).color(theme.muted));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            for choice in &ed.availabilities {
                let fill = if choice.selected { theme.accent } else { theme.surface };
                let fg = if choice.selected { theme.on_accent } else { theme.text };
                let (rect, r) = ui.allocate_exact_size(egui::vec2(if choice.presence.is_some() { 76.0 } else { 52.0 }, 24.0), Sense::click());
                let p = ui.painter();
                let border = if choice.selected {
                    theme.accent
                } else if r.hovered() {
                    theme.muted
                } else {
                    theme.control_border
                };
                p.rect(rect, 6, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
                let mut x = rect.left() + 8.0;
                if let Some(pr) = choice.presence {
                    paint_presence_dot(p, egui::pos2(x + 4.0, rect.center().y), 4.0, pr, fill, theme);
                    x += 13.0;
                }
                p.text(egui::pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, &choice.label, egui::FontId::proportional(SMALL), fg);
                r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, choice.selected, &choice.label));
                if pointed(ui, &r) {
                    act(actions, "status.setPresence", json!({"availability": choice.id}));
                }
            }
        });
        ui.add_space(8.0);
        // Presets and recent statuses.
        ScrollArea::vertical().id_salt("status-presets").max_height(210.0).auto_shrink([false, true]).show(ui, |ui| {
            let mut last_group = String::new();
            for (i, preset) in ed.presets.iter().enumerate() {
                if preset.group != last_group {
                    if !last_group.is_empty() {
                        ui.add_space(4.0);
                    }
                    ui.label(strong(ui, RichText::new(&preset.group).size(SMALL)).color(theme.muted));
                    last_group.clone_from(&preset.group);
                }
                let row_w = ui.available_width();
                ui.horizontal(|ui| {
                    ui.set_max_width(row_w);
                    let w = if preset.custom { (row_w - 30.0).max(80.0) } else { row_w };
                    let mut detail = preset.expiry_label.clone();
                    if let Some(pr) = &preset.presence_label {
                        detail.push_str(&format!(" · {pr}"));
                    }
                    let title = if preset.emoji.is_empty() { preset.text.clone() } else { format!("{}  {}", preset.emoji, preset.text) };
                    let b = row_button(
                        ui,
                        None,
                        RichText::new(&title).size(BODY).color(theme.text),
                        Some(&detail),
                        preset.selected,
                        egui::vec2(w, ROW_HEIGHT),
                        theme,
                    );
                    let accessible = format!("{title}, {detail}");
                    b.widget_info(|| WidgetInfo::selected(Role::Button, true, preset.selected, &accessible));
                    if b.double_clicked() {
                        act(actions, "status.usePreset", json!({"index": i, "apply": true}));
                    } else if pointed(ui, &b) {
                        act(actions, "status.usePreset", json!({"index": i}));
                    }
                    if preset.custom {
                        let del = ui
                            .add(egui::Button::new(RichText::new("x").size(SMALL).color(theme.muted)).min_size(egui::vec2(22.0, ROW_HEIGHT - 4.0)))
                            .on_hover_text("Delete saved preset");
                        del.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Delete preset {title}")));
                        if pointed(ui, &del) {
                            act(actions, "status.deletePreset", json!({"id": preset.id}));
                        }
                    }
                });
            }
        });
        ui.add_space(10.0);
        // Footer buttons.
        ui.horizontal(|ui| {
            let save_preset = ui
                .add_enabled(ed.can_save_preset, egui::Button::new(RichText::new("Save as preset").size(SMALL)))
                .on_hover_text("Keep this emoji, text, expiry & availability across devices (Ctrl+S)");
            save_preset.widget_info(|| WidgetInfo::labeled(Role::Button, ed.can_save_preset, "Save as preset"));
            if pointed(ui, &save_preset) {
                act(actions, "status.savePreset", json!({}));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save = egui::Button::new(RichText::new("Save").size(BODY).color(theme.on_accent)).fill(theme.accent);
                let sr = ui.add(save).on_hover_text("Save status (Enter)");
                sr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save"));
                if pointed(ui, &sr) {
                    act(actions, "status.apply", json!({}));
                }
                let cr = ui.button("Cancel");
                cr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Cancel"));
                if pointed(ui, &cr) {
                    act(actions, "status.close", json!({}));
                }
            });
        });
    });
    if modal.should_close() && focused {
        act(actions, "status.close", json!({}));
    }
}

fn channel_rename_modal(ui: &mut Ui, rename: &hallway_engine::ChannelRenameView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(egui::Id::unique("channel-rename")).show(&ctx, |ui| {
        ui.set_width(400.0);
        let h = ui.label(strong(ui, RichText::new("Rename channel locally").size(16.0)).color(theme.text));
        h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, "Rename channel locally"));
        ui.add_space(2.0);
        ui.label(RichText::new(format!("Teams name: {}", rename.original)).size(SMALL).color(theme.muted));
        ui.add_space(8.0);
        let box_r = Frame::new().stroke(Stroke::new(2.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("#").size(BODY).color(theme.muted));
                if rename.text.is_empty() {
                    ui.label(RichText::new("Enter a local name (blank restores Teams name)").size(BODY).color(theme.muted));
                } else {
                    ui.label(with_caret(layout(&rename.text, theme, BODY), theme));
                }
            });
        });
        let r = box_r.response.interact(Sense::focusable_noninteractive());
        r.widget_info(|| WidgetInfo::text_edit(true, &rename.text, &rename.text, "Local channel name"));
        r.request_focus();
        keep_keys(ui, r.id);
        ui.add_space(6.0);
        ui.label(RichText::new("Only changes how this channel appears in Hallway; never renames it in Teams.").size(SMALL).color(theme.muted));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if rename.has_custom {
                let reset = ui.button(RichText::new("Reset to original").size(SMALL).color(theme.muted));
                reset.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reset to original"));
                if pointed(ui, &reset) {
                    act(actions, "channel.renameReset", json!({}));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save = egui::Button::new(RichText::new("Save").size(BODY).color(theme.on_accent)).fill(theme.accent);
                let sr = ui.add(save).on_hover_text("Save local name (Enter)");
                sr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save"));
                if pointed(ui, &sr) {
                    act(actions, "channel.renameSave", json!({}));
                }
                let cr = ui.button("Cancel");
                cr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Cancel"));
                if pointed(ui, &cr) {
                    act(actions, "channel.renameClose", json!({}));
                }
            });
        });
    });
    if modal.should_close() {
        act(actions, "channel.renameClose", json!({}));
    }
}

fn profile_card(ui: &mut Ui, p: &hallway_engine::ProfileView, can_set_status: bool, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(egui::Id::unique("profile-card")).show(&ctx, |ui| {
        ui.set_width(340.0);
        ui.horizontal(|ui| {
            person(ui, &p.avatar, Some(p.presence), AVATAR, theme.surface, theme);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                let heading = ui.label(strong(ui, RichText::new(&p.name).size(16.0)).color(theme.text));
                heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &p.name));
                let presence_line = match &p.activity {
                    Some(act) => format!("{} · {act}", p.presence_label),
                    None => p.presence_label.clone(),
                };
                ui.label(RichText::new(presence_line).size(SMALL).color(theme.muted));
                if let Some(st) = &p.status_text {
                    let full = match &p.status_until {
                        Some(u) => format!("{st} · {u}"),
                        None => st.clone(),
                    };
                    ui.add(egui::Label::new(RichText::new(full).size(SMALL).color(theme.text)).wrap());
                }
            });
        });
        ui.add_space(8.0);
        if p.loading {
            ui.label(RichText::new("Loading profile…").size(SMALL).color(theme.muted));
        } else {
            for (k, v) in [
                ("Title", p.job_title.as_deref()),
                ("Department", p.department.as_deref()),
                ("Office", p.office_location.as_deref()),
                ("Email", p.email.as_deref()),
            ] {
                if let Some(val) = v {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{k}:")).size(SMALL).color(theme.muted));
                        ui.add(egui::Label::new(RichText::new(val).size(SMALL).color(theme.text)).wrap());
                    });
                }
            }
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if p.can_message {
                let b = egui::Button::new(RichText::new("Message").size(BODY).color(theme.on_accent)).fill(theme.accent);
                if ui.add(b).clicked() {
                    act(actions, "profile.close", json!({}));
                    act(actions, "chat.start", json!({"people": [p.person]}));
                }
            } else if p.is_me && can_set_status {
                let b = egui::Button::new(RichText::new("Edit status").size(BODY).color(theme.on_accent)).fill(theme.accent);
                if ui.add(b).clicked() {
                    act(actions, "profile.close", json!({}));
                    act(actions, "status.open", json!({}));
                }
            }
            if p.can_call {
                let call_btn = ui.add(egui::Button::new(RichText::new("Call").size(BODY).color(theme.text)));
                let call_a11y = format!("Call {}", p.name);
                call_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, &call_a11y));
                if call_btn.on_hover_text("Ring in Microsoft Teams").clicked() {
                    act(actions, "profile.close", json!({}));
                    act(actions, "call.start", json!({"people": [p.person]}));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    act(actions, "profile.close", json!({}));
                }
            });
        });
    });
    if modal.should_close() {
        act(actions, "profile.close", json!({}));
    }
}

fn pinned_modal(ui: &mut Ui, p: &hallway_engine::PinnedView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(egui::Id::unique("pinned-messages")).show(&ctx, |ui| {
        ui.set_width(520.0);
        ui.horizontal(|ui| {
            let heading = ui.label(strong(ui, RichText::new(&p.title).size(16.0)).color(theme.text));
            heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &p.title));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    act(actions, "pinned.close", json!({}));
                }
            });
        });
        ui.add_space(6.0);
        if let Some(e) = &p.empty {
            ui.label(RichText::new(e).color(theme.muted));
            return;
        }
        ScrollArea::vertical().id_salt("pinned-scroll").max_height(380.0).show(ui, |ui| {
            for (i, m) in p.items.iter().enumerate() {
                let fill = if m.selected { theme.selection } else { theme.surface };
                let r = Frame::new()
                    .fill(fill)
                    .stroke(Stroke::new(1.0, theme.control_border))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(strong(ui, RichText::new(&m.author).size(BODY)).color(theme.text));
                            ui.label(RichText::new(&m.time).size(SMALL).color(theme.muted)).on_hover_text(&m.full_time);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Jump").clicked() {
                                    act(actions, "pinned.go", json!({"index": i}));
                                }
                            });
                        });
                        if !m.body.is_empty() {
                            body(ui, m, theme, actions);
                        }
                    })
                    .response;
                if r.clicked() {
                    act(actions, "pinned.go", json!({"index": i}));
                }
                ui.add_space(6.0);
            }
        });
    });
    if modal.should_close() {
        act(actions, "pinned.close", json!({}));
    }
}

fn channel_details_panel(ui: &mut Ui, d: &hallway_engine::ChannelDetailsView, theme: &Theme, actions: &mut Actions) {
    ui.horizontal(|ui| {
        let heading = ui.add(egui::Label::new(strong(ui, RichText::new(&d.title).size(17.0)).color(theme.text)).truncate());
        heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &d.title));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close = ui.button("Close");
            close.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
            if close.clicked() {
                act(actions, "channel.detailsClose", json!({}));
            }
        });
    });
    ui.add_space(4.0);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, theme.rule));
    ui.add_space(6.0);

    let meta: Vec<&str> = [d.team.as_deref(), d.membership.as_deref()].into_iter().flatten().collect();
    if !meta.is_empty() || d.web_url.is_some() {
        ui.horizontal(|ui| {
            if !meta.is_empty() {
                ui.add(egui::Label::new(RichText::new(meta.join(" · ")).size(SMALL).color(theme.muted)).truncate());
            }
            if let Some(url) = &d.web_url {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let open_btn = ui.add(egui::Button::new(RichText::new("Open in Teams").size(SMALL).color(theme.accent)).frame(false));
                    open_btn.widget_info(|| WidgetInfo::labeled(Role::Link, true, "Open in Teams"));
                    if open_btn.on_hover_text(url).clicked() {
                        act(actions, "link.open", json!({"url": url}));
                    }
                });
            }
        });
        ui.add_space(6.0);
    }
    if d.loading {
        ui.label(RichText::new("Loading channel details…").size(SMALL).color(theme.muted));
        ui.add_space(4.0);
    }
    ScrollArea::vertical().id_salt("channel-details-scroll").auto_shrink([false, false]).show(ui, |ui| {
        let desc_h = ui.label(strong(ui, RichText::new("Description").size(SMALL)).color(theme.muted));
        desc_h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, "Description"));
        match &d.description {
            Some(text) => {
                ui.add(egui::Label::new(RichText::new(text).size(BODY).color(theme.text)).wrap());
            }
            None => {
                ui.label(RichText::new("No description.").size(SMALL).color(theme.muted));
            }
        }
        ui.add_space(10.0);

        let members_title = format!("Members ({})", d.members.len());
        let mem_h = ui.label(strong(ui, RichText::new(&members_title).size(SMALL)).color(theme.muted));
        mem_h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &members_title));
        if let Some(note) = &d.members_note {
            ui.add(egui::Label::new(RichText::new(note).size(SMALL).color(theme.muted)).wrap());
        }
        if d.members.is_empty() {
            ui.label(RichText::new("No members listed yet.").size(SMALL).color(theme.muted));
        } else {
            for m in &d.members {
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
                    paint_presence_dot(ui.painter(), dot_rect.center(), 4.0, m.presence, theme.surface, theme);
                    let btn = ui.add(egui::Button::new(RichText::new(&m.name).size(BODY).color(theme.text)).frame(false));
                    btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, &m.name));
                    if btn.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        act(actions, "profile.open", json!({"person": m.id}));
                    }
                    status_badge_widget(ui, m.status_icon.as_deref(), m.status_emoji.as_deref(), m.status_text.as_deref(), theme);
                });
            }
        }
        ui.add_space(10.0);

        let files_title = format!("Files ({})", d.files.len());
        let files_h = ui.label(strong(ui, RichText::new(&files_title).size(SMALL)).color(theme.muted));
        files_h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &files_title));
        if let Some(note) = &d.files_note {
            ui.add(egui::Label::new(RichText::new(note).size(SMALL).color(theme.muted)).wrap());
        }
        if d.files.is_empty() && d.files_note.is_none() {
            ui.label(RichText::new("No files in this channel.").size(SMALL).color(theme.muted));
        } else {
            for f in &d.files {
                let prefix = if f.folder { "Folder: " } else { "" };
                let mut meta_parts = Vec::new();
                if let Some(size) = f.size {
                    meta_parts.push(hallway_model::format_bytes(size));
                }
                if let Some(by) = &f.modified_by {
                    meta_parts.push(format!("Updated by {by}"));
                }
                let label =
                    if meta_parts.is_empty() { format!("{prefix}{}", f.name) } else { format!("{prefix}{} · {}", f.name, meta_parts.join(" · ")) };
                ui.horizontal(|ui| {
                    let btn = ui.add(egui::Button::new(RichText::new(&label).size(SMALL).color(theme.accent)).frame(false));
                    btn.widget_info(|| WidgetInfo::labeled(Role::Link, true, &label));
                    if btn.on_hover_text(&f.url).clicked() {
                        act(actions, "link.open", json!({"url": f.url}));
                    }
                    if !f.folder && hallway_model::is_markdown_name(&f.name) {
                        let pb = ui.add(egui::Button::new(RichText::new("Preview").size(SMALL).color(theme.muted)).frame(false));
                        pb.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Preview {}", f.name)));
                        if pb.on_hover_text("Open formatted Markdown preview").clicked() {
                            act(actions, "document.open", json!({"url": f.url, "title": f.name}));
                        }
                    }
                });
            }
        }
    });
}

/// The emoji picker: what is typed, then the emoji as a grid of buttons (recent ones first);
/// the one under the cursor is named below. A click reacts with it.
fn emoji_picker(ui: &mut Ui, p: &hallway_engine::PickerView, for_status: bool, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(egui::Id::unique("emoji-picker")).show(&ctx, |ui| {
        ui.set_width(f32::from(u16::try_from(p.columns).unwrap_or(8)) * 40.0);
        let title = if for_status { "Choose a status emoji" } else { "Add a reaction" };
        ui.label(strong(ui, RichText::new(title).size(BODY)).color(theme.text));
        let r = Frame::new().stroke(Stroke::new(2.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if p.query.is_empty() {
                ui.label(RichText::new("Find an emoji").size(BODY).color(theme.muted));
            } else {
                ui.label(with_caret(layout(&p.query, theme, BODY), theme));
            }
        });
        let r = r.response.interact(Sense::focusable_noninteractive());
        r.widget_info(|| WidgetInfo::text_edit(true, &p.query, &p.query, "Find an emoji"));
        r.request_focus();
        keep_keys(ui, r.id);
        ui.add_space(4.0);
        if let Some(e) = &p.empty {
            ui.label(RichText::new(e).color(theme.muted));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Skin tone").size(SMALL).color(theme.muted));
            for (i, hand) in p.tones.iter().enumerate() {
                let chosen = usize::from(p.tone) == i;
                let r = ui.add(egui::Button::new(RichText::new(hand).size(16.0)).selected(chosen));
                r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, TONE_NAMES.get(i).copied().unwrap_or("Skin tone")));
                if pointed(ui, &r) {
                    act(actions, "emoji.skinTone", json!({"tone": i}));
                }
            }
        });
        picker_grid(ui, p, theme, actions);
        if let Some(item) = p.items.iter().find(|i| i.selected) {
            let code = item.code.as_deref().unwrap_or_default();
            ui.label(RichText::new(format!("{}  {}  {code}", item.emoji, item.name)).size(SMALL).color(theme.muted));
        }
    });
    if modal.should_close() {
        act(actions, "picker.close", json!({}));
    }
}

/// What each skin tone is called, default first.
const TONE_NAMES: [&str; 6] =
    ["Default skin tone", "Light skin tone", "Medium-light skin tone", "Medium skin tone", "Medium-dark skin tone", "Dark skin tone"];

/// A custom reaction's picture, when it is ready.
fn reaction_picture(ui: &Ui, rv: &hallway_engine::ReactionView) -> Option<egui::Image<'static>> {
    let id = rv.picture.as_ref()?;
    let pictures: Option<Pictures> = ui.ctx().data(|d| d.get_temp(egui::Id::unique(PICTURES)));
    let (texture, _) = pictures.as_ref()?.get(id.as_str())?;
    Some(egui::Image::new((*texture, egui::vec2(16.0, 16.0))))
}

/// A line of the picker: a group's heading, or a row of emoji (their indices).
enum PickerLine<'a> {
    Heading(&'a str),
    Row(std::ops::Range<usize>),
}

/// The picker's lines: each group under its heading, in rows of `columns`.
fn picker_lines(p: &hallway_engine::PickerView) -> Vec<PickerLine<'_>> {
    let mut lines = Vec::new();
    let mut i = 0;
    while i < p.items.len() {
        let group = p.items[i].group.as_str();
        let end = p.items[i..].iter().position(|it| it.group != group).map_or(p.items.len(), |n| i + n);
        lines.push(PickerLine::Heading(group));
        let mut start = i;
        while start < end {
            let stop = (start + p.columns.max(1)).min(end);
            lines.push(PickerLine::Row(start..stop));
            start = stop;
        }
        i = end;
    }
    lines
}

/// The picker's emoji under their groups' headings. Only the lines in view are laid out (there
/// are close to two thousand emoji); the view follows the keyboard's cursor when it moves.
fn picker_grid(ui: &mut Ui, p: &hallway_engine::PickerView, theme: &Theme, actions: &mut Actions) {
    const LINE: f32 = 36.0;
    const HEIGHT: f32 = 260.0;
    let lines = picker_lines(p);
    let selected = p.items.iter().position(|i| i.selected).unwrap_or(0);
    let at = lines.iter().position(|l| matches!(l, PickerLine::Row(r) if r.contains(&selected))).unwrap_or(0);
    let id = egui::Id::unique("emoji-picker-cursor");
    let now = (selected, p.query.clone());
    let moved = ui.ctx().data_mut(|d| {
        let before: Option<(usize, String)> = d.get_temp(id);
        d.insert_temp(id, now.clone());
        before != Some(now)
    });
    let mut area = ScrollArea::vertical().id_salt("emoji-grid").max_height(HEIGHT).auto_shrink([false, true]);
    if moved {
        let line = f32::from(u16::try_from(at).unwrap_or(u16::MAX));
        area = area.vertical_scroll_offset((line * LINE - HEIGHT / 2.0 + LINE / 2.0).max(0.0));
    }
    area.show_rows(ui, LINE, lines.len(), |ui, range| {
        for line in &lines[range] {
            match line {
                PickerLine::Heading(h) => {
                    ui.allocate_ui(egui::vec2(ui.available_width(), LINE - ui.spacing().item_spacing.y), |ui| {
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                            ui.label(strong(ui, RichText::new(*h).size(SMALL)).color(theme.muted))
                        });
                    });
                }
                PickerLine::Row(r) => {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for i in r.clone() {
                            picker_cell(ui, i, &p.items[i], actions);
                        }
                    });
                }
            }
        }
    });
}

fn picker_cell(ui: &mut Ui, i: usize, item: &hallway_engine::PickerItem, actions: &mut Actions) {
    let b = egui::Button::new(RichText::new(&item.emoji).size(20.0)).min_size(egui::vec2(36.0, 32.0)).selected(item.selected);
    let r = ui.add(b).on_hover_text(format!("{}  {}", item.name, item.code.as_deref().unwrap_or_default()));
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, item.selected, format!("{} {}", item.emoji, item.name)));
    if pointed(ui, &r) {
        act(actions, "picker.accept", json!({"index": i}));
    }
}

fn sidebar(ui: &mut Ui, view: &View, theme: &Theme, actions: &mut Actions) {
    let sidebar_w = ui.available_width();
    let (head_rect, _) = ui.allocate_exact_size(egui::vec2(sidebar_w, 24.0), Sense::empty());
    let mut head_ui = ui.new_child(egui::UiBuilder::new().max_rect(head_rect).layout(Layout::left_to_right(Align::Center)));
    head_ui.set_clip_rect(ui.clip_rect().intersect(head_rect));
    head_ui.spacing_mut().item_spacing.x = 7.0;
    crate::brand::paint_brand_icon(&mut head_ui, 22.0);
    let brand_title = if view.account.profiles.len() > 1 {
        view.account.profiles.iter().find(|p| p.id == view.account.active_profile).map_or("Hallway", |p| p.label.as_str())
    } else {
        "Hallway"
    };
    let title_w = (sidebar_w - 22.0 - 24.0 - 14.0).max(40.0);
    head_ui.allocate_ui_with_layout(egui::vec2(title_w, 24.0), Layout::left_to_right(Align::Center), |ui| {
        let h = ui.add(egui::Label::new(strong(ui, RichText::new(brand_title).size(16.0)).color(theme.text)).truncate());
        h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, brand_title));
    });
    head_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), Sense::click());
        if r.hovered() {
            ui.painter().rect_filled(rect, 5, theme.chip);
        }
        let col = if r.hovered() { theme.text } else { theme.muted };
        crate::settings::paint_gear_icon(ui.painter(), rect.center(), col);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Settings"));
        if r.on_hover_text("Settings (Ctrl+,)").clicked() {
            act(actions, "settings.open", json!({}));
        }
    });
    if view.account.mode == hallway_engine::AccountMode::Demo {
        ui.add_space(4.0);
        Frame::new().fill(theme.surface).stroke(Stroke::new(1.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(8, 4)).show(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Demo mode").size(SMALL).color(theme.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = ui.add(egui::Button::new(RichText::new("Sign in").size(SMALL).color(theme.accent)).frame(false));
                        btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Sign in to Microsoft Teams"));
                        if btn.clicked() {
                            act(actions, "account.leaveDemo", json!({}));
                        }
                    });
                });
            },
        );
    }
    ui.add_space(2.0);
    if let Some(me) = &view.me {
        let presence_text = match (&view.my_presence, &view.my_activity) {
            (Some(p), Some(a)) => Some(format!("{p} · {a}")),
            (Some(p), None) => Some(p.clone()),
            (None, Some(a)) => Some(a.clone()),
            (None, None) => None,
        };
        let line = match &presence_text {
            Some(p) => format!("{me}  ·  {p}"),
            None => me.clone(),
        };
        ui.horizontal(|ui| {
            ui.set_max_width(sidebar_w);
            if let Some(pr) = view.my_presence_kind.filter(|p| *p != Presence::Unknown) {
                let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), Sense::hover());
                paint_presence_dot(ui.painter(), dot_rect.center(), 4.2, pr, theme.sidebar, theme);
            }
            let r = ui.add(egui::Label::new(RichText::new(&line).size(SMALL).color(theme.muted)).truncate());
            r.on_hover_text("Click your status below or press Ctrl+Shift+Y to update status & availability.");
        });
    }
    if view.can_set_status || view.my_status.is_some() {
        ui.add_space(4.0);
        let (rect, r) = ui.allocate_exact_size(egui::vec2(sidebar_w, 26.0), Sense::click());
        let p = ui.painter();
        let fill = theme.surface;
        let border = if r.hovered() && view.can_set_status { theme.muted } else { theme.control_border };
        p.rect(rect, 6, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
        let (label_text, color) = match &view.my_status {
            Some(s) => (s.as_str(), theme.text),
            None => ("Set a status…", theme.muted),
        };
        let mut job = egui::text::LayoutJob::simple_singleline(label_text.to_string(), egui::FontId::proportional(SMALL), color);
        job.wrap =
            egui::text::TextWrapping {
                max_width: (rect.width() - 18.0).max(24.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…')
            };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        p.galley(egui::pos2(rect.left() + 9.0, rect.center().y - galley.size().y / 2.0), galley, color);
        let accessible = match (&view.my_status, &view.my_status_until) {
            (Some(s), Some(u)) => format!("Status: {s}, {u}"),
            (Some(s), None) => format!("Status: {s}"),
            (None, _) => "Set a status".to_string(),
        };
        r.widget_info(|| WidgetInfo::labeled(Role::Button, view.can_set_status, &accessible));
        let tip = match (&view.my_status, &view.my_status_until) {
            (Some(s), Some(u)) => format!("{s} · {u}\nClick or press Ctrl+Shift+Y to change"),
            (Some(s), None) => format!("{s}\nClick or press Ctrl+Shift+Y to change"),
            (None, _) => "Set a status or availability (Ctrl+Shift+Y)".to_string(),
        };
        let r = r.on_hover_text(tip);
        if view.can_set_status && r.clicked() {
            act(actions, "status.open", json!({}));
        }
    }
    if let Some(saved) = &view.saved {
        // Said in words, not by colour; a status, so a screen reader hears when it changes.
        let r = ui.add(egui::Label::new(RichText::new(saved).size(SMALL).color(theme.mention).background_color(theme.mention_bg)).wrap());
        r.widget_info(|| WidgetInfo::labeled(Role::Status, true, saved));
    }
    ui.add_space(6.0);
    // A field to search from, as tall as a row, its key at its right end.
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let p = ui.painter();
    p.rect(rect, 6, theme.surface, Stroke::new(1.0, if r.hovered() { theme.muted } else { theme.control_border }), egui::StrokeKind::Inside);
    p.text(rect.left_center() + egui::vec2(10.0, 0.0), egui::Align2::LEFT_CENTER, "Jump to…", egui::FontId::proportional(BODY), theme.muted);
    p.text(rect.right_center() - egui::vec2(10.0, 0.0), egui::Align2::RIGHT_CENTER, "Ctrl+K", egui::FontId::proportional(SMALL), theme.muted);
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Jump to…  Ctrl+K"));
    if r.clicked() {
        act(actions, "nav.quickSwitch", json!({}));
    }
    ui.add_space(6.0);
    ScrollArea::vertical().id_salt("sidebar-scroll").auto_shrink([false, false]).show(ui, |ui| {
        for s in &view.sidebar.shortcuts {
            // "Threads  2 new": the count in words, not only a colour.
            // Laid out as the rows below, its count in a pill as theirs are.
            let text = if s.new > 0 { format!("{}   {} new", s.label, s.new) } else { s.label.clone() };
            let rich = if s.new > 0 {
                strong(ui, RichText::new(&s.label).size(BODY)).color(theme.text)
            } else {
                RichText::new(&s.label).size(BODY).color(theme.muted)
            };
            let row_w = ui.available_width();
            let count = (s.new > 0).then(|| s.new.to_string());
            let trailing_w = count.as_deref().map_or(0.0, |c| pill_size(ui, c).x + 4.0);
            let (full_rect, _) = ui.allocate_exact_size(egui::vec2(row_w, COMPACT_ROW_HEIGHT), Sense::empty());
            let mut row_ui = ui.new_child(egui::UiBuilder::new().max_rect(full_rect).layout(Layout::left_to_right(Align::Center)));
            row_ui.set_clip_rect(ui.clip_rect().intersect(full_rect));
            row_ui.spacing_mut().item_spacing.x = 4.0;
            let w = (row_w - trailing_w).max(40.0);
            let r = row_button(&mut row_ui, None, rich, None, s.selected, egui::vec2(w, COMPACT_ROW_HEIGHT), theme);
            if let Some(c) = count.as_deref() {
                pill(&mut row_ui, c, theme.on_accent, theme.accent);
            }
            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &text));
            if r.clicked() {
                act(actions, &s.command, s.params.clone());
            }
        }
        if !view.sidebar.shortcuts.is_empty() {
            ui.add_space(6.0);
        }
        for section in &view.sidebar.sections {
            sidebar_section(ui, section, view.focus == Focus::Sidebar, theme, actions);
        }
        if let Some(status) = &view.sidebar.status {
            ui.add_space(8.0);
            let r = ui.label(RichText::new(status).size(SMALL).italics().color(theme.muted));
            r.widget_info(|| WidgetInfo::labeled(Role::Status, true, status));
        }
    });
}

fn sidebar_section(ui: &mut Ui, s: &SidebarSection, focused: bool, theme: &Theme, actions: &mut Actions) {
    ui.add_space(8.0);
    let mut title = s.title.clone();
    if s.collapsed && s.unread > 0 {
        title.push_str(&format!("  ({} unread)", s.unread));
    }
    // Its triangle where the rows have their marks, its title where they have their names,
    // and an inline search icon button on the right when the section offers browsing all items.
    let row_w = ui.available_width();
    let action_w = if s.action.is_some() { 26.0 } else { 0.0 };
    ui.horizontal(|ui| {
        ui.set_max_width(row_w);
        ui.spacing_mut().item_spacing.x = 0.0;
        let size = egui::vec2((row_w - action_w - 8.0).max(60.0), COMPACT_ROW_HEIGHT);
        let r = row_button(
            ui,
            Some(if s.collapsed { "▸" } else { "▾" }),
            strong(ui, RichText::new(&title).size(BODY)).color(theme.muted),
            None,
            false,
            size,
            theme,
        );
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, !s.collapsed, &title));
        if r.clicked() {
            act(actions, "sidebar.toggleSection", json!({"section": s.id}));
        }
        if let Some(a) = &s.action {
            let (rect, sr) = ui.allocate_exact_size(egui::vec2(24.0, COMPACT_ROW_HEIGHT), Sense::click());
            let sr = sr.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&a.label);
            sr.widget_info(|| WidgetInfo::labeled(Role::Button, true, &a.label));
            let color = if sr.hovered() { theme.accent } else { theme.muted };
            if sr.hovered() {
                ui.painter().rect_filled(rect.shrink(2.0), 4.0, theme.chip);
            }
            // Paint a crisp magnifying glass so it scales cleanly without relying on font glyphs.
            let c = rect.center() - egui::vec2(1.5, 1.5);
            let radius = 4.2;
            let p = ui.painter();
            p.circle_stroke(c, radius, Stroke::new(1.5, color));
            p.line_segment([c + egui::vec2(3.0, 3.0), c + egui::vec2(6.5, 6.5)], Stroke::new(1.6, color));
            if pointed(ui, &sr) {
                act(actions, &a.command, a.params.clone());
            }
        }
    });
    if let Some(empty) = &s.empty
        && s.rows.is_empty()
    {
        ui.label(RichText::new(empty).size(SMALL).color(theme.muted));
    }
    // A list of channels, with no pictures to fill its rows, is drawn closer together.
    let height = if s.rows.iter().all(|r| r.avatar.is_none()) { COMPACT_ROW_HEIGHT } else { ROW_HEIGHT };
    for row in &s.rows {
        let unread = row.unread > 0 && !row.muted;
        let mut text = RichText::new(&row.label).size(BODY);
        text = if unread { strong(ui, text).color(theme.text) } else { text.color(theme.muted) };
        let row_w = ui.available_width();
        let row_id = ui.make_persistent_id(("sidebar-row", s.id.as_str(), row.conversation.as_str()));
        let was_hovered: bool = ui.ctx().data(|d| d.get_temp(row_id)).unwrap_or(false);
        let has_badge = row.active_call || row.mentions > 0 || unread;
        let show_remove = was_hovered && !has_badge;
        let trailing = sidebar_trailing(row, unread, show_remove);
        let trailing_w = sidebar_trailing_width(ui, &trailing);
        // Reserve the exact row rect so a badge or button can never expand the resizable sidebar.
        let (row_rect, _) = ui.allocate_exact_size(egui::vec2(row_w, height), Sense::empty());
        let mut row_ui = ui.new_child(egui::UiBuilder::new().max_rect(row_rect).layout(Layout::left_to_right(Align::Center)));
        row_ui.set_clip_rect(ui.clip_rect().intersect(row_rect));
        row_ui.spacing_mut().item_spacing.x = 4.0;
        let w = (row_w - trailing_w).max(40.0);
        let r = match &row.avatar {
            Some(a) => person_row_button(&mut row_ui, a, row, text, egui::vec2(w, height), theme),
            None => row_button(&mut row_ui, Some(row.prefix.as_str()), text, None, row.selected, egui::vec2(w, height), theme),
        };
        let remove_hovered = draw_sidebar_trailing(&mut row_ui, &trailing, row, height, theme, actions);
        let hovered_now = remove_hovered || r.hovered() || ui.rect_contains_pointer(row_rect);
        ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered_now));
        // Read as shown, then the whole name where the row shortens it.
        let mut label = row.label.clone();
        if row.full_name != row.label {
            label.push_str(&format!(", {}", row.full_name));
        }
        if let Some(p) = row.presence {
            label.push_str(&format!(" ({})", presence_words(p)));
        }
        if let Some(st) = &row.status_text {
            label.push_str(&format!(", status: {st}"));
        }
        match (row.unread, row.mentions) {
            (0, _) if !row.unread_known => label.push_str(", unread not known until opened"),
            (0, _) => {}
            (n, 0) => label.push_str(&format!(", {n} unread")),
            (n, m) => label.push_str(&format!(", {n} unread, {m} mentioning you")),
        }
        if row.has_draft {
            label.push_str(", has draft");
        }
        if row.active_call {
            label.push_str(if row.meeting { ", meeting in progress" } else { ", call in progress" });
        }
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, row.selected, &label));
        // The whole name where the row shortens it ("#Leadership" is Leadership › General).
        let r = if row.full_name == row.label { r } else { r.on_hover_text(&row.full_name) };
        let r = match row.status_text.as_deref() {
            Some(st) => r.on_hover_text(st),
            None => r,
        };
        let r = if row.unread_known { r } else { r.on_hover_text("Unread messages are not known until you open it.") };
        if row.selected && focused {
            r.request_focus();
            keep_keys(ui, r.id);
        }
        if pointed(ui, &r) {
            act(actions, "nav.select", json!({"conversation": row.conversation}));
        }
        r.context_menu(|ui| {
            if row.prefix == "#" {
                if ui.button("Channel details…").clicked() {
                    act(actions, "channel.details", json!({"conversation": row.conversation}));
                    ui.close();
                }
                if ui.button("Rename channel…").clicked() {
                    act(actions, "channel.renameOpen", json!({"conversation": row.conversation}));
                    ui.close();
                }
                if row.custom_name && ui.button("Reset channel name").clicked() {
                    act(actions, "channel.rename", json!({"conversation": row.conversation, "name": ""}));
                    ui.close();
                }
            }
            if ui.button("Remove from sidebar").clicked() {
                act(actions, "sidebar.remove", json!({"conversation": row.conversation}));
                ui.close();
            }
            let star_label = if s.id == "starred" { "Unstar" } else { "Star" };
            if ui.button(star_label).clicked() {
                act(actions, "sidebar.star", json!({"conversation": row.conversation}));
                ui.close();
            }
            let mute_label = if row.muted { "Unmute" } else { "Mute" };
            if ui.button(mute_label).clicked() {
                act(actions, "sidebar.mute", json!({"conversation": row.conversation}));
                ui.close();
            }
            if row.unread > 0 && ui.button("Mark read").clicked() {
                act(actions, "nav.markRead", json!({"conversation": row.conversation}));
                ui.close();
            }
            if row.prefix != "#" && ui.button("Hide chat in Teams").clicked() {
                act(actions, "chat.hide", json!({"conversation": row.conversation}));
                ui.close();
            }
        });
    }
}

/// A row's mark, centred on `c`: a painted presence dot, or the prefix text (`#`, `+`).
fn mark(p: &egui::Painter, c: egui::Pos2, prefix: &str, theme: &Theme) {
    match prefix {
        "●" => {
            p.circle_filled(c, 4.0, theme.available);
        }
        "⊘" => {
            p.circle_stroke(c, 4.0, Stroke::new(1.5, theme.error));
            p.line_segment([c + egui::vec2(-2.8, 2.8), c + egui::vec2(2.8, -2.8)], Stroke::new(1.5, theme.error));
        }
        "◐" => {
            p.circle_stroke(c, 4.0, Stroke::new(1.8, theme.mention));
        }
        "○" => {
            p.circle_stroke(c, 4.0, Stroke::new(1.5, theme.muted));
        }
        // A section's disclosure triangle, open or closed.
        "▾" | "▸" => disclosure(p, c, prefix == "▾", theme.muted),
        other => {
            p.text(c, egui::Align2::CENTER_CENTER, other, egui::FontId::proportional(BODY), theme.muted);
        }
    }
}

/// A painted open or closed triangle for a section header.
fn disclosure(p: &egui::Painter, c: egui::Pos2, open: bool, color: Color32) {
    let pts = if open {
        vec![c + egui::vec2(-4.0, -2.0), c + egui::vec2(4.0, -2.0), c + egui::vec2(0.0, 3.0)]
    } else {
        vec![c + egui::vec2(-2.0, -4.0), c + egui::vec2(3.0, 0.0), c + egui::vec2(-2.0, 4.0)]
    };
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// A caret: a space with the accent behind it, after the typed text.
fn with_caret(mut job: egui::text::LayoutJob, theme: &Theme) -> egui::text::LayoutJob {
    job.append(" ", 0.0, egui::TextFormat { font_id: egui::FontId::proportional(BODY), background: theme.accent, ..Default::default() });
    job
}

/// A full-width, left-aligned row: a list item that reads like one. Hover and selection fill it.
/// A sidebar or list row's height.
const ROW_HEIGHT: f32 = 28.0;
/// A row's height in a sidebar section with no pictures (channels).
const COMPACT_ROW_HEIGHT: f32 = 24.0;

/// A sidebar person row: draws the selection/hover background behind both the avatar (with its
/// presence dot ringed in the row's fill) and the name so the highlight never crops the badge.
/// When the person has an active status/activity, its compact icon is painted directly after the
/// name rather than right-aligned to the sidebar edge.
fn person_row_button(
    ui: &mut Ui,
    a: &hallway_engine::Avatar,
    row: &hallway_engine::SidebarRow,
    text: RichText,
    size: egui::Vec2,
    theme: &Theme,
) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(size.x.max(40.0), size.y), Sense::click());
    let bg = if row.selected {
        theme.selection
    } else if r.hovered() {
        theme.chip
    } else {
        theme.sidebar
    };
    if row.selected || r.hovered() {
        ui.painter().rect_filled(rect, 4, bg);
    }
    let av_top = rect.center().y - AVATAR_SMALL / 2.0;
    let av_rect = egui::Rect::from_min_size(egui::pos2(rect.left() + 4.0, av_top), egui::vec2(AVATAR_SMALL, AVATAR_SMALL));
    paint_person(ui, av_rect, a, row.presence, bg, theme);
    let left = av_rect.right() + 8.0;
    let has_status = row.status_icon.is_some() || row.status_emoji.is_some();
    let icon_reserve = if has_status { 18.0 } else { 0.0 };
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        (rect.right() - left - 6.0 - icon_reserve).max(12.0),
        egui::TextStyle::Body,
    );
    let text_w = galley.size().x;
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(egui::pos2(left, y), galley, theme.text);
    if has_status {
        let cx = (left + text_w + 10.0).min(rect.right() - 8.0);
        paint_status_badge(ui.painter(), egui::pos2(cx, rect.center().y), row.status_icon.as_deref(), row.status_emoji.as_deref(), theme.muted);
    }
    r
}

/// A row's mark (`#`, a presence dot), when it has one, is drawn inside it, before the text.
fn row_button(
    ui: &mut Ui,
    mark_: Option<&str>,
    text: RichText,
    detail: Option<&str>,
    selected: bool,
    size: egui::Vec2,
    theme: &Theme,
) -> egui::Response {
    // Rows about as tall as the sidebar's text is large, with room to breathe.
    let (rect, r) = ui.allocate_exact_size(egui::vec2(size.x.max(40.0), size.y), Sense::click());
    if selected || r.hovered() {
        ui.painter().rect_filled(rect, 4, if selected { theme.selection } else { theme.chip });
    }
    let mut left = rect.left() + 6.0;
    if let Some(prefix) = mark_ {
        // Centred under a photo's centre in the rows that have one; the text after it starts where
        // theirs does.
        mark(ui.painter(), egui::pos2(left + 5.0, rect.center().y), prefix, theme);
        left += AVATAR_SMALL - 6.0 + 6.0;
    }
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Truncate), rect.right() - left - 6.0, egui::TextStyle::Body);
    let y = rect.center().y - galley.size().y / 2.0;
    let text_w = galley.size().x;
    ui.painter().galley(egui::pos2(left, y), galley, theme.text);
    if let Some(d) = detail {
        let x = left + text_w + 10.0;
        if x < rect.right() - 20.0 {
            let g = ui.painter().layout_no_wrap(d.to_string(), egui::FontId::proportional(SMALL), theme.muted);
            ui.painter().galley(egui::pos2(x, rect.center().y - g.size().y / 2.0), g, theme.muted);
        }
    }
    r
}

enum SidebarTrailing {
    Remove,
    ActiveCall { label: &'static str, can_join: bool },
    Mentions(String),
    Unread(String),
    Draft,
    None,
}

fn sidebar_trailing(row: &hallway_engine::SidebarRow, unread: bool, show_remove: bool) -> SidebarTrailing {
    if show_remove {
        SidebarTrailing::Remove
    } else if row.active_call {
        SidebarTrailing::ActiveCall { label: if row.meeting { "Join" } else { "Call" }, can_join: row.active_call_can_join }
    } else if row.mentions > 0 {
        SidebarTrailing::Mentions(format!("@{}", row.mentions))
    } else if unread {
        SidebarTrailing::Unread(row.unread.to_string())
    } else if row.has_draft {
        SidebarTrailing::Draft
    } else {
        SidebarTrailing::None
    }
}

fn sidebar_trailing_width(ui: &Ui, trailing: &SidebarTrailing) -> f32 {
    match trailing {
        SidebarTrailing::Remove | SidebarTrailing::Draft | SidebarTrailing::None => 24.0,
        SidebarTrailing::ActiveCall { label, .. } => (pill_size(ui, label).x + 4.0).max(24.0),
        SidebarTrailing::Mentions(t) | SidebarTrailing::Unread(t) => (pill_size(ui, t).x + 4.0).max(24.0),
    }
}

fn draw_sidebar_trailing(
    ui: &mut Ui,
    trailing: &SidebarTrailing,
    row: &hallway_engine::SidebarRow,
    height: f32,
    theme: &Theme,
    actions: &mut Actions,
) -> bool {
    match trailing {
        SidebarTrailing::Remove => {
            let rm = ui
                .add_sized(egui::vec2(20.0, height), egui::Button::new(RichText::new("x").size(SMALL).color(theme.muted)).frame(false))
                .on_hover_text("Remove from sidebar");
            rm.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Remove {} from sidebar", row.label)));
            let hovered = rm.hovered();
            if pointed(ui, &rm) {
                act(actions, "sidebar.remove", json!({"conversation": row.conversation}));
            }
            hovered
        }
        SidebarTrailing::ActiveCall { label, can_join: true } => {
            let tip = if row.meeting { "Join meeting in Teams" } else { "Join call in Teams" };
            let btn = pill_button(ui, label, theme.on_accent, theme.accent).on_hover_text(tip);
            let a11y = if row.meeting { format!("Join {}", row.label) } else { format!("Call in {}, join", row.label) };
            btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, &a11y));
            if pointed(ui, &btn) {
                act(actions, "call.join", json!({"conversation": row.conversation}));
            }
            false
        }
        SidebarTrailing::ActiveCall { label, can_join: false } => {
            pill(ui, label, theme.on_accent, theme.accent);
            false
        }
        SidebarTrailing::Mentions(text) => {
            pill(ui, text, theme.mention, theme.mention_bg);
            false
        }
        SidebarTrailing::Unread(text) => {
            pill(ui, text, theme.on_accent, theme.accent);
            false
        }
        SidebarTrailing::Draft => {
            draft_mark(ui, theme);
            false
        }
        SidebarTrailing::None => false,
    }
}

fn pill_galley(ui: &Ui, text: &str, fg: Color32) -> std::sync::Arc<egui::Galley> {
    egui::WidgetText::from(strong(ui, RichText::new(text).size(SMALL)).color(fg)).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    )
}

fn pill_size(ui: &Ui, text: &str) -> egui::Vec2 {
    let g = pill_galley(ui, text, Color32::WHITE);
    egui::vec2(g.size().x.ceil() + 12.0, (g.size().y.ceil() + 2.0).max(16.0))
}

fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let g = pill_galley(ui, text, fg);
    let size = egui::vec2(g.size().x.ceil() + 12.0, (g.size().y.ceil() + 2.0).max(16.0));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 8, bg);
    let pos = egui::pos2(rect.center().x - g.size().x / 2.0, rect.center().y - g.size().y / 2.0);
    ui.painter().galley(pos, g, fg);
}

fn pill_button(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    let g = pill_galley(ui, text, fg);
    let size = egui::vec2(g.size().x.ceil() + 12.0, (g.size().y.ceil() + 2.0).max(16.0));
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter().rect_filled(rect, 8, bg);
    if r.hovered() {
        ui.painter().rect_stroke(rect, 8, Stroke::new(1.0, fg), egui::StrokeKind::Inside);
    }
    let pos = egui::pos2(rect.center().x - g.size().x / 2.0, rect.center().y - g.size().y / 2.0);
    ui.painter().galley(pos, g, fg);
    r
}

/// Compact painted pencil icon for sidebar rows with an unsent draft (fixed 18px width so it
/// never widens the resizable sidebar panel).
fn draft_mark(ui: &mut Ui, theme: &Theme) {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let stroke = Stroke::new(1.4, theme.muted);
    // Diagonal pencil shaft from bottom-left to top-right, with a tiny tip at bottom-left.
    p.line_segment([c + egui::vec2(-3.5, 3.5), c + egui::vec2(4.0, -4.0)], stroke);
    p.line_segment([c + egui::vec2(-5.0, 5.0), c + egui::vec2(-3.5, 3.5)], Stroke::new(1.0, theme.muted));
    p.line_segment([c + egui::vec2(2.0, -5.5), c + egui::vec2(5.5, -2.0)], Stroke::new(1.2, theme.muted));
    r.on_hover_text("Unsent draft");
}

/// Clicked by the pointer or a screen reader. Enter and Space on a focused row belong to the
/// keymap (as in the terminal), so egui's own "the focused widget was pressed" does not count.
pub(crate) fn pointed(ui: &Ui, r: &egui::Response) -> bool {
    r.clicked() && !ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
}

/// The focused pane takes Tab, arrows and Esc itself: they go to the keymap, not egui's focus.
pub(crate) fn keep_keys(ui: &Ui, id: egui::Id) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
    });
}

fn header(ui: &mut Ui, title: &str, subtitle: Option<&str>, theme: &Theme, close: Option<&mut Actions>) {
    ui.horizontal(|ui| {
        let r = ui.add(egui::Label::new(strong(ui, RichText::new(title).size(17.0)).color(theme.text)).truncate());
        r.widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
        if let Some(s) = subtitle {
            ui.add(egui::Label::new(RichText::new(s).size(SMALL).color(theme.muted)).truncate());
        }
        if let Some(actions) = close {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    act(actions, "thread.close", json!({}));
                }
            });
        }
    });
    ui.add_space(4.0);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, theme.rule));
    ui.add_space(6.0);
}

/// The reader: each conversation's unread messages (or each thread) under its name, with Mark
/// read and Open beside it, read here without opening each.
fn reader(ui: &mut Ui, r: &hallway_engine::ReaderView, focused: bool, theme: &Theme, actions: &mut Actions) {
    header(ui, &r.title, r.note.as_deref(), theme, None);
    if let Some(e) = &r.empty {
        ui.label(RichText::new(e).color(theme.muted));
        return;
    }
    let selected = r.blocks.iter().position(|b| b.selected).unwrap_or(0);
    let follow_cursor = cursor_moved(ui.ctx(), egui::Id::unique("reader-cursor"), (selected, r.blocks.len()));
    ScrollArea::vertical().id_salt("reader").auto_shrink([false, false]).show(ui, |ui| {
        for (i, b) in r.blocks.iter().enumerate() {
            let stroke = if b.selected && focused { Stroke::new(2.0, theme.accent) } else { Stroke::new(1.0, theme.control_border) };
            let frame = Frame::new().stroke(stroke).corner_radius(6).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let title = ui.label(strong(ui, RichText::new(&b.title).size(BODY)).color(theme.text));
                    title.widget_info(|| WidgetInfo::labeled(Role::Heading, true, format!("{}, {}", b.title, b.detail)));
                    ui.label(RichText::new(&b.detail).size(SMALL).color(theme.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Open").clicked() {
                            act(actions, "reader.go", json!({"index": i}));
                        }
                        let clear_label = if r.kind == hallway_engine::ReaderKind::Drafts { "Discard" } else { "Mark read" };
                        if ui.button(clear_label).clicked() {
                            act(actions, "reader.markRead", json!({"index": i}));
                        }
                    });
                });
                if let Some(draft) = &b.draft {
                    ui.add(egui::Label::new(RichText::new(draft).size(BODY).color(theme.text)).wrap());
                } else {
                    if b.loading && b.rows.is_empty() {
                        ui.label(RichText::new("Loading…").size(SMALL).color(theme.muted));
                    }
                    let mut block_actions = Actions::new();
                    let _ = rows(
                        ui,
                        &b.rows,
                        &format!("reader-{i}"),
                        RowMode { focused: false, follow_cursor: false, threads: true },
                        theme,
                        &mut block_actions,
                    );
                    for (id, mut params) in block_actions {
                        if id == "timeline.select" {
                            continue;
                        }
                        if id != "link.open"
                            && let Some(obj) = params.as_object_mut()
                        {
                            obj.entry("conversation").or_insert_with(|| json!(b.conversation));
                        }
                        actions.push((id, params));
                    }
                }
            });
            if b.selected && follow_cursor {
                frame.response.scroll_to_me(None);
            }
            ui.add_space(8.0);
        }
    });
}

/// Whether the keyboard cursor in a scrollable list moved since the previous frame.
/// `scroll_to_me` is called only when this returns `true`, so wheel/trackpad scrolling never
/// snaps back to the selected row.
fn cursor_moved<T: PartialEq + Clone + Send + Sync + 'static>(ctx: &egui::Context, id: egui::Id, now: T) -> bool {
    let discarding = ctx.will_discard();
    ctx.data_mut(|d| {
        let before: Option<T> = d.get_temp(id);
        if !discarding {
            d.insert_temp(id, now.clone());
        }
        before.as_ref() != Some(&now)
    })
}

/// Re-run layout in the same frame when a scroll offset settled after painting (avoiding both a
/// one-frame flash and waiting for the idle repaint timer). Falls back to an immediate repaint
/// when the pass limit has already been reached.
fn settle_scroll_pass(ctx: &egui::Context, reason: &'static str) -> bool {
    ctx.request_discard(reason);
    if ctx.will_discard() {
        true
    } else {
        ctx.request_repaint();
        false
    }
}

fn timeline(
    ui: &mut Ui,
    t: &TimelineView,
    composer_view: Option<&ComposerView>,
    focus: Focus,
    details_open: bool,
    theme: &Theme,
    actions: &mut Actions,
) {
    ui.horizontal(|ui| {
        if let Some(name) = t.person_name.as_deref() {
            if let Some(av) = &t.person_avatar {
                let pr = person(ui, av, t.person_presence, 24.0, theme.surface, theme);
                if let Some(p) = t.person_presence.filter(|p| *p != Presence::Unknown) {
                    pr.on_hover_text(presence_words(p));
                }
            } else if let Some(p) = t.person_presence.filter(|p| *p != Presence::Unknown) {
                let (dot_rect, dr) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
                paint_presence_dot(ui.painter(), dot_rect.center(), 4.5, p, theme.surface, theme);
                dr.on_hover_text(presence_words(p));
            }
            let mut heading_label = name.to_string();
            if let Some(p) = t.person_presence.filter(|p| *p != Presence::Unknown) {
                heading_label.push_str(&format!(" ({})", presence_words(p)));
            }
            let r = ui.add(egui::Label::new(strong(ui, RichText::new(name).size(17.0)).color(theme.text)).truncate());
            r.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &heading_label));
            status_badge_widget(ui, t.status_icon.as_deref(), t.status_emoji.as_deref(), t.status_text.as_deref(), theme);
            if let Some(custom) = t.custom_status.as_deref() {
                ui.add(egui::Label::new(RichText::new(custom).size(SMALL).color(theme.muted)).truncate());
            }
        } else {
            let r = ui.add(egui::Label::new(strong(ui, RichText::new(&t.title).size(17.0)).color(theme.text)).truncate());
            r.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &t.title));
            if let Some(s) = t.subtitle.as_deref() {
                ui.add(egui::Label::new(RichText::new(s).size(SMALL).color(theme.muted)).truncate());
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if t.is_chat {
                let b = egui::Button::new(RichText::new("Hide").size(SMALL).color(theme.muted)).frame(false);
                if ui.add(b).on_hover_text("Hide chat in Teams").clicked() {
                    act(actions, "chat.hide", json!({"conversation": t.conversation}));
                }
            } else {
                let color = if details_open { theme.accent } else { theme.muted };
                let b = egui::Button::new(RichText::new("Details").size(SMALL).color(color)).frame(false);
                let r = ui.add(b).on_hover_text("Channel description, members and files");
                r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Channel details"));
                if r.clicked() {
                    if details_open {
                        act(actions, "channel.detailsClose", json!({}));
                    } else {
                        act(actions, "channel.details", json!({"conversation": t.conversation}));
                    }
                }
            }
            let mute_label = if t.muted { "Unmute" } else { "Mute" };
            let b = egui::Button::new(RichText::new(mute_label).size(SMALL).color(if t.muted { theme.accent } else { theme.muted })).frame(false);
            if ui.add(b).clicked() {
                act(actions, "sidebar.mute", json!({"conversation": t.conversation, "muted": !t.muted}));
            }
            if t.pinned_count > 0 {
                let label = format!("Pinned ({})", t.pinned_count);
                let b = egui::Button::new(RichText::new(&label).size(SMALL).color(theme.accent)).frame(false);
                if ui.add(b).clicked() {
                    act(actions, "pinned.open", json!({"conversation": t.conversation}));
                }
            }
            if t.can_meet {
                let b = egui::Button::new(RichText::new("Meet").size(SMALL).color(theme.muted)).frame(false);
                let r = ui.add(b).on_hover_text("Post a Teams meeting card here (/meet)");
                r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Meet"));
                if r.clicked() {
                    act(actions, "meeting.create", json!({"conversation": t.conversation}));
                }
            }
            if t.can_call && !t.call_label.is_empty() {
                let b = egui::Button::new(RichText::new(&t.call_label).size(SMALL).color(theme.accent)).frame(false);
                let tip = if t.is_chat { "Ring in Microsoft Teams (Alt+Shift+C)" } else { "Start and join a Teams meeting (Alt+Shift+C)" };
                let r = ui.add(b).on_hover_text(tip);
                r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &t.call_label));
                if r.clicked() {
                    act(actions, "call.start", json!({"conversation": t.conversation}));
                }
            }
        });
    });
    ui.add_space(4.0);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, theme.rule));
    ui.add_space(6.0);
    if let Some(ac) = &t.active_call {
        Frame::new().fill(theme.chip).corner_radius(6).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
                let icon = if ac.is_meeting { "meeting" } else { "call" };
                paint_status_icon(ui.painter(), ir.center(), icon, theme.accent);
                ui.label(RichText::new(&ac.label).size(SMALL).color(theme.text));
                if ac.can_join {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let join_text = if ac.is_meeting { "Join meeting" } else { "Join call" };
                        let btn = ui
                            .add(egui::Button::new(RichText::new(join_text).size(SMALL).color(theme.on_accent)).fill(theme.accent).corner_radius(4));
                        if btn.clicked() {
                            act(actions, "call.join", json!({"conversation": t.conversation}));
                        }
                    });
                }
            });
        });
        ui.add_space(4.0);
    } else if t.meeting.is_some()
        && ui.add(egui::Button::new(RichText::new("Join meeting").size(SMALL).color(theme.on_accent)).fill(theme.accent)).clicked()
    {
        act(actions, "meeting.join", json!({"conversation": t.conversation}));
    }
    egui::Panel::bottom("composer").frame(Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(0, 8))).show(ui, |ui| {
        if let Some(c) = composer_view {
            composer(ui, c, "composer", focus == Focus::Composer, theme, actions);
        }
    });
    let jump_key = egui::Id::unique(("timeline-jump", t.conversation.as_str()));
    let unseen_key = egui::Id::unique(("timeline-unseen", t.conversation.as_str()));
    let unseen_count: usize = ui.ctx().data_mut(|d| d.get_temp::<(String, usize)>(unseen_key)).map_or(0, |(_, n)| n);
    if unseen_count > 0 {
        let label = if unseen_count == 1 { "1 new message below".to_string() } else { format!("{unseen_count} new messages below") };
        egui::Panel::bottom("new-messages-below").frame(Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(0, 2))).show(ui, |ui| {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(&label).size(SMALL).color(theme.on_accent)).fill(theme.accent).corner_radius(12);
                if ui.add(b).clicked() {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(jump_key, f32::MAX);
                        d.remove_temp::<(String, usize)>(unseen_key);
                    });
                }
            });
        });
    }
    let selected_id = (focus == Focus::Timeline)
        .then(|| t.rows.iter().find_map(|r| if let TimelineRow::Message(m) = r { m.selected.then(|| m.id.to_string()) } else { None }))
        .flatten();
    let has_selected = selected_id.is_some();
    let mut area = ScrollArea::vertical().id_salt(("timeline", t.conversation.as_str())).stick_to_bottom(!has_selected).auto_shrink([false, false]);
    if let Some(y) = ui.ctx().data_mut(|d| d.remove_temp::<f32>(jump_key)) {
        area = area.vertical_scroll_offset(y);
    }
    let mut content_top = 0.0f32;
    let mut above_delta = 0.0f32;
    let follow_cursor = match selected_id {
        Some(id) => cursor_moved(ui.ctx(), egui::Id::unique(("timeline-cursor", t.conversation.as_str())), (id, t.rows.len())),
        None => {
            ui.ctx().data_mut(|d| d.remove_temp::<(String, usize)>(egui::Id::unique(("timeline-cursor", t.conversation.as_str()))));
            false
        }
    };
    let out = area.show(ui, |ui| {
        content_top = ui.cursor().top();
        if t.loading {
            ui.label(RichText::new("Loading messages…").color(theme.muted));
        }
        if t.loading_older {
            let r = ui.label(RichText::new("Loading earlier messages…").size(SMALL).color(theme.muted));
            r.widget_info(|| WidgetInfo::labeled(Role::Status, true, "Loading earlier messages"));
        } else if t.more {
            let r = ui.add(egui::Button::new(RichText::new("Load earlier messages").size(SMALL).color(theme.accent)).frame(false));
            if r.clicked() {
                act(actions, "timeline.loadOlder", json!({}));
            }
        }
        if let Some(empty) = &t.empty {
            ui.label(RichText::new(empty).color(theme.muted));
        }
        above_delta =
            rows(ui, &t.rows, t.conversation.as_str(), RowMode { focused: focus == Focus::Timeline, follow_cursor, threads: true }, theme, actions);
    });
    // Near the top, the page before loads; when messages or media arrive above, anchor the scroll
    // offset in the same frame so nothing flashes or jumps.
    let painted_y = (out.inner_rect.top() - content_top).max(0.0);
    let settled_y = out.state.clamped_offset().y;
    let first = t.rows.iter().find_map(|r| if let TimelineRow::Message(m) = r { Some(m.id.to_string()) } else { None }).unwrap_or_default();
    let newest = t.rows.iter().rev().find_map(|r| if let TimelineRow::Message(m) = r { Some(m.id.to_string()) } else { None }).unwrap_or_default();
    let key = egui::Id::unique(("timeline-top", t.conversation.as_str()));
    let height = out.content_size.y;
    let at_bottom = height <= out.inner_rect.height() + 4.0 || settled_y + out.inner_rect.height() >= height - 24.0;
    let discarding = ui.ctx().will_discard();
    if !discarding {
        ui.ctx().data_mut(|d| {
            if at_bottom {
                d.insert_temp(unseen_key, (newest.clone(), 0usize));
            } else if let Some((prev_newest, prev_count)) = d.get_temp::<(String, usize)>(unseen_key) {
                if !prev_newest.is_empty() && prev_newest != newest {
                    let added = t
                        .rows
                        .iter()
                        .rev()
                        .filter_map(|r| if let TimelineRow::Message(m) = r { Some(m.id.as_str()) } else { None })
                        .take_while(|id| *id != prev_newest)
                        .count();
                    d.insert_temp(unseen_key, (newest.clone(), prev_count + added));
                }
            } else {
                d.insert_temp(unseen_key, (newest.clone(), 0usize));
            }
        });
    }
    let before: Option<(String, f32)> = ui.ctx().data_mut(|d| d.get_temp(key));
    let layout_changed = before.as_ref().is_none_or(|(_, was_height)| (height - *was_height).abs() > 0.5);
    let mut discarded = false;
    if let Some((was_first, was_height)) = &before
        && !was_first.is_empty()
        && *was_first != first
        && height > *was_height
        && painted_y + out.inner_rect.height() < *was_height - 2.0
    {
        ui.ctx().data_mut(|d| d.insert_temp(jump_key, painted_y + height - *was_height));
        discarded = settle_scroll_pass(ui.ctx(), "timeline prepend anchor");
    } else if above_delta.abs() > 0.5 && (settled_y - painted_y).abs() <= 1.0 && painted_y > 0.0 {
        ui.ctx().data_mut(|d| d.insert_temp(jump_key, (painted_y + above_delta).max(0.0)));
        discarded = settle_scroll_pass(ui.ctx(), "timeline above-fold anchor");
    } else if layout_changed && (settled_y - painted_y).abs() > 1.0 && out.state.velocity().y.abs() < 0.1 {
        discarded = settle_scroll_pass(ui.ctx(), "timeline scroll settle");
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, (first, height)));
    if !discarded && t.more && !t.loading_older && settled_y < 300.0 {
        act(actions, "timeline.loadOlder", json!({}));
    }
}

/// Heights of message rows drawn before, at one width: rows far outside the visible part of a
/// list take their remembered height instead of being laid out, so a long history costs only
/// what is on screen.
#[derive(Clone, Default)]
struct Heights {
    width: f32,
    by_message: std::collections::HashMap<String, f32>,
}

#[derive(Clone, Copy)]
struct RowMode {
    focused: bool,
    follow_cursor: bool,
    threads: bool,
}

/// Lay out `rows`, returning the net height change of messages whose previous bottom sat above
/// the visible clip rect (so a scrolled-up list can keep visible messages anchored).
fn rows(ui: &mut Ui, rows: &[TimelineRow], list: &str, mode: RowMode, theme: &Theme, actions: &mut Actions) -> f32 {
    let id = egui::Id::unique(("row-heights", list));
    let width = ui.available_width().round();
    let mut heights: Heights = ui.ctx().data_mut(|d| d.get_temp(id)).filter(|h: &Heights| h.width == width).unwrap_or_default();
    heights.width = width;
    let clip = ui.clip_rect();
    // A screen above and below is laid out, so scrolling never shows a gap.
    let (top_edge, bottom_edge) = (clip.top() - clip.height(), clip.bottom() + clip.height());
    let mut above_delta = 0.0f32;
    for row in rows {
        match row {
            TimelineRow::Day { label, new } => rule(ui, label, if *new { theme.new_line } else { theme.muted }, theme),
            TimelineRow::New { label } => rule(ui, label, theme.new_line, theme),
            TimelineRow::Message(m) => {
                let top = ui.cursor().top();
                let prev = heights.by_message.get(m.id.as_str()).copied();
                if !m.selected
                    && let Some(h) = prev
                    && (top + h < top_edge || top > bottom_edge)
                {
                    ui.add_space(h);
                    continue;
                }
                message(ui, m, mode, theme, actions);
                let h = ui.cursor().top() - top;
                if let Some(old) = prev
                    && (top - above_delta) + old <= clip.top()
                    && (h - old).abs() > 0.5
                {
                    above_delta += h - old;
                }
                heights.by_message.insert(m.id.to_string(), h);
            }
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, heights));
    above_delta
}

fn rule(ui: &mut Ui, label: &str, color: Color32, theme: &Theme) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let w = ui.available_width();
        let galley = ui.painter().layout_no_wrap(label.to_string(), egui::FontId::proportional(SMALL), color);
        let (rect, r) = ui.allocate_exact_size(egui::vec2(w, galley.size().y + 4.0), Sense::hover());
        let mid = rect.center().y;
        let text_w = galley.size().x + 16.0;
        let stroke = Stroke::new(1.0, if color == theme.muted { theme.rule } else { color });
        ui.painter().hline(rect.left()..=rect.center().x - text_w / 2.0, mid, stroke);
        ui.painter().hline(rect.center().x + text_w / 2.0..=rect.right(), mid, stroke);
        ui.painter().galley(egui::pos2(rect.center().x - galley.size().x / 2.0, rect.top() + 2.0), galley, color);
        r.widget_info(|| WidgetInfo::labeled(Role::Splitter, true, label));
    });
    ui.add_space(2.0);
}

/// Markup text whose `https://` links open on click, with the hand pointer and full address on
/// hover; empty whitespace past the end of a shorter line is not hit-tested as a link.
fn linked_text(ui: &mut Ui, text: &str, size: f32, mentions: &[String], theme: &Theme, actions: &mut Actions) {
    let bold = crate::fonts::has_bold(ui.ctx()).then(|| crate::fonts::bold_family(ui.ctx()));
    let (mut job, links) = crate::markup::layout_links(text, theme, size, mentions, bold.as_ref());
    let max_w = ui.available_width().min(ui.clip_rect().width()).max(40.0);
    job.wrap.max_width = max_w;
    let galley = ui.painter().layout_job(job);
    let r = ui.add(egui::Label::new(galley.clone()));
    if links.is_empty() {
        return;
    }
    let origin = r.rect.left_top().to_vec2();
    let full_text = galley.text();
    for (i, (range, url)) in links.iter().enumerate() {
        if range.is_empty() {
            continue;
        }
        let label: String = full_text.chars().skip(range.start).take(range.len()).collect();
        let start_rect = galley.pos_from_cursor(egui::text::CCursor::new(range.start));
        let end_rect = galley.pos_from_cursor(egui::text::CCursor::new(range.end));
        let local_rect = if (start_rect.top() - end_rect.top()).abs() < 1.0 {
            egui::Rect::from_min_max(start_rect.min, end_rect.max)
        } else {
            egui::Rect::from_min_max(egui::pos2(0.0, start_rect.top()), egui::pos2(galley.size().x.max(end_rect.right()), end_rect.bottom()))
        };
        let rect = local_rect.translate(origin).intersect(r.rect);
        if rect.width() < 1.0 || rect.height() < 1.0 {
            continue;
        }
        let link_r = ui.interact(rect, r.id.with(("inline-link", i)), Sense::click());
        let accessible = if label.is_empty() { url.clone() } else { label };
        link_r.widget_info(|| WidgetInfo::labeled(Role::Link, true, &accessible));
        let link_r = link_r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
        if link_r.clicked() {
            act(actions, "link.open", json!({"url": url}));
        }
    }
}

/// A message's text. Pipe tables embedded in Markdown messages render as full-width formatted
/// tables alongside normal prose/mentions/links.
fn body(ui: &mut Ui, m: &MessageRow, theme: &Theme, actions: &mut Actions) {
    let segments = split_body_tables(&m.body);
    if segments.len() == 1 && !segments[0].0 {
        linked_text(ui, &m.body, BODY, &m.mentions, theme, actions);
        return;
    }
    for (is_table, chunk) in segments {
        if is_table {
            ui.add_space(4.0);
            crate::markdown::render(ui, &chunk, false, theme, actions);
            ui.add_space(4.0);
        } else if !chunk.trim().is_empty() {
            linked_text(ui, &chunk, BODY, &m.mentions, theme, actions);
        }
    }
}

/// Split a message body into alternating `(is_table, text)` segments while ignoring fenced code.
fn split_body_tables(text: &str) -> Vec<(bool, String)> {
    use hallway_engine::markup::{is_table_separator, split_table_row};
    let raw: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<(bool, String)> = Vec::new();
    let mut prose: Vec<&str> = Vec::new();
    let mut in_fence = false;
    let mut i = 0;
    while i < raw.len() {
        let line = raw[i];
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            prose.push(line);
            i += 1;
            continue;
        }
        if !in_fence && split_table_row(line).is_some() && raw.get(i + 1).is_some_and(|next| is_table_separator(next)) {
            if !prose.is_empty() {
                out.push((false, prose.join("\n")));
                prose.clear();
            }
            let start = i;
            i += 2;
            while i < raw.len() && split_table_row(raw[i]).is_some() {
                i += 1;
            }
            out.push((true, raw[start..i].join("\n")));
            continue;
        }
        prose.push(line);
        i += 1;
    }
    if !prose.is_empty() || out.is_empty() {
        out.push((false, prose.join("\n")));
    }
    out
}

/// Compact inline system row for a call lifecycle event (started, ended, recording, transcript).
fn call_event_row(ui: &mut Ui, m: &MessageRow, ev: &hallway_engine::CallEventView, theme: &Theme, actions: &mut Actions) {
    let fill = if m.selected { theme.selection } else { Color32::TRANSPARENT };
    let row_w = ui.available_width().min(ui.clip_rect().width()).max(120.0);
    Frame::new().fill(fill).corner_radius(4).inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.set_max_width((row_w - 16.0).max(100.0));
        ui.horizontal_wrapped(|ui| {
            let icon = if ev.kind == "recording" || ev.kind == "transcript" { "meeting" } else { "call" };
            let (ir, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
            paint_status_icon(ui.painter(), ir.center(), icon, theme.muted);
            ui.label(RichText::new(&ev.text).size(SMALL).color(theme.text));
            if let Some(detail) = &ev.detail {
                ui.label(RichText::new(format!("· {detail}")).size(SMALL).color(theme.muted));
            }
            ui.label(RichText::new(&m.time).size(SMALL).color(theme.muted)).on_hover_text(&m.full_time);
            if let (Some(label), Some(url)) = (&ev.action_label, &ev.action_url) {
                let btn = ui.add(egui::Button::new(RichText::new(label).size(SMALL).color(theme.accent)).frame(false));
                btn.widget_info(|| WidgetInfo::labeled(Role::Link, true, label));
                if btn.on_hover_text(url).clicked() {
                    act(actions, "link.open", json!({"url": url}));
                }
            }
        });
    });
}

/// Structured meeting card shown on messages carrying a Teams meeting join link.
fn meeting_card_widget(
    ui: &mut Ui,
    message_id: &hallway_model::MessageId,
    card: &hallway_engine::MeetingCardView,
    theme: &Theme,
    actions: &mut Actions,
) {
    ui.add_space(4.0);
    let resp = Frame::new()
        .fill(theme.chip)
        .stroke(Stroke::new(1.0, theme.rule))
        .corner_radius(6)
        .inner_margin(Margin { left: 12, right: 10, top: 8, bottom: 8 })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::hover());
                paint_status_icon(ui.painter(), ir.center(), "meeting", theme.accent);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(strong(ui, RichText::new(&card.subject).size(BODY)).color(theme.text));
                    ui.label(RichText::new("Microsoft Teams meeting").size(SMALL).color(theme.muted));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let join = ui
                        .add(egui::Button::new(RichText::new("Join meeting").size(SMALL).color(theme.on_accent)).fill(theme.accent).corner_radius(4));
                    let join_label = format!("Join meeting {}", card.subject);
                    join.widget_info(|| WidgetInfo::labeled(Role::Button, true, &join_label));
                    if join.on_hover_text("Join in Teams or browser (j)").clicked() {
                        act(actions, "meeting.join", json!({"message": message_id}));
                    }
                });
            });
        });
    let r = resp.response.rect;
    let bar = egui::Rect::from_min_max(r.left_top(), egui::pos2(r.left() + 3.5, r.bottom()));
    ui.painter().rect_filled(bar, egui::CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, theme.accent);
}

fn message(ui: &mut Ui, m: &MessageRow, mode: RowMode, theme: &Theme, actions: &mut Actions) {
    if let Some(ev) = &m.call_event {
        call_event_row(ui, m, ev, theme, actions);
        return;
    }
    let fill = if m.selected { theme.selection } else { Color32::TRANSPARENT };
    // The hover highlight is painted under the row once its rect is known (below).
    let hover_bg = ui.painter().add(egui::Shape::Noop);
    let top = if m.continuation { 1 } else { 6 };
    // Never let wide message content inflate the row past the visible timeline width, so text,
    // tables, reactions and hover actions always stay inside the readable area.
    let row_w = ui.available_width().min(ui.clip_rect().width()).max(120.0);
    // The row's click area is registered before its contents, so a reaction chip or the replies
    // link under the pointer takes the click, not the row.
    let r = ui
        .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
            ui.set_max_width(row_w);
            Frame::new().fill(fill).corner_radius(4).inner_margin(Margin { left: 8, right: 8, top, bottom: 2 }).show(ui, |ui| {
                let inner_w = (row_w - 16.0).max(100.0);
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                let body_w = (inner_w - AVATAR - 6.0 - ui.spacing().item_spacing.x * 2.0).max(80.0);
                // The avatar in a column of its own beside the name and first lines; a message
                // under another by the same person lines up with its text.
                ui.horizontal_top(|ui| {
                    if m.continuation {
                        // Taken like the avatar, item spacing and all, so the text lines up.
                        ui.allocate_exact_size(egui::vec2(AVATAR, 0.0), Sense::hover());
                    } else {
                        avatar(ui, m.avatar.photo.as_ref().map(|p| p.as_str()), AVATAR, theme);
                    }
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.set_width(body_w);
                        ui.set_max_width(body_w);
                        if !m.continuation {
                            ui.horizontal(|ui| {
                                let author_btn = egui::Button::new(strong(ui, RichText::new(&m.author).size(BODY)).color(theme.text)).frame(false);
                                if ui.add(author_btn).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    act(actions, "profile.open", json!({"message": m.id}));
                                }
                                status_badge_widget(
                                    ui,
                                    m.author_status_icon.as_deref(),
                                    m.author_status_emoji.as_deref(),
                                    m.author_status.as_deref(),
                                    theme,
                                );
                                ui.label(RichText::new(&m.time).size(SMALL).color(theme.muted)).on_hover_text(&m.full_time);
                                if m.edited {
                                    ui.label(RichText::new("(edited)").size(SMALL).color(theme.muted));
                                }
                            });
                        }
                        if let Some(q) = &m.quote {
                            linked_text(ui, &format!("> {q}"), SMALL, &[], theme, actions);
                        }
                        if !m.body.is_empty() {
                            body(ui, m, theme, actions);
                        }
                        // Under the message before it there is no author line to say so.
                        if m.continuation && m.edited {
                            ui.label(RichText::new("(edited)").size(SMALL).color(theme.muted));
                        }
                        // A file's preview shows in the file's card, below.
                        for image in m.images.iter().filter(|i| !i.preview) {
                            picture(ui, image, PICTURE_MAX, theme, actions);
                        }
                        if let Some(card) = &m.meeting_card {
                            meeting_card_widget(ui, &m.id, card, theme, actions);
                        } else if m.meeting.is_some() {
                            let r = ui.add(egui::Button::new(RichText::new("Join meeting").size(SMALL).color(theme.on_accent)).fill(theme.accent));
                            if r.clicked() {
                                act(actions, "meeting.join", json!({"message": m.id}));
                            }
                        }
                        for a in &m.attachments {
                            attachment(ui, a, &m.images, &m.documents, theme, actions);
                        }
                        for p in &m.previews {
                            link_preview(ui, p, theme, actions);
                        }
                        match (&m.failed, m.pending) {
                            (Some(f), _) => {
                                ui.label(RichText::new(format!("Not sent: {f}")).size(SMALL).color(theme.error));
                                ui.horizontal(|ui| {
                                    if ui.button(RichText::new("Send again").size(SMALL)).clicked() {
                                        act(actions, "chat.retry", json!({"message": m.id}));
                                    }
                                    if ui.button(RichText::new("Discard").size(SMALL)).clicked() {
                                        act(actions, "chat.discard", json!({"message": m.id}));
                                    }
                                });
                            }
                            (None, true) => {
                                ui.label(RichText::new("Sending…").size(SMALL).color(theme.muted));
                            }
                            (None, false) => {
                                if let Some(c) = &m.change {
                                    ui.label(RichText::new(c).size(SMALL).color(theme.muted));
                                }
                            }
                        }
                        if !m.reactions.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                for rv in &m.reactions {
                                    let pic = reaction_picture(ui, rv);
                                    let shown = rv.display_emoji();
                                    let text = RichText::new(if pic.is_some() { rv.count.to_string() } else { format!("{shown} {}", rv.count) });
                                    let text = text.size(SMALL).color(theme.text);
                                    let b = match pic {
                                        Some(image) => egui::Button::image_and_text(image, text),
                                        None => egui::Button::new(text),
                                    };
                                    let b = b
                                        .fill(if rv.mine { theme.chip_mine } else { theme.chip })
                                        .stroke(Stroke::new(1.0, if rv.mine { theme.accent } else { theme.control_border }))
                                        .corner_radius(10);
                                    let r = ui.add(b);
                                    let r = if rv.custom { r.on_hover_text(format!("{}: your organisation's own emoji", rv.emoji)) } else { r };
                                    let label = format!(
                                        "{shown} {} reaction{}{}",
                                        rv.count,
                                        if rv.count == 1 { "" } else { "s" },
                                        if rv.mine { ", yours" } else { "" }
                                    );
                                    r.widget_info(|| WidgetInfo::selected(Role::Button, true, rv.mine, &label));
                                    if r.clicked() {
                                        act(actions, "chat.react", json!({"message": m.id, "emoji": rv.emoji, "useTone": !rv.mine}));
                                    }
                                }
                            });
                        }
                        if mode.threads
                            && let Some(t) = &m.thread
                        {
                            let text = format!("{}  ·  {}  ·  {}", t.label, t.people.join(", "), t.last_reply);
                            let r = ui.add(egui::Button::new(RichText::new(text).size(SMALL).color(theme.accent)).frame(false));
                            if r.clicked() {
                                act(actions, "thread.open", json!({"message": m.id}));
                            }
                        }
                    });
                });
            });
        })
        .response;
    // The bar and its menu are layers of their own over the row, so the pointer on either counts
    // as on the row: the highlight stays while it moves onto them.
    let bar = ui.scope_id().with(("message-actions", m.id.as_str()));
    let on_bar = ui.ctx().pointer_hover_pos().is_some_and(|p| ui.ctx().layer_id_at(p).is_some_and(|l| l.id == bar));
    let menu_open = egui::Popup::is_id_open(ui.ctx(), more_popup_id(bar));
    let hovered = on_bar || menu_open || ui.rect_contains_pointer(r.rect);
    if !m.selected && hovered {
        // Halfway to `chip`, so chips, cards and code spans on the row keep their contrast.
        ui.painter().set(hover_bg, egui::Shape::rect_filled(r.rect, 4, theme.surface.lerp_to_gamma(theme.chip, 0.5)));
    }
    if m.mentions_me {
        // Subtle left gutter matching the terminal app (`▎`) instead of washing the whole row in
        // `mention_bg`, so inline `@Name` pills stay distinct against the normal surface.
        let bar = egui::Rect::from_min_max(r.rect.left_top() + egui::vec2(0.0, 2.0), egui::pos2(r.rect.left() + 3.0, r.rect.bottom() - 2.0));
        ui.painter().rect_filled(bar, 1.5, theme.mention);
    }
    let mut summary = format!("{} at {}: {}", m.author, m.time, hallway_engine::markup::plain(&m.body));
    for image in &m.images {
        summary.push_str(&format!(". {}", image.label()));
    }
    r.widget_info(|| WidgetInfo::selected(Role::ListItem, true, m.selected, &summary));
    if m.selected && mode.focused {
        r.request_focus();
        keep_keys(ui, r.id);
        if mode.follow_cursor {
            r.scroll_to_me(Some(Align::Center));
        }
    }
    if pointed(ui, &r) {
        act(actions, "timeline.select", json!({"message": m.id}));
    }
    // Its buttons, at its top right, while the pointer is over it or it is selected.
    let visible_right = r.rect.right().min(ui.clip_rect().right());
    let corner = egui::pos2(visible_right - 8.0, r.rect.top() + 2.0);
    if !m.actions.is_empty() && (m.selected || hovered) && ui.clip_rect().contains(corner) {
        action_bar(ui, m, bar, corner, theme, actions);
    }
}

/// A message's buttons (add a reaction, reply, edit, mark unread, delete), floating over its top
/// right corner as on other chat apps; each says its key on hover.
fn action_bar(ui: &mut Ui, m: &MessageRow, id: egui::Id, corner: egui::Pos2, theme: &Theme, actions: &mut Actions) {
    let more_id = more_popup_id(id);
    egui::Area::new(id)
        .pivot(egui::Align2::RIGHT_TOP)
        .fixed_pos(corner)
        // At full strength at once: fading in, it reads as disabled while the pointer passes.
        .fade_in(false)
        .constrain_to(ui.clip_rect())
        .show(ui.ctx(), |ui| {
            Frame::new()
                .fill(theme.surface)
                .stroke(Stroke::new(1.0, theme.control_border))
                .corner_radius(6)
                .inner_margin(Margin::symmetric(4, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Quiet until the pointer is over a button, which then gets a soft rounded fill.
                        let w = &mut ui.visuals_mut().widgets;
                        for state in [&mut w.inactive, &mut w.hovered, &mut w.active] {
                            state.bg_stroke = Stroke::NONE;
                            state.corner_radius = 5.into();
                        }
                        w.inactive.weak_bg_fill = Color32::TRANSPARENT;
                        w.hovered.weak_bg_fill = theme.chip;
                        w.active.weak_bg_fill = theme.selection;
                        // Add reaction and reply are icons, as in Slack; the rest wait under "⋯".
                        let quick: Vec<_> = m.actions.iter().filter_map(|a| icon_for(&a.command).map(|icon| (a, icon))).collect();
                        let more: Vec<_> = m.actions.iter().filter(|a| icon_for(&a.command).is_none()).collect();
                        for (a, icon) in quick {
                            let b = egui::Button::new("").frame(true).min_size(egui::vec2(26.0, 22.0));
                            let mut r = ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand);
                            paint_action_icon(ui.painter(), r.rect.center(), icon, theme.text);
                            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &a.label));
                            r = match &a.key {
                                Some(k) => r.on_hover_text(format!("{}  ({k})", a.label)),
                                None => r.on_hover_text(&a.label),
                            };
                            if r.clicked() {
                                act(actions, &a.command, a.params.clone());
                            }
                        }
                        if !more.is_empty() {
                            let b = egui::Button::new("").frame(true).min_size(egui::vec2(26.0, 22.0));
                            let r = ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("More actions");
                            paint_action_icon(ui.painter(), r.rect.center(), "more", theme.text);
                            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "More actions"));
                            egui::Popup::menu(&r).id(more_id).show(|ui| {
                                ui.set_min_width(190.0);
                                for a in more {
                                    // Its label alone names the button; its key waits at the right, muted.
                                    let mut b = egui::Button::new(RichText::new(&a.label).size(SMALL).color(theme.text)).frame(false);
                                    if let Some(k) = a.key.as_deref().filter(|k| !k.eq_ignore_ascii_case(&a.label)) {
                                        b = b.shortcut_text(RichText::new(k).size(SMALL).color(theme.muted));
                                    }
                                    let r = ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand);
                                    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &a.label));
                                    if r.clicked() {
                                        act(actions, &a.command, a.params.clone());
                                        ui.close();
                                    }
                                }
                            });
                        }
                    });
                });
        });
}

/// The icon of a command that is one of the two always-visible buttons.
fn icon_for(command: &str) -> Option<&'static str> {
    match command {
        "react.pick" => Some("react"),
        "thread.open" => Some("reply"),
        _ => None,
    }
}

/// An action button's icon, painted in one colour as the status icons are, so it follows the
/// theme (no font carries these glyphs in a single colour).
fn paint_action_icon(p: &egui::Painter, c: egui::Pos2, kind: &str, color: Color32) {
    let s = Stroke::new(1.3, color);
    match kind {
        // A smiling face.
        "react" => {
            p.circle_stroke(c, 7.0, s);
            for dx in [-2.6, 2.6] {
                p.circle_filled(c + egui::vec2(dx, -1.9), 1.0, color);
            }
            let smile: Vec<_> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI * (0.2 + 0.6 * i as f32 / 8.0);
                    c + egui::vec2(4.2 * a.cos(), 4.2 * a.sin() - 0.4)
                })
                .collect();
            p.add(egui::Shape::line(smile, s));
        }
        // A speech bubble with a tail at its bottom left.
        "reply" => {
            let bubble = egui::Rect::from_center_size(c - egui::vec2(0.0, 1.0), egui::vec2(14.0, 10.0));
            p.rect_stroke(bubble, 3.0, s, egui::StrokeKind::Middle);
            p.add(egui::Shape::line(vec![c + egui::vec2(-4.0, 4.0), c + egui::vec2(-4.5, 7.0), c + egui::vec2(-1.0, 4.0)], s));
        }
        // Three dots.
        _ => {
            for dx in [-5.0, 0.0, 5.0] {
                p.circle_filled(c + egui::vec2(dx, 0.0), 1.6, color);
            }
        }
    }
}

/// The popup of a message's "⋯" button.
fn more_popup_id(bar: egui::Id) -> egui::Id {
    bar.with("more")
}

fn composer(ui: &mut Ui, c: &ComposerView, pane: &str, focused: bool, theme: &Theme, actions: &mut Actions) {
    crate::composer::draw(ui, c, pane, focused, theme, actions);
}

fn thread_panel(ui: &mut Ui, t: &ThreadView, focused: bool, theme: &Theme, actions: &mut Actions) {
    ui.horizontal(|ui| {
        let heading = ui.label(strong(ui, RichText::new(&t.title).size(17.0)).color(theme.text));
        heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &t.title));
        ui.label(RichText::new(&t.subtitle).size(SMALL).color(theme.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Close").clicked() {
                act(actions, "thread.close", json!({}));
            }
            if t.can_meet {
                let meet = ui.add(egui::Button::new(RichText::new("Meet").size(SMALL).color(theme.muted)).frame(false));
                meet.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Post meeting in thread"));
                if meet.on_hover_text("Post a Teams meeting card in this thread").clicked() {
                    act(actions, "meeting.create", json!({"replyTo": t.root.id}));
                }
            }
        });
    });
    ui.add_space(4.0);
    let rect = ui.available_rect_before_wrap();
    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, theme.rule));
    ui.add_space(6.0);
    egui::Panel::bottom("thread-composer").frame(Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(0, 8))).show(ui, |ui| {
        composer(ui, &t.composer, "thread", focused, theme, actions);
    });
    let jump_key = egui::Id::unique(("thread-jump", t.root.id.as_str()));
    let selected_id = focused
        .then(|| t.replies.iter().find_map(|r| if let TimelineRow::Message(m) = r { m.selected.then(|| m.id.to_string()) } else { None }))
        .flatten();
    let has_selected = selected_id.is_some();
    let follow_cursor = match selected_id {
        Some(id) => cursor_moved(ui.ctx(), egui::Id::unique(("thread-cursor", t.root.id.as_str())), (id, t.replies.len())),
        None => {
            ui.ctx().data_mut(|d| d.remove_temp::<(String, usize)>(egui::Id::unique(("thread-cursor", t.root.id.as_str()))));
            false
        }
    };
    let mut area = ScrollArea::vertical().id_salt(("thread-scroll", t.root.id.as_str())).stick_to_bottom(!has_selected).auto_shrink([false, false]);
    if let Some(y) = ui.ctx().data_mut(|d| d.remove_temp::<f32>(jump_key)) {
        area = area.vertical_scroll_offset(y);
    }
    let mut content_top = 0.0f32;
    let mut above_delta = 0.0f32;
    let out = area.show(ui, |ui| {
        content_top = ui.cursor().top();
        message(ui, &t.root, RowMode { focused: false, follow_cursor: false, threads: false }, theme, actions);
        above_delta = rows(ui, &t.replies, &format!("thread-{}", t.root.id), RowMode { focused, follow_cursor, threads: false }, theme, actions);
    });
    let painted_y = (out.inner_rect.top() - content_top).max(0.0);
    let settled_y = out.state.clamped_offset().y;
    let key = egui::Id::unique(("thread-height", t.root.id.as_str()));
    let height = out.content_size.y;
    let before: Option<f32> = ui.ctx().data_mut(|d| d.get_temp(key));
    let layout_changed = before.is_none_or(|was_height| (height - was_height).abs() > 0.5);
    if above_delta.abs() > 0.5 && (settled_y - painted_y).abs() <= 1.0 && painted_y > 0.0 {
        ui.ctx().data_mut(|d| d.insert_temp(jump_key, (painted_y + above_delta).max(0.0)));
        let _ = settle_scroll_pass(ui.ctx(), "thread above-fold anchor");
    } else if layout_changed && (settled_y - painted_y).abs() > 1.0 && out.state.velocity().y.abs() < 0.1 {
        let _ = settle_scroll_pass(ui.ctx(), "thread scroll settle");
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, height));
}

/// Search in a modal: the field, how to narrow it, then the results (place, author, time, text).
fn search_panel(ui: &mut Ui, sv: &hallway_engine::SearchView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    egui::Modal::new(egui::Id::unique("search")).show(&ctx, |ui| {
        ui.set_width(620.0);
        let r = Frame::new().stroke(Stroke::new(2.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if sv.query.is_empty() {
                ui.label(RichText::new(&sv.placeholder).size(16.0).color(theme.muted));
            } else {
                ui.label(with_caret(layout(&sv.query, theme, 16.0), theme));
            }
        });
        let r = r.response.interact(Sense::focusable_noninteractive());
        r.widget_info(|| WidgetInfo::text_edit(true, &sv.query, &sv.query, &sv.placeholder));
        r.request_focus();
        keep_keys(ui, r.id);
        ui.label(RichText::new(&sv.hint).size(SMALL).color(theme.muted));
        if let Some(n) = &sv.note {
            ui.label(RichText::new(n).size(SMALL).color(theme.mention));
        }
        if sv.loading {
            ui.label(RichText::new("Searching…").size(SMALL).color(theme.muted));
        }
        if let Some(e) = &sv.empty {
            ui.label(RichText::new(e).color(theme.muted));
        }
        ui.add_space(6.0);
        let selected = sv.results.iter().position(|r| r.selected).unwrap_or(0);
        let follow_cursor = cursor_moved(ui.ctx(), egui::Id::unique("search-cursor"), (selected, sv.query.clone()));
        ScrollArea::vertical().id_salt("search-results").max_height(420.0).show(ui, |ui| {
            for (i, res) in sv.results.iter().enumerate() {
                let fill = if res.selected { theme.selection } else { Color32::TRANSPARENT };
                let r = ui
                    .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
                        Frame::new().fill(fill).corner_radius(4).inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                strong(ui, RichText::new(format!("{}  ·  {}  ·  {}", res.place, res.author, res.when)).size(SMALL)).color(theme.text),
                            );
                            ui.add(egui::Label::new(layout(&res.text, theme, SMALL)).truncate());
                        });
                    })
                    .response;
                let label = format!("{} in {}, {}: {}", res.author, res.place, res.when, res.text);
                r.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, res.selected, &label));
                if res.selected && follow_cursor {
                    r.scroll_to_me(None);
                }
                if pointed(ui, &r) {
                    act(actions, "search.accept", json!({"index": i}));
                }
            }
        });
    });
}

/// The groups of results as buttons, "People 1", "Group chats 4", the one the cursor is in
/// selected; a click jumps there (`command` with its index), as Tab does.
fn group_strip(ui: &mut Ui, groups: &[hallway_engine::ResultGroup], command: &str, theme: &Theme, actions: &mut Actions) {
    if groups.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (i, g) in groups.iter().enumerate() {
            let text = format!("{} {}", g.label, g.count);
            let fill = if g.current { theme.selection } else { Color32::TRANSPARENT };
            let stroke = if g.current { Stroke::new(1.0, theme.accent) } else { Stroke::new(1.0, theme.control_border) };
            let color = if g.current { theme.text } else { theme.muted };
            let r = ui.add(egui::Button::new(RichText::new(&text).size(SMALL).color(color)).fill(fill).stroke(stroke).corner_radius(6));
            r.widget_info(|| WidgetInfo::selected(Role::Tab, true, g.current, &text));
            if r.clicked() {
                act(actions, command, json!({"index": i}));
            }
        }
        ui.add_space(4.0);
        ui.label(RichText::new("·  Tab jumps").size(11.5).color(theme.muted));
    });
    ui.add_space(4.0);
}

/// A heading above a group of results.
fn group_heading(ui: &mut Ui, label: &str, first: bool, theme: &Theme) {
    ui.add_space(if first { 2.0 } else { 8.0 });
    let r = ui.label(strong(ui, RichText::new(label).size(SMALL)).color(theme.muted));
    r.widget_info(|| WidgetInfo::labeled(Role::Heading, true, label));
}

fn switcher(ui: &mut Ui, sw: &QuickSwitcherView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect().size();
    let width = 460.0_f32.min((screen.x - 48.0).max(260.0));
    let list_h = (screen.y * 0.56).clamp(220.0, 440.0);
    let modal = egui::Modal::new(egui::Id::unique("quick-switcher")).show(&ctx, |ui| {
        ui.set_width(width);
        if !sw.picked.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(strong(ui, RichText::new("To:").size(SMALL)).color(theme.muted));
                for person in &sw.picked {
                    let chip_text = format!("{} ×", person.name);
                    let r = ui
                        .add(
                            egui::Button::new(RichText::new(&chip_text).size(SMALL).color(theme.text))
                                .fill(theme.chip)
                                .stroke(Stroke::new(1.0, theme.control_border))
                                .corner_radius(10),
                        )
                        .on_hover_text(format!("Remove {}", person.name));
                    let remove_label = format!("Remove {}", person.name);
                    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &remove_label));
                    if r.clicked() {
                        act(actions, "quickSwitch.unpick", json!({"person": person.id}));
                    }
                }
                let start_label = if sw.picked.len() > 1 { "Start group chat" } else { "Start chat" };
                let start_btn =
                    ui.add(egui::Button::new(RichText::new(start_label).size(SMALL).color(theme.on_accent)).fill(theme.accent).corner_radius(6));
                start_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, start_label));
                if start_btn.clicked() {
                    act(actions, "quickSwitch.startChat", json!({}));
                }
                let call_btn = ui.add(egui::Button::new(RichText::new("Call").size(SMALL).color(theme.text)).corner_radius(6));
                call_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Call selected people"));
                if call_btn.on_hover_text("Ring selected people in Microsoft Teams").clicked() {
                    let people: Vec<String> = sw.picked.iter().map(|p| p.id.to_string()).collect();
                    act(actions, "quickSwitch.close", json!({}));
                    act(actions, "call.start", json!({"people": people}));
                }
            });
            ui.add_space(6.0);
        }
        let r = Frame::new().stroke(Stroke::new(2.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if sw.query.is_empty() {
                ui.label(RichText::new(&sw.placeholder).size(16.0).color(theme.muted));
            } else {
                ui.label(with_caret(layout(&sw.query, theme, 16.0), theme));
            }
        });
        let r = r.response.interact(Sense::focusable_noninteractive());
        r.widget_info(|| WidgetInfo::text_edit(true, &sw.query, &sw.query, &sw.placeholder));
        r.request_focus();
        keep_keys(ui, r.id);
        ui.add_space(6.0);
        if let Some(e) = &sw.empty {
            ui.label(RichText::new(e).color(theme.muted));
        }
        group_strip(ui, &sw.groups, "quickSwitch.group", theme, actions);
        let selected = sw.results.iter().position(|r| r.selected).unwrap_or(0);
        let follow_cursor = cursor_moved(ui.ctx(), egui::Id::unique("switcher-cursor"), (selected, sw.query.clone()));
        ScrollArea::vertical().id_salt("quick-switcher-results").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            for (i, res) in sw.results.iter().enumerate() {
                if let Some(g) = &res.group {
                    group_heading(ui, g, i == 0, theme);
                }
                let rt = RichText::new(&res.label).size(BODY).color(theme.text);
                let rt = if res.unread > 0 { strong(ui, rt) } else { rt };
                let show_add = sw.can_group_chat && sw.picked.is_empty() && res.pickable.is_some();
                let call_person = res.person.as_ref().or(res.pickable.as_ref());
                let show_call = sw.picked.is_empty() && call_person.is_some();
                let b = ui
                    .horizontal(|ui| {
                        let extra_w = if show_add { 30.0 } else { 0.0 } + if show_call { 42.0 } else { 0.0 };
                        let w = (ui.available_width() - extra_w).max(60.0);
                        let row = row_button(ui, Some(&res.prefix), rt, res.detail.as_deref(), res.selected, egui::vec2(w, ROW_HEIGHT), theme);
                        if let Some(pid) = call_person.filter(|_| show_call) {
                            let call_btn = ui
                                .add_sized(
                                    egui::vec2(38.0, 24.0),
                                    egui::Button::new(RichText::new("Call").size(SMALL).color(theme.accent)).frame(false),
                                )
                                .on_hover_text("Ring in Microsoft Teams");
                            let call_label = format!("Call {}", res.label);
                            call_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, &call_label));
                            if call_btn.clicked() {
                                act(actions, "quickSwitch.close", json!({}));
                                act(actions, "call.start", json!({"people": [pid]}));
                            }
                        }
                        if show_add {
                            let add_btn = ui
                                .add_sized(egui::vec2(24.0, 24.0), egui::Button::new(RichText::new("+").size(BODY).color(theme.muted)).frame(false))
                                .on_hover_text("Add to a new group chat (Ctrl+Enter)");
                            let add_label = format!("Add {} to group chat", res.label);
                            add_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, &add_label));
                            if add_btn.clicked() {
                                act(actions, "quickSwitch.pick", json!({"index": i}));
                            }
                        }
                        row
                    })
                    .inner;
                b.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, res.selected, &res.label));
                if res.selected && follow_cursor {
                    b.scroll_to_me(None);
                }
                if pointed(ui, &b) {
                    act(actions, "quickSwitch.accept", json!({"index": i}));
                }
            }
        });
    });
    if modal.should_close() {
        act(actions, "quickSwitch.close", json!({}));
    }
}

fn browser(ui: &mut Ui, b: &BrowserView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect().size();
    let width = 560.0_f32.min((screen.x - 48.0).max(280.0));
    let list_h = (screen.y * 0.58).clamp(220.0, 460.0);
    let modal = egui::Modal::new(egui::Id::unique("channel-browser")).show(&ctx, |ui| {
        ui.set_width(width);
        let heading = ui.label(strong(ui, RichText::new(&b.title).size(16.0)).color(theme.text));
        heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &b.title));
        ui.add_space(4.0);
        let r = Frame::new().stroke(Stroke::new(2.0, theme.accent)).corner_radius(6).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if b.query.is_empty() {
                ui.label(RichText::new(&b.placeholder).size(BODY).color(theme.muted));
            } else {
                ui.label(with_caret(layout(&b.query, theme, BODY), theme));
            }
        });
        let r = r.response.interact(Sense::focusable_noninteractive());
        r.widget_info(|| WidgetInfo::text_edit(true, &b.query, &b.query, &b.placeholder));
        r.request_focus();
        keep_keys(ui, r.id);
        ui.add_space(4.0);
        let status = [b.position.as_str(), b.note.as_deref().unwrap_or("")].join("   ");
        let s = ui.label(RichText::new(status.trim()).size(SMALL).color(theme.muted));
        s.widget_info(|| WidgetInfo::labeled(Role::Status, true, status.trim()));
        if let Some(e) = &b.empty {
            ui.label(RichText::new(e).color(theme.muted));
        }
        // The view holds a window of rows around the cursor; the list scrolls freely within it,
        // and only snaps to the cursor when the keyboard selection or query changes.
        group_strip(ui, &b.groups, "browse.group", theme, actions);
        let selected = b.rows.iter().position(|r| r.selected).map_or(b.start, |i| b.start + i);
        let follow_cursor = cursor_moved(ui.ctx(), egui::Id::unique("browser-cursor"), (b.kind as u8, selected, b.query.clone()));
        ScrollArea::vertical().id_salt(("browser-list", b.kind as u8)).max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            if b.start > 0 && ui.link(RichText::new("Previous").size(SMALL)).clicked() {
                act(actions, "browse.move", json!({"delta": -20}));
            }
            for (i, row) in b.rows.iter().enumerate() {
                if let Some(g) = &row.group {
                    group_heading(ui, g, i == 0, theme);
                }
                let index = b.start + i;
                if b.kind.chat_like() {
                    chat_row(ui, row, index, follow_cursor, theme, actions);
                    continue;
                }
                let hit = ui
                    .horizontal(|ui| {
                        let w = ui.available_width() - 110.0;
                        let rt = RichText::new(&row.label).size(BODY).color(theme.text);
                        let open = row_button(ui, Some("#"), rt, row.detail.as_deref(), row.selected, egui::vec2(w, ROW_HEIGHT), theme);
                        let (word, command) = if row.in_sidebar { ("Remove", "browse.toggle") } else { ("Add", "browse.toggle") };
                        let toggle = ui.add(egui::Button::new(RichText::new(word).size(SMALL).color(theme.accent)).frame(false));
                        toggle.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("{word} {} {}", row.label, if row.in_sidebar { "from the sidebar" } else { "to the sidebar" }),
                            )
                        });
                        if toggle.clicked() {
                            act(actions, command, json!({"index": index}));
                        }
                        open
                    })
                    .inner;
                let state = if row.in_sidebar { ", in your sidebar" } else { "" };
                hit.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, row.selected, format!("{}{state}", row.label)));
                if row.selected && follow_cursor {
                    hit.scroll_to_me(None);
                }
                if pointed(ui, &hit) {
                    act(actions, "browse.accept", json!({"index": index}));
                }
            }
            let remaining = b.total.saturating_sub(b.start + b.rows.len());
            if remaining > 0 && ui.link(RichText::new(format!("Next ({remaining} more)")).size(SMALL)).clicked() {
                act(actions, "browse.move", json!({"delta": 20}));
            }
        });
        // Older chats: a click (or ↓ at the end) looks further back.
        if let Some(older) = &b.older
            && ui.link(RichText::new(older).size(SMALL)).clicked()
        {
            act(actions, "browse.older", json!({}));
        }
    });
    if modal.should_close() {
        act(actions, "browse.close", json!({}));
    }
}

/// A chat in the history: who (picture and availability), the newest message under the name,
/// and when it came. Unread chats are bold and marked.
fn chat_row(ui: &mut Ui, row: &hallway_engine::BrowserRow, index: usize, follow_cursor: bool, theme: &Theme, actions: &mut Actions) {
    let width = ui.available_width();
    let (rect, hit) = ui.allocate_exact_size(egui::vec2(width, AVATAR_LIST + 12.0), Sense::click());
    if row.selected || hit.hovered() {
        ui.painter().rect_filled(rect, 6, if row.selected { theme.selection } else { theme.chip });
    }
    let back = if row.selected {
        theme.selection
    } else if hit.hovered() {
        theme.chip
    } else {
        theme.surface
    };
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(8.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
    match &row.avatar {
        Some(a) => {
            person(&mut inner, a, row.presence, AVATAR_LIST, back, theme);
        }
        None => {
            let (r, _) = inner.allocate_exact_size(egui::vec2(AVATAR_LIST, AVATAR_LIST), Sense::hover());
            inner.painter().rect_filled(r, (AVATAR_LIST * 0.22).round(), theme.chip);
            inner.painter().text(r.center(), egui::Align2::CENTER_CENTER, &row.prefix, egui::FontId::proportional(BODY), theme.muted);
        }
    }
    inner.add_space(8.0);
    inner.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.horizontal(|ui| {
            let name = RichText::new(&row.label).size(BODY).color(theme.text);
            let name = if row.unread { strong(ui, name) } else { name };
            let when = row.when.clone().unwrap_or_default();
            let room = ui.available_width() - 90.0;
            ui.allocate_ui_with_layout(egui::vec2(room.max(40.0), 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(name).truncate());
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(when).size(SMALL).color(if row.unread { theme.text } else { theme.muted }));
                if row.unread {
                    let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, theme.accent);
                }
            });
        });
        let line = match (&row.detail, &row.preview) {
            (Some(people), Some(p)) => format!("{people} · {p}"),
            (None, Some(p)) => p.clone(),
            (Some(people), None) => people.clone(),
            (None, None) => String::new(),
        };
        ui.add(egui::Label::new(RichText::new(line).size(SMALL).color(theme.muted)).truncate());
    });
    let mut label = row.label.clone();
    if let Some(p) = row.presence {
        label.push_str(&format!(" ({})", presence_words(p)));
    }
    if row.unread {
        label.push_str(", unread");
    }
    if let Some(w) = &row.when {
        label.push_str(&format!(", last message {w}"));
    }
    if let Some(p) = &row.preview {
        label.push_str(&format!(": {p}"));
    }
    hit.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, row.selected, &label));
    if row.selected && follow_cursor {
        hit.scroll_to_me(None);
    }
    if pointed(ui, &hit) {
        act(actions, "browse.accept", json!({"index": index}));
    }
}

/// Text drawn semibold where a face can (`fonts::has_bold`), and egui's strong colour otherwise.
fn strong(ui: &egui::Ui, text: RichText) -> RichText {
    crate::fonts::strong_text(ui.ctx(), text)
}
