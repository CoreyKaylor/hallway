//! The message markup every layer shares, for front-ends to draw and providers to convert: `*bold*`, `_italic_`,
//! `~strike~`, `\`code\``, fenced code blocks, `> quote` lines, `• ` and `1. ` list lines,
//! `@mentions`, and links: an `https://` address as it is, or `<https://…|its text>`. Providers turn their formats into it (Graph: `crates/graph/src/body.rs`), and
//! what a person types in it goes back out the same way. One parser, so the terminal and the
//! desktop agree on what is bold.

/// A stretch of a line drawn one way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub mention: bool,
    /// The address a link goes to; `text` is what it says (the address itself for a bare one).
    pub link: Option<String>,
}

impl Run {
    /// What to draw: the text, with a long bare address shortened ([`short`]), and the real target
    /// host revealed when a link's label looks like a URL for a different host.
    pub fn shown(&self) -> String {
        match &self.link {
            Some(url) if *url == self.text => short(url),
            Some(url) => {
                if let Some(label_host) = url_like_host(&self.text)
                    && let Some(actual_host) = url_host(url)
                    && label_host != actual_host
                {
                    format!("{} ({actual_host})", self.text)
                } else {
                    self.text.clone()
                }
            }
            None => self.text.clone(),
        }
    }
}

/// Extract the normalized (lowercase, `www.`-stripped) host from an `http(s)://` URL.
fn url_host(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host =
        if host_port.starts_with('[') { host_port.split(']').next().map(|h| format!("{h}]"))? } else { host_port.split(':').next()?.to_string() };
    let host = host.strip_prefix("www.").unwrap_or(&host).trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_string())
}

/// If `label` looks like a URL (`https://…`, `http://…`, `www.…`, or any `scheme://…`), return
/// its normalized host (or empty sentinel when the scheme is non-HTTP) so mismatches with the
/// actual link target are surfaced to the reader.
fn url_like_host(label: &str) -> Option<String> {
    let trimmed = label.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(url_host(trimmed).unwrap_or_default());
    }
    if lower.starts_with("www.") {
        return Some(url_host(&format!("https://{trimmed}")).unwrap_or_default());
    }
    if lower.contains("://") {
        return Some(String::new());
    }
    None
}

/// Most characters of an address drawn as it is; a longer one is shortened.
const SHORT_ADDRESS: usize = 60;

/// An address as a reader needs it: without `https://` and `www.`, and when long, without its
/// query and cut after the start of its path.
pub fn short(url: &str) -> String {
    let bare = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let bare = bare.strip_prefix("www.").unwrap_or(bare);
    let bare = bare.strip_suffix('/').unwrap_or(bare);
    if bare.chars().count() <= SHORT_ADDRESS {
        return bare.to_string();
    }
    let path = bare.split(['?', '#']).next().unwrap_or(bare);
    let cut: String = path.chars().take(SHORT_ADDRESS - 1).collect();
    format!("{cut}…")
}

/// The text of a body as read: markers gone, links as their text, lines kept.
pub fn plain(body: &str) -> String {
    lines(body)
        .into_iter()
        .filter(|(k, _)| *k != LineKind::Fence)
        .map(|(k, line)| match k {
            LineKind::Code => line.to_string(),
            LineKind::Rule => "---".to_string(),
            _ => inline(line, &[]).iter().map(Run::shown).collect(),
        })
        .collect::<Vec<String>>()
        .join("\n")
}

/// The links in a body, in order (code is not looked in).
pub fn links(body: &str) -> Vec<String> {
    lines(body)
        .into_iter()
        .filter(|(k, _)| matches!(k, LineKind::Plain | LineKind::Quote | LineKind::Heading(_)))
        .flat_map(|(_, line)| inline(line, &[]))
        .filter_map(|r| r.link)
        .collect()
}

/// What a line of a body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Plain,
    /// After `> `; the marker is gone from the text.
    Quote,
    /// Markdown ATX heading (`# Title` .. `###### Title`); the `# ` prefix is gone.
    Heading(u8),
    /// Horizontal rule (`---`, `***`, `___`).
    Rule,
    /// Inside a fenced code block; drawn as it is, no inline markup.
    Code,
    /// The fence itself (`\`\`\``), drawn as nothing or a rule.
    Fence,
}

