//! Rich composer editing primitives: cursor, selection, undo/redo, live Markdown replacements,
//! formatting commands (`bold`, `italic`, `strike`, `code`, `codeBlock`, `quote`, lists, links),
//! smart list/quote continuation, and staged attachments.

use std::ops::Range;
use std::sync::Arc;

use hallway_model::ImageId;
use serde::Serialize;

/// Maximum undo/redo snapshots kept per draft.
const MAX_HISTORY: usize = 100;

/// Cursor position and optional selection anchor inside a draft (UTF-8 byte offsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DraftSelection {
    pub(crate) cursor: usize,
    pub(crate) anchor: Option<usize>,
}

impl DraftSelection {
    pub(crate) fn collapsed(cursor: usize) -> Self {
        Self { cursor, anchor: None }
    }

    pub(crate) fn clamp(self, draft: &str) -> Self {
        let cursor = clamp_boundary(draft, self.cursor);
        let anchor = self.anchor.map(|a| clamp_boundary(draft, a)).filter(|&a| a != cursor);
        Self { cursor, anchor }
    }

    pub(crate) fn range(self, draft: &str) -> Range<usize> {
        let s = self.clamp(draft);
        match s.anchor {
            Some(a) if a < s.cursor => a..s.cursor,
            Some(a) => s.cursor..a,
            None => s.cursor..s.cursor,
        }
    }

    pub(crate) fn has_selection(self, draft: &str) -> bool {
        let r = self.range(draft);
        r.start < r.end
    }
}

/// One undo/redo snapshot of a draft and its selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    pub(crate) draft: String,
    pub(crate) sel: DraftSelection,
}

/// Per-draft undo/redo stacks.
#[derive(Clone, Debug, Default)]
pub(crate) struct DraftHistory {
    pub(crate) undo: Vec<HistoryEntry>,
    pub(crate) redo: Vec<HistoryEntry>,
}

impl DraftHistory {
    pub(crate) fn push(&mut self, draft: &str, sel: DraftSelection) {
        let entry = HistoryEntry { draft: draft.to_string(), sel };
        if self.undo.last() == Some(&entry) {
            return;
        }
        self.undo.push(entry);
        if self.undo.len() > MAX_HISTORY {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub(crate) fn undo(&mut self, current: HistoryEntry) -> Option<HistoryEntry> {
        let prev = self.undo.pop()?;
        self.redo.push(current);
        Some(prev)
    }

    pub(crate) fn redo(&mut self, current: HistoryEntry) -> Option<HistoryEntry> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }
}

/// A file or image staged in the composer waiting to be sent with the message.
#[derive(Clone, Debug)]
pub(crate) struct StagedAttachment {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) content_type: Option<String>,
    pub(crate) inline_image: bool,
    pub(crate) preview_image: Option<ImageId>,
    pub(crate) bytes: Arc<Vec<u8>>,
}

/// Which formatting states are active at the composer's cursor (for highlighting toolbar controls).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveFormats {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub code_block: bool,
    pub quote: bool,
    pub bullet_list: bool,
    pub ordered_list: bool,
}

/// Clamp `idx` to the nearest valid UTF-8 character boundary in `s` (at or before `idx`).
pub(crate) fn clamp_boundary(s: &str, idx: usize) -> usize {
    let mut b = idx.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

pub(crate) fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let idx = clamp_boundary(s, idx);
    s[..idx].char_indices().next_back().map_or(0, |(b, _)| b)
}

pub(crate) fn next_char_boundary(s: &str, idx: usize) -> usize {
    let idx = clamp_boundary(s, idx);
    s[idx..].chars().next().map_or(s.len(), |c| idx + c.len_utf8())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(crate) fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let mut b = clamp_boundary(s, idx);
    while b > 0 {
        let prev = prev_char_boundary(s, b);
        let c = s[prev..b].chars().next().unwrap_or(' ');
        if !c.is_whitespace() {
            break;
        }
        b = prev;
    }
    if b == 0 {
        return 0;
    }
    let last_prev = prev_char_boundary(s, b);
    let want_word = is_word_char(s[last_prev..b].chars().next().unwrap_or(' '));
    while b > 0 {
        let prev = prev_char_boundary(s, b);
        let c = s[prev..b].chars().next().unwrap_or(' ');
        if c.is_whitespace() || is_word_char(c) != want_word {
            break;
        }
        b = prev;
    }
    b
}

