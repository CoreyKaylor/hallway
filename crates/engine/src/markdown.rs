//! Bounded, panic-free Markdown parser for formatted `.md` file previews.
//!
//! Shared between desktop/web (`hallway-ui-egui`) and terminal (`hallway-tui`) front-ends so both
//! render headings, paragraphs, emphasis, inline code, links, fenced code blocks, blockquotes,
//! bullet/numbered/task lists, horizontal rules, and pipe tables identically.

/// Most top-level blocks kept from one document.
const MAX_BLOCKS: usize = 400;
/// Most nested blockquote/list levels parsed before flattening.
const MAX_DEPTH: usize = 6;
/// Most columns kept in one Markdown table.
const MAX_TABLE_COLS: usize = 16;
/// Most body rows kept in one Markdown table.
const MAX_TABLE_ROWS: usize = 200;
/// Most lines kept in one fenced code block.
const MAX_CODE_LINES: usize = 400;

/// One block element of a parsed Markdown document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, spans: Vec<Span> },
    Paragraph(Vec<Span>),
    CodeBlock { language: Option<String>, code: String },
    BlockQuote(Vec<Block>),
    List { ordered: bool, start: u32, items: Vec<ListItem> },
    Table { headers: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
}

/// One item in a bullet, numbered, or task list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub checked: Option<bool>,
    pub spans: Vec<Span>,
    pub children: Vec<Block>,
}

/// One styled inline run inside a heading, paragraph, list item, or table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: Option<String>,
}

/// Parse a complete Markdown document into blocks (bounded for hostile input).
pub fn parse(source: &str) -> Vec<Block> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    parse_blocks(&lines, 0, &mut out, MAX_BLOCKS);
    out
}

/// Parse at most `max_blocks` blocks for a compact inline card preview, reporting whether more
/// blocks follow in the full document.
pub fn preview_blocks(source: &str, max_blocks: usize) -> (Vec<Block>, bool) {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let cap = max_blocks.min(MAX_BLOCKS);
    parse_blocks(&lines, 0, &mut out, cap.saturating_add(1));
    if out.len() > cap {
        out.truncate(cap);
        (out, true)
    } else {
        (out, false)
    }
}

fn parse_blocks(lines: &[&str], depth: usize, out: &mut Vec<Block>, limit: usize) {
    let mut i = 0usize;
    while i < lines.len() && out.len() < limit {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some((fence_ch, fence_len, language)) = parse_fence(trimmed) {
            let (block, next) = parse_code_block(lines, i, fence_ch, fence_len, language);
            out.push(block);
            i = next;
            continue;
        }
        if let Some((level, text)) = parse_heading(trimmed) {
            out.push(Block::Heading { level, spans: parse_inline(text) });
            i += 1;
            continue;
        }
        if is_rule(trimmed) {
            out.push(Block::Rule);
            i += 1;
            continue;
        }
        if trimmed.starts_with('>') {
            let (block, next) = parse_blockquote(lines, i, depth);
            out.push(block);
            i = next;
            continue;
        }
        if let Some((block, next)) = parse_table(lines, i) {
            out.push(block);
            i = next;
            continue;
        }
        if let Some((block, next)) = parse_list(lines, i, depth) {
            out.push(block);
            i = next;
            continue;
        }
        let (block, next) = parse_paragraph(lines, i);
        out.push(block);
        i = next;
    }
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    let level = u8::try_from(hashes).unwrap_or(6);
    Some((level, text))
}

fn parse_fence(trimmed: &str) -> Option<(char, usize, Option<String>)> {
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().filter(|s| !s.is_empty()).map(str::to_string);
    Some((ch, count, lang))
}

fn parse_code_block(lines: &[&str], start: usize, fence_ch: char, fence_len: usize, language: Option<String>) -> (Block, usize) {
    let mut code_lines = Vec::new();
    let mut i = start + 1;
    while i < lines.len() {
        let t = lines[i].trim();
        let closing = t.chars().take_while(|&c| c == fence_ch).count();
        if closing >= fence_len && t[closing..].trim().is_empty() {
            i += 1;
            break;
        }
        if code_lines.len() < MAX_CODE_LINES {
            code_lines.push(lines[i]);
        }
        i += 1;
    }
    (Block::CodeBlock { language, code: code_lines.join("\n") }, i)
}

fn is_rule(trimmed: &str) -> bool {
    let mut ch = None;
    let mut count = 0usize;
    for c in trimmed.chars() {
        if c == ' ' || c == '\t' {
            continue;
        }
        if c != '-' && c != '*' && c != '_' {
            return false;
        }
        match ch {
            None => ch = Some(c),
            Some(prev) if prev != c => return false,
            _ => {}
        }
        count += 1;
    }
    count >= 3
}

