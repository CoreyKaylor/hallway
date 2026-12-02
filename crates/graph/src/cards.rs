//! Message attachments from Graph: file references and cards (adaptive, hero and thumbnail
//! cards, as Microsoft documents them), flattened to what the app can show: a title, lines of
//! text and the links offered. Buttons that post back to a bot are left out; the view says the
//! card may offer more in the official client.

use hallway_model::{Attachment, CardAction};
use serde_json::Value;

use crate::wire::ChatAttachment;

/// Most lines kept from one card, and characters per line.
const MAX_LINES: usize = 40;
const MAX_LINE: usize = 500;
/// Most links (buttons, pictures) kept from one card, columns and rows of a table, characters of
/// a picture's alt text.
const MAX_LINKS: usize = 8;
const MAX_TABLE_COLS: usize = 16;
const MAX_ALT: usize = 80;
/// How deep card elements nest before the rest is skipped (hostile cards).
const MAX_DEPTH: usize = 12;

/// A file attachment that is a picture or a renderable document (by its name), or a card with a
/// Graph/SharePoint-hosted thumbnail, as a picture to draw.
pub fn picture(a: &ChatAttachment) -> Option<hallway_model::ImageRef> {
    let kind = a.content_type.as_deref().unwrap_or_default();
    if kind == "reference" {
        let url = https(a.content_url.as_deref()?)?;
        let name = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| file_name(&url), str::to_string);
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        // A picture shows itself; a document shows Graph's picture of its first page.
        let preview = match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "heic" | "heif" | "tif" | "tiff" | "jfif" => false,
            "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "html" | "htm" | "odt" | "ods" | "odp" | "rtf" | "csv" => true,
            _ => return None,
        };
        return Some(hallway_model::ImageRef {
            id: crate::body::shared_preview(&url)?,
            alt: Some(name),
            width: None,
            height: None,
            link: Some(url),
            preview,
        });
    }
    if matches!(kind, "application/vnd.microsoft.card.adaptive" | "application/vnd.microsoft.card.hero" | "application/vnd.microsoft.card.thumbnail")
    {
        return card_picture(a);
    }
    None
}

/// A Graph- or SharePoint-hosted thumbnail attached to a hero/thumbnail/adaptive card.
fn card_picture(a: &ChatAttachment) -> Option<hallway_model::ImageRef> {
    let content: Option<Value> = a.content.as_deref().and_then(|c| serde_json::from_str(c).ok());
    let candidate = a
        .thumbnail_url
        .as_deref()
        .or_else(|| content.as_ref()?.get("images")?.as_array()?.iter().find_map(|img| img.get("url").and_then(Value::as_str)))?;
    let id = crate::body::hosted_content(candidate).or_else(|| crate::body::shared_preview(candidate))?;
    let title = content.as_ref().and_then(|c| text_of(c, "title")).or_else(|| a.name.clone());
    Some(hallway_model::ImageRef { id, alt: title, width: None, height: None, link: None, preview: false })
}

/// The attachment as the app shows it; `None` for kinds it doesn't (quoted-message references,
/// for one, which the body already shows).
pub fn attachment(a: &ChatAttachment) -> Option<Attachment> {
    let kind = a.content_type.as_deref().unwrap_or_default();
    match kind {
        "reference" => {
            let url = https(a.content_url.as_deref()?)?;
            let name = a.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| file_name(&url));
            Some(Attachment::File { name, url, size: None })
        }
        "application/vnd.microsoft.card.adaptive" | "application/vnd.microsoft.card.hero" | "application/vnd.microsoft.card.thumbnail" => {
            let content: Value = serde_json::from_str(a.content.as_deref()?).ok()?;
            let mut card = Card::default();
            if kind.ends_with("adaptive") {
                card.elements(content.get("body"), 0);
                card.actions(content.get("actions"), 0);
            } else {
                card.title = text_of(&content, "title");
                card.line(text_of(&content, "subtitle"));
                card.line(text_of(&content, "text"));
                for b in content.get("buttons").and_then(Value::as_array).into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("openUrl") {
                        card.action(text_of(b, "title"), b.get("value").and_then(Value::as_str));
                    }
                }
            }
            (card.title.is_some() || !card.lines.is_empty() || !card.links.is_empty()).then(|| Attachment::Card {
                title: card.title,
                text: card.lines.join("\n"),
                actions: card.links,
            })
        }
        _ => None,
    }
}

