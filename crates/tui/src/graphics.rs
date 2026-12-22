//! Pictures in the terminal (docs/images.md). Drawing reserves the same rows for a picture
//! whichever way it is shown: half blocks in the cells, so every truecolour terminal shows
//! something, and a [`Placement`] for each visible picture, which the app overlays with the
//! kitty graphics protocol or sixel when the terminal has one.
//!
//! The protocol encoders (`kitty_*`, [`sixel`]) stay in this repository on purpose: no other
//! Craft app has a terminal front-end (docs/images.md, "Where the encoder lives").

use std::cell::RefCell;
use std::sync::Arc;

use hallway_engine::images::Picture;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// How pictures are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageMode {
    /// Their description only (`[Image: …]`): what agents, snapshots and plain terminals get.
    #[default]
    Text,
    /// Half blocks, two pixels to a cell, in 24-bit colour.
    Blocks,
    /// Half blocks, then the kitty graphics protocol over them.
    Kitty,
    /// Half blocks, then sixel over them.
    Sixel,
}

impl ImageMode {
    /// The mode a terminal should get, from its environment: kitty where the terminal says it
    /// is one that has the protocol, sixel likewise, half blocks with truecolour, else text.
    /// Inside tmux, half blocks: the protocols need passthrough set up.
    pub fn detect(env: impl Fn(&str) -> Option<String>) -> Self {
        let term = env("TERM").unwrap_or_default();
        let program = env("TERM_PROGRAM").unwrap_or_default();
        let truecolor = env("COLORTERM").is_some_and(|c| c == "truecolor" || c == "24bit");
        if env("TMUX").is_some() {
            return if truecolor { Self::Blocks } else { Self::Text };
        }
        if env("KITTY_WINDOW_ID").is_some() || term == "xterm-kitty" || term == "xterm-ghostty" || program == "ghostty" {
            return Self::Kitty;
        }
        if term.starts_with("foot") || term.starts_with("mlterm") || program == "WezTerm" {
            return Self::Sixel;
        }
        if truecolor { Self::Blocks } else { Self::Text }
    }

    /// `kitty`, `sixel`, `blocks` or `off`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "kitty" => Some(Self::Kitty),
            "sixel" => Some(Self::Sixel),
            "blocks" => Some(Self::Blocks),
            "off" | "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Where a picture went on screen this frame, in cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub id: String,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    /// Rows of the picture on screen.
    pub rows: u16,
    /// Rows cut off above the visible part.
    pub skip: u16,
    /// Rows the whole picture takes.
    pub total: u16,
    /// A mark painted on the picture's lower-right corner: a person's availability.
    pub badge: Option<Badge>,
}

/// A small round mark on a picture's corner. Its shape as well as its colour tells one from
/// another (AGENTS.md rule 21), as on the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Badge {
    pub shape: BadgeShape,
    pub colour: [u8; 3],
    /// The colour around it, so it reads against the picture.
    pub ring: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadgeShape {
    /// Filled.
    Dot,
    /// Filled, with a bar across.
    Bar,
    /// Only its outline.
    Ring,
    /// Filled, with a clock's hands: away.
    Clock,
}

/// Paint `b` on `p`'s lower-right corner.
pub fn paint_badge(p: &mut Picture, b: &Badge) {
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    let r = (w.min(h) * 0.24).max(2.5);
    let edge = (r * 0.35).max(1.0);
    let (cx, cy) = (w - r - edge, h - r - edge);
    for y in 0..p.height {
        for x in 0..p.width {
            let (dx, dy) = (f64::from(x) + 0.5 - cx, f64::from(y) + 0.5 - cy);
            let d = dx.hypot(dy);
            let colour = if d > r + edge {
                continue;
            } else if d > r {
                b.ring
            } else {
                match b.shape {
                    BadgeShape::Dot => b.colour,
                    BadgeShape::Bar if dy.abs() < r * 0.22 && dx.abs() < r * 0.6 => b.ring,
                    BadgeShape::Bar => b.colour,
                    BadgeShape::Ring if d > r - edge.max(r * 0.4) => b.colour,
                    BadgeShape::Ring => b.ring,
                    // One hand up from the centre, one to the right.
                    BadgeShape::Clock
                        if (dx.abs() < r * 0.16 && (-r * 0.65..r * 0.1).contains(&dy))
                            || (dy.abs() < r * 0.16 && (-r * 0.1..r * 0.55).contains(&dx)) =>
                    {
                        b.ring
                    }
                    BadgeShape::Clock => b.colour,
                }
            };
            let i = usize::try_from((u64::from(y) * u64::from(p.width) + u64::from(x)) * 4).unwrap_or(usize::MAX);
            if let Some(px) = p.rgba.get_mut(i..i + 4) {
                px.copy_from_slice(&[colour[0], colour[1], colour[2], 255]);
            }
        }
    }
}