fn parse_blockquote(lines: &[&str], start: usize, depth: usize) -> (Block, usize) {
    let mut inner = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let Some(rest) = trimmed.strip_prefix('>') else { break };
        inner.push(rest.strip_prefix(' ').unwrap_or(rest));
        i += 1;
    }
    if depth >= MAX_DEPTH {
        let text = inner.join(" ");
        return (Block::Paragraph(parse_inline(text.trim())), i);
    }
    let mut blocks = Vec::new();
    parse_blocks(&inner, depth + 1, &mut blocks, MAX_BLOCKS);
    (Block::BlockQuote(blocks), i)
}

fn parse_table(lines: &[&str], start: usize) -> Option<(Block, usize)> {
    if start + 1 >= lines.len() {
        return None;
    }
    let header_line = lines[start].trim();
    let sep_line = lines[start + 1].trim();
    if !header_line.contains('|') || !is_table_separator(sep_line) {
        return None;
    }
    let headers: Vec<Vec<Span>> = split_table_cells(header_line).into_iter().take(MAX_TABLE_COLS).map(parse_inline).collect();
    if headers.is_empty() {
        return None;
    }
    let cols = headers.len();
    let mut rows = Vec::new();
    let mut i = start + 2;
    while i < lines.len() && rows.len() < MAX_TABLE_ROWS {
        let t = lines[i].trim();
        if t.is_empty() || !t.contains('|') {
            break;
        }
        let mut cells: Vec<Vec<Span>> = split_table_cells(t).into_iter().take(cols).map(parse_inline).collect();
        while cells.len() < cols {
            cells.push(Vec::new());
        }
        rows.push(cells);
        i += 1;
    }
    Some((Block::Table { headers, rows }, i))
}

fn is_table_separator(line: &str) -> bool {
    if !line.contains('|') && !line.contains('-') {
        return false;
    }
    let cells = split_table_cells(line);
    if cells.is_empty() {
        return false;
    }
    cells.into_iter().all(|cell| {
        let c = cell.trim();
        let inner = c.strip_prefix(':').unwrap_or(c);
        let inner = inner.strip_suffix(':').unwrap_or(inner);
        !inner.is_empty() && inner.bytes().all(|b| b == b'-')
    })
}

fn split_table_cells(line: &str) -> Vec<&str> {
    let s = line.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    let s = s.strip_suffix('|').unwrap_or(s);
    hallway_model::markup::split_unescaped_pipes(s).into_iter().map(str::trim).collect()
}

struct ListMarker<'a> {
    indent: usize,
    ordered: bool,
    number: u32,
    checked: Option<bool>,
    rest: &'a str,
}

fn parse_list_marker(line: &str) -> Option<ListMarker<'_>> {
    let indent = line.bytes().take_while(|&b| b == b' ').count();
    let after = &line[indent..];
    let (ordered, number, content) =
        if let Some(rest) = after.strip_prefix("- ").or_else(|| after.strip_prefix("* ")).or_else(|| after.strip_prefix("+ ")) {
            (false, 1, rest)
        } else {
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 || digits > 6 {
                return None;
            }
            let sep = after.as_bytes().get(digits).copied()?;
            if (sep != b'.' && sep != b')') || after.as_bytes().get(digits + 1) != Some(&b' ') {
                return None;
            }
            let num = after[..digits].parse::<u32>().ok()?;
            (true, num, &after[digits + 2..])
        };
    let (checked, rest) = if let Some(r) = content.strip_prefix("[ ] ") {
        (Some(false), r)
    } else if let Some(r) = content.strip_prefix("[x] ").or_else(|| content.strip_prefix("[X] ")) {
        (Some(true), r)
    } else {
        (None, content)
    };
    Some(ListMarker { indent, ordered, number, checked, rest })
}