#[derive(Default)]
struct Card {
    title: Option<String>,
    lines: Vec<String>,
    links: Vec<CardAction>,
    /// Keep `**bold**` as written: the text goes into a Markdown table, not the app's markup.
    markdown: bool,
}

impl Card {
    fn line(&mut self, text: Option<String>) {
        let Some(t) = text else { return };
        for l in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if self.lines.len() < MAX_LINES {
                // Cards write bold as **x**; the app's markup writes *x*.
                let l = if self.markdown { l.to_string() } else { l.replace("**", "*") };
                self.lines.push(l.chars().take(MAX_LINE).collect());
            }
        }
    }

    fn action(&mut self, title: Option<String>, url: Option<&str>) {
        if let (Some(title), Some(url)) = (title, url.and_then(https)) {
            self.link(CardAction { title, url });
        }
    }

    fn link(&mut self, link: CardAction) {
        if self.links.len() < MAX_LINKS {
            self.links.push(link);
        }
    }

    fn elements(&mut self, items: Option<&Value>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for item in items.and_then(Value::as_array).into_iter().flatten() {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "TextBlock" => {
                    let text = text_of(item, "text");
                    let heading = matches!(item.get("size").and_then(Value::as_str), Some("large" | "extraLarge" | "Large" | "ExtraLarge"))
                        || matches!(item.get("weight").and_then(Value::as_str), Some("bolder" | "Bolder"));
                    if heading && self.title.is_none() && self.lines.is_empty() {
                        self.title = text;
                    } else {
                        self.line(text);
                    }
                }
                "RichTextBlock" => {
                    let runs: String = item
                        .get("inlines")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r.as_str().map(str::to_string).or_else(|| text_of(r, "text")))
                        .collect();
                    self.line(Some(runs));
                }
                "FactSet" => {
                    for f in item.get("facts").and_then(Value::as_array).into_iter().flatten() {
                        let (t, v) = (text_of(f, "title").unwrap_or_default(), text_of(f, "value").unwrap_or_default());
                        self.line(Some(format!("{t}: {v}")));
                    }
                }
                "Image" => self.image(item),
                "ImageSet" => {
                    for img in item.get("images").and_then(Value::as_array).into_iter().flatten() {
                        self.image(img);
                    }
                }
                "Container" => self.elements(item.get("items"), depth + 1),
                "ColumnSet" => {
                    // Columns sit side by side: keep their text on one line, as the card shows it. A dot, not a
                    // pipe, so the row is never mistaken for part of a table next to it.
                    let columns: Vec<_> = item.get("columns").and_then(Value::as_array).into_iter().flatten().map(|c| c.get("items")).collect();
                    let mut cells = self.cells(columns, depth);
                    cells.retain(|c| !c.lines.is_empty());
                    // A card often opens with `[icon | Bold title]`: that heading is the card's title.
                    if self.title.is_none()
                        && self.lines.is_empty()
                        && let Some(i) = cells.iter().position(|c| c.heading)
                    {
                        let mut c = cells.remove(i);
                        self.title = Some(c.lines.remove(0));
                        if !c.lines.is_empty() {
                            cells.insert(i, Cell { lines: c.lines, heading: false });
                        }
                    }
                    if cells.iter().all(|c| c.lines.len() == 1) {
                        let row: Vec<_> = cells.into_iter().filter_map(|c| c.lines.into_iter().next()).collect();
                        self.line((!row.is_empty()).then(|| row.join("  ·  ")));
                    } else {
                        // Multi-line columns can't share a line: stack them.
                        for c in cells {
                            for l in c.lines {
                                self.line(Some(l));
                            }
                        }
                    }
                }
                "Table" => self.table(item, depth),
                "ActionSet" => self.actions(item.get("actions"), depth + 1),
                _ => {}
            }
        }
    }

    /// The text of each cell or column, line by line; links they carry are kept.
    fn cells(&mut self, cells: Vec<Option<&Value>>, depth: usize) -> Vec<Cell> {
        let mut parts = Vec::new();
        for items in cells.into_iter().take(MAX_TABLE_COLS) {
            let mut sub = Card { markdown: self.markdown, ..Card::default() };
            sub.elements(items, depth + 1);
            for l in sub.links {
                self.link(l);
            }
            let heading = sub.title.is_some();
            let lines: Vec<String> = sub.title.into_iter().chain(sub.lines).collect();
            parts.push(Cell { lines, heading });
        }
        parts
    }

    /// Written as a Markdown pipe table, which the message view draws as a grid. Rows, columns and
    /// the width of each cell are bounded so a hostile card can't flood the message.
    fn table(&mut self, item: &Value, depth: usize) {
        // The rows and the separator must fit in the lines left.
        let room = MAX_LINES.saturating_sub(self.lines.len());
        if room < 3 {
            return;
        }
        let rows: Vec<Vec<String>> = item
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(room - 1)
            .map(|row| {
                let cells: Vec<_> = row.get("cells").and_then(Value::as_array).into_iter().flatten().map(|c| c.get("items")).collect();
                let mut inner = Card { markdown: true, ..Card::default() };
                let cells = inner.cells(cells, depth);
                for l in inner.links {
                    self.link(l);
                }
                cells.into_iter().map(|c| c.lines.join(" ")).collect()
            })
            .collect();
        let width = rows.iter().map(Vec::len).max().unwrap_or(0).min(MAX_TABLE_COLS);
        if width == 0 {
            return;
        }
        // Each row ("| " + cells + " |") has to fit a line, or it would be cut mid-row.
        let cell_max = (MAX_LINE.saturating_sub(2 + 3 * width) / width).max(1);
        for (i, row) in rows.iter().enumerate() {
            let cells: Vec<String> = (0..width).map(|c| row.get(c).map_or_else(String::new, |t| table_cell(t, cell_max))).collect();
            self.lines.push(format!("| {} |", cells.join(" | ")));
            if i == 0 {
                self.lines.push(format!("|{}", " --- |".repeat(width)));
            }
        }
    }

    /// A picture the app can't fetch for itself (it only loads Graph-hosted ones) is offered as a
    /// link that opens in the browser; without a link, its alt text stands in. Small avatars and
    /// badges with no alt text are decoration and are left out.
    fn image(&mut self, item: &Value) {
        let alt = text_of(item, "altText").map(|a| one_line(&a, MAX_ALT));
        let decoration = alt.is_none()
            && (item.get("style").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("person"))
                || item.get("size").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("small")));
        if decoration {
            return;
        }
        match item.get("url").and_then(Value::as_str).and_then(https) {
            Some(url) => self.link(CardAction { title: alt.map_or_else(|| "View image".to_string(), |a| format!("Image: {a}")), url }),
            None => self.line(alt.map(|a| format!("[{a}]"))),
        }
    }

    fn actions(&mut self, actions: Option<&Value>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for a in actions.and_then(Value::as_array).into_iter().flatten() {
            match a.get("type").and_then(Value::as_str).unwrap_or_default() {
                "Action.OpenUrl" => self.action(text_of(a, "title"), a.get("url").and_then(Value::as_str)),
                "Action.ShowCard" => {
                    if let Some(card) = a.get("card") {
                        self.elements(card.get("body"), depth + 1);
                        self.actions(card.get("actions"), depth + 1);
                    }
                }
                _ => {}
            }
        }
    }
}