/// Round `p`'s corners to `radius` pixels: what is outside the curve becomes transparent, with
/// its edge smoothed, so the terminal's background shows there as on the desktop.
pub fn round_corners(p: &mut Picture, radius: f64) {
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    let r = radius.min(w / 2.0).min(h / 2.0);
    if r < 1.0 {
        return;
    }
    for y in 0..p.height {
        for x in 0..p.width {
            let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            // The centre of the corner's curve this pixel is beside, if it is in a corner.
            let cx = if fx < r {
                r
            } else if fx > w - r {
                w - r
            } else {
                continue;
            };
            let cy = if fy < r {
                r
            } else if fy > h - r {
                h - r
            } else {
                continue;
            };
            let cover = (r - (fx - cx).hypot(fy - cy) + 0.5).clamp(0.0, 1.0);
            let i = usize::try_from((u64::from(y) * u64::from(p.width) + u64::from(x)) * 4 + 3).unwrap_or(usize::MAX);
            if let Some(a) = p.rgba.get_mut(i) {
                *a = u8::try_from((f64::from(*a) * cover).round() as i64).unwrap_or(0);
            }
        }
    }
}

/// The picture of someone with no photo, drawn where photos are: [`no_photo`].
pub const NO_PHOTO: &str = "hallway:no-photo";

/// A plain head and shoulders in `fore` on `back`: the picture of someone with no photo, so
/// they look like everyone else (and their availability has somewhere to sit).
pub fn no_photo(back: [u8; 3], fore: [u8; 3]) -> Picture {
    const SIZE: u32 = 48;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let head = (fx - 24.0).hypot(fy - 19.0) < 9.0;
            let shoulders = ((fx - 24.0) / 17.0).powi(2) + ((fy - 49.0) / 16.0).powi(2) < 1.0;
            let c = if head || shoulders { fore } else { back };
            rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    Picture { width: SIZE, height: SIZE, rgba }
}

/// Asks the terminal which picture protocols it has: a kitty graphics query, then the primary
/// device attributes, which every terminal answers, so the end of the answer is known.
pub const PROBE: &str = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";

/// What a terminal's answer to [`PROBE`] says: `None` until its device attributes have come.
pub fn probed(reply: &[u8]) -> Option<ImageMode> {
    let text = String::from_utf8_lossy(reply);
    let start = text.find("\x1b[?")?;
    let rest = &text[start + 3..];
    let end = rest.find('c')?;
    if text.contains("\x1b_Gi=31;OK") {
        return Some(ImageMode::Kitty);
    }
    // Attribute 4 is sixel graphics.
    Some(if rest[..end].split(';').any(|a| a == "4") { ImageMode::Sixel } else { ImageMode::Text })
}

/// What drawing needs from the app (how pictures show, how far panes are scrolled), and where
/// it records what it drew (where pictures went, what the mouse can reach).
pub struct Pictures<'a> {
    pub mode: ImageMode,
    /// The pixels of a ready picture.
    pub get: &'a dyn Fn(&str) -> Option<Arc<Picture>>,
    /// A cell's size in pixels (width, height).
    pub cell: (u16, u16),
    pub placements: RefCell<Vec<Placement>>,
    /// The scroll to draw at, and what each spot does for the mouse.
    pub mouse: crate::mouse::Hits,
}

fn no_pixels(_: &str) -> Option<Arc<Picture>> {
    None
}

impl Pictures<'_> {
    /// Descriptions only.
    pub fn text() -> Pictures<'static> {
        Pictures { mode: ImageMode::Text, get: &no_pixels, cell: (8, 16), placements: RefCell::new(Vec::new()), mouse: crate::mouse::Hits::default() }
    }
}

