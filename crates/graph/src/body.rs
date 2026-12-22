//! Message bodies: Graph's HTML to the engine's plain markup, and back for sending.
//!
//! The engine's markup is plain text with `*bold*`, `_italic_`, backticked code, `> quote`
//! lines and `@mentions` (docs/architecture.md). Anything else becomes its text.

use craft_html::{Lexer, Options, Token, escape, unescape};
use hallway_model::{ImageId, ImageRef};

/// Where Graph serves a message's pictures. An image id is the path after it.
const GRAPH_V1: &str = "https://graph.microsoft.com/v1.0/";
const GRAPH_BETA: &str = "https://graph.microsoft.com/beta/";

/// Plain markup from a Graph body. `html` is false for `contentType: text`.
#[cfg(test)]
pub fn to_markup(content: &str, html: bool) -> String {
    read(content, html).0
}

/// The picture a hosted-content address names, as an image id; `None` for any other address,
/// so nothing outside Graph is ever fetched for a message.
pub(crate) fn hosted_content(src: &str) -> Option<ImageId> {
    let path = src.strip_prefix(GRAPH_V1).or_else(|| src.strip_prefix(GRAPH_BETA))?;
    let clean = !path.contains(['?', '#', '\\'])
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
        && path.contains("/hostedContents/")
        && path.ends_with("/$value")
        && path.split('/').all(safe_hosted_segment);
    clean.then(|| ImageId::new(path))
}

/// One path segment of a Graph hosted-content URL: allows valid percent-encoding (such as
/// `19%3A…%40thread.tacv2` or `%3D`), while rejecting empty segments, dot segments, slashes,
/// query/fragment/control characters even after decoding, or malformed `%` escapes.
fn safe_hosted_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    let bytes = seg.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let Some((hi, lo)) = bytes.get(i + 1).and_then(|&h| hex_nibble(h)).zip(bytes.get(i + 2).and_then(|&l| hex_nibble(l))) else {
                return false;
            };
            decoded.push((hi << 4) | lo);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let Ok(text) = std::str::from_utf8(&decoded) else { return false };
    !text.is_empty()
        && text != "."
        && text != ".."
        && !text.contains(['/', '\\', '?', '#'])
        && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The profile photo of user `user` (a directory object id), as an image id; `None` for an id
/// that isn't one, so it can't steer the request elsewhere.
pub(crate) fn profile_photo(user: &str) -> Option<ImageId> {
    let fine = !user.is_empty() && user.len() <= 64 && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    fine.then(|| ImageId::new(format!("users/{user}/photos/48x48/$value")))
}

/// Whether `url` points at a OneDrive or SharePoint host that Microsoft Graph's `/shares` API can
/// resolve to a `driveItem`.
pub(crate) fn is_share_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    crate::file_host(&host) || host == "1drv.ms" || host == "onedrive.live.com"
}

