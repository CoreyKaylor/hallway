//! Word wrapping by display width (wide characters and emoji take two cells).

use hallway_engine::markup::Run;
use unicode_width::UnicodeWidthChar;

/// Drop control characters so terminal width calculations and rendered cells never carry
/// ANSI/OSC escape sequences (ESC, BEL, C1 controls) or mismatch ratatui's width.
fn sanitize_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// `text` broken into lines of at most `width` cells; long words are split.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.split('\n') {
        let para = sanitize_line(para);
        let mut line = String::new();
        let mut used = 0usize;
        for word in para.split(' ') {
            let w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
            let gap = usize::from(used > 0);
            if used + gap + w <= width {
                if gap == 1 {
                    line.push(' ');
                }
                line.push_str(word);
                used += gap + w;
                continue;
            }
            if used > 0 {
                out.push(std::mem::take(&mut line));
                used = 0;
            }
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if used + cw > width && used > 0 {
                    out.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push(c);
                used += cw;
            }
        }
        out.push(line);
    }
    out
}

/// A line of the shared markup's runs broken into lines of at most `width` cells, each run as
/// drawn ([`Run::shown`]): a link or a bold stretch that wraps stays one on both lines. Spaces
/// at the start of a wrapped line are dropped; long words are split.
pub(crate) fn wrap_runs(runs: &[Run], width: usize) -> Vec<Vec<Run>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<Run>> = vec![Vec::new()];
    let mut used = 0usize;
    for run in runs {
        let shown = sanitize_line(&run.shown());
        for (space, piece) in pieces(&shown) {
            let w: usize = piece.chars().map(|c| c.width().unwrap_or(0)).sum();
            if space {
                if used == 0 && lines.len() > 1 {
                    continue;
                }
                if used + w > width {
                    lines.push(Vec::new());
                    used = 0;
                    continue;
                }
                append(&mut lines, run, piece);
                used += w;
            } else if used + w <= width {
                append(&mut lines, run, piece);
                used += w;
            } else {
                if used > 0 {
                    lines.push(Vec::new());
                    used = 0;
                }
                for c in piece.chars() {
                    let cw = c.width().unwrap_or(0);
                    if used + cw > width && used > 0 {
                        lines.push(Vec::new());
                        used = 0;
                    }
                    append(&mut lines, run, &c.to_string());
                    used += cw;
                }
            }
        }
    }
    lines
}

/// `text` as stretches of spaces and of everything else, in order: (whether spaces, the stretch).
fn pieces(text: &str) -> Vec<(bool, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut space = None;
    for (i, c) in text.char_indices() {
        let s = c.is_whitespace();
        if space.is_some_and(|was| was != s) {
            out.push((space.unwrap_or(false), &text[start..i]));
            start = i;
        }
        space = Some(s);
    }
    if let Some(s) = space {
        out.push((s, &text[start..]));
    }
    out
}

/// `piece` of `run` at the end of the last line, joined to the run before it when drawn alike.
fn append(lines: &mut [Vec<Run>], run: &Run, piece: &str) {
    let Some(line) = lines.last_mut() else { return };
    let alike =
        |a: &Run| (a.bold, a.italic, a.strike, a.code, a.mention, &a.link) == (run.bold, run.italic, run.strike, run.code, run.mention, &run.link);
    match line.last_mut() {
        Some(last) if alike(last) => last.text.push_str(piece),
        _ => line.push(Run { text: piece.to_string(), ..run.clone() }),
    }
}

/// `text` cut to `width` cells, ending in "…" when cut.
pub(crate) fn truncate(text: &str, width: usize) -> String {
    let clean = sanitize_line(text);
    let mut out = String::new();
    let mut used = 0;
    let total: usize = clean.chars().map(|c| c.width().unwrap_or(0)).sum();
    if total <= width {
        return clean;
    }
    for c in clean.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > width {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::{truncate, wrap, wrap_runs};
    use hallway_engine::markup::inline;

    #[test]
    fn wrapped_lines_fit_and_keep_every_word() {
        let text = "the quick brown fox jumps over the lazy dog 🙂🙂🙂";
        let lines = wrap(text, 10);
        assert!(lines.iter().all(|l| unicode_width::UnicodeWidthStr::width(l.as_str()) <= 10));
        assert_eq!(lines.join(" ").split_whitespace().count(), text.split_whitespace().count());
        assert!(truncate("abcdefghij", 5).ends_with('…'));
        assert_eq!(truncate("abc", 5), "abc");
    }

    #[test]
    fn a_link_that_wraps_stays_a_link_on_each_line_and_nothing_is_lost() {
        let runs = inline("read <https://example.com/plan|the quarterly plan for next year> today", &[]);
        let lines = wrap_runs(&runs, 16);
        let width = |l: &Vec<hallway_engine::markup::Run>| l.iter().map(|r| unicode_width::UnicodeWidthStr::width(r.text.as_str())).sum::<usize>();
        assert!(lines.iter().all(|l| width(l) <= 16));
        let linked: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.iter().any(|r| r.link.is_some())).map(|(i, _)| i).collect();
        assert!(linked.len() > 1, "the link goes over more than one line, as a link on each");
        let words: Vec<String> = lines.iter().flatten().flat_map(|r| r.text.split_whitespace().map(str::to_string).collect::<Vec<_>>()).collect();
        assert_eq!(words.join(" "), "read the quarterly plan for next year today");
    }
}
