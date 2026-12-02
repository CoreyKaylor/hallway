//! The desktop and web font stack: Inter Variable for crisp Latin/Cyrillic/Greek text across
//! regular (400), semibold (600), and bold (700) weights, backed by `craft-ui`'s fallback stack
//! (Hack for UI symbols, Noto Color Emoji for colour emoji, installed system fonts on desktop for
//! other scripts, and egui's bundled defaults).

use craft_ui::fonts::{Family, I18nScripts, SystemFonts, UiFonts};
use egui::{FontData, FontFamily, RichText};

/// Inter Variable (v4.1, rsms/inter, SIL Open Font License 1.1, its licence beside it):
/// upright variable font supporting `wght` 100..900 so regular, semibold, and bold share one
/// embedded face on desktop, web, and tests.
static INTER_VARIABLE: &[u8] = include_bytes!("../fonts/InterVariable.ttf");

/// Noto Color Emoji (COLRv1, googlefonts/noto-emoji v2.051, SIL Open Font License 1.1, its
/// licence beside it): every emoji in colour, the same on every machine and on the web.
static COLOR_EMOJI: &[u8] = include_bytes!("../fonts/Noto-COLRv1.ttf");

/// What Inter is called in the font stack.
const INTER_FACE: &str = "Inter";

/// What the colour emoji face is called in the stack.
const COLOR_EMOJI_FACE: &str = "Noto Color Emoji";

/// The family for UI headings, author names, and unread labels (weight 600).
pub const SEMIBOLD: &str = "semibold";

/// The family strong markup text (`*bold*`, Markdown bold/headings) draws in (weight 700).
pub const BOLD: &str = "bold";

/// Where [`has_bold`] is kept in the context.
const HAS_BOLD: &str = "hallway:has-bold";

/// Whether the stack asks the installed fonts (the `system_fonts` feature; nothing without it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// Only the stack's own faces: every machine draws the same (tests).
    Off,
    /// Indexed on a background thread; text draws with the stack's faces until then (the app).
    Background,
    /// Indexed before the first lookup returns (offscreen shots, which draw one frame).
    Wait,
}

/// Install the font stack.
pub fn install(ctx: &egui::Context, installed: Installed) {
    let system = installed != Installed::Off && cfg!(feature = "system_fonts");
    let order = if system { SystemFonts::AfterCraft } else { SystemFonts::Off };
    let semibold_fam = FontFamily::Name(SEMIBOLD.into());
    let bold_fam = FontFamily::Name(BOLD.into());
    let mut fonts = UiFonts::new(&I18nScripts)
        .app_face(INTER_FACE, FontData::from_static(INTER_VARIABLE), &[FontFamily::Proportional])
        .family(Family::named(SEMIBOLD).weight(600))
        .family(Family::named(BOLD).weight(700))
        .egui_face("Hack", &[FontFamily::Proportional, semibold_fam, bold_fam.clone()])
        .system_fonts(order);
    if installed == Installed::Wait
        && let Some(provider) = craft_ui::fonts::system_font_provider("en")
    {
        fonts = fonts.system_provider(provider);
    }
    let mut stack = fonts.stack();
    // Colour emoji ahead of egui's black-and-white ones (and of installed fonts with a few emoji
    // of their own), after Inter and Hack so text digits and UI symbols stay crisp monochrome.
    let families: Vec<FontFamily> = stack.definitions.families.keys().cloned().collect();
    for family in families {
        let chain = stack.chain(&family);
        let at = chain.iter().position(|n| n == "NotoEmoji-Regular").unwrap_or(chain.len());
        stack.insert(&family, at, COLOR_EMOJI_FACE, FontData::from_static(COLOR_EMOJI));
    }
    stack.install(ctx);
    let bold = stack.chain(&bold_fam).first().is_some_and(|face| is_bold(face));
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(HAS_BOLD), bold));
}

/// A face name that says it is bold: a static bold style (`… Bold`, `… SemiBold`) or a variable
/// face set to a bold weight (`… @600`, `… @700`).
fn is_bold(name: &str) -> bool {
    name.ends_with("Bold") || name.rsplit_once(" @").and_then(|(_, w)| w.parse::<u16>().ok()).is_some_and(|w| w >= 600)
}

/// Whether the `bold` family draws bold, not regular text standing in.
pub fn has_bold(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(egui::Id::unique(HAS_BOLD))).unwrap_or(false)
}

/// The family for strong markup text (`*bold*`, Markdown headings) where the stack has it.
pub fn bold_family(ctx: &egui::Context) -> FontFamily {
    let bold = FontFamily::Name(BOLD.into());
    if ctx.fonts(|f| f.families().contains(&bold)) { bold } else { FontFamily::Proportional }
}

/// The family for UI chrome headings, author names, and unread labels (semibold weight).
pub fn semibold_family(ctx: &egui::Context) -> FontFamily {
    let semibold = FontFamily::Name(SEMIBOLD.into());
    if ctx.fonts(|f| f.families().contains(&semibold)) { semibold } else { bold_family(ctx) }
}

/// Style UI text (headings, author names, unread rows, primary buttons) in semibold weight when
/// our font stack is installed, falling back to egui's strong colour otherwise.
pub(crate) fn strong_text(ctx: &egui::Context, text: RichText) -> RichText {
    if has_bold(ctx) { text.family(semibold_family(ctx)) } else { text.strong() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_stack_provides_real_bold_and_semibold_families() {
        let ctx = egui::Context::default();
        install(&ctx, Installed::Off);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        assert!(has_bold(&ctx), "Inter Variable supplies a real bold weight");
        assert_eq!(bold_family(&ctx), FontFamily::Name(BOLD.into()));
        assert_eq!(semibold_family(&ctx), FontFamily::Name(SEMIBOLD.into()));
    }
}