/// One cell or column: its lines of text, and whether the first is a heading.
struct Cell {
    lines: Vec<String>,
    heading: bool,
}

/// `text` on one line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max { flat.chars().take(max.saturating_sub(1)).chain(['…']).collect() } else { flat }
}

/// A table cell: one line, cut to `max` characters, with its pipes escaped so they stay text.
fn table_cell(text: &str, max: usize) -> String {
    let escaped = one_line(text, usize::MAX).replace('|', "\\|");
    if escaped.chars().count() <= max {
        return escaped;
    }
    let mut cut: String = escaped.chars().take(max.saturating_sub(1)).collect();
    if cut.ends_with('\\') {
        cut.pop();
    }
    cut.push('…');
    cut
}

fn text_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// `url` if it is an https address with no control characters and a clean authority.
///
/// Microsoft Graph often returns SharePoint/OneDrive `contentUrl` values with unencoded spaces
/// (e.g. `Shared Documents` or macOS screenshot narrow no-break spaces `U+202F`). Percent-encode
/// any whitespace in the path/query/fragment so downstream `/shares/u!...` encoding and link
/// opening work without double-encoding already-escaped sequences.
pub(crate) fn https(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    if url.chars().any(char::is_control) {
        return None;
    }
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return None;
    }
    let mut encoded = String::with_capacity(url.len());
    encoded.push_str("https://");
    encoded.push_str(authority);
    for c in tail.chars() {
        if c.is_whitespace() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).as_bytes() {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{b:02X}");
            }
        } else {
            encoded.push(c);
        }
    }
    (encoded.len() < 4096).then_some(encoded)
}