pub(crate) fn next_word_boundary(s: &str, idx: usize) -> usize {
    let mut b = clamp_boundary(s, idx);
    while b < s.len() {
        let next = next_char_boundary(s, b);
        let c = s[b..next].chars().next().unwrap_or(' ');
        if !c.is_whitespace() {
            break;
        }
        b = next;
    }
    if b >= s.len() {
        return s.len();
    }
    let first_next = next_char_boundary(s, b);
    let want_word = is_word_char(s[b..first_next].chars().next().unwrap_or(' '));
    while b < s.len() {
        let next = next_char_boundary(s, b);
        let c = s[b..next].chars().next().unwrap_or(' ');
        if c.is_whitespace() || is_word_char(c) != want_word {
            break;
        }
        b = next;
    }
    b
}

fn line_bounds(s: &str, idx: usize) -> Range<usize> {
    let idx = clamp_boundary(s, idx);
    let start = s[..idx].rfind('\n').map_or(0, |p| p + 1);
    let end = s[idx..].find('\n').map_or(s.len(), |p| idx + p);
    start..end
}

fn move_vertical(s: &str, idx: usize, delta: i64) -> usize {
    let idx = clamp_boundary(s, idx);
    let steps = delta.unsigned_abs();
    if steps == 0 {
        return idx;
    }
    let mut cur = line_bounds(s, idx);
    let col = s[cur.start..idx].chars().count();
    for _ in 0..steps {
        if delta < 0 {
            if cur.start == 0 {
                return 0;
            }
            cur = line_bounds(s, cur.start.saturating_sub(1));
        } else {
            if cur.end >= s.len() {
                return s.len();
            }
            cur = line_bounds(s, (cur.end + 1).min(s.len()));
        }
    }
    let line_str = &s[cur.start..cur.end];
    let byte_off = line_str.char_indices().nth(col).map_or(line_str.len(), |(b, _)| b);
    cur.start + byte_off
}

/// Move the cursor by `delta` in `unit` (`"char"`, `"word"`, `"line"`, `"lineVert"`, `"all"`).
pub(crate) fn move_cursor(draft: &str, sel: DraftSelection, delta: i64, unit: &str, extend: bool) -> DraftSelection {
    let sel = sel.clamp(draft);
    if delta == 0 {
        return sel;
    }
    let steps = delta.unsigned_abs();
    let (mut cur, remaining) = if !extend && sel.has_selection(draft) && unit == "char" {
        let r = sel.range(draft);
        let collapsed = if delta < 0 { r.start } else { r.end };
        (collapsed, steps - 1)
    } else {
        (sel.cursor, steps)
    };
    let next = match unit {
        "word" => {
            for _ in 0..remaining {
                let stepped = if delta < 0 { prev_word_boundary(draft, cur) } else { next_word_boundary(draft, cur) };
                if stepped == cur {
                    break;
                }
                cur = stepped;
            }
            cur
        }
        "line" => {
            let b = line_bounds(draft, cur);
            if delta < 0 { b.start } else { b.end }
        }
        "lineVert" => move_vertical(draft, cur, delta),
        "all" => {
            if delta < 0 {
                0
            } else {
                draft.len()
            }
        }
        _ => {
            for _ in 0..remaining {
                let stepped = if delta < 0 { prev_char_boundary(draft, cur) } else { next_char_boundary(draft, cur) };
                if stepped == cur {
                    break;
                }
                cur = stepped;
            }
            cur
        }
    };
    set_cursor(draft, sel, next, extend)
}

/// Place cursor at byte `offset` (optionally extending the existing selection).
pub(crate) fn set_cursor(draft: &str, sel: DraftSelection, offset: usize, extend: bool) -> DraftSelection {
    let sel = sel.clamp(draft);
    let offset = clamp_boundary(draft, offset);
    if extend {
        let anchor = sel.anchor.unwrap_or(sel.cursor);
        DraftSelection { cursor: offset, anchor: (anchor != offset).then_some(anchor) }
    } else {
        DraftSelection::collapsed(offset)
    }
}