/// Parse a Markdown ATX heading (`# `..`###### ` followed by non-empty text).
/// Never matches `#channel` mentions because a space is required right after the `#`s.
pub fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?.trim();
    if rest.is_empty() {
        return None;
    }
    u8::try_from(hashes).ok().map(|lvl| (lvl, rest))
}

/// Whether `line` is a Markdown horizontal rule (`---`, `***`, `___`, 3+ repeated markers).
pub fn is_rule(line: &str) -> bool {
    let t = line.trim();
    if t.len() < 3 || t.contains('|') {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for c in t.chars() {
        if c == ' ' || c == '\t' {
            continue;
        }
        if !matches!(c, '-' | '*' | '_') {
            return false;
        }
        if let Some(m) = marker
            && m != c
        {
            return false;
        }
        marker = Some(c);
        count += 1;
    }
    count >= 3
}

/// Split a Markdown pipe-table row (`| a | b |` or `a | b`) into trimmed cell slices.
pub fn split_table_row(line: &str) -> Option<Vec<&str>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let has_outer = trimmed.starts_with('|') || trimmed.ends_with('|');
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
    if cells.len() >= 2 || (has_outer && !cells.is_empty() && !cells[0].is_empty()) { Some(cells) } else { None }
}

/// Whether `line` is a Markdown table header separator (`| --- | :---: | ---: |`).
pub fn is_table_separator(line: &str) -> bool {
    let Some(cells) = split_table_row(line) else { return false };
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            t.contains('-') && t.bytes().all(|b| matches!(b, b'-' | b':'))
        })
}

/// The lines of `body`, each with its kind and its text without the line's own marker.
pub fn lines(body: &str) -> Vec<(LineKind, &str)> {
    let mut out = Vec::new();
    let mut code = false;
    for line in body.split('\n') {
        if line.trim_start().starts_with("```") {
            code = !code;
            out.push((LineKind::Fence, ""));
        } else if code {
            out.push((LineKind::Code, line));
        } else if let Some(rest) = line.strip_prefix("> ").or_else(|| (line == ">").then_some("")) {
            out.push((LineKind::Quote, rest));
        } else if let Some((lvl, rest)) = parse_heading(line) {
            out.push((LineKind::Heading(lvl), rest));
        } else if is_rule(line) {
            out.push((LineKind::Rule, ""));
        } else {
            out.push((LineKind::Plain, line));
        }
    }
    out
}

/// One styled span of a single line, carrying its exact UTF-8 byte ranges in the source line.
/// Live-preview editors hide markers outside `group` and reveal them when the cursor enters
/// `group`, mapping every rendered character directly back to its byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Byte range of the outermost formatted construct containing this span (`inner` for plain text).
    pub group: std::ops::Range<usize>,
    /// Byte range of the visible content characters in the source line.
    pub inner: std::ops::Range<usize>,
    pub run: Run,
}

#[derive(Clone, Copy, Default)]
struct StyleFlags {
    bold: bool,
    italic: bool,
    strike: bool,
}

#[derive(Clone, Copy)]
enum Delim {
    Bold,
    Italic,
    BoldItalic,
    Strike,
    Code,
}

impl StyleFlags {
    fn has_delim(self, d: Delim) -> bool {
        match d {
            Delim::Bold => self.bold,
            Delim::Italic => self.italic,
            Delim::BoldItalic => self.bold && self.italic,
            Delim::Strike => self.strike,
            Delim::Code => false,
        }
    }

    fn with_delim(mut self, d: Delim) -> Self {
        match d {
            Delim::Bold => self.bold = true,
            Delim::Italic => self.italic = true,
            Delim::BoldItalic => {
                self.bold = true;
                self.italic = true;
            }
            Delim::Strike => self.strike = true,
            Delim::Code => {}
        }
        self
    }

    fn apply(self, run: &mut Run) {
        run.bold |= self.bold;
        run.italic |= self.italic;
        run.strike |= self.strike;
    }
}

/// Inline markup of one line as runs. Markers count only at word edges (`a*b*c` stays as it is)
/// and only when closed on the same line. `names` are the people the message mentions: `@` and
/// the longest of them is one mention; otherwise `@` and one word.
pub fn inline(text: &str, names: &[String]) -> Vec<Run> {
    inline_spans(text, names).into_iter().map(|s| s.run).collect()
}