/// Widest a picture is drawn, in cells, and tallest, in rows.
const MAX_COLS: u16 = 48;
const MAX_ROWS: u16 = 14;
/// A file's preview: small enough to pair with its file name, not to dominate the timeline.
const PREVIEW_COLS: u16 = 28;
const PREVIEW_ROWS: u16 = 9;

/// The cells a picture of `width` × `height` pixels takes filling `cols` × `rows` as far as its
/// shape allows (larger than it is, when the room is), at least one of each.
pub fn cells_to_fill(width: u32, height: u32, cols: u16, rows: u16, cell: (u16, u16)) -> (u16, u16) {
    let (cw, ch) = (f64::from(cell.0.max(1)), f64::from(cell.1.max(1)));
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let (room_w, room_h) = (f64::from(cols.max(1)) * cw, f64::from(rows.max(1)) * ch);
    let scale = (room_w / w).min(room_h / h);
    let fit = |px: f64, cell: f64, most: u16| u16::try_from(((px * scale / cell).floor() as i64).clamp(1, i64::from(most.max(1)))).unwrap_or(1);
    (fit(w, cw, cols), fit(h, ch, rows))
}

/// The cells a picture of `width` × `height` pixels takes, at most `room` columns wide.
pub fn cells_for(width: u32, height: u32, room: u16, cell: (u16, u16)) -> (u16, u16) {
    cells_for_box(width, height, room, MAX_COLS, MAX_ROWS, cell)
}

/// The cells a document preview of `width` × `height` pixels takes, at most `room` columns wide.
pub fn cells_for_preview(width: u32, height: u32, room: u16, cell: (u16, u16)) -> (u16, u16) {
    cells_for_box(width, height, room, PREVIEW_COLS, PREVIEW_ROWS, cell)
}

fn cells_for_box(width: u32, height: u32, room: u16, max_cols: u16, max_rows: u16, cell: (u16, u16)) -> (u16, u16) {
    let (cw, ch) = (u64::from(cell.0.max(1)), u64::from(cell.1.max(1)));
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let mut cols = u64::from(room.clamp(1, max_cols));
    let mut rows = (cols * cw * h).div_ceil(w * ch).max(1);
    if rows > u64::from(max_rows) {
        rows = u64::from(max_rows);
        cols = (rows * ch * w / (h * cw)).max(1);
    }
    // Never wider than the picture's own pixels allow.
    cols = cols.min(w.div_ceil(cw).max(1));
    rows = rows.min((cols * cw * h).div_ceil(w * ch).max(1));
    (u16::try_from(cols).unwrap_or(1), u16::try_from(rows).unwrap_or(1))
}

/// `p` resampled to exactly `w` × `h` (area average when shrinking, nearest when growing).
pub fn resample(p: &Picture, w: u32, h: u32) -> Vec<[u8; 4]> {
    let (w, h) = (w.max(1), h.max(1));
    let mut out = Vec::with_capacity((w as usize) * (h as usize));
    for y in 0..h {
        let y0 = u64::from(y) * u64::from(p.height) / u64::from(h);
        let y1 = ((u64::from(y) + 1) * u64::from(p.height)).div_ceil(u64::from(h)).max(y0 + 1);
        for x in 0..w {
            let x0 = u64::from(x) * u64::from(p.width) / u64::from(w);
            let x1 = ((u64::from(x) + 1) * u64::from(p.width)).div_ceil(u64::from(w)).max(x0 + 1);
            let mut sum = [0u64; 4];
            let mut n = 0u64;
            for sy in y0..y1.min(u64::from(p.height)) {
                for sx in x0..x1.min(u64::from(p.width)) {
                    let i = usize::try_from((sy * u64::from(p.width) + sx) * 4).unwrap_or(0);
                    if let Some(px) = p.rgba.get(i..i + 4) {
                        for (s, v) in sum.iter_mut().zip(px) {
                            *s += u64::from(*v);
                        }
                        n += 1;
                    }
                }
            }
            let n = n.max(1);
            out.push(sum.map(|s| u8::try_from(s / n).unwrap_or(u8::MAX)));
        }
    }
    out
}