/// Select the word surrounding byte `offset` (for double-click).
pub(crate) fn select_word(draft: &str, offset: usize) -> DraftSelection {
    let offset = clamp_boundary(draft, offset);
    if draft.is_empty() {
        return DraftSelection::collapsed(0);
    }
    let probe = if offset < draft.len() { offset } else { prev_char_boundary(draft, offset) };
    let ch = draft[probe..].chars().next().unwrap_or(' ');
    let cls = |c: char| -> u8 {
        if c.is_whitespace() {
            0
        } else if is_word_char(c) {
            1
        } else {
            2
        }
    };
    let target = cls(ch);
    let mut start = probe;
    while start > 0 {
        let prev = prev_char_boundary(draft, start);
        if cls(draft[prev..start].chars().next().unwrap_or(' ')) != target {
            break;
        }
        start = prev;
    }
    let mut end = next_char_boundary(draft, probe);
    while end < draft.len() {
        let next = next_char_boundary(draft, end);
        if cls(draft[end..next].chars().next().unwrap_or(' ')) != target {
            break;
        }
        end = next;
    }
    DraftSelection { cursor: end, anchor: (start != end).then_some(start) }
}

/// Replace the selection (or insert at cursor) with `text`.
pub(crate) fn replace_selection(draft: &str, sel: DraftSelection, text: &str) -> (String, DraftSelection, Range<usize>) {
    let r = sel.range(draft);
    let mut out = String::with_capacity(draft.len() - r.len() + text.len());
    out.push_str(&draft[..r.start]);
    out.push_str(text);
    out.push_str(&draft[r.end..]);
    let cursor = r.start + text.len();
    (out, DraftSelection::collapsed(cursor), r)
}

/// Smart paste: normalizes line endings, and if text is selected while pasting a web URL, wraps
/// the selection as `<url|selected>`.
pub(crate) fn smart_paste(draft: &str, sel: DraftSelection, raw: &str) -> (String, DraftSelection, Range<usize>) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let r = sel.range(draft);
    let trimmed = normalized.trim();
    let is_url = (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && trimmed.len() > 8
        && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '|'));
    if r.start < r.end && is_url {
        let selected = &draft[r.clone()];
        if !selected.contains(['\n', '<', '>', '|']) && !selected.trim().is_empty() {
            let link = format!("<{trimmed}|{selected}>");
            return replace_selection(draft, sel, &link);
        }
    }
    replace_selection(draft, sel, &normalized)
}

/// Delete selection, or delete backward/forward by `unit` (`"char"`, `"word"`, `"line"`).
pub(crate) fn delete_range(draft: &str, sel: DraftSelection, forward: bool, unit: &str) -> Option<Range<usize>> {
    let sel = sel.clamp(draft);
    let r = sel.range(draft);
    if r.start < r.end {
        return Some(r);
    }
    let cur = sel.cursor;
    let range = match (forward, unit) {
        (false, "word") => prev_word_boundary(draft, cur)..cur,
        (true, "word") => cur..next_word_boundary(draft, cur),
        (false, "line") => line_bounds(draft, cur).start..cur,
        (true, "line") => cur..line_bounds(draft, cur).end,
        (false, _) => prev_char_boundary(draft, cur)..cur,
        (true, _) => cur..next_char_boundary(draft, cur),
    };
    (range.start < range.end).then_some(range)
}

/// Whether the cursor sits inside an unclosed fenced code block (` ``` `).
pub(crate) fn in_code_block(draft: &str, cursor: usize) -> bool {
    let cursor = clamp_boundary(draft, cursor);
    let line_start = line_bounds(draft, cursor).start;
    let mut inside = false;
    for line in draft[..line_start].split('\n') {
        if line.trim_start().starts_with("```") {
            inside = !inside;
        }
    }
    inside
}

/// Smart newline: continues bullet lists (`- ` / `• `), ordered lists (`1. ` → `2. `), and
/// blockquotes (`> `); pressing newline on an empty list/quote prefix clears the prefix to exit.
pub(crate) fn smart_newline(draft: &str, sel: DraftSelection) -> (String, DraftSelection, Range<usize>) {
    let sel = sel.clamp(draft);
    let r = sel.range(draft);
    if r.start < r.end || in_code_block(draft, sel.cursor) {
        return replace_selection(draft, sel, "\n");
    }
    let bounds = line_bounds(draft, sel.cursor);
    let before = &draft[bounds.start..sel.cursor];
    let after = &draft[sel.cursor..bounds.end];
    if let Some((prefix, next_prefix)) = list_or_quote_prefix(before) {
        if before.len() == prefix.len() && after.trim().is_empty() {
            // Empty item: clear the prefix so the person exits the list or quote cleanly.
            let clear = DraftSelection { cursor: bounds.end, anchor: Some(bounds.start) };
            return replace_selection(draft, clear, "");
        }
        let ins = format!("\n{next_prefix}");
        return replace_selection(draft, sel, &ins);
    }
    replace_selection(draft, sel, "\n")
}