/// The preview of a shared file (a picture or document attached as a file, kept in OneDrive or
/// SharePoint): Graph's large thumbnail of the file its link names, through the shares API.
pub fn shared_preview(url: &str) -> Option<ImageId> {
    use base64::Engine as _;
    let url = url.split('#').next().unwrap_or(url);
    let ok = is_share_url(url) && url.len() <= 1500;
    ok.then(|| ImageId::new(format!("shares/u!{}{PREVIEW}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(url))))
}

/// What follows the encoded link in a [`shared_preview`] id.
const PREVIEW: &str = "/driveItem/thumbnails/0/large/content";

/// Whether `id` is a [`shared_preview`]: the shares path with a base64url link and nothing else.
fn is_shared_preview(id: &ImageId) -> bool {
    id.as_str()
        .strip_prefix("shares/u!")
        .and_then(|r| r.strip_suffix(PREVIEW))
        .is_some_and(|enc| !enc.is_empty() && enc.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// Whether `id` is a person's profile photo, as [`profile_photo`] names them.
pub(crate) fn is_profile_photo(id: &ImageId) -> bool {
    id.as_str().strip_prefix("users/").and_then(|r| r.strip_suffix("/photos/48x48/$value")).and_then(profile_photo).as_ref() == Some(id)
}

/// Whether `id` names a picture Graph keeps: a message's hosted content or a profile photo.
pub(crate) fn graph_picture(id: &ImageId) -> bool {
    is_profile_photo(id) || is_shared_preview(id) || hosted_content(&format!("{GRAPH_V1}{id}")).as_ref() == Some(id)
}

/// Plain markup from a Graph body, and the pictures in it (Graph's hosted content), which leave
/// no text behind. `html` is false for `contentType: text`.
pub fn read(content: &str, html: bool) -> (String, Vec<ImageRef>) {
    read_with_mentions(content, html, &[])
}

/// [`read`], turning `<at id="n">` tags whose `n` is in `channel_ids` into `#` instead of `@`
/// (channel and team mentions).
pub fn read_with_mentions(content: &str, html: bool, channel_ids: &[u32]) -> (String, Vec<ImageRef>) {
    if !html {
        return (tidy(&neutralize_links(&hallway_model::strip_controls_multiline(content))), Vec::new());
    }
    let mut w = Writer::default();
    let opts = Options { drop: &["script", "style", "head", "title"], ..Options::default() };
    for token in Lexer::with(content, opts) {
        match token {
            Token::Text(t) if w.pre => w.code_text(&unescape(t)),
            Token::Text(t) => w.text(&unescape(t)),
            Token::Start(tag) => match tag.name.as_str() {
                "br" => w.newline(),
                "pre" => {
                    w.block();
                    w.raw("```");
                    w.newline();
                    w.pre = true;
                }
                "ul" => {
                    w.block();
                    w.lists.push(None);
                }
                "ol" => {
                    w.block();
                    w.lists.push(Some(0));
                }
                "li" => {
                    w.block();
                    let marker = match w.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{n}. ")
                        }
                        _ => "• ".to_string(),
                    };
                    w.raw(&marker);
                }
                "p" | "div" => w.block(),
                "h1" => {
                    w.block();
                    w.raw("# ");
                }
                "h2" => {
                    w.block();
                    w.raw("## ");
                }
                "h3" | "h4" | "h5" | "h6" => {
                    w.block();
                    w.raw("### ");
                }
                "hr" => {
                    w.block();
                    w.raw("---");
                    w.block();
                }
                "table" => {
                    w.block();
                    w.table_rows = 0;
                    w.table_cols = 0;
                    w.in_table = true;
                }
                "tr" => {
                    w.block();
                    w.table_row_cols = 0;
                }
                "th" | "td" => {
                    if w.in_table {
                        if w.table_row_cols == 0 {
                            w.raw("| ");
                        } else {
                            w.raw(" | ");
                        }
                        w.table_row_cols += 1;
                    }
                }
                "blockquote" => {
                    w.block();
                    w.quote = w.quote.saturating_add(1);
                }
                "b" | "strong" => w.raw("*"),
                "i" | "em" => w.raw("_"),
                "s" | "strike" | "del" => w.raw("~"),
                "code" if !w.pre => w.raw("`"),
                "at" => {
                    let is_channel = tag.attr("id").and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|id| channel_ids.contains(&id));
                    w.raw(if is_channel { "#" } else { "@" });
                }
                "img" => {
                    let alt = tag.attr("alt").map(|a| hallway_model::clean_inline(&a)).filter(|a| !a.is_empty());
                    let emoji = tag.attr("itemtype").is_some_and(|t| t.contains("Emoji"));
                    match tag.attr("src").as_deref().and_then(hosted_content).filter(|_| !emoji) {
                        Some(id) => {
                            let px = |name: &str| tag.attr(name).and_then(|v| v.trim().trim_end_matches("px").parse::<u32>().ok()).filter(|v| *v > 0);
                            w.images.push(ImageRef { id, alt, width: px("width"), height: px("height"), link: None, preview: false });
                        }
                        None if emoji => w.text(alt.as_deref().unwrap_or_default()),
                        None => w.text(&alt.map_or_else(|| "[image]".to_string(), |a| format!("[{a}]"))),
                    }
                }
                "emoji" => w.text(&tag.attr("alt").unwrap_or_default()),
                "a" => w.link = tag.attr("href").map(|h| (h, w.out.len())),
                _ => {}
            },
            Token::End(name) => match name.as_str() {
                "pre" => {
                    w.pre = false;
                    w.block();
                    w.raw("```");
                    w.block();
                }
                "ul" | "ol" => {
                    w.lists.pop();
                    w.block();
                }
                "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => w.block(),
                "tr" => {
                    if w.in_table && w.table_row_cols > 0 {
                        w.raw(" |");
                        w.table_cols = w.table_cols.max(w.table_row_cols);
                        w.block();
                        if w.table_rows == 0 {
                            let sep = vec!["---"; w.table_cols].join(" | ");
                            w.raw(&format!("| {sep} |"));
                            w.block();
                        }
                        w.table_rows += 1;
                        w.table_row_cols = 0;
                    } else {
                        w.block();
                    }
                }
                "table" => {
                    w.in_table = false;
                    w.table_rows = 0;
                    w.table_cols = 0;
                    w.table_row_cols = 0;
                    w.block();
                }
                "blockquote" => {
                    w.quote = w.quote.saturating_sub(1);
                    w.block();
                }
                "b" | "strong" => w.raw("*"),
                "i" | "em" => w.raw("_"),
                "s" | "strike" | "del" => w.raw("~"),
                "code" if !w.pre => w.raw("`"),
                "a" => {
                    if let Some((href, start)) = w.link.take() {
                        w.end_link(&href, start);
                    }
                }
                _ => {}
            },
        }
    }
    (tidy(&w.out), w.images)
}

/// Maximum `> ` quote prefix levels emitted per line, bounding nested `<blockquote>` expansion.
const MAX_QUOTE_DEPTH: usize = 8;

#[derive(Default)]
struct Writer {
    out: String,
    images: Vec<ImageRef>,
    /// Inside `<pre>`: text as it is, line breaks and all.
    pre: bool,
    /// Open lists: `None` for bullets, `Some(n)` for numbers (the last one written).
    lists: Vec<Option<u32>>,
    quote: usize,
    /// The open link: its address, and where its text starts in `out`.
    link: Option<(String, usize)>,
    /// Whitespace seen and not yet written.
    space: bool,
    /// Table tracking so HTML `<table>` reads back as a Markdown pipe table.
    in_table: bool,
    table_rows: usize,
    table_cols: usize,
    table_row_cols: usize,
}

impl Writer {
    /// A link's text was written from `start`: it becomes `<href|text>` in the markup (the bare
    /// address when its text is the address), so front-ends draw it as a link. An address that
    /// isn't a web one, or text the markup can't hold, stays text with the address after it.
    fn end_link(&mut self, href: &str, start: usize) {
        let start = start.min(self.out.len());
        let start = start + (self.out[start..].len() - self.out[start..].trim_start().len());
        let text = self.out[start..].to_string();
        let web = (href.starts_with("https://") || href.starts_with("http://"))
            && !href.contains(|c: char| c.is_whitespace() || matches!(c, '|' | '<' | '>'));
        if !web {
            return;
        }
        if text.is_empty() {
            self.raw(href);
        } else if text == href || text.trim_end_matches('/') == href.trim_end_matches('/') {
            // The address itself: the markup finds it as it is.
        } else if !text.contains(['\n', '|', '<', '>']) {
            self.out.truncate(start);
            self.out.push_str(&format!("<{href}|{text}>"));
        } else {
            self.raw(&format!(" ({href})"));
        }
    }

    fn at_line_start(&self) -> bool {
        self.out.is_empty() || self.out.ends_with('\n')
    }

    fn prefix(&mut self) {
        if self.at_line_start() {
            for _ in 0..self.quote.min(MAX_QUOTE_DEPTH) {
                self.out.push_str("> ");
            }
        }
    }

    fn text(&mut self, t: &str) {
        for c in t.chars() {
            if c.is_whitespace() {
                self.space = true;
                continue;
            }
            if c.is_control() {
                continue;
            }
            if self.space && !self.at_line_start() && !self.out.ends_with(' ') {
                self.out.push(' ');
            }
            self.space = false;
            self.prefix();
            self.out.push(c);
            if c == '/'
                && let Some(pos) = neutralize_link_tail(&mut self.out)
                && let Some((_, ref mut start)) = self.link
                && pos <= *start
            {
                *start += 1;
            }
        }
    }

    fn raw(&mut self, s: &str) {
        if self.space && !self.at_line_start() && !self.out.ends_with(' ') {
            self.out.push(' ');
        }
        self.space = false;
        self.prefix();
        self.out.push_str(s);
    }

    fn code_text(&mut self, t: &str) {
        self.space = false;
        self.out.push_str(&hallway_model::strip_controls_multiline(t));
    }

    fn newline(&mut self) {
        self.space = false;
        self.prefix();
        self.out.push('\n');
    }

    fn block(&mut self) {
        self.space = false;
        if !self.at_line_start() {
            self.out.push('\n');
        }
    }
}

/// Break `<http(s)://` and `](http(s)://` link-markup sequences in untrusted plain text or
/// subjects so literal message text cannot forge labeled links (`<url|label>` or `[label](url)`).
pub(crate) fn neutralize_links(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(c);
        if c == '/' {
            neutralize_link_tail(&mut out);
        }
    }
    out
}

/// If `out` just completed a literal `<http(s)://` or `](http(s)://` sequence, insert a space
/// after `<` or `]` so downstream markup parsing leaves the real URL visible instead of hiding it
/// behind a spoofed label. Returns the byte index where the space was inserted.
fn neutralize_link_tail(out: &mut String) -> Option<usize> {
    const PATTERNS: [(&[u8], usize); 4] = [(b"<https://", 1), (b"<http://", 1), (b"](https://", 1), (b"](http://", 1)];
    let bytes = out.as_bytes();
    for (pat, offset_after_prefix) in PATTERNS {
        if bytes.len() >= pat.len() && bytes[bytes.len() - pat.len()..].eq_ignore_ascii_case(pat) {
            let insert_at = bytes.len() - pat.len() + offset_after_prefix;
            out.insert(insert_at, ' ');
            return Some(insert_at);
        }
    }
    None
}

/// Trim lines and the whole, and keep at most one blank line in a row.
fn tidy(s: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in s.lines().map(str::trim_end) {
        if line.trim().is_empty() && out.last().is_none_or(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out.join("\n").trim_start().to_string()
}

/// Graph HTML for what the person typed, without mentions.
#[cfg(test)]
pub fn to_html(text: &str) -> String {
    to_html_with(text, &[]).0
}

/// A Graph `mentions` entry for `<at id="n">`: either a user or a channel/team notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mention {
    User {
        user: String,
        /// The text shown inside `<at id="n">…</at>` and Graph's `mentionText` (may be shortened
        /// to a first name).
        text: String,
        /// The user's full directory display name (`mentioned.user.displayName`).
        display_name: String,
    },
    Channel {
        /// Teams channel (or team) id.
        id: String,
        /// The channel's display name shown inside `<at id="n">…</at>` and `mentionText`.
        display_name: String,
        /// `"channel"` or `"team"`.
        identity_type: String,
    },
}

/// How an outgoing `#channel` token in the draft should be encoded into Graph HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HtmlChannel {
    /// Notify everyone in the current channel (`<at id="n">display_name</at>` + conversation mention).
    Notify {
        /// Text after `#` in the draft (e.g. `"technology-leadership"`).
        draft_text: String,
        id: String,
        display_name: String,
        identity_type: String,
    },
    /// Link to open a different channel (`<a href="url">label</a>` — using Teams' native channel
    /// name so Teams users never see local `#slug` naming).
    Link {
        /// Text after `#` in the draft (e.g. `"design"`).
        draft_text: String,
        /// Teams-native label shown inside the link (e.g. `"Design"` or `"Pottery Collective - General"`).
        label: String,
        url: String,
    },
}

impl HtmlChannel {
    fn draft_text(&self) -> &str {
        match self {
            Self::Notify { draft_text, .. } | Self::Link { draft_text, .. } => draft_text,
        }
    }
}

/// Graph HTML for what the person typed in the shared markup: `*bold*`, `_italic_`, `~strike~`,
/// `\`code\``, fenced code blocks, `> ` quotes, `- `/`• `/`1. ` lists, links, and `@Name` for each
/// of `people` (user id, display name), which become Graph mentions. Everything typed is
/// escaped; nothing typed becomes markup the person didn't write.
pub fn to_html_with(text: &str, people: &[(String, String)]) -> (String, Vec<Mention>) {
    to_html_with_mentions(text, &[], &[], people)
}

/// [`to_html_with`], also resolving `explicit` user mentions (`(user id, shown text, display name)`)
/// and `channels` (`#channel` notifications and cross-channel links).
pub fn to_html_with_mentions(
    text: &str,
    explicit: &[(String, String, String)],
    channels: &[HtmlChannel],
    people: &[(String, String)],
) -> (String, Vec<Mention>) {
    use hallway_model::markup::{LineKind, is_table_separator, lines, split_table_row};
    let mut names: Vec<String> = explicit.iter().map(|(_, shown, _)| shown.clone()).collect();
    names.extend(channels.iter().map(|c| format!("#{}", c.draft_text())));
    names.extend(people.iter().map(|(_, n)| n.clone()));
    let mut unused_explicit: Vec<bool> = vec![true; explicit.len()];
    let mut mentions: Vec<Mention> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    // Consecutive lines of one kind gather into one block.
    let mut pending: Vec<(&str, String)> = Vec::new();
    let flush = |pending: &mut Vec<(&str, String)>, blocks: &mut Vec<String>| {
        let Some(kind) = pending.first().map(|(k, _)| *k) else { return };
        let items: Vec<String> = pending.drain(..).map(|(_, l)| l).collect();
        blocks.push(match kind {
            "quote" => format!("<blockquote>{}</blockquote>", items.join("<br>")),
            "ul" => format!("<ul>{}</ul>", items.iter().map(|i| format!("<li>{i}</li>")).collect::<String>()),
            "ol" => format!("<ol>{}</ol>", items.iter().map(|i| format!("<li>{i}</li>")).collect::<String>()),
            "code" => format!("<pre><code>{}</code></pre>", items.join("\n")),
            _ => items.join("<br>"),
        });
    };
    let parsed = lines(text);
    let mut i = 0;
    while i < parsed.len() {
        let (kind, line) = parsed[i];
        if kind == LineKind::Plain
            && let Some(header) = split_table_row(line)
            && parsed.get(i + 1).is_some_and(|&(nk, nl)| nk == LineKind::Plain && is_table_separator(nl))
        {
            flush(&mut pending, &mut blocks);
            let mut body_rows = Vec::new();
            let mut j = i + 2;
            while let Some(&(rk, rl)) = parsed.get(j) {
                if rk != LineKind::Plain {
                    break;
                }
                let Some(cells) = split_table_row(rl) else { break };
                body_rows.push(cells);
                j += 1;
            }
            let mut tbl = String::from("<table><thead><tr>");
            for cell in &header {
                let h = inline_html(cell, &names, explicit, &mut unused_explicit, channels, people, &mut mentions);
                tbl.push_str(&format!("<th>{h}</th>"));
            }
            tbl.push_str("</tr></thead>");
            if !body_rows.is_empty() {
                tbl.push_str("<tbody>");
                for row in &body_rows {
                    tbl.push_str("<tr>");
                    for col in 0..header.len() {
                        let cell = row.get(col).copied().unwrap_or("");
                        let h = inline_html(cell, &names, explicit, &mut unused_explicit, channels, people, &mut mentions);
                        tbl.push_str(&format!("<td>{h}</td>"));
                    }
                    tbl.push_str("</tr>");
                }
                tbl.push_str("</tbody>");
            }
            tbl.push_str("</table>");
            blocks.push(tbl);
            i = j;
            continue;
        }
        let (k, content) = match kind {
            LineKind::Fence => {
                // A fence starts or ends a block either way.
                flush(&mut pending, &mut blocks);
                i += 1;
                continue;
            }
            LineKind::Heading(lvl) => {
                flush(&mut pending, &mut blocks);
                let tag = lvl.clamp(1, 3);
                let h = inline_html(line, &names, explicit, &mut unused_explicit, channels, people, &mut mentions);
                blocks.push(format!("<h{tag}>{h}</h{tag}>"));
                i += 1;
                continue;
            }
            LineKind::Rule => {
                flush(&mut pending, &mut blocks);
                blocks.push("<hr>".to_string());
                i += 1;
                continue;
            }
            LineKind::Code => ("code", escape(line)),
            LineKind::Quote => ("quote", inline_html(line, &names, explicit, &mut unused_explicit, channels, people, &mut mentions)),
            LineKind::Plain => match list_item(line) {
                Some((ordered, task, rest)) => {
                    let h = inline_html(rest, &names, explicit, &mut unused_explicit, channels, people, &mut mentions);
                    let item = match task {
                        Some(true) => format!("☑ {h}"),
                        Some(false) => format!("☐ {h}"),
                        None => h,
                    };
                    (if ordered { "ol" } else { "ul" }, item)
                }
                None => ("plain", inline_html(line, &names, explicit, &mut unused_explicit, channels, people, &mut mentions)),
            },
        };
        if pending.first().is_some_and(|(pk, _)| *pk != k) {
            flush(&mut pending, &mut blocks);
        }
        pending.push((k, content));
        i += 1;
    }
    flush(&mut pending, &mut blocks);
    // Blocks of their own need no <br> between them; plain runs do.
    let mut out = String::new();
    for (i, b) in blocks.iter().enumerate() {
        let block = |s: &str| {
            s.starts_with("<blockquote>")
                || s.starts_with("<ul>")
                || s.starts_with("<ol>")
                || s.starts_with("<pre>")
                || s.starts_with("<h1")
                || s.starts_with("<h2")
                || s.starts_with("<h3")
                || s.starts_with("<hr")
                || s.starts_with("<table")
        };
        if i > 0 && !block(b) && !block(&blocks[i - 1]) {
            out.push_str("<br>");
        }
        out.push_str(b);
    }
    (out, mentions)
}

/// `- x`, `* x`, `• x` (bullets, optionally indented or with `[ ]`/`[x]` task box) or
/// `1. x` / `1) x` (numbers): `(ordered, task_done, text)`.
fn list_item(line: &str) -> Option<(bool, Option<bool>, &str)> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")).or_else(|| trimmed.strip_prefix("• ")) {
        if let Some(r) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
            return Some((false, Some(true), r));
        }
        if let Some(r) = rest.strip_prefix("[ ] ") {
            return Some((false, Some(false), r));
        }
        return Some((false, None, rest));
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let rest = &trimmed[digits..];
    rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")).map(|r| (true, None, r))
}

