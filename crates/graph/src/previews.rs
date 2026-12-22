//! Link and document previews from Microsoft Graph: OneDrive/SharePoint items (via `/shares`)
//! and Teams message deep links (via `/chats` and `/teams`). Everything stays inside Graph and
//! existing permissions.

use hallway_model::{ImageRef, LinkPreview, format_bytes};

use crate::{body, wire};

/// Most bytes fetched for a Markdown file preview (256 KiB).
const MAX_MARKDOWN_BYTES: u64 = 256 << 10;
/// Most characters kept from a fetched Markdown file preview.
const MAX_MARKDOWN_CHARS: usize = 32_768;

/// Graph path for a OneDrive/SharePoint link's metadata and thumbnail dimensions, or `None` for
/// any other URL.
pub(crate) fn share_item_path(url: &str) -> Option<String> {
    let encoded = encode_share_url(url)?;
    Some(format!("/shares/u!{encoded}/driveItem?$select=id,name,size,file,folder,webUrl,lastModifiedBy,parentReference&$expand=thumbnails"))
}

/// Graph path for downloading a shared OneDrive/SharePoint file's raw content: prefers the
/// canonical `/drives/{driveId}/items/{itemId}/content` path from the resolved `DriveItem`,
/// falling back to `/shares/u!{encoded}/driveItem/content`.
pub(crate) fn item_content_path(url: &str, item: &wire::DriveItem) -> Option<String> {
    if !item.id.is_empty()
        && let Some(drive) = item.parent_reference.as_ref().and_then(|p| p.drive_id.as_deref()).filter(|d| !d.is_empty())
    {
        return Some(format!("/drives/{}/items/{}/content", seg_part(drive), seg_part(&item.id)));
    }
    let encoded = encode_share_url(url)?;
    Some(format!("/shares/u!{encoded}/driveItem/content"))
}

fn seg_part(s: &str) -> String {
    s.replace('%', "%25").replace('/', "%2F").replace('?', "%3F").replace('#', "%23")
}

fn encode_share_url(url: &str) -> Option<String> {
    use base64::Engine as _;
    let clean = url.split('#').next().unwrap_or(url);
    if !body::is_share_url(clean) || clean.len() > 1500 {
        return None;
    }
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(clean))
}

/// Whether `item` is a Markdown file (regardless of size).
pub(crate) fn is_markdown_file(url: &str, item: &wire::DriveItem) -> bool {
    if item.folder.is_some() {
        return false;
    }
    if item.name.as_deref().is_some_and(hallway_model::is_markdown_name) || hallway_model::is_markdown_name(url) {
        return true;
    }
    item.file
        .as_ref()
        .and_then(|f| f.mime_type.as_deref())
        .is_some_and(|m| m.eq_ignore_ascii_case("text/markdown") || m.eq_ignore_ascii_case("text/x-markdown"))
}

/// Reason a Markdown file shouldn't be fetched for preview (too large), or `None` when ok to fetch.
pub(crate) fn markdown_size_error(item: &wire::DriveItem) -> Option<String> {
    let size = item.size?;
    (size > MAX_MARKDOWN_BYTES).then(|| format!("File is too large for preview ({}; limit 256 KB).", format_bytes(size)))
}

/// Decode raw UTF-8 Markdown bytes into clean normalized text, rejecting binary content and
/// bounding length.
pub(crate) fn decode_markdown(bytes: &[u8]) -> Result<String, String> {
    let limit = usize::try_from(MAX_MARKDOWN_BYTES).unwrap_or(usize::MAX);
    if bytes.is_empty() {
        return Err("This Markdown file is empty.".into());
    }
    if bytes.len() > limit {
        return Err(format!("File is too large for preview ({}; limit 256 KB).", format_bytes(bytes.len() as u64)));
    }
    if bytes.contains(&0) {
        return Err("File contains binary data instead of Markdown text.".into());
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| "File isn't valid UTF-8 text.".to_string())?;
    let clean = hallway_model::strip_controls_multiline(raw.strip_prefix('\u{feff}').unwrap_or(raw));
    let trimmed = clean.trim_end();
    if trimmed.trim().is_empty() {
        return Err("This Markdown file is empty.".into());
    }
    if trimmed.chars().count() > MAX_MARKDOWN_CHARS {
        let cut: String = trimmed.chars().take(MAX_MARKDOWN_CHARS).collect();
        Ok(format!("{}\n\n…", cut.trim_end()))
    } else {
        Ok(trimmed.to_string())
    }
}

