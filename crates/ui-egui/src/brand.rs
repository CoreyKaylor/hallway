//! Hallway's original layered-portals app icon (`docs/assets/logo.svg`, authored for this project).
//!
//! Rendered directly from the same geometric primitives and gradients so desktop window/Dock icons
//! and the sidebar brand mark share one sharp source without extra image-decoding dependencies.

use std::f32::consts::{FRAC_PI_2, PI};

use egui::{ColorImage, IconData, Id, Image, Role, Sense, TextureHandle, TextureOptions, Ui, WidgetInfo, vec2};
use hallway_notify::IconBadge;

const BRAND_TEXTURE_KEY: &str = "hallway-brand-icon-tex";
const BADGE_RING_RGB: [f32; 3] = [16.0, 21.0, 24.0];
const BADGE_TOP_RGB: [f32; 3] = [232.0, 58.0, 48.0];
const BADGE_BOT_RGB: [f32; 3] = [196.0, 34.0, 28.0];
const BADGE_TEXT_RGB: [f32; 3] = [255.0, 255.0, 255.0];

/// Hallway's 256×256 RGBA desktop application icon for [`egui::ViewportBuilder::with_icon`].
pub fn app_icon() -> IconData {
    app_icon_with_badge(IconBadge::None)
}

/// Hallway's 256×256 RGBA desktop application icon with an unread badge overlay (`None` for the
/// plain icon, `Dot` for non-mention unreads, or `Count(n)` rendered as `1`..`99` / `99+`).
pub fn app_icon_with_badge(badge: IconBadge) -> IconData {
    let size = 256;
    IconData { rgba: render_rgba(size, badge), width: size, height: size }
}

/// Draw Hallway's app icon at `size × size` points (cached once per `egui::Context` at 64×64 for
/// crisp Retina rendering).
pub(crate) fn paint_brand_icon(ui: &mut Ui, size: f32) {
    let key = Id::unique(BRAND_TEXTURE_KEY);
    let tex = if let Some(t) = ui.ctx().data(|d| d.get_temp::<TextureHandle>(key)) {
        t
    } else {
        let px = 64;
        let image = ColorImage::from_rgba_unmultiplied([px as usize, px as usize], &render_rgba(px, IconBadge::None));
        let handle = ui.ctx().load_texture("hallway-brand-icon", image, TextureOptions::LINEAR);
        ui.ctx().data_mut(|d| d.insert_temp(key, handle.clone()));
        handle
    };
    let r = ui.add(Image::new((tex.id(), vec2(size, size))).sense(Sense::hover()));
    r.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Hallway icon"));
}

/// Precomputed layout for a notification badge overlay in the 256×256 icon coordinate space.
struct BadgeLayout {
    cx: f32,
    cy: f32,
    hx: f32,
    hy: f32,
    ring_pad: f32,
    glyphs: [Option<(char, f32)>; 3],
    glyph_scale: f32,
    stroke_r: f32,
}

impl BadgeLayout {
    fn from_badge(badge: IconBadge) -> Option<Self> {
        match badge {
            IconBadge::None => None,
            IconBadge::Dot => {
                Some(Self { cx: 204.0, cy: 52.0, hx: 28.0, hy: 28.0, ring_pad: 9.0, glyphs: [None; 3], glyph_scale: 1.0, stroke_r: 0.0 })
            }
            IconBadge::Count(_) => {
                let label = badge.count_label()?;
                let mut chars = label.chars();
                let hy = 50.0;
                let cy = 58.0;
                let ring_pad = 7.0;
                match (chars.next(), chars.next(), chars.next()) {
                    (Some(c0), None, None) => {
                        let hx = 50.0;
                        let cx = 248.0 - hx;
                        Some(Self { cx, cy, hx, hy, ring_pad, glyphs: [Some((c0, cx)), None, None], glyph_scale: 1.0, stroke_r: 5.2 })
                    }
                    (Some(c0), Some(c1), None) => {
                        let hx = 65.0;
                        let cx = 248.0 - hx;
                        Some(Self {
                            cx,
                            cy,
                            hx,
                            hy,
                            ring_pad,
                            glyphs: [Some((c0, cx - 19.5)), Some((c1, cx + 19.5)), None],
                            glyph_scale: 0.90,
                            stroke_r: 4.8,
                        })
                    }
                    (Some(c0), Some(c1), Some(c2)) => {
                        let hx = 78.0;
                        let cx = 248.0 - hx;
                        Some(Self {
                            cx,
                            cy,
                            hx,
                            hy,
                            ring_pad,
                            glyphs: [Some((c0, cx - 33.5)), Some((c1, cx + 0.5)), Some((c2, cx + 34.0))],
                            glyph_scale: 0.80,
                            stroke_r: 4.4,
                        })
                    }
                    _ => None,
                }
            }
        }
    }
}