/// The last path segment of a URL, undecoded, for a file that came without a name.
fn file_name(url: &str) -> String {
    url.split(['?', '#']).next().and_then(|p| p.rsplit('/').find(|s| !s.is_empty())).unwrap_or("file").to_string()
}

#[cfg(test)]
mod tests {
    use hallway_model::{Attachment, CardAction};
    use serde_json::json;

    use super::{MAX_LINE, MAX_LINES, MAX_LINKS, MAX_TABLE_COLS, attachment};
    use crate::wire::ChatAttachment;

    fn card(kind: &str, content: &serde_json::Value) -> ChatAttachment {
        ChatAttachment { content_type: Some(kind.into()), content: Some(content.to_string()), ..ChatAttachment::default() }
    }

    #[test]
    fn adaptive_cards_flatten_to_a_title_lines_and_links() {
        let c = json!({"type": "AdaptiveCard", "body": [
            {"type": "TextBlock", "text": "Build failed", "weight": "bolder"},
            {"type": "TextBlock", "text": "Pipeline **main** broke"},
            {"type": "FactSet", "facts": [{"title": "Stage", "value": "test"}]},
            {"type": "ColumnSet", "columns": [{"items": [{"type": "TextBlock", "text": "left"}]}]}
        ], "actions": [
            {"type": "Action.OpenUrl", "title": "Open run", "url": "https://ci.example/run/1"},
            {"type": "Action.OpenUrl", "title": "Sneaky", "url": "javascript:alert(1)"},
            {"type": "Action.Submit", "title": "Approve"}
        ]});
        let Some(Attachment::Card { title, text, actions }) = attachment(&card("application/vnd.microsoft.card.adaptive", &c)) else { panic!() };
        assert_eq!(title.as_deref(), Some("Build failed"));
        assert!(text.contains("Pipeline *main* broke") && text.contains("Stage: test") && text.contains("left"));
        assert_eq!(actions.len(), 1, "only https links, no bot buttons");
    }

    fn adaptive(body: serde_json::Value) -> (Option<String>, String, Vec<CardAction>) {
        let c = json!({"type": "AdaptiveCard", "body": body});
        let Some(Attachment::Card { title, text, actions }) = attachment(&card("application/vnd.microsoft.card.adaptive", &c)) else { panic!() };
        (title, text, actions)
    }

    fn cell(t: &str) -> serde_json::Value {
        json!({"type": "TableCell", "items": [{"type": "TextBlock", "text": t}]})
    }