fn list_or_quote_prefix(line: &str) -> Option<(String, String)> {
    if line.starts_with("> ") {
        return Some(("> ".into(), "> ".into()));
    }
    if line.starts_with("- ") {
        return Some(("- ".into(), "- ".into()));
    }
    if line.starts_with("• ") {
        return Some(("• ".into(), "• ".into()));
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && let Some(sep) = line[digits..].strip_prefix(". ").map(|_| ". ").or_else(|| line[digits..].strip_prefix(") ").map(|_| ") "))
        && let Ok(n) = line[..digits].parse::<u32>()
    {
        let cur = format!("{}{sep}", &line[..digits]);
        let next = format!("{}{sep}", n.saturating_add(1));
        return Some((cur, next));
    }
    None
}

/// Live Markdown replacements triggered right after a single character is inserted at `cursor`:
/// - `**text**` → `*text*`
/// - `~~text~~` → `~text~`
/// - `[label](https://…)` → `<https://…|label>`
///
/// Never triggers inside code blocks or inline code.
pub(crate) fn live_markdown_replace(draft: &str, cursor: usize) -> Option<(String, usize)> {
    let cursor = clamp_boundary(draft, cursor);
    if in_code_block(draft, cursor) {
        return None;
    }
    let prefix = &draft[..cursor];
    let suffix = &draft[cursor..];
    if crate::emoji::in_code(prefix) {
        return None;
    }
    // `**bold**` -> `*bold*`, `~~strike~~` -> `~strike~`
    for marker in ['*', '~'] {
        let double = if marker == '*' { "**" } else { "~~" };
        if let Some(before_end) = prefix.strip_suffix(double)
            && let Some(open) = before_end.rfind(double)
        {
            let inner = &before_end[open + double.len()..];
            let boundary = open == 0 || !before_end[..open].chars().next_back().is_some_and(char::is_alphanumeric);
            if boundary && !inner.is_empty() && !inner.contains('\n') && !inner.starts_with(char::is_whitespace) && !inner.contains(marker) {
                let mut out = String::with_capacity(draft.len());
                out.push_str(&before_end[..open]);
                out.push(marker);
                out.push_str(inner);
                out.push(marker);
                let new_cursor = out.len();
                out.push_str(suffix);
                return Some((out, new_cursor));
            }
        }
    }
    // `[label](https://...)` -> `<https://...|label>`
    if let Some(before_paren) = prefix.strip_suffix(')')
        && let Some(mid) = before_paren.rfind("](")
        && let Some(open) = before_paren[..mid].rfind('[')
    {
        let label = &before_paren[open + 1..mid];
        let url = &before_paren[mid + 2..];
        let valid_url = (url.starts_with("https://") || url.starts_with("http://"))
            && url.len() > 8
            && !url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '|'));
        if valid_url && !label.is_empty() && !label.contains(['\n', '<', '>', '|', '[', ']']) {
            let mut out = String::with_capacity(draft.len());
            out.push_str(&before_paren[..open]);
            out.push('<');
            out.push_str(url);
            out.push('|');
            out.push_str(label);
            out.push('>');
            let new_cursor = out.len();
            out.push_str(suffix);
            return Some((out, new_cursor));
        }
    }
    None
}

/// Apply a formatting action (`bold`, `italic`, `strike`, `code`, `codeBlock`, `quote`,
/// `bulletList`, `orderedList`, `link`) to `draft` at `sel`.
pub(crate) fn apply_format(draft: &str, sel: DraftSelection, kind: &str, url: Option<&str>) -> Option<(String, DraftSelection)> {
    let sel = sel.clamp(draft);
    match kind {
        "bold" => Some(toggle_inline(draft, sel, '*')),
        "italic" => Some(toggle_inline(draft, sel, '_')),
        "strike" => Some(toggle_inline(draft, sel, '~')),
        "code" => Some(toggle_inline(draft, sel, '`')),
        "codeBlock" => Some(toggle_code_block(draft, sel)),
        "quote" => Some(toggle_line_prefix(draft, sel, LineStyle::Quote)),
        "bulletList" => Some(toggle_line_prefix(draft, sel, LineStyle::Bullet)),
        "orderedList" => Some(toggle_line_prefix(draft, sel, LineStyle::Ordered)),
        "link" => Some(insert_link(draft, sel, url)),
        _ => None,
    }
}