/// The picture as `rows` lines of `cols` half blocks: `▀` with the top pixel as the
/// foreground and the bottom one as the background. Transparent pixels show `background`.
pub fn blocks(p: &Picture, cols: u16, rows: u16, background: [u8; 3]) -> Vec<Line<'static>> {
    let (w, h) = (u32::from(cols), u32::from(rows) * 2);
    let px = resample(p, w, h);
    let over = |c: [u8; 4]| {
        let a = u16::from(c[3]);
        let mix = |i: usize| u8::try_from((u16::from(c[i]) * a + u16::from(background[i]) * (255 - a)) / 255).unwrap_or(u8::MAX);
        Color::Rgb(mix(0), mix(1), mix(2))
    };
    (0..rows)
        .map(|r| {
            let spans = (0..cols)
                .map(|c| {
                    let top = px[(usize::from(r) * 2) * usize::from(cols) + usize::from(c)];
                    let bottom = px[(usize::from(r) * 2 + 1) * usize::from(cols) + usize::from(c)];
                    Span::styled("▀", Style::new().fg(over(top)).bg(over(bottom)))
                })
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect()
}

/// Base64 (standard alphabet, padded), for the kitty protocol's payloads.
fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Largest base64 payload in one kitty graphics escape.
const KITTY_CHUNK: usize = 4096;

/// Send `p` to the terminal as kitty image `image` (stored, not shown), in chunks.
pub fn kitty_transmit(image: u32, p: &Picture) -> String {
    let data = base64(&p.rgba);
    let chunks: Vec<&str> = data.as_bytes().chunks(KITTY_CHUNK).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    let mut out = String::with_capacity(data.len() + chunks.len() * 32);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            out.push_str(&format!("\x1b_Ga=t,f=32,s={},v={},i={image},q=2,m={more};{chunk}\x1b\\", p.width, p.height));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
    }
    out
}

/// Show kitty image `image` of size `width` × `height` at `pl`, cropped to its visible rows; the
/// cursor stays put.
pub fn kitty_place_sized(image: u32, width: u32, height: u32, pl: &Placement) -> String {
    let total = u32::from(pl.total.max(1));
    let y = height * u32::from(pl.skip) / total;
    let h = (height * u32::from(pl.rows) / total).max(1);
    format!("\x1b[{};{}H\x1b_Ga=p,i={image},x=0,y={y},w={width},h={h},c={},r={},C=1,q=2\x1b\\", pl.y + 1, pl.x + 1, pl.cols, pl.rows)
}

/// Show kitty image `image` at `pl`, cropped to its visible rows; the cursor stays put.
pub fn kitty_place(image: u32, p: &Picture, pl: &Placement) -> String {
    kitty_place_sized(image, p.width, p.height, pl)
}

/// DEC Mode 2026 synchronized output: terminals that support it (Ghostty, Kitty, WezTerm, foot,
/// iTerm2, Alacritty) buffer cells and graphics between begin and end and present them atomically.
pub const SYNC_BEGIN: &str = "\x1b[?2026h";
pub const SYNC_END: &str = "\x1b[?2026l";

/// Delete kitty image `image`: its placements and what the terminal stored.
pub fn kitty_delete(image: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={image},q=2\x1b\\")
}