    #[test]
    fn tables_and_columns_keep_their_cells_on_one_line_and_external_images_become_links() {
        let (_, text, actions) = adaptive(json!([
            {"type": "Table", "rows": [
                {"type": "TableRow", "cells": [cell("Service"), cell("Status")]},
                {"type": "TableRow", "cells": [cell("api"), cell("down")]}
            ]},
            {"type": "ColumnSet", "columns": [
                {"items": [{"type": "TextBlock", "text": "Env"}]},
                {"items": [{"type": "TextBlock", "text": "prod"}]}
            ]},
            {"type": "Image", "url": "https://grafana.example/chart.png", "altText": "CPU"}
        ]));
        for want in ["| Service | Status |", "| --- | --- |", "| api | down |", "Env  ·  prod"] {
            assert!(text.contains(want), "{want} in {text}");
        }
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].url, "https://grafana.example/chart.png");
    }

    #[test]
    fn table_cells_keep_bold_for_markdown_and_escape_pipes() {
        let (_, text, _) = adaptive(json!([{"type": "Table", "rows": [
            {"type": "TableRow", "cells": [cell("**Name**"), cell("Op")]},
            {"type": "TableRow", "cells": [cell("a"), cell("foo || bar")]}
        ]}]));
        assert!(text.contains("| **Name** | Op |") && text.contains(r"| a | foo \|\| bar |"), "{text}");
        let cells = hallway_model::markup::split_table_row(text.lines().nth(2).unwrap()).unwrap();
        assert_eq!(cells.len(), 2, "escaped pipes don't add columns: {text}");
    }

    #[test]
    fn a_leading_column_set_heading_is_the_title_and_empty_columns_add_no_separators() {
        let image = json!({"type": "Image", "url": "https://x.example/a.png", "style": "person", "size": "small"});
        let (title, text, actions) = adaptive(json!([
            {"type": "ColumnSet", "columns": [
                {"items": [image.clone()]},
                {"items": [{"type": "TextBlock", "text": "Deploy failed", "weight": "bolder"}]}
            ]},
            {"type": "ColumnSet", "columns": [{"items": [image]}, {"items": [{"type": "TextBlock", "text": "Alice"}]}]},
            {"type": "ColumnSet", "columns": [{"items": []}, {"items": []}]}
        ]));
        assert_eq!(title.as_deref(), Some("Deploy failed"));
        assert_eq!(text, "Alice");
        assert!(actions.is_empty(), "avatars with no alt text are decoration");
    }

    #[test]
    fn multi_line_columns_stack_instead_of_collapsing_into_one_line() {
        let (_, text, _) = adaptive(json!([{"type": "ColumnSet", "columns": [
            {"items": [{"type": "TextBlock", "text": "a1"}, {"type": "TextBlock", "text": "a2"}]},
            {"items": [{"type": "TextBlock", "text": "b1"}]}
        ]}]));
        assert_eq!(text, "a1\na2\nb1");
    }

    #[test]
    fn hostile_cards_are_bounded() {
        let image = |i: usize| json!({"type": "Image", "url": format!("https://x.example/{i}.png"), "altText": format!("pic\n{}", "x".repeat(300))});
        let rows: Vec<_> = (0..500)
            .map(|r| json!({"type": "TableRow", "cells": (0..40).map(|c| cell(&format!("{r}-{c}-{}", "w".repeat(100)))).collect::<Vec<_>>()}))
            .collect();
        let (_, text, actions) = adaptive(json!([
            {"type": "ImageSet", "images": (0..100).map(image).collect::<Vec<_>>()},
            {"type": "Table", "rows": rows}
        ]));
        assert!(actions.len() <= MAX_LINKS && actions.iter().all(|a| a.title.chars().count() < 100 && !a.title.contains('\n')));
        let lines: Vec<_> = text.lines().collect();
        assert!(lines.len() <= MAX_LINES, "{}", lines.len());
        for l in lines {
            assert!(l.chars().count() <= MAX_LINE && l.ends_with('|'), "row cut mid-way: {l}");
            assert!(hallway_model::markup::split_table_row(l).unwrap().len() <= MAX_TABLE_COLS);
        }
    }

    #[test]
    fn documents_show_a_picture_of_their_first_page_and_other_files_none() {
        let file = |host: &str, name: &str| ChatAttachment {
            content_type: Some("reference".into()),
            content_url: Some(format!("https://{host}/sites/x/Shared%20Documents/{}", name.trim())),
            name: Some(name.into()),
            ..ChatAttachment::default()
        };
        let picture = super::picture;
        let pdf = picture(&file("contoso.sharepoint.com", " plan.pdf ")).expect("a SharePoint PDF has a preview");
        assert!(pdf.preview && pdf.alt.as_deref() == Some("plan.pdf") && pdf.link.as_deref().is_some_and(|l| l.ends_with("plan.pdf")), "{pdf:?}");
        assert!(crate::body::graph_picture(&pdf.id), "fetched from Graph, as other pictures are");
        assert!(picture(&file("example.com", "plan.pdf")).is_none(), "non-Microsoft hosts don't go to Graph's shares API");
        assert!(picture(&file("contoso.sharepoint.com", "notes.zip")).is_none(), "nothing to show for an archive");
        assert!(picture(&file("contoso.sharepoint.com", "photo.png")).is_some_and(|p| !p.preview), "a picture is itself, not a preview");
        // SharePoint contentUrls often arrive with unencoded spaces (and macOS screenshot U+202F).
        let spaced = ChatAttachment {
            content_type: Some("reference".into()),
            content_url: Some("https://contoso.sharepoint.com/sites/eng/Shared Documents/Tech Leadership/Shot 7.15\u{202f}AM.png".into()),
            name: Some("Shot 7.15\u{202f}AM.png".into()),
            ..ChatAttachment::default()
        };
        let pic = picture(&spaced).expect("SharePoint image with unencoded spaces resolves");
        assert!(!pic.preview);
        assert_eq!(
            pic.link.as_deref(),
            Some("https://contoso.sharepoint.com/sites/eng/Shared%20Documents/Tech%20Leadership/Shot%207.15%E2%80%AFAM.png")
        );
        assert!(crate::body::graph_picture(&pic.id));
        let Some(Attachment::File { url, .. }) = attachment(&spaced) else { panic!("attachment kept") };
        assert_eq!(url, "https://contoso.sharepoint.com/sites/eng/Shared%20Documents/Tech%20Leadership/Shot%207.15%E2%80%AFAM.png");
    }

    #[test]
    fn files_need_an_https_address_and_hostile_cards_stay_bounded() {
        let f = ChatAttachment {
            content_type: Some("reference".into()),
            content_url: Some("https://contoso.example/sites/x/Shared%20Documents/plan.docx".into()),
            ..ChatAttachment::default()
        };
        assert!(matches!(attachment(&f), Some(Attachment::File { name, url, .. }) if name == "plan.docx" && url.contains("Shared%20Documents")));
        for bad_url in
            ["file:///etc/passwd", "https://bad host.example/a.png", "https://contoso.example/a\nb.png", "https://contoso.example/a\tb.png"]
        {
            let bad = ChatAttachment { content_type: Some("reference".into()), content_url: Some(bad_url.into()), ..ChatAttachment::default() };
            assert!(attachment(&bad).is_none(), "{bad_url}");
        }
        let mut deep = json!({"type": "TextBlock", "text": "bottom"});
        for _ in 0..200 {
            deep = json!({"type": "Container", "items": [deep]});
        }
        let _ = attachment(&card("application/vnd.microsoft.card.adaptive", &json!({"body": [deep]})));
        let many: Vec<_> = (0..1000).map(|i| json!({"type": "TextBlock", "text": format!("line {i}")})).collect();
        let Some(Attachment::Card { text, .. }) = attachment(&card("application/vnd.microsoft.card.adaptive", &json!({"body": many}))) else {
            panic!()
        };
        assert!(text.lines().count() <= 40);
        assert!(attachment(&card("application/vnd.microsoft.card.adaptive", &json!("not an object"))).is_none());
    }
}
