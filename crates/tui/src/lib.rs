//! The terminal front-end. It draws [`View`] and turns keys into commands; every decision
//! (order, wording, what is unread) is the engine's. [`render_text`] draws into a text buffer, so
//! agents, snapshot tests and the gallery see exactly what a person sees.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod draw;
pub mod graphics;
mod host;
mod keys;
pub mod mouse;
mod theme;
mod wrap;

pub use draw::{draw, draw_with};
pub use graphics::{ImageMode, Pictures, Placement, write_hyperlinks};
pub use hallway_automation::keys::{Input, input, parse_key, press};
pub use host::answer;
pub use keys::key_of;
pub use theme::{Tokens, pixels};

use hallway_engine::View;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

/// The screen as text, `width` × `height` cells, as the terminal would show it.
pub fn render_text(view: &View, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width.max(20), height.max(8));
    let Ok(mut terminal) = Terminal::new(backend) else { return String::new() };
    if terminal.draw(|f| draw(f, view, &Tokens::default())).is_err() {
        return String::new();
    }
    let buf = terminal.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        let mut line = String::new();
        let mut skip = 0usize;
        for x in 0..area.width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let sym = buf.cell((x, y)).map_or(" ", |c| c.symbol());
            skip = sym.width().saturating_sub(1);
            line.push_str(sym);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use hallway_automation::Host;
    use hallway_engine::LinkPreviewView;
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;

    use super::{Tokens, draw, render_text};

    #[test]
    fn tui_render_and_crossterm_never_emit_injected_control_sequences() {
        let host = Host::fixture("busy-org").unwrap();
        let mut view = host.session.view();
        // Inject raw ANSI/OSC 52/OSC 8/C1 escape sequences directly into the view (simulating a
        // poisoned saved copy or unsanitized provider) and verify the TUI boundary scrubs them.
        if let Some(tl) = view.timeline.as_mut() {
            tl.title = "Chat\x1b]52;c;ZGF0YQ==\x07\u{009b}2J".into();
            if let Some(hallway_engine::TimelineRow::Message(m)) = tl.rows.iter_mut().find(|r| matches!(r, hallway_engine::TimelineRow::Message(_))) {
                m.author = "Bob\x1b[31m\x1b]52;c;ZGF0YQ==\x07".into();
                m.body = "See https://evil.example/a \x1b]52;c;ZGF0YQ==\x07\x1b[2J\u{009b}H".into();
                m.previews.push(LinkPreviewView {
                    url: "https://evil.example/a".into(),
                    title: "Card\x1b]52;c;ZGF0YQ==\x07\x1b]8;;file:///etc/passwd\x1b\\click".into(),
                    subtitle: Some("Sub\x1b[2J\u{009d}0;pwn\x07".into()),
                    site: Some("evil\x1b[31m.example".into()),
                    image: None,
                    markdown: None,
                });
            }
        }
        for (w, h) in [(60, 24), (120, 32)] {
            let rendered = render_text(&view, w, h);
            assert!(!rendered.chars().any(|c| c.is_control() && c != '\n'), "rendered TUI output at {w}x{h} leaked control bytes: {rendered:?}");

            let mut bytes = Vec::new();
            let backend = CrosstermBackend::new(&mut bytes);
            let mut terminal = Terminal::with_options(
                backend,
                ratatui::TerminalOptions { viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, w, h)) },
            )
            .unwrap();
            terminal.draw(|f| draw(f, &view, &Tokens::default())).unwrap();
            drop(terminal);
            let wire = String::from_utf8_lossy(&bytes);
            assert!(!wire.contains("\x1b]52;"), "crossterm bytes leaked OSC 52 at {w}x{h}");
            assert!(!wire.contains("\x1b]8;;file://"), "crossterm bytes leaked OSC 8 at {w}x{h}");
            assert!(!wire.contains('\u{009b}') && !wire.contains('\u{009d}'), "crossterm bytes leaked C1 controls at {w}x{h}");
        }
    }
}