fn parse_list(lines: &[&str], start: usize, depth: usize) -> Option<(Block, usize)> {
    let first = parse_list_marker(lines[start])?;
    let base_indent = first.indent;
    let ordered = first.ordered;
    let start_num = first.number;
    let mut items = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let Some(m) = parse_list_marker(lines[i]) else { break };
        if m.indent != base_indent || m.ordered != ordered {
            break;
        }
        let mut text = m.rest.trim().to_string();
        let mut child_lines = Vec::new();
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            if next.trim().is_empty() {
                // Keep blank line only if another indented line belongs to this item.
                if lines.get(i + 1).is_some_and(|l| l.bytes().take_while(|&b| b == b' ').count() >= base_indent + 2) {
                    child_lines.push("");
                    i += 1;
                    continue;
                }
                break;
            }
            let ind = next.bytes().take_while(|&b| b == b' ').count();
            if ind >= base_indent + 2 {
                let stripped = &next[(base_indent + 2).min(next.len())..];
                if child_lines.is_empty() && parse_list_marker(stripped).is_none() && !stripped.trim_start().starts_with('>') {
                    text.push(' ');
                    text.push_str(stripped.trim());
                } else {
                    child_lines.push(stripped);
                }
                i += 1;
            } else {
                break;
            }
        }
        let mut children = Vec::new();
        if !child_lines.is_empty() && depth < MAX_DEPTH {
            parse_blocks(&child_lines, depth + 1, &mut children, MAX_BLOCKS);
        }
        items.push(ListItem { checked: m.checked, spans: parse_inline(&text), children });
    }
    Some((Block::List { ordered, start: start_num, items }, i))
}

fn parse_paragraph(lines: &[&str], start: usize) -> (Block, usize) {
    let mut parts = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if i > start
            && (parse_fence(trimmed).is_some()
                || parse_heading(trimmed).is_some()
                || is_rule(trimmed)
                || trimmed.starts_with('>')
                || parse_list_marker(line).is_some()
                || parse_table(lines, i).is_some())
        {
            break;
        }
        parts.push(trimmed);
        i += 1;
    }
    let joined = parts.join(" ");
    (Block::Paragraph(parse_inline(&joined)), i)
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    link: Option<String>,
}

/// Parse inline Markdown formatting (bold, italic, code, strikethrough, links) into styled spans.
pub fn parse_inline(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut buf = String::new();
    parse_inline_into(text, &Style::default(), &mut buf, &mut out, 0);
    flush(&mut buf, &Style::default(), &mut out);
    out
}

fn flush(buf: &mut String, style: &Style, out: &mut Vec<Span>) {
    if buf.is_empty() {
        return;
    }
    out.push(Span { text: std::mem::take(buf), bold: style.bold, italic: style.italic, code: false, strike: style.strike, link: style.link.clone() });
}

fn parse_inline_into(text: &str, style: &Style, buf: &mut String, out: &mut Vec<Span>, depth: usize) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &text[i..];
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = rest[1..].chars().next();
            if let Some(c) = next {
                buf.push(c);
                i += 1 + c.len_utf8();
                continue;
            }
        }
        if bytes[i] == b'`'
            && let Some((code, consumed)) = take_code_span(rest)
        {
            flush(buf, style, out);
            out.push(Span {
                text: code.to_string(),
                bold: style.bold,
                italic: style.italic,
                code: true,
                strike: style.strike,
                link: style.link.clone(),
            });
            i += consumed;
            continue;
        }
        if bytes[i] == b'['
            && style.link.is_none()
            && depth < MAX_DEPTH
            && let Some((label, url, consumed)) = take_link(rest)
        {
            flush(buf, style, out);
            let mut inner = style.clone();
            inner.link = Some(url);
            let mut lbuf = String::new();
            parse_inline_into(label, &inner, &mut lbuf, out, depth + 1);
            flush(&mut lbuf, &inner, out);
            i += consumed;
            continue;
        }
        if bytes[i] == b'<'
            && style.link.is_none()
            && let Some((url, consumed)) = take_autolink(rest)
        {
            flush(buf, style, out);
            out.push(Span { text: url.clone(), bold: style.bold, italic: style.italic, code: false, strike: style.strike, link: Some(url) });
            i += consumed;
            continue;
        }
        if depth < MAX_DEPTH
            && let Some((delim, next_style, inner, consumed)) = take_delimited(text, i, style)
        {
            let _ = delim;
            flush(buf, style, out);
            let mut ibuf = String::new();
            parse_inline_into(inner, &next_style, &mut ibuf, out, depth + 1);
            flush(&mut ibuf, &next_style, out);
            i += consumed;
            continue;
        }
        if let Some(c) = rest.chars().next() {
            buf.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
}

fn take_code_span(rest: &str) -> Option<(&str, usize)> {
    let ticks = rest.bytes().take_while(|&b| b == b'`').count();
    if ticks == 0 || ticks > 6 {
        return None;
    }
    let marker = &rest[..ticks];
    let after = &rest[ticks..];
    let close = after.find(marker)?;
    let content = after[..close].trim();
    Some((content, ticks + close + ticks))
}

fn take_link(rest: &str) -> Option<(&str, String, usize)> {
    let close_bracket = find_closing_bracket(rest)?;
    let after_bracket = &rest[close_bracket + 1..];
    let url_start = after_bracket.strip_prefix('(')?;
    let close_paren = url_start.find(')')?;
    let raw_url = url_start[..close_paren].trim();
    let url = raw_url.split_whitespace().next().unwrap_or_default().trim_matches(['<', '>']);
    if !safe_http_url(url) {
        return None;
    }
    let label = &rest[1..close_bracket];
    Some((label, url.to_string(), close_bracket + 2 + close_paren + 1))
}