/// Render `docs/assets/logo.svg` into an `size × size` straight-RGBA pixel buffer, optionally with
/// a top-right unread badge overlay.
pub(crate) fn render_rgba(size: u32, badge: IconBadge) -> Vec<u8> {
    let n = size as usize;
    let mut out = vec![0u8; n * n * 4];
    let scale = 256.0 / (size as f32);
    // Slight supersample margin keeps arch strokes smooth at small sidebar sizes.
    let aa = scale.max(1.0);
    let overlay = BadgeLayout::from_badge(badge);

    for iy in 0..n {
        let py = (iy as f32 + 0.5) * scale;
        for ix in 0..n {
            let px = (ix as f32 + 0.5) * scale;
            let mut acc = [0.0f32; 4];

            // 1. Rounded square tile: x=12..244, y=12..244, rx=54.
            let sd_tile = sd_round_rect(px - 128.0, py - 128.0, 116.0, 116.0, 54.0);
            let bg_t = (((px - 12.0) + (py - 12.0)) / 464.0).clamp(0.0, 1.0);
            let bg = lerp_rgb([25.0, 35.0, 40.0], [16.0, 21.0, 24.0], bg_t);
            over(&mut acc, bg, cov(sd_tile, aa));

            // Tile border: 3px stroke in #293840.
            let sd_border = sd_tile.abs() - 1.5;
            over(&mut acc, [41.0, 56.0, 64.0], cov(sd_border, aa));

            // 2. Outer portal arch: center (128, 120), r=72, width=16, bottom=198.
            let sd_outer = sd_arch_stroke(px, py, 120.0, 72.0, 8.0, 198.0);
            let t_outer = ((py - 48.0) / 150.0).clamp(0.0, 1.0);
            let c_outer = lerp_rgb([45.0, 123.0, 130.0], [20.0, 61.0, 66.0], t_outer);
            over(&mut acc, c_outer, cov(sd_outer, aa));

            // 3. Mid portal arch: center (128, 128), r=46, width=15, bottom=198.
            let sd_mid = sd_arch_stroke(px, py, 128.0, 46.0, 7.5, 198.0);
            let t_mid = ((py - 82.0) / 116.0).clamp(0.0, 1.0);
            let c_mid = lerp_rgb([109.0, 218.0, 218.0], [40.0, 148.0, 153.0], t_mid);
            over(&mut acc, c_mid, cov(sd_mid, aa));

            // 4. Inner sunlit doorway: center (128, 136), r=21, bottom=198.
            let sd_inner = sd_arch_fill(px, py, 136.0, 21.0, 198.0);
            let t_inner = ((py - 115.0) / 83.0).clamp(0.0, 1.0);
            let c_inner = lerp_rgb([252.0, 224.0, 155.0], [229.0, 169.0, 66.0], t_inner);
            over(&mut acc, c_inner, cov(sd_inner, aa));

            // 5. Base threshold line: (46, 199) to (210, 199), width=4, round caps.
            let sd_floor = (px - px.clamp(46.0, 210.0)).hypot(py - 199.0) - 2.0;
            over(&mut acc, [49.0, 73.0, 80.0], cov(sd_floor, aa));

            // 6. Optional top-right unread badge (dot or count pill).
            if let Some(b) = &overlay {
                overlay_badge(&mut acc, px, py, aa, b);
            }

            let idx = (iy * n + ix) * 4;
            if acc[3] > 1e-4 {
                out[idx] = (acc[0] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (acc[1] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (acc[2] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = (acc[3] * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn overlay_badge(acc: &mut [f32; 4], px: f32, py: f32, aa: f32, b: &BadgeLayout) {
    let dx = px - b.cx;
    let dy = py - b.cy;
    if dx.abs() > b.hx + b.ring_pad + aa || dy.abs() > b.hy + b.ring_pad + aa {
        return;
    }
    let sd_ring = sd_round_rect(dx, dy, b.hx + b.ring_pad, b.hy + b.ring_pad, b.hy + b.ring_pad);
    over(acc, BADGE_RING_RGB, cov(sd_ring, aa));

    let sd_fill = sd_round_rect(dx, dy, b.hx, b.hy, b.hy);
    let t = ((py - (b.cy - b.hy)) / (2.0 * b.hy)).clamp(0.0, 1.0);
    over(acc, lerp_rgb(BADGE_TOP_RGB, BADGE_BOT_RGB, t), cov(sd_fill, aa));

    if b.stroke_r > 0.0 {
        let mut d_glyph = f32::INFINITY;
        for (ch, gx) in b.glyphs.into_iter().flatten() {
            let lx = (px - gx) / b.glyph_scale;
            let ly = (py - b.cy) / b.glyph_scale;
            let d = glyph_dist(ch, lx, ly) * b.glyph_scale;
            d_glyph = d_glyph.min(d);
        }
        over(acc, BADGE_TEXT_RGB, cov(d_glyph - b.stroke_r, aa));
    }
}

/// Unsigned distance to the centerline of a geometric sans-serif badge glyph (`0`..=`9`, `+`) in
/// local coordinates roughly `[-14, 14] × [-24, 24]`.
fn glyph_dist(ch: char, x: f32, y: f32) -> f32 {
    let p = [x, y];
    match ch {
        '0' => sd_round_rect(x, y, 13.0, 23.5, 12.5).abs(),
        '1' => {
            sd_segment(p, [1.0, -23.5], [1.0, 23.5]).min(sd_segment(p, [1.0, -23.5], [-9.5, -14.5])).min(sd_segment(p, [-9.5, 23.5], [11.5, 23.5]))
        }
        '2' => {
            sd_arc(p, [0.0, -11.0], 12.5, -PI, 0.25).min(sd_segment(p, [12.11, -7.91], [-12.5, 23.5])).min(sd_segment(p, [-12.5, 23.5], [13.0, 23.5]))
        }
        '3' => sd_arc(p, [-1.0, -11.75], 11.75, -2.55, FRAC_PI_2).min(sd_arc(p, [-1.0, 11.75], 11.75, -FRAC_PI_2, 2.55)),
        '4' => sd_segment(p, [6.5, -23.5], [-13.5, 7.0]).min(sd_segment(p, [-13.5, 7.0], [13.5, 7.0])).min(sd_segment(p, [6.5, -23.5], [6.5, 23.5])),
        '5' => sd_segment(p, [11.5, -23.5], [-9.5, -23.5])
            .min(sd_segment(p, [-9.5, -23.5], [-10.5, -3.5]))
            .min(sd_segment(p, [-10.5, -3.5], [-1.0, -3.5]))
            .min(sd_arc(p, [-1.0, 10.0], 13.5, -FRAC_PI_2, 2.50)),
        '6' => (x.hypot(y - 10.0) - 13.5).abs().min(sd_segment(p, [-12.5, 4.5], [-2.0, -16.5])).min(sd_segment(p, [-2.0, -16.5], [5.5, -23.5])),
        '7' => sd_segment(p, [-12.5, -23.5], [12.5, -23.5]).min(sd_segment(p, [12.5, -23.5], [-5.0, 23.5])),
        '8' => (x.hypot(y + 12.0) - 11.5).abs().min((x.hypot(y - 11.0) - 12.5).abs()),
        '9' => glyph_dist('6', -x, -y),
        '+' => sd_segment(p, [-10.5, 0.0], [10.5, 0.0]).min(sd_segment(p, [0.0, -10.5], [0.0, 10.5])),
        _ => f32::INFINITY,
    }
}

/// Unsigned distance from `p` to the line segment `a..=b`.
fn sd_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let pax = p[0] - a[0];
    let pay = p[1] - a[1];
    let bax = b[0] - a[0];
    let bay = b[1] - a[1];
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 { ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0) } else { 0.0 };
    (pax - bax * h).hypot(pay - bay * h)
}

/// Unsigned distance from `p` to a circular arc around `c` with radius `r` spanning `[a0, a1]`.
fn sd_arc(p: [f32; 2], c: [f32; 2], r: f32, a0: f32, a1: f32) -> f32 {
    let mid = 0.5 * (a0 + a1);
    let half_span = 0.5 * (a1 - a0).abs();
    let dx = p[0] - c[0];
    let dy = p[1] - c[1];
    let (ms, mc) = mid.sin_cos();
    let rx = dx * mc + dy * ms;
    let ry = (-dx * ms + dy * mc).abs();
    let (ss, sc) = half_span.sin_cos();
    if ry * sc > rx * ss { (rx - r * sc).hypot(ry - r * ss) } else { (rx.hypot(ry) - r).abs() }
}

fn sd_round_rect(dx: f32, dy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = dx.abs() - (hx - r);
    let qy = dy.abs() - (hy - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn sd_arch_fill(px: f32, py: f32, cy: f32, r: f32, bottom: f32) -> f32 {
    let d_disk = (px - 128.0).hypot(py - cy) - r;
    let rx = (px - 128.0).abs() - r;
    let mid_y = 0.5 * (cy + bottom);
    let half_h = 0.5 * (bottom - cy);
    let ry = (py - mid_y).abs() - half_h;
    let d_rect = rx.max(0.0).hypot(ry.max(0.0)) + rx.max(ry).min(0.0);
    d_disk.min(d_rect)
}

fn sd_arch_stroke(px: f32, py: f32, cy: f32, r: f32, hw: f32, bottom: f32) -> f32 {
    let d_outer = sd_arch_fill(px, py, cy, r + hw, bottom);
    // Extend inner cut past `bottom` so the arch legs end with flat butt caps at `py == bottom`.
    let d_inner = sd_arch_fill(px, py, cy, (r - hw).max(0.0), bottom + hw + 10.0);
    d_outer.max(-d_inner)
}

fn cov(sd: f32, aa: f32) -> f32 {
    (0.5 - sd / aa).clamp(0.0, 1.0)
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Premultiplied source-over compositing.
fn over(dst: &mut [f32; 4], rgb: [f32; 3], alpha: f32) {
    if alpha <= 0.0 {
        return;
    }
    let inv = 1.0 - alpha;
    dst[0] = rgb[0] * alpha + dst[0] * inv;
    dst[1] = rgb[1] * alpha + dst[1] * inv;
    dst[2] = rgb[2] * alpha + dst[2] * inv;
    dst[3] = alpha + dst[3] * inv;
}

#[cfg(test)]
mod tests {
    use hallway_notify::IconBadge;

    use super::{app_icon, app_icon_with_badge};

    fn badge_pixel_stats(rgba: &[u8]) -> (usize, usize, u32) {
        let mut red = 0usize;
        let mut white = 0usize;
        let mut min_red_x = 256u32;
        for y in 0..120u32 {
            for x in 60..256u32 {
                let i = ((y * 256 + x) * 4) as usize;
                let (r, g, b, a) = (rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]);
                if a > 200 && r > 170 && g < 90 && b < 90 {
                    red += 1;
                    min_red_x = min_red_x.min(x);
                }
                if a > 200 && r > 230 && g > 230 && b > 230 {
                    white += 1;
                }
            }
        }
        (red, white, min_red_x)
    }

    #[test]
    fn app_icon_has_expected_dimensions_transparent_corners_and_warm_portal_center() {
        let icon = app_icon();
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        // Outer corner is transparent (rounded tile inset).
        assert_eq!(icon.rgba[3], 0, "top-left corner is transparent");
        // Sunlit amber doorway near (128, 160) is warm and opaque.
        let center = (160 * 256 + 128) * 4;
        assert_eq!(icon.rgba[center + 3], 255);
        assert!(icon.rgba[center] > icon.rgba[center + 2], "inner portal is warm amber (R > B)");
    }

    #[test]
    fn badged_app_icons_render_dot_and_growing_numbered_pills() {
        let plain = app_icon();
        assert_eq!(app_icon_with_badge(IconBadge::None).rgba, plain.rgba);
        assert_eq!(app_icon_with_badge(IconBadge::Count(0)).rgba, plain.rgba);

        let (plain_red, plain_white, _) = badge_pixel_stats(&plain.rgba);
        assert_eq!(plain_red, 0, "plain icon has no red badge pixels");
        assert_eq!(plain_white, 0, "plain icon has no white numeral pixels");

        let dot = app_icon_with_badge(IconBadge::Dot);
        let (dot_red, dot_white, _) = badge_pixel_stats(&dot.rgba);
        assert!(dot_red > 500, "dot badge paints a visible red circle: {dot_red}");
        assert_eq!(dot_white, 0, "dot badge paints no numeral text");

        let one = app_icon_with_badge(IconBadge::Count(3));
        let (one_red, one_white, one_min_x) = badge_pixel_stats(&one.rgba);
        assert!(one_red > dot_red, "numbered badge is larger than subtle unread dot");
        assert!(one_white > 100, "single-digit badge paints crisp white glyph pixels: {one_white}");

        let two = app_icon_with_badge(IconBadge::Count(42));
        let (two_red, two_white, two_min_x) = badge_pixel_stats(&two.rgba);
        assert!(two_min_x < one_min_x, "two-digit pill extends wider left than single digit");
        assert!(two_red > one_red && two_white > one_white);

        let overflow = app_icon_with_badge(IconBadge::Count(120));
        let (_, over_white, over_min_x) = badge_pixel_stats(&overflow.rgba);
        assert!(over_min_x < two_min_x, "99+ pill extends wider left than two digits");
        assert!(over_white > two_white);

        // Every numeral glyph 0..=9 renders visible white strokes.
        for n in 1..=10 {
            let icon = app_icon_with_badge(IconBadge::Count(n));
            let (_, white, _) = badge_pixel_stats(&icon.rgba);
            assert!(white > 100, "badge count {n} draws visible white numeral pixels: {white}");
        }
        // Center warm doorway stays unobstructed even under the widest 99+ pill.
        let center = (160 * 256 + 128) * 4;
        assert_eq!(&overflow.rgba[center..center + 4], &plain.rgba[center..center + 4]);
    }
}
