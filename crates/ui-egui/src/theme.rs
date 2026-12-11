//! Colour tokens. Every colour the desktop draws comes from here; light and dark are both checked
//! for WCAG contrast (text 4.5:1, control boundaries 3:1).

use egui::Color32;
use hallway_engine::appearance::{self, PALETTES, Palette};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub dark: bool,
    /// The timeline and the thread.
    pub surface: Color32,
    /// The sidebar.
    pub sidebar: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    /// Text drawn on `accent`.
    pub on_accent: Color32,
    pub mention: Color32,
    pub mention_bg: Color32,
    pub new_line: Color32,
    pub error: Color32,
    pub selection: Color32,
    /// Boundaries of controls (the composer, chips).
    pub control_border: Color32,
    /// Lines between regions; decorative.
    pub rule: Color32,
    pub chip: Color32,
    pub chip_mine: Color32,
    pub available: Color32,
}

impl Theme {
    /// Our light theme.
    pub fn light() -> Self {
        Self::from_palette(&PALETTES[0])
    }

    /// Our dark theme.
    pub fn dark() -> Self {
        Self::from_palette(&PALETTES[1])
    }

    /// The theme for a palette. Surfaces take the palette's colours as they are; a text colour
    /// that would be hard to read on a surface it sits on is moved toward black or white until it
    /// reads (text 4.5:1, control boundaries 3:1), so every theme passes the same contrast tests.
    pub fn from_palette(p: &Palette) -> Self {
        let rgb = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        let surface = rgb(p.surface);
        let sidebar = rgb(p.sidebar);
        let accent_raw = rgb(p.accent);
        let selection = mix(surface, accent_raw, if p.dark { 0.22 } else { 0.16 });
        let chip = rgb(p.raised);
        let chip_mine = mix(surface, accent_raw, if p.dark { 0.28 } else { 0.2 });
        let mention_bg = mix(surface, rgb(p.mention), if p.dark { 0.16 } else { 0.18 });
        let backs = [surface, sidebar, selection, chip, chip_mine];
        let text = readable(rgb(p.text), &backs, 4.5);
        let muted = readable(rgb(p.muted), &backs, 4.5);
        let accent = readable(accent_raw, &[surface, sidebar], 4.5);
        let on_accent = if contrast(Color32::BLACK, accent) >= contrast(Color32::WHITE, accent) { Color32::BLACK } else { Color32::WHITE };
        let error = readable(rgb(p.error), &[surface], 4.5);
        Theme {
            dark: p.dark,
            surface,
            sidebar,
            text,
            muted,
            accent,
            on_accent,
            mention: readable(rgb(p.mention), &[mention_bg], 4.5),
            mention_bg,
            new_line: error,
            error,
            selection,
            control_border: readable(mix(muted, surface, 0.3), &[surface], 3.0),
            rule: mix(surface, text, 0.12),
            chip,
            chip_mine,
            available: readable(rgb(p.success), &[surface], 4.5),
        }
    }

    /// egui's own widgets in these colours.
    pub fn apply(&self, ctx: &egui::Context) {
        self.apply_with_preference(ctx, if self.dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
    }

    /// egui's own widgets in these colours, keeping egui's `ThemePreference` (and native window
    /// titlebar sync) aligned with `pref`, and populating both dark and light style slots so a
    /// late OS `system_theme()` update never flashes unstyled defaults.
    pub(crate) fn apply_with_preference(&self, ctx: &egui::Context, pref: egui::ThemePreference) {
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = self.surface;
        v.window_fill = self.surface;
        v.extreme_bg_color = self.surface;
        v.override_text_color = Some(self.text);
        v.selection.bg_fill = self.selection;
        v.hyperlink_color = self.accent;
        // Widget states through craft-ui's shared mechanism, from these tokens.
        craft_ui::theme::WidgetPalette {
            noninteractive: self.surface,
            inactive: self.chip,
            hovered: self.selection,
            active: self.chip_mine,
            open: self.selection,
        }
        .apply_to(&mut v.widgets, egui::CornerRadius::same(4), egui::Stroke::new(1.0, self.text));
        v.widgets.noninteractive.bg_stroke.color = self.rule;
        // Control boundaries keep 3:1 against the surface (the composer, buttons).
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, self.control_border);
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, self.accent);
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0, self.accent);
        ctx.set_theme(pref);
        ctx.set_visuals_of(egui::Theme::Dark, v.clone());
        ctx.set_visuals_of(egui::Theme::Light, v);
    }
}

fn rgb(c: Color32) -> [u8; 3] {
    [c.r(), c.g(), c.b()]
}

fn color(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// `a` moved toward `b` by `t` (0 to 1).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    color(appearance::mix(rgb(a), rgb(b), t))
}

fn readable(fg: Color32, backs: &[Color32], ratio: f32) -> Color32 {
    let backs: Vec<[u8; 3]> = backs.iter().map(|b| rgb(*b)).collect();
    color(appearance::readable(rgb(fg), &backs, ratio))
}

/// WCAG 2 contrast ratio of two opaque colours.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    appearance::contrast(rgb(a), rgb(b))
}

#[cfg(test)]
mod tests {
    use super::{Theme, contrast};

    #[test]
    fn every_text_token_is_readable_on_every_surface_it_sits_on() {
        for t in hallway_engine::appearance::PALETTES.iter().map(Theme::from_palette) {
            for bg in [t.surface, t.sidebar, t.selection, t.chip, t.chip_mine] {
                for fg in [t.text, t.muted] {
                    assert!(contrast(fg, bg) >= 4.5, "{fg:?} on {bg:?} in dark={}: {:.2}", t.dark, contrast(fg, bg));
                }
            }
            for fg in [t.accent, t.new_line, t.error, t.available] {
                assert!(contrast(fg, t.surface) >= 4.5, "{fg:?} on surface, dark={}", t.dark);
            }
            assert!(contrast(t.mention, t.mention_bg) >= 4.5);
            assert!(contrast(t.on_accent, t.accent) >= 4.5);
            assert!(contrast(t.control_border, t.surface) >= 3.0, "control boundaries, dark={}", t.dark);
        }
    }
}