fn find_closing_bracket(rest: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

fn take_autolink(rest: &str) -> Option<(String, usize)> {
    let close = rest.find('>')?;
    let inner = &rest[1..close];
    if safe_http_url(inner) && !inner.chars().any(char::is_whitespace) { Some((inner.to_string(), close + 1)) } else { None }
}

fn safe_http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && url.len() <= 2000
}

fn take_delimited<'a>(text: &'a str, idx: usize, style: &Style) -> Option<(&'static str, Style, &'a str, usize)> {
    let rest = &text[idx..];
    let prev = text[..idx].chars().next_back();
    let candidates: &[(&'static str, bool, bool, bool, bool)] = &[
        ("***", true, true, false, false),
        ("**", true, false, false, false),
        ("__", true, false, false, true),
        ("~~", false, false, true, false),
        ("*", false, true, false, false),
        ("_", false, true, false, true),
    ];
    for &(delim, bold, italic, strike, word_bound) in candidates {
        if !rest.starts_with(delim) {
            continue;
        }
        if word_bound && prev.is_some_and(char::is_alphanumeric) {
            continue;
        }
        let after = &rest[delim.len()..];
        if after.is_empty() || after.starts_with(char::is_whitespace) {
            continue;
        }
        let Some(close) = find_closing_delim(after, delim, word_bound) else { continue };
        let inner = &after[..close];
        if inner.is_empty() || inner.ends_with(char::is_whitespace) {
            continue;
        }
        let mut next = style.clone();
        next.bold |= bold;
        next.italic |= italic;
        next.strike |= strike;
        return Some((delim, next, inner, delim.len() + close + delim.len()));
    }
    None
}

fn find_closing_delim(after: &str, delim: &str, word_bound: bool) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(pos) = after[offset..].find(delim) {
        let abs = offset + pos;
        let next_ch = after[abs + delim.len()..].chars().next();
        if !word_bound || !next_ch.is_some_and(char::is_alphanumeric) {
            return Some(abs);
        }
        offset = abs + delim.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{Block, parse, parse_inline, preview_blocks};

    #[test]
    fn parses_headings_lists_code_quotes_tables_and_inline_links() {
        let md = "\
# Release Plan

Ship **v2.0** with _formatted_ `markdown` and ~~legacy~~ [docs](https://example.com/docs).

> Keep it simple.

- [x] Done item
- [ ] Pending item
  - Nested note

1. First
2. Second

---

| Name | Status |
| --- | --- |
| Graph | Ready |

```rust
fn main() {}
```
";
        let blocks = parse(md);
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert!(matches!(blocks[1], Block::Paragraph(_)));
        assert!(matches!(blocks[2], Block::BlockQuote(_)));
        assert!(matches!(blocks[3], Block::List { ordered: false, .. }));
        assert!(matches!(blocks[4], Block::List { ordered: true, start: 1, .. }));
        assert!(matches!(blocks[5], Block::Rule));
        assert!(matches!(blocks[6], Block::Table { .. }));
        assert!(matches!(blocks[7], Block::CodeBlock { language: Some(ref l), .. } if l == "rust"));

        let spans = parse_inline("See **bold** and [site](https://example.com) and `a_b_c`");
        assert!(spans.iter().any(|s| s.bold && s.text == "bold"));
        assert!(spans.iter().any(|s| s.link.as_deref() == Some("https://example.com") && s.text == "site"));
        assert!(spans.iter().any(|s| s.code && s.text == "a_b_c"));
    }

    #[test]
    fn rejects_non_http_links_and_handles_hostile_input_without_panicking() {
        let spans = parse_inline("[bad](javascript:alert(1)) and foo_bar_baz");
        assert!(spans.iter().all(|s| s.link.is_none()), "javascript: links are never clickable");
        assert_eq!(spans.iter().map(|s| s.text.as_str()).collect::<String>(), "[bad](javascript:alert(1)) and foo_bar_baz");

        let hostile = format!("{}\n{}\n{}", "> ".repeat(200), "*".repeat(500), "[a(".repeat(300));
        let blocks = parse(&hostile);
        assert!(!blocks.is_empty());

        let many = (0..50).map(|i| format!("Paragraph {i}")).collect::<Vec<_>>().join("\n\n");
        let (short, truncated) = preview_blocks(&many, 5);
        assert_eq!(short.len(), 5);
        assert!(truncated);
    }
}