/// Precomputed single-pass indexes for one line so link scanners stay O(n) on hostile input.
struct LineIndex {
    next_gt: Vec<Option<usize>>,
    matching_paren: Vec<Option<usize>>,
}

impl LineIndex {
    fn build(chars: &[(usize, char)]) -> Self {
        let has_angle = chars.iter().any(|&(_, c)| c == '<');
        let next_gt = if has_angle {
            let mut out = vec![None; chars.len()];
            let mut last_gt = None;
            for (idx, &(_, c)) in chars.iter().enumerate().rev() {
                if c == '>' {
                    last_gt = Some(idx);
                }
                out[idx] = last_gt;
            }
            out
        } else {
            Vec::new()
        };

        let has_bracket = chars.iter().any(|&(_, c)| c == '[');
        let matching_paren = if has_bracket {
            let mut out = vec![None; chars.len()];
            let mut stack = Vec::new();
            for (idx, &(_, c)) in chars.iter().enumerate() {
                match c {
                    '(' => stack.push(idx),
                    ')' => {
                        if let Some(open) = stack.pop() {
                            out[open] = Some(idx);
                        }
                    }
                    c if c.is_whitespace() || c.is_control() || matches!(c, '<' | '>') => stack.clear(),
                    _ => {}
                }
            }
            out
        } else {
            Vec::new()
        };

        Self { next_gt, matching_paren }
    }
}

struct SpanCtx<'a> {
    text: &'a str,
    index: &'a LineIndex,
    names: &'a [String],
}

/// Like [`inline`], returning each styled run with its exact source byte ranges (`group` and `inner`).
pub fn inline_spans(text: &str, names: &[String]) -> Vec<Span> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let index = LineIndex::build(&chars);
    let ctx = SpanCtx { text, index: &index, names };
    let mut out = Vec::new();
    parse_spans(&ctx, &chars, 0, StyleFlags::default(), None, &mut out);
    out
}

fn byte_at(chars: &[(usize, char)], idx: usize, end_byte: usize) -> usize {
    chars.get(idx).map_or(end_byte, |(b, _)| *b)
}

fn starts_address_indexed(chars: &[(usize, char)]) -> bool {
    let s: String = chars.iter().take(8).map(|&(_, c)| c).collect();
    s.starts_with("https://") || s.starts_with("http://")
}

fn address_len_indexed(chars: &[(usize, char)]) -> usize {
    let mut end = chars.iter().position(|&(_, c)| c.is_whitespace() || matches!(c, '<' | '>' | '"')).unwrap_or(chars.len());
    let first_open = chars[..end].iter().position(|&(_, c)| c == '(');
    loop {
        match chars[..end].last().map(|&(_, c)| c) {
            Some('.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~') => end -= 1,
            Some(')') if first_open.is_none_or(|p| p >= end) => end -= 1,
            _ => break end,
        }
    }
}

fn match_angle(
    text: &str,
    chars: &[(usize, char)],
    i: usize,
    base: usize,
    end_byte: usize,
    index: &LineIndex,
) -> Option<(usize, String, String, std::ops::Range<usize>)> {
    if chars[i].1 != '<' || !starts_address_indexed(&chars[i + 1..]) {
        return None;
    }
    let mut j = i + 1;
    let mut pipe: Option<usize> = None;
    let mut close: Option<usize> = None;
    while j < chars.len() {
        match chars[j].1 {
            '>' => {
                close = Some(j);
                break;
            }
            '|' => {
                pipe = Some(j);
                let next_global = index.next_gt.get(base + j + 1).copied().flatten()?;
                if next_global < base + chars.len() {
                    close = Some(next_global - base);
                }
                break;
            }
            '<' => return None,
            c if c.is_whitespace() || c.is_control() => return None,
            _ => j += 1,
        }
    }
    let close = close?;
    let url_start_b = chars[i + 1].0;
    let url_end_b = chars[pipe.unwrap_or(close)].0;
    let url = &text[url_start_b..url_end_b];
    if url.len() <= 8 {
        return None;
    }
    let (label, inner_range) = if let Some(pipe_i) = pipe {
        let label_start = byte_at(chars, pipe_i + 1, end_byte);
        let label_end = chars[close].0;
        if label_start < label_end && !text[label_start..label_end].trim().is_empty() {
            (text[label_start..label_end].to_string(), label_start..label_end)
        } else {
            (url.to_string(), url_start_b..url_end_b)
        }
    } else {
        (url.to_string(), url_start_b..url_end_b)
    };
    Some((close + 1, url.to_string(), label, inner_range))
}