fn toggle_inline(draft: &str, sel: DraftSelection, ch: char) -> (String, DraftSelection) {
    let mlen = ch.len_utf8();
    let r = sel.range(draft);
    // Selection exists: unwrap if already wrapped (inside or right outside), else wrap.
    if r.start < r.end {
        let selected = &draft[r.clone()];
        if selected.len() > 2 * mlen && selected.starts_with(ch) && selected.ends_with(ch) {
            let inner = &selected[mlen..selected.len() - mlen];
            let mut out = String::with_capacity(draft.len());
            out.push_str(&draft[..r.start]);
            out.push_str(inner);
            out.push_str(&draft[r.end..]);
            return (out, DraftSelection { cursor: r.start + inner.len(), anchor: Some(r.start) });
        }
        if r.start >= mlen && r.end + mlen <= draft.len() && draft[..r.start].ends_with(ch) && draft[r.end..].starts_with(ch) {
            let start = r.start - mlen;
            let mut out = String::with_capacity(draft.len());
            out.push_str(&draft[..start]);
            out.push_str(selected);
            out.push_str(&draft[r.end + mlen..]);
            return (out, DraftSelection { cursor: start + selected.len(), anchor: Some(start) });
        }
        let mut out = String::with_capacity(draft.len() + 2 * mlen);
        out.push_str(&draft[..r.start]);
        out.push(ch);
        out.push_str(selected);
        out.push(ch);
        out.push_str(&draft[r.end..]);
        return (out, DraftSelection { cursor: r.start + mlen + selected.len(), anchor: Some(r.start + mlen) });
    }
    // No selection: if cursor sits right between empty markers (`**`), remove them; if on a word,
    // toggle-wrap the word; otherwise insert an empty pair and put the cursor between them.
    let cur = sel.cursor;
    if cur >= mlen && cur + mlen <= draft.len() && draft[..cur].ends_with(ch) && draft[cur..].starts_with(ch) {
        let start = cur - mlen;
        let mut out = String::with_capacity(draft.len());
        out.push_str(&draft[..start]);
        out.push_str(&draft[cur + mlen..]);
        return (out, DraftSelection::collapsed(start));
    }
    let touches_word =
        draft[..cur].chars().next_back().is_some_and(char::is_alphanumeric) || draft[cur..].chars().next().is_some_and(char::is_alphanumeric);
    if touches_word {
        let word_sel = select_word(
            draft,
            if cur < draft.len() && draft[cur..].chars().next().is_some_and(char::is_alphanumeric) { cur } else { prev_char_boundary(draft, cur) },
        );
        if word_sel.has_selection(draft) {
            return toggle_inline(draft, word_sel, ch);
        }
    }
    let mut out = String::with_capacity(draft.len() + 2 * mlen);
    out.push_str(&draft[..cur]);
    out.push(ch);
    out.push(ch);
    out.push_str(&draft[cur..]);
    (out, DraftSelection::collapsed(cur + mlen))
}