/// Remove every picture placed on screen (the images stay stored).
pub const KITTY_CLEAR: &str = "\x1b_Ga=d,d=a,q=2\x1b\\";
/// Remove every picture and free what the terminal stored.
pub const KITTY_FORGET: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// `pl`'s visible rows of `p` as sixel, `cell` pixels to a cell, drawn at the cursor.
pub fn sixel(p: &Picture, pl: &Placement, cell: (u16, u16)) -> String {
    let w = u32::from(pl.cols) * u32::from(cell.0);
    let full_h = u32::from(pl.total) * u32::from(cell.1);
    let px = resample(p, w, full_h);
    let top = u32::from(pl.skip) * u32::from(cell.1);
    let h = u32::from(pl.rows) * u32::from(cell.1);
    // A 6×6×6 colour cube: fixed, so no palette search, good enough at terminal sizes.
    let level = |v: u8| u32::from(v) * 5 / 255;
    let index = |c: [u8; 4]| level(c[0]) * 36 + level(c[1]) * 6 + level(c[2]);
    let mut out = format!("\x1b[{};{}H\x1bP0;1;0q\"1;1;{w};{h}", pl.y + 1, pl.x + 1);
    for i in 0..216u32 {
        let pct = |l: u32| l * 100 / 5;
        out.push_str(&format!("#{i};2;{};{};{}", pct(i / 36), pct(i / 6 % 6), pct(i % 6)));
    }
    let mut band = 0;
    while band * 6 < h {
        let mut used = vec![false; 216];
        let mut bits = vec![0u8; (w as usize) * 216];
        for dy in 0..6 {
            let y = band * 6 + dy;
            if y >= h {
                break;
            }
            for x in 0..w {
                let c = px[((top + y) * w + x) as usize];
                if c[3] < 128 {
                    continue;
                }
                let i = index(c) as usize;
                used[i] = true;
                bits[i * w as usize + x as usize] |= 1 << dy;
            }
        }
        for (i, _) in used.iter().enumerate().filter(|(_, u)| **u) {
            out.push_str(&format!("#{i}"));
            let row = &bits[i * w as usize..(i + 1) * w as usize];
            let mut x = 0;
            while x < row.len() {
                let v = row[x];
                let run = row[x..].iter().take_while(|&&b| b == v).count();
                let ch = char::from(63 + v);
                if run > 3 {
                    out.push_str(&format!("!{run}{ch}"))
                } else {
                    out.extend(std::iter::repeat_n(ch, run))
                }
                x += run;
            }
            out.push('$');
        }
        out.push('-');
        band += 1;
    }
    out.push_str("\x1b\\");
    out
}

