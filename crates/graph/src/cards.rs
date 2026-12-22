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
/// How deep card elements nest before the rest is skipped (hostile cards).
const MAX_DEPTH: usize = 12;

/// A file attachment that is a picture or a renderable document (by its name), or a card with a
/// Graph/SharePoint-hosted thumbnail, as a picture to draw.
pub fn picture(a: &ChatAttachment) -> Option<hallway_model::ImageRef> {
    let kind = a.content_type.as_deref().unwrap_or_default();
    if kind == "reference" {
        let url = https(a.content_url.as_deref()?)?;
        let name = a.name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| file_name(&url));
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
    let title =
        content.as_ref().and_then(|c| inline_of(c, "title")).or_else(|| a.name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()));
    Some(hallway_model::ImageRef { id, alt: title, width: None, height: None, link: None, preview: false })
}

/// The attachment as the app shows it; `None` for kinds it doesn't (quoted-message references,
/// for one, which the body already shows).
pub fn attachment(a: &ChatAttachment) -> Option<Attachment> {
    let kind = a.content_type.as_deref().unwrap_or_default();
    match kind {
        "reference" => {
            let url = https(a.content_url.as_deref()?)?;
            let name = a.name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| file_name(&url));
            Some(Attachment::File { name, url, size: None })
        }
        "application/vnd.microsoft.card.adaptive" | "application/vnd.microsoft.card.hero" | "application/vnd.microsoft.card.thumbnail" => {
            let content: Value = serde_json::from_str(a.content.as_deref()?).ok()?;
            let mut card = Card::default();
            if kind.ends_with("adaptive") {
                card.elements(content.get("body"), 0);
                card.actions(content.get("actions"), 0);
            } else {
                card.title = inline_of(&content, "title");
                card.line(text_of(&content, "subtitle"));
                card.line(text_of(&content, "text"));
                for b in content.get("buttons").and_then(Value::as_array).into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("openUrl") {
                        card.action(inline_of(b, "title"), b.get("value").and_then(Value::as_str));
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
}

impl Card {
    fn line(&mut self, text: Option<String>) {
        let Some(t) = text else { return };
        for l in t.lines().map(hallway_model::clean_inline).filter(|l| !l.is_empty()) {
            if self.lines.len() < MAX_LINES {
                // Cards write bold as **x**; the app's markup writes *x*.
                self.lines.push(l.replace("**", "*").chars().take(MAX_LINE).collect());
            }
        }
    }

    fn action(&mut self, title: Option<String>, url: Option<&str>) {
        if let (Some(title), Some(url)) = (title.map(|t| hallway_model::clean_inline(&t)).filter(|t| !t.is_empty()), url.and_then(https)) {
            self.links.push(CardAction { title, url });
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
                        self.title = text.map(|t| hallway_model::clean_inline(&t)).filter(|t| !t.is_empty());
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
                        .filter_map(|r| r.as_str().map(hallway_model::strip_controls_multiline).or_else(|| text_of(r, "text")))
                        .collect();
                    self.line(Some(runs));
                }
                "FactSet" => {
                    for f in item.get("facts").and_then(Value::as_array).into_iter().flatten() {
                        let (t, v) = (inline_of(f, "title").unwrap_or_default(), inline_of(f, "value").unwrap_or_default());
                        self.line(Some(format!("{t}: {v}")));
                    }
                }
                "Image" => self.line(inline_of(item, "altText").map(|a| format!("[{a}]"))),
                "Container" => self.elements(item.get("items"), depth + 1),
                "ColumnSet" => {
                    for c in item.get("columns").and_then(Value::as_array).into_iter().flatten() {
                        self.elements(c.get("items"), depth + 1);
                    }
                }
                "ActionSet" => self.actions(item.get("actions"), depth + 1),
                _ => {}
            }
        }
    }

    fn actions(&mut self, actions: Option<&Value>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for a in actions.and_then(Value::as_array).into_iter().flatten() {
            match a.get("type").and_then(Value::as_str).unwrap_or_default() {
                "Action.OpenUrl" => self.action(inline_of(a, "title"), a.get("url").and_then(Value::as_str)),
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

fn text_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(hallway_model::strip_controls_multiline).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn inline_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(hallway_model::clean_inline).filter(|s| !s.is_empty())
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
    use hallway_model::Attachment;
    use serde_json::json;

    use super::attachment;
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