/// Where a `https://teams.microsoft.com/l/message/...` link points in Graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TeamsMessageLink {
    Chat { chat: String, message: String },
    Channel { team: String, channel: String, message: String, parent: Option<String> },
}

/// Parse a documented Teams message link (`https://teams.microsoft.com/l/message/{thread}/{msg}?…`)
/// into its Graph target. Strictly validates segment characters so nothing can steer the path.
pub(crate) fn parse_teams_message_link(url: &str) -> Option<TeamsMessageLink> {
    let rest = url.strip_prefix("https://teams.microsoft.com/l/message/").or_else(|| url.strip_prefix("https://teams.cloud.microsoft/l/message/"))?;
    let no_frag = rest.split('#').next().unwrap_or(rest);
    let (path, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    let thread = percent_decode(segs.next()?)?;
    let message = percent_decode(segs.next()?)?;
    if segs.next().is_some() || !safe_id(&thread) || !safe_id(&message) {
        return None;
    }
    let mut group_id: Option<String> = None;
    let mut parent_id: Option<String> = None;
    for kv in query.split('&') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        match k {
            "groupId" => group_id = percent_decode(v).filter(|s| safe_id(s)),
            "parentMessageId" => parent_id = percent_decode(v).filter(|s| safe_id(s)),
            _ => {}
        }
    }
    match group_id {
        Some(team) if thread.contains("@thread.tacv2") || thread.contains("@thread.skype") => {
            let parent = parent_id.filter(|p| p != &message);
            Some(TeamsMessageLink::Channel { team, channel: thread, message, parent })
        }
        _ => Some(TeamsMessageLink::Chat { chat: thread, message }),
    }
}

/// Extract the Graph meeting chat id (`19:meeting_…@thread.v2`) from a Teams `meetup-join` URL,
/// rejecting channel meetings (`@thread.tacv2`) and hostile/traversal paths.
pub(crate) fn meeting_chat_id(join_url: &str) -> Option<String> {
    let lower = join_url.to_ascii_lowercase();
    let prefix_len = [
        "https://teams.microsoft.com/l/meetup-join/",
        "https://teams.cloud.microsoft/l/meetup-join/",
        "https://teams.microsoft.us/l/meetup-join/",
        "https://teams.live.com/l/meetup-join/",
    ]
    .into_iter()
    .find(|prefix| lower.starts_with(prefix))
    .map(str::len)?;
    let rest = &join_url[prefix_len..];
    let no_frag = rest.split('#').next().unwrap_or(rest);
    let path = no_frag.split('?').next().unwrap_or(no_frag);
    let seg = path.split('/').find(|s| !s.is_empty())?;
    let thread = percent_decode(seg)?;
    let is_meeting = thread.starts_with("19:meeting_") && (thread.ends_with("@thread.v2") || thread.ends_with("@thread.skype"));
    (is_meeting && safe_id(&thread)).then_some(thread)
}

fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && !s.contains("..")
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('?')
        && !s.contains('#')
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex(*bytes.get(i + 1)?)?;
            let lo = hex(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Build a [`LinkPreview`] from Graph's `driveItem` response for `url`.
pub(crate) fn from_drive_item(url: &str, item: &wire::DriveItem) -> LinkPreview {
    let title = item.name.as_deref().map(hallway_model::clean_inline).filter(|n| !n.is_empty()).unwrap_or_else(|| fallback_name(url));
    let site = Some(share_site(url).to_string());
    let mut parts: Vec<String> = Vec::new();
    if let Some(folder) = &item.folder {
        match folder.child_count {
            Some(1) => parts.push("Folder · 1 item".into()),
            Some(n) => parts.push(format!("Folder · {n} items")),
            None => parts.push("Folder".into()),
        }
    } else if let Some(kind) = file_kind(&title, item.file.as_ref().and_then(|f| f.mime_type.as_deref())) {
        parts.push(kind.into());
    }
    if let Some(size) = item.size.filter(|&s| s > 0 && item.folder.is_none()) {
        parts.push(format_bytes(size));
    }
    if let Some(by) = item
        .last_modified_by
        .as_ref()
        .and_then(|l| l.user.as_ref())
        .and_then(|u| u.display_name.as_deref())
        .map(hallway_model::clean_inline)
        .filter(|n| !n.is_empty())
    {
        parts.push(format!("Updated by {by}"));
    }
    let thumb = item.thumbnails.iter().find_map(|t| t.large.as_ref());
    let image = thumb.and_then(|t| {
        Some(ImageRef {
            id: body::shared_preview(url)?,
            alt: Some(title.clone()),
            width: t.width.filter(|&w| w > 0),
            height: t.height.filter(|&h| h > 0),
            link: Some(url.to_string()),
            preview: true,
        })
    });
    LinkPreview {
        url: url.to_string(),
        title,
        subtitle: (!parts.is_empty()).then(|| parts.join(" · ")),
        site,
        image,
        size: item.size.filter(|&s| s > 0 && item.folder.is_none()),
        markdown: None,
        markdown_error: None,
    }
}

/// Build a [`LinkPreview`] from a linked Teams message.
pub(crate) fn from_message(url: &str, m: &wire::ChatMessage) -> Option<LinkPreview> {
    if m.deleted_date_time.is_some() {
        return None;
    }
    let author = m
        .from
        .as_ref()
        .and_then(|f| f.user.as_ref().or(f.application.as_ref()))
        .and_then(|u| u.display_name.as_deref())
        .map(hallway_model::clean_inline)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Message".into());
    let raw = m.body.as_ref().map_or(String::new(), |b| {
        let html = !b.content_type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("text"));
        body::read(b.content.as_deref().unwrap_or_default(), html).0
    });
    let plain = hallway_model::markup::plain(&raw);
    let compact = hallway_model::clean_inline(&plain);
    let subject = m.subject.as_deref().map(hallway_model::clean_inline).filter(|s| !s.is_empty());
    let snippet = if compact.is_empty() {
        subject.clone()
    } else {
        let cut: String = compact.chars().take(140).collect();
        Some(if compact.chars().count() > 140 { format!("{cut}…") } else { cut })
    };
    let title = match subject {
        Some(subject) => format!("{author}: {subject}"),
        None => author,
    };
    Some(LinkPreview {
        url: url.to_string(),
        title,
        subtitle: snippet,
        site: Some("Teams message".into()),
        image: None,
        size: None,
        markdown: None,
        markdown_error: None,
    })
}

fn share_site(url: &str) -> &'static str {
    let host = url.strip_prefix("https://").unwrap_or(url).split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    if host.contains("-my.sharepoint.") || host == "1drv.ms" || host == "onedrive.live.com" { "OneDrive" } else { "SharePoint" }
}

fn file_kind(name: &str, mime: Option<&str>) -> Option<&'static str> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "pdf" => Some("PDF"),
        "doc" | "docx" | "odt" | "rtf" => Some("Word"),
        "ppt" | "pptx" | "odp" => Some("PowerPoint"),
        "xls" | "xlsx" | "ods" | "csv" => Some("Excel"),
        "loop" | "fluid" => Some("Loop"),
        "md" | "markdown" | "mdown" | "mkd" => Some("Markdown"),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => Some("Image"),
        "mp4" | "mov" | "webm" => Some("Video"),
        _ => match mime.unwrap_or_default() {
            "application/pdf" => Some("PDF"),
            "text/markdown" | "text/x-markdown" => Some("Markdown"),
            m if m.contains("wordprocessingml") => Some("Word"),
            m if m.contains("presentationml") => Some("PowerPoint"),
            m if m.contains("spreadsheetml") => Some("Excel"),
            _ => None,
        },
    }
}

fn fallback_name(url: &str) -> String {
    url.split(['?', '#']).next().and_then(|p| p.rsplit('/').find(|s| !s.is_empty())).unwrap_or("Shared file").to_string()
}

#[cfg(test)]
mod tests {
    use super::{TeamsMessageLink, from_drive_item, from_message, meeting_chat_id, parse_teams_message_link, share_item_path};
    use crate::wire;

    #[test]
    fn share_item_path_accepts_microsoft_shares_and_rejects_external_hosts() {
        let sp = "https://contoso.sharepoint.com/:w:/s/eng/EeX8a?e=abc#page=2";
        let path = share_item_path(sp).expect("SharePoint sharing link resolves");
        assert!(path.starts_with("/shares/u!") && path.contains("$expand=thumbnails"), "{path}");
        assert!(share_item_path("https://1drv.ms/b/s!abc").is_some());
        assert!(share_item_path("https://example.com/report.pdf").is_none());
    }