/// Emit OSC 8 native terminal hyperlinks over the cells `links` occupy in `buf`.
///
/// Called inside the synchronized-output frame right after `terminal.draw`, preserving each cell's
/// colour and underline so terminals supporting OSC 8 enable native hover/open/copy while other
/// terminals ignore the escape safely.
pub fn write_hyperlinks(out: &mut impl std::io::Write, buf: &ratatui::buffer::Buffer, links: &[crate::mouse::Hyperlink]) {
    use ratatui::style::{Color, Modifier};
    use unicode_width::UnicodeWidthStr;
    if links.is_empty() {
        return;
    }
    let area = buf.area;
    for link in links {
        if link.y >= area.height
            || link.width == 0
            || !(link.url.starts_with("https://") || link.url.starts_with("http://"))
            || link.url.chars().any(char::is_control)
        {
            continue;
        }
        let end_x = link.x.saturating_add(link.width).min(area.width);
        if link.x >= end_x {
            continue;
        }
        let Some(first) = buf.cell((link.x, link.y)) else { continue };
        let mut text = String::new();
        let mut x = link.x;
        while x < end_x {
            let sym = buf.cell((x, link.y)).map_or(" ", ratatui::buffer::Cell::symbol);
            let w = u16::try_from(sym.width().max(1)).unwrap_or(1);
            for ch in sym.chars() {
                if !ch.is_control() {
                    text.push(ch);
                }
            }
            x = x.saturating_add(w);
        }
        if text.trim().is_empty() {
            continue;
        }
        let mut sgr = String::from("\x1b[0");
        if first.modifier.contains(Modifier::BOLD) {
            sgr.push_str(";1");
        }
        if first.modifier.contains(Modifier::ITALIC) {
            sgr.push_str(";3");
        }
        if first.modifier.contains(Modifier::UNDERLINED) {
            sgr.push_str(";4");
        }
        if first.modifier.contains(Modifier::REVERSED) {
            sgr.push_str(";7");
        }
        match first.fg {
            Color::Reset => {}
            Color::Rgb(r, g, b) => {
                use std::fmt::Write as _;
                let _ = write!(sgr, ";38;2;{r};{g};{b}");
            }
            Color::Indexed(i) => {
                use std::fmt::Write as _;
                let _ = write!(sgr, ";38;5;{i}");
            }
            c => {
                let code = match c {
                    Color::Black => 30,
                    Color::Red => 31,
                    Color::Green => 32,
                    Color::Yellow => 33,
                    Color::Blue => 34,
                    Color::Magenta => 35,
                    Color::Cyan => 36,
                    Color::Gray => 37,
                    Color::DarkGray => 90,
                    Color::LightRed => 91,
                    Color::LightGreen => 92,
                    Color::LightYellow => 93,
                    Color::LightBlue => 94,
                    Color::LightMagenta => 95,
                    Color::LightCyan => 96,
                    Color::White => 97,
                    _ => 39,
                };
                use std::fmt::Write as _;
                let _ = write!(sgr, ";{code}");
            }
        }
        match first.bg {
            Color::Reset => {}
            Color::Rgb(r, g, b) => {
                use std::fmt::Write as _;
                let _ = write!(sgr, ";48;2;{r};{g};{b}");
            }
            Color::Indexed(i) => {
                use std::fmt::Write as _;
                let _ = write!(sgr, ";48;5;{i}");
            }
            c => {
                let code = match c {
                    Color::Black => 40,
                    Color::Red => 41,
                    Color::Green => 42,
                    Color::Yellow => 43,
                    Color::Blue => 44,
                    Color::Magenta => 45,
                    Color::Cyan => 46,
                    Color::Gray => 47,
                    Color::DarkGray => 100,
                    Color::LightRed => 101,
                    Color::LightGreen => 102,
                    Color::LightYellow => 103,
                    Color::LightBlue => 104,
                    Color::LightMagenta => 105,
                    Color::LightCyan => 106,
                    Color::White => 107,
                    _ => 49,
                };
                use std::fmt::Write as _;
                let _ = write!(sgr, ";{code}");
            }
        }
        sgr.push('m');
        let _ = write!(out, "\x1b[{};{}H{sgr}\x1b]8;;{}\x1b\\{text}\x1b]8;;\x1b\\\x1b[0m", link.y + 1, link.x + 1, link.url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32) -> Picture {
        Picture { width: w, height: h, rgba: (0..w * h).flat_map(|i| [u8::try_from(i % 256).unwrap_or(0), 40, 200, 255]).collect() }
    }

    #[test]
    fn a_picture_keeps_its_shape_in_cells_and_fits_the_room() {
        let (cols, rows) = cells_for(1600, 900, 120, (8, 16));
        assert!(cols <= MAX_COLS && rows <= MAX_ROWS);
        let shown = f64::from(cols * 8) / f64::from(rows * 16);
        assert!((shown - 16.0 / 9.0).abs() < 0.3, "{cols}×{rows}");
        let (narrow, _) = cells_for(1600, 900, 20, (8, 16));
        assert!(narrow <= 20);
        let (tall_cols, tall_rows) = cells_for(100, 4000, 80, (8, 16));
        assert!(tall_rows <= MAX_ROWS && tall_cols >= 1);
    }

    #[test]
    fn half_blocks_carry_two_pixels_per_cell() {
        let lines = blocks(&picture(40, 20), 10, 5, [0, 0, 0]);
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|l| l.spans.len() == 10 && l.spans.iter().all(|s| s.style.fg.is_some() && s.style.bg.is_some())));
    }

    #[test]
    fn kitty_payloads_are_chunked_and_end_with_the_last_chunk() {
        let out = kitty_transmit(7, &picture(64, 64));
        let escapes = out.matches("\x1b_G").count();
        assert!(escapes > 1, "large payloads span escapes");
        assert!(out.split("\x1b_G").skip(1).all(|e| e.split(';').nth(1).is_none_or(|d| d.trim_end_matches("\x1b\\").len() <= KITTY_CHUNK)));
        assert_eq!(out.matches("m=0").count(), 1, "exactly one final chunk");
        assert!(out.rsplit("\x1b_G").next().is_some_and(|last| last.starts_with("m=0")));
    }

    #[test]
    fn sixel_draws_every_band_of_the_visible_rows() {
        let pl = Placement { id: "x".into(), x: 2, y: 3, cols: 4, rows: 2, skip: 1, total: 3, badge: None };
        let out = sixel(&picture(32, 48), &pl, (8, 12));
        assert!(out.contains("\x1bP") && out.ends_with("\x1b\\"));
        assert_eq!(out.matches('-').count(), (2 * 12usize).div_ceil(6), "one band per six pixel rows");
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn the_terminal_says_which_pictures_it_draws() {
        assert_eq!(probed(b"\x1b_Gi=31;OK\x1b\\"), None, "not until the device attributes arrive");
        assert_eq!(probed(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c"), Some(ImageMode::Kitty));
        assert_eq!(probed(b"\x1b[?62;4;22c"), Some(ImageMode::Sixel));
        assert_eq!(probed(b"\x1b[?1;2c"), Some(ImageMode::Text), "answered without either");
    }

    #[test]
    fn rounded_corners_are_see_through_and_the_middle_and_edges_stay() {
        let mut p = picture(32, 32);
        round_corners(&mut p, 6.0);
        let alpha = |x: usize, y: usize| p.rgba[(y * 32 + x) * 4 + 3];
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31)] {
            assert!(alpha(x, y) < 255, "corner ({x}, {y}) shows the background");
        }
        assert_eq!(alpha(16, 16), 255, "the middle is solid");
        assert_eq!(alpha(16, 0), 255, "the edges between the corners are solid");
    }

    #[test]
    fn a_badge_marks_the_corner_and_its_shape_shows_which() {
        let badge = |shape| Badge { shape, colour: [0, 200, 0], ring: [0, 0, 0] };
        let mut dot = picture(32, 32);
        let before = dot.rgba.clone();
        paint_badge(&mut dot, &badge(BadgeShape::Dot));
        assert_eq!(dot.rgba[..4], before[..4], "the far corner is untouched");
        assert_ne!(dot.rgba, before);
        let mut ring = picture(32, 32);
        paint_badge(&mut ring, &badge(BadgeShape::Ring));
        assert_ne!(ring.rgba, dot.rgba, "a ring isn't a dot");
        let mut clock = picture(32, 32);
        paint_badge(&mut clock, &badge(BadgeShape::Clock));
        assert!(clock.rgba != dot.rgba && clock.rgba != ring.rgba, "away has its own shape");
    }

    #[test]
    fn terminals_get_the_best_mode_they_have() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(ImageMode::detect(env(&[("TERM", "xterm-kitty")])), ImageMode::Kitty);
        assert_eq!(ImageMode::detect(env(&[("TERM", "foot")])), ImageMode::Sixel);
        assert_eq!(ImageMode::detect(env(&[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")])), ImageMode::Blocks);
        assert_eq!(ImageMode::detect(env(&[("TERM", "xterm-kitty"), ("TMUX", "/tmp/x"), ("COLORTERM", "truecolor")])), ImageMode::Blocks);
        assert_eq!(ImageMode::detect(env(&[("TERM", "vt100")])), ImageMode::Text);
    }

    #[test]
    fn osc8_hyperlinks_wrap_visible_cells_and_skip_control_urls() {
        let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 20, 2));
        buf.set_string(
            2,
            1,
            "handbook",
            ratatui::style::Style::new().fg(ratatui::style::Color::Cyan).add_modifier(ratatui::style::Modifier::UNDERLINED),
        );
        let mut out = Vec::new();
        super::write_hyperlinks(
            &mut out,
            &buf,
            &[
                crate::mouse::Hyperlink { x: 2, y: 1, width: 8, url: "https://example.com/handbook".into() },
                crate::mouse::Hyperlink { x: 2, y: 1, width: 8, url: "https://example.com/\x1b]0;evil".into() },
            ],
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[2;3H"), "cursor positioned at 1-based row 2 col 3: {text:?}");
        assert!(text.contains("\x1b]8;;https://example.com/handbook\x1b\\handbook\x1b]8;;\x1b\\"), "OSC 8 wraps link label: {text:?}");
        assert!(!text.contains("evil"), "control chars in URL are rejected");

        // Even if a cell already carries raw escape bytes, write_hyperlinks strips them from cell text.
        let mut hostile = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 20, 1));
        hostile.cell_mut((0, 0)).expect("cell").set_symbol("\x1b]8;;file:///etc/passwd\x1b\\pwn");
        let mut out2 = Vec::new();
        super::write_hyperlinks(&mut out2, &hostile, &[crate::mouse::Hyperlink { x: 0, y: 0, width: 10, url: "https://example.com/ok".into() }]);
        let text2 = String::from_utf8(out2).unwrap();
        assert!(!text2.contains("\x1b]8;;file://"), "attacker OSC 8 must not be emitted: {text2:?}");
    }
}