fn toggle_code_block(draft: &str, sel: DraftSelection) -> (String, DraftSelection) {
    let r = sel.range(draft);
    let need_leading_nl = r.start > 0 && !draft[..r.start].ends_with('\n');
    let lead = if need_leading_nl { "\n" } else { "" };
    if r.start < r.end {
        let selected = &draft[r.clone()];
        let trimmed = selected.trim_matches('\n');
        if let Some(inner) = trimmed.strip_prefix("```\n").and_then(|s| s.strip_suffix("\n```")) {
            let (out, new_sel, _) = replace_selection(draft, sel, inner);
            return (out, new_sel);
        }
        let wrapped = format!("{lead}```\n{selected}\n```");
        let (out, _, _) = replace_selection(draft, sel, &wrapped);
        let inner_start = r.start + lead.len() + 4;
        return (out, DraftSelection { cursor: inner_start + selected.len(), anchor: Some(inner_start) });
    }
    let inserted = format!("{lead}```\n\n```");
    let (out, _, _) = replace_selection(draft, sel, &inserted);
    let cursor = r.start + lead.len() + 4;
    (out, DraftSelection::collapsed(cursor))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineStyle {
    Quote,
    Bullet,
    Ordered,
}

fn strip_any_line_prefix(line: &str) -> (Option<LineStyle>, &str) {
    if let Some(rest) = line.strip_prefix("> ") {
        return (Some(LineStyle::Quote), rest);
    }
    if line == ">" {
        return (Some(LineStyle::Quote), "");
    }
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("• ")) {
        return (Some(LineStyle::Bullet), rest);
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && let Some(rest) = line[digits..].strip_prefix(". ").or_else(|| line[digits..].strip_prefix(") "))
    {
        return (Some(LineStyle::Ordered), rest);
    }
    (None, line)
}

fn toggle_line_prefix(draft: &str, sel: DraftSelection, style: LineStyle) -> (String, DraftSelection) {
    let r = sel.range(draft);
    let start_line = line_bounds(draft, r.start).start;
    let end_probe = if r.end > r.start && draft[..r.end].ends_with('\n') { r.end - 1 } else { r.end };
    let end_line = line_bounds(draft, end_probe).end;
    let block = &draft[start_line..end_line];
    let lines: Vec<&str> = block.split('\n').collect();
    let all_same = lines.iter().all(|l| strip_any_line_prefix(l).0 == Some(style));
    let mut rebuilt = Vec::with_capacity(lines.len());
    for (idx, l) in lines.iter().enumerate() {
        let (_, body) = strip_any_line_prefix(l);
        if all_same {
            rebuilt.push(body.to_string());
        } else {
            let prefix = match style {
                LineStyle::Quote => "> ".to_string(),
                LineStyle::Bullet => "- ".to_string(),
                LineStyle::Ordered => format!("{}. ", idx + 1),
            };
            rebuilt.push(format!("{prefix}{body}"));
        }
    }
    let replacement = rebuilt.join("\n");
    let mut out = String::with_capacity(draft.len() + 16);
    out.push_str(&draft[..start_line]);
    out.push_str(&replacement);
    out.push_str(&draft[end_line..]);
    let new_cursor = start_line + replacement.len();
    let new_sel =
        if r.start < r.end { DraftSelection { cursor: new_cursor, anchor: Some(start_line) } } else { DraftSelection::collapsed(new_cursor) };
    (out, new_sel)
}

fn insert_link(draft: &str, sel: DraftSelection, url: Option<&str>) -> (String, DraftSelection) {
    let r = sel.range(draft);
    let selected = &draft[r.clone()];
    if let Some(u) = url.map(str::trim).filter(|u| !u.is_empty()) {
        let label = if selected.is_empty() { "link" } else { selected };
        let link = format!("<{u}|{label}>");
        let (out, new_sel, _) = replace_selection(draft, sel, &link);
        return (out, new_sel);
    }
    if !selected.is_empty() && (selected.starts_with("https://") || selected.starts_with("http://")) {
        let link = format!("<{selected}|link>");
        let (out, _, _) = replace_selection(draft, sel, &link);
        let label_start = r.start + 1 + selected.len() + 1;
        return (out, DraftSelection { cursor: label_start + 4, anchor: Some(label_start) });
    }
    let label = if selected.is_empty() { "link" } else { selected };
    let link = format!("<https://|{label}>");
    let (out, _, _) = replace_selection(draft, sel, &link);
    let url_pos = r.start + "<https://".len();
    (out, DraftSelection::collapsed(url_pos))
}

/// Detect which formatting styles are active at `sel.cursor` in `draft`.
pub(crate) fn active_formats(draft: &str, sel: DraftSelection) -> ActiveFormats {
    let sel = sel.clamp(draft);
    let mut active = ActiveFormats { code_block: in_code_block(draft, sel.cursor), ..ActiveFormats::default() };
    if active.code_block {
        return active;
    }
    let bounds = line_bounds(draft, sel.cursor);
    let line = &draft[bounds.start..bounds.end];
    match strip_any_line_prefix(line).0 {
        Some(LineStyle::Quote) => active.quote = true,
        Some(LineStyle::Bullet) => active.bullet_list = true,
        Some(LineStyle::Ordered) => active.ordered_list = true,
        None => {}
    }
    let rel = sel.cursor.saturating_sub(bounds.start);
    let content_off = match strip_any_line_prefix(line).0 {
        Some(LineStyle::Quote) if line.starts_with("> ") => 2,
        Some(LineStyle::Quote) => 1,
        _ => 0,
    };
    let text = &line[content_off..];
    let rel_text = rel.saturating_sub(content_off);
    for span in hallway_model::markup::inline_spans(text, &[]) {
        if rel_text >= span.group.start && rel_text <= span.group.end {
            active.bold |= span.run.bold;
            active.italic |= span.run.italic;
            active.strike |= span.run.strike;
            active.code |= span.run.code;
        }
    }
    active
}

/// Adjust byte offsets of `DraftMention` / `DraftChannelMention` after replacing `replaced` with
/// `inserted_len` bytes.
pub(crate) fn shift_range(start: &mut usize, replaced: &Range<usize>, inserted_len: usize) {
    if *start >= replaced.end {
        *start = start.saturating_sub(replaced.len()).saturating_add(inserted_len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_movement_and_selection_respect_words_lines_and_utf8() {
        let draft = "hello 👋 world\nsecond line";
        let end = DraftSelection::collapsed(draft.len());
        let left = move_cursor(draft, end, -1, "word", false);
        assert_eq!(&draft[left.cursor..], "line");
        let start_line = move_cursor(draft, end, -1, "line", false);
        assert_eq!(&draft[start_line.cursor..], "second line");
        let up = move_cursor(draft, end, -1, "lineVert", false);
        assert!(up.cursor <= "hello 👋 world".len());
        let sel = move_cursor(draft, DraftSelection::collapsed(0), 1, "word", true);
        assert_eq!(&draft[sel.range(draft)], "hello");

        // Zero delta is a no-op; multi-step deltas move by their magnitude.
        assert_eq!(move_cursor(draft, sel, 0, "char", false), sel);
        let back3 = move_cursor("hello world", DraftSelection::collapsed(11), -3, "char", false);
        assert_eq!(back3.cursor, 8);
        let words2 = move_cursor("one two three four", DraftSelection::collapsed(0), 2, "word", false);
        assert_eq!(words2.cursor, 7);
        let down2 = move_cursor("aa\nbb\ncc", DraftSelection::collapsed(1), 2, "lineVert", false);
        assert_eq!(down2.cursor, 7);
    }

    #[test]
    fn formatting_toggles_wrap_and_unwrap_inline_and_blocks() {
        let sel = DraftSelection { cursor: 8, anchor: Some(3) };
        let (bolded, s1) = apply_format("hi there!", sel, "bold", None).unwrap();
        assert_eq!(bolded, "hi *there*!");
        assert_eq!(&bolded[s1.range(&bolded)], "there");
        let (unbolded, _) = apply_format(&bolded, s1, "bold", None).unwrap();
        assert_eq!(unbolded, "hi there!");

        let (listed, _) = apply_format("one\ntwo", DraftSelection { cursor: 7, anchor: Some(0) }, "orderedList", None).unwrap();
        assert_eq!(listed, "1. one\n2. two");
        let (unlisted, _) = apply_format(&listed, DraftSelection { cursor: listed.len(), anchor: Some(0) }, "orderedList", None).unwrap();
        assert_eq!(unlisted, "one\ntwo");
    }

    #[test]
    fn live_markdown_replaces_double_markers_and_markdown_links_outside_code() {
        assert_eq!(live_markdown_replace("say **hi**", 10), Some(("say *hi*".into(), 8)));
        assert_eq!(live_markdown_replace("cut ~~old~~ now", 11), Some(("cut ~old~ now".into(), 9)));
        assert_eq!(live_markdown_replace("see [docs](https://example.com/a)", 33), Some(("see <https://example.com/a|docs>".into(), 32)));
        assert_eq!(live_markdown_replace("`**not bold**`", 13), None);
    }

    #[test]
    fn smart_paste_wraps_selected_text_with_url_and_newline_continues_lists() {
        let (out, _, _) = smart_paste("check the spec", DraftSelection { cursor: 14, anchor: Some(6) }, "https://example.com/spec");
        assert_eq!(out, "check <https://example.com/spec|the spec>");

        let (next_item, sel, _) = smart_newline("1. first", DraftSelection::collapsed(8));
        assert_eq!(next_item, "1. first\n2. ");
        assert_eq!(sel.cursor, next_item.len());

        let (exited, sel2, _) = smart_newline("1. first\n2. ", DraftSelection::collapsed(12));
        assert_eq!(exited, "1. first\n");
        assert_eq!(sel2.cursor, exited.len());
    }
}