fn match_md_link(
    text: &str,
    chars: &[(usize, char)],
    i: usize,
    base: usize,
    end_byte: usize,
    index: &LineIndex,
) -> Option<(usize, String, String, std::ops::Range<usize>)> {
    if chars[i].1 != '[' {
        return None;
    }
    let close_b = chars[i + 1..].iter().position(|&(_, x)| x == ']' || x == '[').map(|p| p + i + 1)?;
    if chars[close_b].1 != ']' || close_b == i + 1 {
        return None;
    }
    let open_paren = close_b + 1;
    if chars.get(open_paren).map(|&(_, c)| c) != Some('(') {
        return None;
    }
    let url_start_i = close_b + 2;
    if !starts_address_indexed(&chars[url_start_i..]) {
        return None;
    }
    let close_paren_global = index.matching_paren.get(base + open_paren).copied().flatten()?;
    if close_paren_global >= base + chars.len() {
        return None;
    }
    let j = close_paren_global - base;
    if j <= url_start_i {
        return None;
    }
    let url_start_b = chars[url_start_i].0;
    let url_end_b = byte_at(chars, j, end_byte);
    let url = &text[url_start_b..url_end_b];
    if url.len() <= 8 {
        return None;
    }
    let label_start_b = chars[i + 1].0;
    let label_end_b = chars[close_b].0;
    let label = text[label_start_b..label_end_b].to_string();
    if label.trim().is_empty() {
        return None;
    }
    Some((j + 1, url.to_string(), label, label_start_b..label_end_b))
}

fn find_closing_run(chars: &[(usize, char)], start: usize, marker: char, len: usize) -> Option<usize> {
    if start + len > chars.len() {
        return None;
    }
    for pos in start..=(chars.len() - len) {
        if (0..len).all(|k| chars[pos + k].1 == marker) {
            return Some(pos);
        }
    }
    None
}

fn match_delimited(chars: &[(usize, char)], i: usize, boundary: bool, flags: StyleFlags) -> Option<(Delim, usize, usize)> {
    let c = chars[i].1;
    if !matches!(c, '*' | '_' | '~' | '`') || !boundary {
        return None;
    }
    // Check multi-character Markdown delimiters (`***`, `**`, `__`, `~~`) before single ones.
    let candidates: &[(usize, Delim)] = match c {
        '*' => &[(3, Delim::BoldItalic), (2, Delim::Bold), (1, Delim::Bold)],
        '_' => &[(2, Delim::Bold), (1, Delim::Italic)],
        '~' => &[(2, Delim::Strike), (1, Delim::Strike)],
        '`' => &[(1, Delim::Code)],
        _ => &[],
    };
    for &(len, delim) in candidates {
        if flags.has_delim(delim) || i + len >= chars.len() {
            continue;
        }
        if !(0..len).all(|k| chars[i + k].1 == c) {
            continue;
        }
        if chars[i + len].1.is_whitespace() || (len == 1 && chars[i + 1].1 == c) {
            continue;
        }
        let Some(end) = find_closing_run(chars, i + len + 1, c, len) else { continue };
        if chars.get(end + len).is_some_and(|&(_, n)| n.is_alphanumeric()) {
            continue;
        }
        return Some((delim, len, end));
    }
    None
}

fn match_at_mention(chars: &[(usize, char)], i: usize, boundary: bool, names: &[String]) -> Option<usize> {
    if chars[i].1 != '@' || !boundary || !chars.get(i + 1).is_some_and(|&(_, n)| n.is_alphanumeric()) {
        return None;
    }
    let word_end = chars[i + 1..].iter().position(|&(_, x)| !(x.is_alphanumeric() || x == '.' || x == '-')).map_or(chars.len(), |p| p + i + 1);
    let named = names
        .iter()
        .filter(|n| !n.is_empty() && !n.starts_with('#'))
        .filter(|n| n.chars().enumerate().all(|(off, nc)| chars.get(i + 1 + off).map(|&(_, c)| c) == Some(nc)))
        .map(|n| i + 1 + n.chars().count())
        .max();
    Some(named.unwrap_or(word_end))
}