fn inline_html(
    text: &str,
    names: &[String],
    explicit: &[(String, String, String)],
    unused_explicit: &mut [bool],
    channels: &[HtmlChannel],
    people: &[(String, String)],
    mentions: &mut Vec<Mention>,
) -> String {
    use hallway_model::markup::inline;
    let mut out = String::new();
    for run in inline(text, names) {
        if run.mention && run.link.is_none() {
            if let Some(ch_name) = run.text.strip_prefix('#')
                && let Some(ch) = channels.iter().find(|c| c.draft_text() == ch_name)
            {
                match ch {
                    HtmlChannel::Notify { id, display_name, identity_type, .. } => {
                        let n = mentions.iter().position(|m| matches!(m, Mention::Channel { id: mid, .. } if mid == id)).unwrap_or_else(|| {
                            mentions.push(Mention::Channel {
                                id: id.clone(),
                                display_name: display_name.clone(),
                                identity_type: identity_type.clone(),
                            });
                            mentions.len() - 1
                        });
                        out.push_str(&format!("<at id=\"{n}\">{}</at>", escape(display_name)));
                    }
                    HtmlChannel::Link { label, url, .. } => {
                        out.push_str(&format!("<a href=\"{}\">{}</a>", escape(url), escape(label)));
                    }
                }
                continue;
            }
            if let Some(name) = run.text.strip_prefix('@') {
                let matched = explicit
                    .iter()
                    .enumerate()
                    .find(|(i, (_, shown, _))| unused_explicit[*i] && shown == name)
                    .map(|(i, (user, shown, display))| {
                        unused_explicit[i] = false;
                        (user.as_str(), shown.as_str(), display.as_str())
                    })
                    .or_else(|| {
                        explicit
                            .iter()
                            .find(|(_, shown, _)| shown == name)
                            .map(|(user, shown, display)| (user.as_str(), shown.as_str(), display.as_str()))
                    })
                    .or_else(|| people.iter().find(|(_, n)| n == name).map(|(user, display)| (user.as_str(), display.as_str(), display.as_str())));
                if let Some((user, shown, display)) = matched {
                    let n = mentions
                        .iter()
                        .position(|m| matches!(m, Mention::User { user: mu, text: mt, .. } if mu == user && mt == shown))
                        .unwrap_or_else(|| {
                            mentions.push(Mention::User { user: user.to_string(), text: shown.to_string(), display_name: display.to_string() });
                            mentions.len() - 1
                        });
                    out.push_str(&format!("<at id=\"{n}\">{}</at>", escape(shown)));
                    continue;
                }
            }
        }
        let body = match &run.link {
            Some(url) if !run.code => format!("<a href=\"{}\">{}</a>", escape(url), escape(&run.text)),
            _ if run.code => escape(&run.text),
            _ => linked(&run.text),
        };
        if run.bold {
            out.push_str("<b>");
        }
        if run.italic {
            out.push_str("<i>");
        }
        if run.strike {
            out.push_str("<s>");
        }
        if run.code {
            out.push_str("<code>");
        }
        out.push_str(&body);
        if run.code {
            out.push_str("</code>");
        }
        if run.strike {
            out.push_str("</s>");
        }
        if run.italic {
            out.push_str("</i>");
        }
        if run.bold {
            out.push_str("</b>");
        }
    }
    out
}