    #[test]
    fn teams_message_links_parse_channel_reply_and_chat_targets() {
        let ch = "https://teams.microsoft.com/l/message/19%3Achan%40thread.tacv2/1700000002?tenantId=t1&groupId=g1&parentMessageId=1700000001";
        assert_eq!(
            parse_teams_message_link(ch),
            Some(TeamsMessageLink::Channel {
                team: "g1".into(),
                channel: "19:chan@thread.tacv2".into(),
                message: "1700000002".into(),
                parent: Some("1700000001".into()),
            })
        );
        let root = "https://teams.microsoft.com/l/message/19%3Achan%40thread.tacv2/1700000001?groupId=g1&parentMessageId=1700000001";
        assert_eq!(
            parse_teams_message_link(root),
            Some(TeamsMessageLink::Channel { team: "g1".into(), channel: "19:chan@thread.tacv2".into(), message: "1700000001".into(), parent: None })
        );
        let dm = "https://teams.microsoft.com/l/message/19%3Auser1_user2%40unq.gbl.spaces/1700000005?context=%7B%7D";
        assert_eq!(
            parse_teams_message_link(dm),
            Some(TeamsMessageLink::Chat { chat: "19:user1_user2@unq.gbl.spaces".into(), message: "1700000005".into() })
        );
        assert!(parse_teams_message_link("https://teams.microsoft.com/l/message/..%2Fme/123").is_none());
    }

    #[test]
    fn parses_teams_meeting_join_urls_and_rejects_channel_or_hostile_paths() {
        let join = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_ODc4MTQz%40thread.v2/0?context=%7b%7d";
        assert_eq!(meeting_chat_id(join).as_deref(), Some("19:meeting_ODc4MTQz@thread.v2"));
        let cloud = "https://teams.cloud.microsoft/l/meetup-join/19%3Ameeting_abc%40thread.v2/0";
        assert_eq!(meeting_chat_id(cloud).as_deref(), Some("19:meeting_abc@thread.v2"));
        // Channel meetings belong to their channel, not a standalone meeting chat.
        assert!(meeting_chat_id("https://teams.microsoft.com/l/meetup-join/19%3achan%40thread.tacv2/0").is_none());
        // Hostile traversal or non-Teams host must be rejected.
        assert!(meeting_chat_id("https://teams.microsoft.com/l/meetup-join/19%3ameeting_..%2F@thread.v2/0").is_none());
        assert!(meeting_chat_id("https://evil.example/l/meetup-join/19%3ameeting_abc%40thread.v2/0").is_none());
    }

    #[test]
    fn drive_item_and_message_build_rich_previews() {
        let item = wire::DriveItem {
            name: Some("Q4 Plan.pdf".into()),
            size: Some(1_572_864),
            last_modified_by: Some(wire::IdentitySet { user: Some(wire::Identity { id: None, display_name: Some("Ada".into()) }) }),
            thumbnails: vec![wire::ThumbnailSet { large: Some(wire::Thumbnail { width: Some(612), height: Some(792) }) }],
            ..wire::DriveItem::default()
        };
        let p = from_drive_item("https://contoso.sharepoint.com/:b:/s/eng/abc", &item);
        assert_eq!(p.title, "Q4 Plan.pdf");
        assert_eq!(p.site.as_deref(), Some("SharePoint"));
        assert_eq!(p.subtitle.as_deref(), Some("PDF · 1.5 MB · Updated by Ada"));
        let img = p.image.expect("thumbnail advertised");
        assert!(img.preview && img.width == Some(612) && img.height == Some(792));

        let msg = wire::ChatMessage {
            id: "m1".into(),
            reply_to_id: None,
            chat_id: None,
            channel_identity: None,
            message_type: Some("message".into()),
            created_date_time: None,
            last_edited_date_time: None,
            last_modified_date_time: None,
            deleted_date_time: None,
            subject: Some("Release".into()),
            web_url: None,
            from: Some(wire::From { user: Some(wire::Identity { id: Some("u1".into()), display_name: Some("Elin".into()) }), application: None }),
            body: Some(wire::Body { content_type: Some("html".into()), content: Some("<p>Shipped <b>v2</b> today.</p>".into()) }),
            mentions: Vec::new(),
            reactions: Vec::new(),
            replies: Vec::new(),
            attachments: Vec::new(),
            event_detail: None,
        };
        let mp = from_message("https://teams.microsoft.com/l/message/19:c/m1", &msg).expect("message preview");
        assert_eq!(mp.title, "Elin: Release");
        assert_eq!(mp.subtitle.as_deref(), Some("Shipped v2 today."));
        assert_eq!(mp.site.as_deref(), Some("Teams message"));
    }
}