fn match_hash_mention(chars: &[(usize, char)], i: usize, boundary: bool, names: &[String]) -> Option<usize> {
    if chars[i].1 != '#' || !boundary {
        return None;
    }
    names
        .iter()
        .filter_map(|n| n.strip_prefix('#').filter(|rest| !rest.is_empty()))
        .filter_map(|n| {
            let len = n.chars().count();
            let matches_chars = n.chars().enumerate().all(|(off, nc)| chars.get(i + 1 + off).map(|&(_, c)| c) == Some(nc));
            let clean_end = chars.get(i + 1 + len).is_none_or(|&(_, next)| !next.is_alphanumeric() && next != '-');
            (matches_chars && clean_end).then_some(i + 1 + len)
        })
        .max()
}

fn parse_spans(
    ctx: &SpanCtx<'_>,
    chars: &[(usize, char)],
    base: usize,
    flags: StyleFlags,
    outer_group: Option<std::ops::Range<usize>>,
    out: &mut Vec<Span>,
) {
    let text = ctx.text;
    let index = ctx.index;
    let names = ctx.names;
    let end_byte = chars.last().map_or(0, |&(b, c)| b + c.len_utf8());
    let mut plain_start: Option<usize> = None;
    let flush = |out: &mut Vec<Span>, plain_start: &mut Option<usize>, upto: usize| {
        if let Some(start) = plain_start.take()
            && start < upto
        {
            let mut run = Run { text: text[start..upto].to_string(), ..Run::default() };
            flags.apply(&mut run);
            let group = outer_group.clone().unwrap_or(start..upto);
            out.push(Span { group, inner: start..upto, run });
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let (byte_i, c) = chars[i];
        let boundary = i == 0 || !chars[i - 1].1.is_alphanumeric();
        if let Some((next_i, url, label, inner_range)) =
            match_angle(text, chars, i, base, end_byte, index).or_else(|| match_md_link(text, chars, i, base, end_byte, index))
        {
            flush(out, &mut plain_start, byte_i);
            let raw_end = byte_at(chars, next_i, end_byte);
            let channel_link = label.starts_with('#')
                && (url.starts_with("https://teams.microsoft.com/l/channel/") || url.starts_with("https://teams.cloud.microsoft/l/channel/"));
            let mut run = Run { text: label, link: Some(url), mention: channel_link, ..Run::default() };
            flags.apply(&mut run);
            let group = outer_group.clone().unwrap_or(byte_i..raw_end);
            out.push(Span { group, inner: inner_range, run });
            i = next_i;
            continue;
        }
        if boundary && starts_address_indexed(&chars[i..]) {
            let len = address_len_indexed(&chars[i..]);
            if len > 8 {
                flush(out, &mut plain_start, byte_i);
                let url_end = byte_at(chars, i + len, end_byte);
                let url = text[byte_i..url_end].to_string();
                let mut run = Run { text: url.clone(), link: Some(url), ..Run::default() };
                flags.apply(&mut run);
                let group = outer_group.clone().unwrap_or(byte_i..url_end);
                out.push(Span { group, inner: byte_i..url_end, run });
                i += len;
                continue;
            }
        }
        if let Some((delim, len, end)) = match_delimited(chars, i, boundary, flags) {
            flush(out, &mut plain_start, byte_i);
            let raw_end = byte_at(chars, end + len, end_byte);
            let inner_start = chars[i + len].0;
            let inner_end = chars[end].0;
            let group = outer_group.clone().unwrap_or(byte_i..raw_end);
            if matches!(delim, Delim::Code) {
                let mut run = Run { text: text[inner_start..inner_end].to_string(), code: true, ..Run::default() };
                flags.apply(&mut run);
                out.push(Span { group, inner: inner_start..inner_end, run });
            } else {
                parse_spans(ctx, &chars[i + len..end], base + i + len, flags.with_delim(delim), Some(group), out);
            }
            i = end + len;
            continue;
        }
        if let Some(end) = match_at_mention(chars, i, boundary, names) {
            flush(out, &mut plain_start, byte_i);
            let end_b = byte_at(chars, end, end_byte);
            let mut run = Run { text: text[byte_i..end_b].to_string(), mention: true, ..Run::default() };
            flags.apply(&mut run);
            let group = outer_group.clone().unwrap_or(byte_i..end_b);
            out.push(Span { group, inner: byte_i..end_b, run });
            i = end;
            continue;
        }
        if let Some(end) = match_hash_mention(chars, i, boundary, names) {
            flush(out, &mut plain_start, byte_i);
            let end_b = byte_at(chars, end, end_byte);
            let mut run = Run { text: text[byte_i..end_b].to_string(), mention: true, ..Run::default() };
            flags.apply(&mut run);
            let group = outer_group.clone().unwrap_or(byte_i..end_b);
            out.push(Span { group, inner: byte_i..end_b, run });
            i = end;
            continue;
        }
        let _ = c;
        if plain_start.is_none() {
            plain_start = Some(byte_i);
        }
        i += 1;
    }
    flush(out, &mut plain_start, end_byte);
}

#[cfg(test)]
mod tests {
    use super::{LineKind, inline, lines};

    #[test]
    fn markers_become_styles_and_only_markers_go() {
        let runs = inline("a *b* _c_ ~d~ `e` @Ada f", &[]);
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(text, "a b c d e @Ada f");
        assert!(runs.iter().any(|r| r.bold && r.text == "b"));
        assert!(runs.iter().any(|r| r.italic && r.text == "c"));
        assert!(runs.iter().any(|r| r.strike && r.text == "d"));
        assert!(runs.iter().any(|r| r.code && r.text == "e"));
        assert!(runs.iter().any(|r| r.mention && r.text == "@Ada"));
        for literal in ["a*b*c", "snake_case_name", "2 * 3 * 4", "*", "`"] {
            let t: String = inline(literal, &[]).iter().map(|r| r.text.as_str()).collect();
            assert_eq!(t, literal, "{literal} stays as typed");
        }
    }

    #[test]
    fn links_bare_or_with_their_text_carry_the_address_and_prose_angles_stay() {
        let runs = inline("see <https://example.com/a|the plan>, https://example.com/b_c_d. and (https://example.com/e)", &[]);
        let links: Vec<(&str, &str)> = runs.iter().filter_map(|r| Some((r.text.as_str(), r.link.as_deref()?))).collect();
        assert_eq!(
            links,
            [
                ("the plan", "https://example.com/a"),
                ("https://example.com/b_c_d", "https://example.com/b_c_d"),
                ("https://example.com/e", "https://example.com/e")
            ]
        );
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(text.ends_with(". and (https://example.com/e)"), "the punctuation after an address stays text: {text}");
        assert!(inline("*<https://example.com|bold link>*", &[]).iter().any(|r| r.bold && r.link.is_some() && r.text == "bold link"));
        for literal in ["a < b > c", "<not a link>", "<https://has space|x>", "`<https://example.com|code>`"] {
            assert!(inline(literal, &[]).iter().all(|r| r.link.is_none() || literal.contains("has space")), "{literal}");
        }
        assert!(super::plain("hi <https://example.com|there>").ends_with("there"));
    }

    #[test]
    fn a_long_bare_address_is_shortened_where_drawn_and_kept_whole_as_the_link() {
        let url = format!("https://dashboards.example.com/d/adoption/overview?orgId=1&from=now&to=now&{}", "x".repeat(80));
        let run = inline(&url, &[]).remove(0);
        assert_eq!(run.link.as_deref(), Some(url.as_str()));
        assert!(run.shown().chars().count() < url.chars().count() && run.shown().starts_with("dashboards.example.com/d/adoption"));
        assert_eq!(super::short("https://www.example.com/"), "example.com");
    }

    #[test]
    fn fences_hold_code_lines_as_they_are() {
        let l = lines("before\n```\nlet *x* = 1;\n```\n> said");
        let kinds: Vec<LineKind> = l.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [LineKind::Plain, LineKind::Fence, LineKind::Code, LineKind::Fence, LineKind::Quote]);
        assert_eq!(l[2].1, "let *x* = 1;");
    }

    #[test]
    fn nested_inline_styles_and_spans_track_exact_source_byte_ranges() {
        let line = "👋 *_both_* and <https://example.com|plan>";
        let spans = super::inline_spans(line, &[]);
        let both = spans.iter().find(|s| s.run.text == "both").expect("nested bold+italic span");
        assert!(both.run.bold && both.run.italic);
        assert_eq!(&line[both.group.clone()], "*_both_*");
        assert_eq!(&line[both.inner.clone()], "both");

        let link = spans.iter().find(|s| s.run.link.is_some()).expect("link span");
        assert_eq!(&line[link.group.clone()], "<https://example.com|plan>");
        assert_eq!(&line[link.inner.clone()], "plan");
    }

    #[test]
    fn pasted_markdown_syntax_parses_double_markers_links_headings_rules_and_tables() {
        let doc = "## Release\n**bold** ~~old~~ ***both*** [docs](https://example.com/d)\n---\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let ls = lines(doc);
        assert_eq!(ls[0], (LineKind::Heading(2), "Release"));
        assert_eq!(ls[2], (LineKind::Rule, ""));
        assert!(super::is_table_separator(ls[4].1));
        assert_eq!(super::split_table_row(ls[3].1), Some(vec!["A", "B"]));

        let runs = inline(ls[1].1, &[]);
        assert!(runs.iter().any(|r| r.bold && r.text == "bold"));
        assert!(runs.iter().any(|r| r.strike && r.text == "old"));
        assert!(runs.iter().any(|r| r.bold && r.italic && r.text == "both"));
        assert!(runs.iter().any(|r| r.text == "docs" && r.link.as_deref() == Some("https://example.com/d")));
        assert_eq!(super::links(doc), vec!["https://example.com/d"]);
    }

    #[test]
    fn pathological_unclosed_links_and_trailing_parens_parse_cleanly() {
        let trailing_parens = format!("https://example.com/a{}", ")".repeat(20_000));
        let runs = inline(&trailing_parens, &[]);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].link.as_deref(), Some("https://example.com/a"));
        assert_eq!(runs[1].text.len(), 20_000);

        let unclosed_angles = "<https://example.com/a".repeat(5_000);
        let angle_runs = inline(&unclosed_angles, &[]);
        assert_eq!(angle_runs.iter().map(|r| r.text.len()).sum::<usize>(), unclosed_angles.len());

        let invalid_angles_with_gt = format!("{} >", "<https://example.com/a b ".repeat(5_000));
        let invalid_runs = inline(&invalid_angles_with_gt, &[]);
        assert!(invalid_runs.iter().any(|r| r.link.as_deref() == Some("https://example.com/a")));

        let unclosed_md = "[x](https://example.com/a".repeat(5_000);
        let md_runs = inline(&unclosed_md, &[]);
        assert_eq!(md_runs.iter().map(|r| r.text.len()).sum::<usize>(), unclosed_md.len());

        let nested_unclosed_md = format!("{})", "[x](https://(".repeat(5_000));
        let nested_runs = inline(&nested_unclosed_md, &[]);
        assert!(!nested_runs.is_empty());

        // Balanced parens in a valid Markdown link and an inner valid link after an unclosed outer one.
        let balanced = inline("[wiki](https://example.com/a_(b)) and [outer](https://x( [inner](https://example.com/y))", &[]);
        let links: Vec<(&str, &str)> = balanced.iter().filter_map(|r| Some((r.text.as_str(), r.link.as_deref()?))).collect();
        assert_eq!(links, [("wiki", "https://example.com/a_(b)"), ("https://x(", "https://x("), ("inner", "https://example.com/y")]);
    }

    #[test]
    fn mismatched_url_labels_reveal_actual_target_host() {
        let spoofed = inline("<https://evil.example/login|https://login.microsoftonline.com>", &[]);
        assert_eq!(spoofed[0].shown(), "https://login.microsoftonline.com (evil.example)");

        let www_spoof = inline("[www.microsoft.com/security](https://evil.example/phish)", &[]);
        assert_eq!(www_spoof[0].shown(), "www.microsoft.com/security (evil.example)");

        let same_host = inline("<https://www.example.com/path?x=1|https://example.com/path>", &[]);
        assert_eq!(same_host[0].shown(), "https://example.com/path");

        let normal_label = inline("<https://example.com/doc|Release notes>", &[]);
        assert_eq!(normal_label[0].shown(), "Release notes");
    }
}