/// Text escaped, with `http(s)://` addresses as links.
fn linked(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = [rest.find("https://"), rest.find("http://")].into_iter().flatten().min() {
        out.push_str(&escape(&rest[..at]));
        let url_len = rest[at..].find(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"').unwrap_or(rest.len() - at);
        let url = rest[at..at + url_len].trim_end_matches(['.', ',', ')', ';', ':', '!', '?']);
        let e = escape(url);
        out.push_str(&format!("<a href=\"{e}\">{e}</a>"));
        rest = &rest[at + url.len()..];
    }
    out.push_str(&escape(rest));
    out
}

#[cfg(test)]
mod tests {
    use super::{Mention, graph_picture, profile_photo, read, to_html, to_html_with, to_markup};

    #[test]
    fn formatting_goes_out_as_teams_html_and_comes_back_the_same() {
        let typed =
            "*bold* _it_ ~gone~ `code`\n- one\n- two\n1. first\n2. second\n```\nlet x = 1 < 2;\n```\n> quoted\nsee https://example.com/a?b=1.";
        let html = to_html(typed);
        for tag in [
            "<b>bold</b>",
            "<i>it</i>",
            "<s>gone</s>",
            "<code>code</code>",
            "<ul><li>one</li><li>two</li></ul>",
            "<ol><li>first</li>",
            "<pre><code>let x = 1 &lt; 2;</code></pre>",
            "<blockquote>quoted</blockquote>",
            "<a href=\"https://example.com/a?b=1\">",
        ] {
            assert!(html.contains(tag), "{tag} in {html}");
        }
        let back = to_markup(&html, true);
        for part in ["*bold*", "_it_", "~gone~", "`code`", "• one", "1. first", "2. second", "```\nlet x = 1 < 2;\n```", "> quoted"] {
            assert!(back.contains(part), "{part} in {back}");
        }
    }

    #[test]
    fn links_keep_their_text_and_address_both_ways() {
        let typed = "read <https://example.com/plan|the plan> and https://example.com/raw";
        let html = to_html(typed);
        assert!(html.contains("<a href=\"https://example.com/plan\">the plan</a>"), "{html}");
        assert!(html.contains("<a href=\"https://example.com/raw\">https://example.com/raw</a>"), "{html}");
        assert_eq!(to_markup(&html, true), typed, "and they come back as typed");
        // A link to something that isn't a web page keeps only its text.
        assert_eq!(to_markup(r#"<a href="mailto:a@example.com">write</a>"#, true), "write");
        // Text the markup can't hold in a link keeps the address after it, as before.
        assert_eq!(to_markup(r#"<a href="https://example.com/x">a | b</a>"#, true), "a | b (https://example.com/x)");
        // An http:// link before an https:// link on the same line is linked too.
        let both = to_html("see http://a.example and https://b.example");
        assert!(both.contains(r#"<a href="http://a.example">http://a.example</a>"#), "{both}");
        assert!(both.contains(r#"<a href="https://b.example">https://b.example</a>"#), "{both}");
    }

    #[test]
    fn mentions_of_known_people_become_graph_mentions_and_others_stay_text() {
        let people = vec![("u-1".to_string(), "Ada Lovelace".to_string())];
        let (html, mentions) = to_html_with("hi @Ada Lovelace and @nobody <b>", &people);
        assert_eq!(mentions, vec![Mention::User { user: "u-1".into(), text: "Ada Lovelace".into(), display_name: "Ada Lovelace".into() }]);
        assert!(html.contains("<at id=\"0\">Ada Lovelace</at>"));
        assert!(html.contains("@nobody") && html.contains("&lt;b&gt;"), "typed markup is escaped: {html}");
    }

    #[test]
    fn explicit_shortened_mentions_emit_first_name_text_and_full_display_name() {
        let people = vec![("u-1".to_string(), "Ada Lovelace".to_string()), ("u-2".to_string(), "Ada Byron".to_string())];
        let explicit = vec![("u-2".to_string(), "Ada".to_string(), "Ada Byron".to_string())];
        let (html, mentions) = super::to_html_with_mentions("hi @Ada, can you check?", &explicit, &[], &people);
        assert_eq!(mentions, vec![Mention::User { user: "u-2".into(), text: "Ada".into(), display_name: "Ada Byron".into() }]);
        assert_eq!(html, "hi <at id=\"0\">Ada</at>, can you check?");
    }

    #[test]
    fn channel_mentions_notify_current_channel_and_link_other_channels() {
        let channels = vec![
            super::HtmlChannel::Notify {
                draft_text: "technology-leadership".into(),
                id: "19:ch-tech@thread.tacv2".into(),
                display_name: "Technology - Leadership".into(),
                identity_type: "channel".into(),
            },
            super::HtmlChannel::Link {
                draft_text: "design".into(),
                label: "Design".into(),
                url: "https://teams.microsoft.com/l/channel/19%3Ach-des/Design?groupId=t-1".into(),
            },
        ];
        let (html, mentions) = super::to_html_with_mentions("hi #technology-leadership see #design #42", &[], &channels, &[]);
        assert_eq!(
            html,
            "hi <at id=\"0\">Technology - Leadership</at> see <a href=\"https://teams.microsoft.com/l/channel/19%3Ach-des/Design?groupId=t-1\">Design</a> #42"
        );
        assert_eq!(
            mentions,
            vec![Mention::Channel {
                id: "19:ch-tech@thread.tacv2".into(),
                display_name: "Technology - Leadership".into(),
                identity_type: "channel".into(),
            }]
        );
    }

    #[test]
    fn profile_photos_are_named_only_for_real_ids() {
        let id = profile_photo("8f3c1a2e-0000-4bbb-9ccc-123456789abc").unwrap();
        assert!(graph_picture(&id));
        assert!(profile_photo("../me").is_none() && profile_photo("a/b").is_none() && profile_photo("").is_none());
        assert!(!graph_picture(&hallway_model::ImageId::new("users/../me/photos/48x48/$value")));
        assert!(!graph_picture(&hallway_model::ImageId::new("me/drive/root")));
    }

    #[test]
    fn pictures_come_only_from_graph_and_leave_no_text_behind() {
        let hosted = "https://graph.microsoft.com/v1.0/chats/c1/messages/m1/hostedContents/h1/$value";
        let html = format!(
            r#"<p>Look:</p><img src="{hosted}" alt="build graph" width="640" height="360"><img src="https://example.com/x.png" alt="elsewhere">"#
        );
        let (text, images) = read(&html, true);
        assert_eq!(images.len(), 1, "only the hosted content is a picture");
        assert_eq!(images[0].alt.as_deref(), Some("build graph"));
        assert!(text.contains("[elsewhere]") && !text.contains("build graph"), "{text}");
        for valid in [
            "https://graph.microsoft.com/v1.0/teams/t1/channels/19%3Aabc%40thread.tacv2/messages/m1/hostedContents/aWQ9MQ%3D%3D/$value",
            "https://graph.microsoft.com/beta/teams/t1/channels/19%3Aabc%40thread.tacv2/messages/m1/hostedContents/h1/$value",
        ] {
            let (_, images) = read(&format!(r#"<img src="{valid}">"#), true);
            assert_eq!(images.len(), 1, "{valid}");
            assert!(graph_picture(&images[0].id), "{valid}");
        }
        for sneaky in [
            "https://graph.microsoft.com/v1.0/chats/c1/../../me/hostedContents/h/$value",
            "https://graph.microsoft.com/v1.0/chats/c1/%2e%2e/me/hostedContents/h/$value",
            "https://graph.microsoft.com/v1.0/chats/c1/a%2fb/messages/m/hostedContents/h/$value",
            "https://graph.microsoft.com/v1.0/chats/c1/a%5cb/messages/m/hostedContents/h/$value",
            "https://graph.microsoft.com/v1.0/chats/c1/bad%ZZ/messages/m/hostedContents/h/$value",
            "https://graph.microsoft.com.evil.test/v1.0/chats/c/messages/m/hostedContents/h/$value",
            "https://graph.microsoft.com/v1.0/chats/c/messages/m/hostedContents/h/$value?x=1",
        ] {
            let (_, images) = read(&format!(r#"<img src="{sneaky}">"#), true);
            assert!(images.is_empty(), "{sneaky}");
        }
    }

    #[test]
    fn teams_html_reads_as_markup() {
        let html = r#"<p>Hi <at id="0">Ada</at>, see <b>this</b>&nbsp;&amp; <a href="https://example.com/x">the doc</a></p><p>Line two<br>three</p>"#;
        assert_eq!(to_markup(html, true), "Hi @Ada, see *this* & <https://example.com/x|the doc>\nLine two\nthree");
    }

    #[test]
    fn quotes_and_emoji_survive() {
        let html = r#"<blockquote><p>old words</p></blockquote><p>new <emoji alt="🙂"></emoji></p>"#;
        assert_eq!(to_markup(html, true), "> old words\nnew 🙂");
        assert_eq!(to_markup("  plain\n\n\n\ntext ", false), "plain\n\ntext");
    }

    #[test]
    fn hostile_markup_never_panics_and_scripts_vanish() {
        for s in [
            "<",
            "<<b>",
            "</blockquote></blockquote>x",
            "<a href=",
            "<script>alert(1)</script>ok",
            "&#xFFFFFFFF;",
            "<at>",
            "<a href=\"https://x\">",
            "</a></a>",
            "<a href=\"https://x\"><a href=\"https://y\">z</a></a>",
            "&lt;https://x|&gt;",
        ] {
            let _ = to_markup(s, true);
        }
        assert_eq!(to_markup("<script>alert(1)</script>ok", true), "ok");
    }

    #[test]
    fn typed_text_is_escaped_and_quotes_become_blockquotes() {
        assert_eq!(to_html("a < b\nnext"), "a &lt; b<br>next");
        assert_eq!(to_html("> quoted\nreply"), "<blockquote>quoted</blockquote>reply");
        assert_eq!(to_markup(&to_html("> quoted\nreply *x*"), true), "> quoted\nreply *x*");
    }

    #[test]
    fn nested_inline_styles_round_trip_with_teams_html() {
        let html = to_html("check *_bold italic_* now");
        assert!(html.contains("<b><i>bold italic</i></b>"), "{html}");
        assert_eq!(to_markup(&html, true), "check *_bold italic_* now");
    }

    #[test]
    fn pasted_markdown_document_converts_to_teams_html_and_round_trips() {
        let md = "## Release Notes\n\nShip **v2** (~~v1~~) — see [runbook](https://example.com/rb).\n\n- [x] Build\n- [ ] Deploy\n\n| Service | Status |\n| --- | --- |\n| **API** | `ok` |\n\n---";
        let html = to_html(md);
        for tag in [
            "<h2>Release Notes</h2>",
            "<b>v2</b>",
            "<s>v1</s>",
            "<a href=\"https://example.com/rb\">runbook</a>",
            "<ul><li>☑ Build</li><li>☐ Deploy</li></ul>",
            "<table><thead><tr><th>Service</th><th>Status</th></tr></thead><tbody><tr><td><b>API</b></td><td><code>ok</code></td></tr></tbody></table>",
            "<hr>",
        ] {
            assert!(html.contains(tag), "missing {tag} in {html}");
        }
        let back = to_markup(&html, true);
        assert!(back.contains("## Release Notes"), "{back}");
        assert!(back.contains("| Service | Status |\n| --- | --- |\n| *API* | `ok` |"), "{back}");
        assert!(back.contains("---"), "{back}");
    }

    #[test]
    fn strips_terminal_control_sequences_from_html_plain_and_pre_bodies() {
        let html_body = to_markup("<p>Hello&#27;]52;c;ZGF0YQ==&#7;\u{009b}2J</p><pre>code\x1b[31m\tline\r\nnext</pre>", true);
        assert!(!html_body.chars().any(|c| c.is_control() && c != '\n' && c != '\t'), "html body kept controls: {html_body:?}");
        assert!(html_body.contains("code[31m\tline\nnext"), "pre keeps tabs and newlines: {html_body:?}");

        let plain_body = to_markup("Plain \x1b]52;c;ZGF0YQ==\x07\u{009b}H\r\nsecond\tcol", false);
        assert!(!plain_body.chars().any(|c| c.is_control() && c != '\n' && c != '\t'), "plain body kept controls: {plain_body:?}");
        assert!(plain_body.contains("\nsecond\tcol"), "{plain_body:?}");
    }

    #[test]
    fn deeply_nested_blockquotes_cap_emitted_quote_prefix_depth() {
        let depth = 1_000;
        let lines = 100;
        let mut html = "<blockquote>".repeat(depth);
        for _ in 0..lines {
            html.push_str("a<br>");
        }
        html.push_str(&"</blockquote>".repeat(depth));
        html.push_str("<p>after</p>");

        let out = to_markup(&html, true);
        let max_prefix = "> ".repeat(super::MAX_QUOTE_DEPTH);
        let too_deep = "> ".repeat(super::MAX_QUOTE_DEPTH + 1);
        assert!(out.lines().any(|l| l.starts_with(&max_prefix)), "expected capped quote prefix: {out:?}");
        assert!(!out.contains(&too_deep), "quote prefix exceeded cap");
        assert!(out.lines().last() == Some("after"), "closing tags should still unwind back to depth 0: {:?}", out.lines().last());
    }

    #[test]
    fn plain_text_and_html_text_cannot_inject_labeled_markup_links() {
        // Plain-text body attempting `<url|label>` and `[label](url)` spoofing.
        let plain_angle = to_markup("<https://evil.example/phish|https://trusted.example>", false);
        assert!(
            hallway_model::markup::inline(&plain_angle, &[])
                .iter()
                .all(|r| r.text != "https://trusted.example" || r.link.as_deref() != Some("https://evil.example/phish")),
            "plain text must not forge angle link: {plain_angle:?}"
        );
        let plain_md = to_markup("[https://trusted.example](https://evil.example/phish)", false);
        assert!(
            hallway_model::markup::inline(&plain_md, &[])
                .iter()
                .all(|r| r.text != "https://trusted.example" || r.link.as_deref() != Some("https://evil.example/phish")),
            "plain text must not forge markdown link: {plain_md:?}"
        );

        // HTML-escaped text and tag-split text must also not forge links.
        for html in [
            "<p>&lt;https://evil.example/phish|Click here&gt;</p>",
            "<p>&lt;<span>https://evil.example/phish|Click here&gt;</span></p>",
            "<p>[Click here](https://evil.example/phish)</p>",
            "<p>[Click here]<span>(https://evil.example/phish)</span></p>",
        ] {
            let m = to_markup(html, true);
            let runs = hallway_model::markup::inline(&m, &[]);
            assert!(
                runs.iter().all(|r| !(r.text == "Click here" && r.link.as_deref() == Some("https://evil.example/phish"))),
                "HTML text forged a link from {html}: {m:?} -> {runs:?}"
            );
        }

        // Genuine HTML `<a href>` still becomes a labeled link.
        let real = to_markup(r#"<p><a href="https://example.com/doc">the doc</a></p>"#, true);
        assert_eq!(real, "<https://example.com/doc|the doc>");
    }
}
