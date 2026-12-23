//! Welcome / Sign-In screen and the tabbed Settings modal (`settings.open`).
//!
//! All state mutations go out as engine commands in [`Actions`] (AGENTS.md rule 14); all colours
//! come from [`Theme`] tokens; all icons are pure vectors so bundled-font glyph tests stay clean.

use egui::{Align, Color32, Frame, Id, Layout, Margin, RichText, Role, ScrollArea, Sense, Stroke, Ui, WidgetInfo, vec2};
use hallway_engine::{AccountMode, AccountProfileState, SettingsTab, SettingsView, View};
use serde_json::json;

use crate::Theme;
use crate::draw::Actions;

const BODY: f32 = 14.0;
const SMALL: f32 = 12.0;

#[derive(Clone, Debug, Default)]
struct SettingsFormState {
    /// Which profile is loaded into the form (`None` when creating a new profile).
    loaded_profile: Option<String>,
    adding: bool,
    last_add_request: u64,
    label: String,
    use_custom: bool,
    client_id: String,
    tenant: String,
    channel_edits: bool,
    tz_draft: String,
    tz_initialized: bool,
    relay_url: String,
    relay_token: String,
    relay_initialized: bool,
    validation_error: Option<String>,
}

impl SettingsFormState {
    fn load_from(&mut self, profile: &AccountProfileState) {
        self.loaded_profile = Some(profile.id.clone());
        self.adding = false;
        self.label = profile.label.clone();
        self.use_custom = profile.is_custom_app();
        self.client_id = profile.client_id.clone().unwrap_or_default();
        self.tenant = profile.tenant.clone().unwrap_or_default();
        self.channel_edits = profile.channel_edits;
        self.validation_error = None;
    }

    fn start_add(&mut self) {
        self.loaded_profile = None;
        self.adding = true;
        self.label = "Work account".into();
        self.use_custom = false;
        self.client_id.clear();
        self.tenant.clear();
        self.channel_edits = false;
        self.validation_error = None;
    }
}

fn act(actions: &mut Actions, id: &str, params: serde_json::Value) {
    actions.push((id.to_string(), params));
}

/// Crisp vector gear icon (no missing Unicode glyph risk) for the sidebar Settings button.
pub(crate) fn paint_gear_icon(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    let s = Stroke::new(1.35, color);
    p.circle_stroke(c, 4.1, s);
    p.circle_stroke(c, 1.5, Stroke::new(1.2, color));
    for i in 0..8 {
        let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
        let dir = vec2(angle.cos(), angle.sin());
        p.line_segment([c + dir * 4.5, c + dir * 6.3], Stroke::new(1.6, color));
    }
}

/// Subtle rail background derived from `theme.sidebar` so the multi-account rail reads as a
/// distinct outer chrome strip in both light and dark themes.
pub(crate) fn rail_fill(theme: &Theme) -> Color32 {
    let shift = |c: u8| if theme.dark { c.saturating_sub(10) } else { c.saturating_sub(12) };
    Color32::from_rgb(shift(theme.sidebar.r()), shift(theme.sidebar.g()), shift(theme.sidebar.b()))
}

/// 1–2 uppercase monogram initials derived from an account profile's label (or user name).
fn account_monogram(profile: &AccountProfileState) -> String {
    let source = if profile.label.trim().is_empty() { profile.user_name.as_deref().unwrap_or("A") } else { profile.label.as_str() };
    let words: Vec<&str> = source.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let chars: Vec<char> = match words.as_slice() {
        [] => vec!['A'],
        [only] => only.chars().take(2).collect(),
        [first, second, ..] => first.chars().take(1).chain(second.chars().take(1)).collect(),
    };
    chars.into_iter().flat_map(char::to_uppercase).take(2).collect()
}

/// Narrow vertical account switcher rail rendered to the left of the sidebar ONLY when more than
/// one account profile is configured.
pub(crate) fn account_rail(ui: &mut Ui, view: &View, theme: &Theme, actions: &mut Actions) {
    let bg = rail_fill(theme);
    let rail_rect = ui.max_rect();
    // Crisp 1px separator on the right edge of the rail.
    ui.painter().vline(rail_rect.right(), rail_rect.y_range(), Stroke::new(1.0, theme.rule));

    let profiles = &view.account.profiles;
    let active_id = view.account.active_profile.as_str();

    ScrollArea::vertical().id_salt("account-rail-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add_space(6.0);
            for (idx, prof) in profiles.iter().enumerate() {
                let is_active = prof.id == active_id;
                let tile_size = vec2(38.0, 38.0);
                let (rect, r) = ui.allocate_exact_size(tile_size, Sense::click());
                let p = ui.painter();

                // Left active indicator pill (non-colour + colour signal).
                if is_active {
                    let pill = egui::Rect::from_min_max(
                        egui::pos2(rail_rect.left() + 1.0, rect.top() + 6.0),
                        egui::pos2(rail_rect.left() + 4.5, rect.bottom() - 6.0),
                    );
                    p.rect_filled(pill, 2.0, theme.accent);
                }

                // Rounded account monogram tile.
                let (tile_fill, text_col, border) = if is_active {
                    (theme.accent, theme.on_accent, Stroke::new(2.0, theme.text))
                } else if r.hovered() {
                    (theme.chip, theme.text, Stroke::new(1.5, theme.muted))
                } else {
                    (theme.surface, theme.text, Stroke::new(1.0, theme.control_border))
                };
                p.rect(rect, 9.0, tile_fill, border, egui::StrokeKind::Inside);

                let mono = account_monogram(prof);
                p.text(rect.center(), egui::Align2::CENTER_CENTER, &mono, egui::FontId::proportional(13.5), text_col);

                // Signed-in status dot in bottom-right corner of the tile.
                let dot_c = rect.right_bottom() - vec2(4.5, 4.5);
                p.circle_filled(dot_c, 4.5, bg);
                if prof.signed_in {
                    p.circle_filled(dot_c, 3.0, theme.available);
                } else {
                    p.circle_stroke(dot_c, 2.6, Stroke::new(1.3, theme.muted));
                }

                let status = match (&prof.user_name, prof.signed_in) {
                    (Some(u), true) => format!("Signed in as {u}"),
                    (None, true) => "Signed in".to_string(),
                    (_, false) => "Not signed in".to_string(),
                };
                let shortcut_hint = (idx < 9).then(|| format!("Ctrl+{}", idx + 1));
                let accessible = match &shortcut_hint {
                    Some(k) => format!("Account {}: {} ({status}, {k})", idx + 1, prof.label),
                    None => format!("Account {}: {} ({status})", idx + 1, prof.label),
                };
                r.widget_info(|| WidgetInfo::selected(Role::Button, true, is_active, &accessible));
                let tip = match &shortcut_hint {
                    Some(k) => format!("{}\n{status} · {k}", prof.label),
                    None => format!("{}\n{status}", prof.label),
                };
                if r.on_hover_text(tip).clicked() && !is_active {
                    act(actions, "account.switch", json!({"profile": prof.id}));
                }

                // Keyboard shortcut hint directly under the tile (Ctrl+1 .. Ctrl+9).
                if let Some(k) = shortcut_hint {
                    ui.label(RichText::new(k).size(10.0).color(if is_active { theme.text } else { theme.muted }));
                }
                ui.add_space(4.0);
            }

            // "+" Add account button at the bottom of the rail stack.
            let (plus_rect, pr) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
            let fill = if pr.hovered() { theme.chip } else { Color32::TRANSPARENT };
            let border = if pr.hovered() { theme.muted } else { theme.control_border };
            let p = ui.painter();
            p.rect(plus_rect, 9.0, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
            let col = if pr.hovered() { theme.text } else { theme.muted };
            let c = plus_rect.center();
            p.line_segment([c - vec2(5.5, 0.0), c + vec2(5.5, 0.0)], Stroke::new(1.7, col));
            p.line_segment([c - vec2(0.0, 5.5), c + vec2(0.0, 5.5)], Stroke::new(1.7, col));
            pr.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add account"));
            if pr.on_hover_text("Add another Microsoft account").clicked() {
                act(actions, "settings.open", json!({"tab": "account", "addAccount": true}));
            }
            ui.add_space(8.0);
        });
    });
}

/// Full-window Welcome / Sign-In screen shown when running in account-managed mode without a
/// signed-in session.
pub(crate) fn sign_in_screen(ui: &mut Ui, view: &View, theme: &Theme, actions: &mut Actions) {
    let account = &view.account;
    let active = account.profiles.iter().find(|p| p.id == account.active_profile).or_else(|| account.profiles.first());

    egui::CentralPanel::no_frame().show(ui, |ui| {
        Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(24, 24)).show(ui, |ui| {
            let avail = ui.available_size();
            ui.set_min_size(avail);
            ScrollArea::vertical().id_salt("sign-in-scroll").auto_shrink([false, false]).show(ui, |ui| {
                let card_w = 500.0f32.min((avail.x - 32.0).max(300.0));
                let top_pad = ((avail.y - 520.0) * 0.35).max(16.0);
                ui.add_space(top_pad);
                ui.vertical_centered(|ui| {
                    Frame::new()
                        .fill(theme.sidebar)
                        .stroke(Stroke::new(1.0, theme.rule))
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(28, 24))
                        .show(ui, |ui| {
                            ui.set_width(card_w);
                            ui.vertical(|ui| {
                                // Header with brand icon & tagline.
                                ui.horizontal(|ui| {
                                    crate::brand::paint_brand_icon(ui, 44.0);
                                    ui.add_space(10.0);
                                    ui.vertical(|ui| {
                                        let h = ui.label(strong(ui, RichText::new("Welcome to Hallway").size(20.0)).color(theme.text));
                                        h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, "Welcome to Hallway"));
                                        ui.label(
                                            RichText::new("Fast, keyboard-first Microsoft Teams via official Microsoft Graph.")
                                                .size(SMALL)
                                                .color(theme.muted),
                                        );
                                    });
                                });
                                ui.add_space(16.0);

                                // Multi-account profile selector when more than one profile is configured.
                                if account.profiles.len() > 1 {
                                    ui.label(RichText::new("Account profile").size(SMALL).color(theme.muted));
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        for p in &account.profiles {
                                            let selected = p.id == account.active_profile;
                                            let title = match &p.user_name {
                                                Some(u) if !u.is_empty() => format!("{} ({u})", p.label),
                                                _ => p.label.clone(),
                                            };
                                            let btn = egui::Button::new(RichText::new(&title).size(SMALL).color(if selected {
                                                theme.on_accent
                                            } else {
                                                theme.text
                                            }))
                                            .fill(if selected { theme.accent } else { theme.chip })
                                            .corner_radius(6);
                                            let r = ui.add(btn);
                                            r.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, &title));
                                            if r.clicked() && !selected {
                                                act(actions, "account.switch", json!({"profile": p.id}));
                                            }
                                        }
                                    });
                                    ui.add_space(12.0);
                                }

                                // Active app registration summary card.
                                if let Some(prof) = active {
                                    Frame::new()
                                        .fill(theme.surface)
                                        .stroke(Stroke::new(1.0, theme.rule))
                                        .corner_radius(6)
                                        .inner_margin(Margin::symmetric(12, 8))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    let reg = if prof.is_custom_app() {
                                                        format!("Custom app · {}", prof.effective_client_id())
                                                    } else {
                                                        "Built-in Hallway registration".to_string()
                                                    };
                                                    ui.label(strong(ui, RichText::new(&reg).size(SMALL)).color(theme.text));
                                                    ui.label(
                                                        RichText::new(format!("Tenant: {}", prof.effective_tenant())).size(SMALL).color(theme.muted),
                                                    );
                                                });
                                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                    let cfg = ui.add(
                                                        egui::Button::new(RichText::new("Custom app…").size(SMALL).color(theme.accent)).frame(false),
                                                    );
                                                    cfg.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Configure custom app registration"));
                                                    if cfg.clicked() {
                                                        act(actions, "settings.open", json!({"tab": "account", "guide": true}));
                                                    }
                                                });
                                            });
                                        });
                                    ui.add_space(14.0);
                                }

                                // Error banner if the previous sign-in attempt failed.
                                if let Some(err) = &account.error {
                                    Frame::new()
                                        .fill(theme.surface)
                                        .stroke(Stroke::new(1.0, theme.error))
                                        .corner_radius(6)
                                        .inner_margin(Margin::symmetric(12, 8))
                                        .show(ui, |ui| {
                                            let r = ui.add(egui::Label::new(RichText::new(err).size(SMALL).color(theme.error)).wrap());
                                            r.widget_info(|| WidgetInfo::labeled(Role::Alert, true, err));
                                        });
                                    ui.add_space(12.0);
                                }

                                // Mode-specific sign-in controls.
                                match &account.mode {
                                    AccountMode::SigningInBrowser { url, .. } => {
                                        Frame::new()
                                            .fill(theme.surface)
                                            .stroke(Stroke::new(1.0, theme.accent))
                                            .corner_radius(6)
                                            .inner_margin(Margin::symmetric(14, 12))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    strong(ui, RichText::new("Waiting for Microsoft sign-in in your browser…").size(BODY))
                                                        .color(theme.text),
                                                );
                                                ui.add_space(4.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new("Complete sign-in in the browser tab that just opened, then return here.")
                                                            .size(SMALL)
                                                            .color(theme.muted),
                                                    )
                                                    .wrap(),
                                                );
                                                ui.add_space(10.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    if let Some(u) = url {
                                                        if ui.button("Open browser again").clicked() {
                                                            act(actions, "link.open", json!({"url": u}));
                                                        }
                                                        if ui.button("Copy sign-in link").clicked() {
                                                            ui.ctx().copy_text(u.clone());
                                                            act(actions, "notice.show", json!({"text": "Copied sign-in URL to clipboard."}));
                                                        }
                                                    }
                                                    if ui.button(RichText::new("Cancel").color(theme.error)).clicked() {
                                                        act(actions, "account.cancelSignIn", json!({}));
                                                    }
                                                });
                                            });
                                    }
                                    AccountMode::SigningInDeviceCode { user_code, verification_uri, message, .. } => {
                                        Frame::new()
                                            .fill(theme.surface)
                                            .stroke(Stroke::new(1.0, theme.accent))
                                            .corner_radius(6)
                                            .inner_margin(Margin::symmetric(14, 12))
                                            .show(ui, |ui| {
                                                ui.label(strong(ui, RichText::new("Sign in with device code").size(BODY)).color(theme.text));
                                                ui.add_space(6.0);
                                                if let Some(code) = user_code {
                                                    let uri = verification_uri.as_deref().unwrap_or("https://microsoft.com/devicelogin");
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(
                                                                message.as_deref().unwrap_or("Open the verification page and enter this code:"),
                                                            )
                                                            .size(SMALL)
                                                            .color(theme.muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.add_space(8.0);
                                                    Frame::new()
                                                        .fill(theme.sidebar)
                                                        .stroke(Stroke::new(1.0, theme.control_border))
                                                        .corner_radius(6)
                                                        .inner_margin(Margin::symmetric(14, 8))
                                                        .show(ui, |ui| {
                                                            ui.horizontal(|ui| {
                                                                ui.label(RichText::new(code).monospace().strong().size(20.0).color(theme.accent));
                                                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                                    if ui.button("Copy code").clicked() {
                                                                        ui.ctx().copy_text(code.clone());
                                                                        act(
                                                                            actions,
                                                                            "notice.show",
                                                                            json!({"text": "Copied device code to clipboard."}),
                                                                        );
                                                                    }
                                                                });
                                                            });
                                                        });
                                                    ui.add_space(8.0);
                                                    ui.horizontal_wrapped(|ui| {
                                                        if ui.button("Open verification page").clicked() {
                                                            act(actions, "link.open", json!({"url": uri}));
                                                        }
                                                        if ui.button(RichText::new("Cancel").color(theme.error)).clicked() {
                                                            act(actions, "account.cancelSignIn", json!({}));
                                                        }
                                                    });
                                                } else {
                                                    ui.label(
                                                        RichText::new("Requesting a device code from Microsoft…").size(SMALL).color(theme.muted),
                                                    );
                                                    ui.add_space(6.0);
                                                    if ui.button(RichText::new("Cancel").color(theme.error)).clicked() {
                                                        act(actions, "account.cancelSignIn", json!({}));
                                                    }
                                                }
                                            });
                                    }
                                    _ => {
                                        let channel_edits = active.is_some_and(|p| p.channel_edits);
                                        let primary = ui.add_sized(
                                            vec2(ui.available_width(), 36.0),
                                            egui::Button::new(strong(ui, RichText::new("Sign in with Microsoft").size(BODY)).color(theme.on_accent))
                                                .fill(theme.accent)
                                                .corner_radius(6),
                                        );
                                        primary.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Sign in with Microsoft"));
                                        if primary.clicked() {
                                            act(actions, "account.signIn", json!({"method": "browser", "channelEdits": channel_edits}));
                                        }
                                        ui.add_space(8.0);
                                        let secondary = ui.add_sized(
                                            vec2(ui.available_width(), 32.0),
                                            egui::Button::new(RichText::new("Sign in with device code").size(BODY).color(theme.text))
                                                .fill(theme.chip)
                                                .stroke(Stroke::new(1.0, theme.control_border))
                                                .corner_radius(6),
                                        );
                                        secondary.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Sign in with device code"));
                                        if secondary.clicked() {
                                            act(actions, "account.signIn", json!({"method": "deviceCode", "channelEdits": channel_edits}));
                                        }
                                        ui.add_space(10.0);
                                        if let Some(prof) = active {
                                            let mut ce = prof.channel_edits;
                                            let cb = ui.checkbox(
                                                &mut ce,
                                                RichText::new("Allow editing & deleting channel messages (requires admin consent)")
                                                    .size(SMALL)
                                                    .color(theme.muted),
                                            );
                                            if cb.changed() {
                                                act(
                                                    actions,
                                                    "account.saveProfile",
                                                    json!({
                                                        "profile": prof.id,
                                                        "label": prof.label,
                                                        "clientId": prof.client_id.clone().unwrap_or_default(),
                                                        "tenant": prof.tenant.clone().unwrap_or_default(),
                                                        "channelEdits": ce,
                                                        "signIn": false
                                                    }),
                                                );
                                            }
                                        }
                                    }
                                }

                                ui.add_space(16.0);
                                ui.separator();
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    let demo =
                                        ui.add(egui::Button::new(RichText::new("Try demo workspace").size(SMALL).color(theme.muted)).frame(false));
                                    demo.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Try demo workspace"));
                                    if demo.clicked() {
                                        act(actions, "account.tryDemo", json!({}));
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let set = ui.add(egui::Button::new(RichText::new("Settings").size(SMALL).color(theme.muted)).frame(false));
                                        set.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Settings"));
                                        if set.clicked() {
                                            act(actions, "settings.open", json!({"tab": "account"}));
                                        }
                                    });
                                });
                            });
                        });
                });
            });
        });
    });
}

/// Centered tabbed Settings modal (`settings.open`).
pub(crate) fn settings_modal(ui: &mut Ui, view: &View, settings: &SettingsView, theme: &Theme, actions: &mut Actions) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect().size();
    let w = 780.0f32.min((screen.x - 32.0).max(360.0));
    let h = 560.0f32.min((screen.y - 40.0).max(320.0));

    let form_key = Id::unique("hallway-settings-form");
    let mut form: SettingsFormState = ctx.data(|d| d.get_temp(form_key)).unwrap_or_default();
    if settings.add_request != 0 && form.last_add_request != settings.add_request {
        form.start_add();
        form.last_add_request = settings.add_request;
    }
    if !form.adding {
        let wanted = form.loaded_profile.as_deref().unwrap_or(view.account.active_profile.as_str());
        if (form.loaded_profile.is_none() || !view.account.profiles.iter().any(|p| p.id == wanted))
            && let Some(p) = view.account.profiles.iter().find(|p| p.id == view.account.active_profile).or_else(|| view.account.profiles.first())
        {
            form.load_from(p);
        }
    }
    if !form.tz_initialized {
        form.tz_draft = view.time.chosen.zone.clone().unwrap_or_default();
        form.tz_initialized = true;
    }

    let modal_id = Id::unique("settings-modal");
    let modal = egui::Modal::new(modal_id)
        .area(egui::Modal::default_area(modal_id).default_width(w))
        .frame(Frame::new().fill(theme.surface).stroke(Stroke::new(1.0, theme.control_border)).corner_radius(10).inner_margin(Margin::same(0)))
        .show(&ctx, |ui| {
            ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                // Modal header.
                let header_h = 44.0;
                ui.allocate_ui_with_layout(vec2(w, header_h), Layout::top_down(Align::Min), |ui| {
                    Frame::new().fill(theme.sidebar).inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
                        let inner_w = (w - 32.0).max(200.0);
                        ui.allocate_ui_with_layout(vec2(inner_w, 24.0), Layout::left_to_right(Align::Center), |ui| {
                            let h = ui.label(strong(ui, RichText::new("Settings").size(16.0)).color(theme.text));
                            h.widget_info(|| WidgetInfo::labeled(Role::Heading, true, "Settings"));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let close = ui.button("Close");
                                close.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close settings"));
                                if close.clicked() {
                                    act(actions, "settings.close", json!({}));
                                }
                                ui.add_space(8.0);
                                ui.label(RichText::new("Ctrl+,").size(SMALL).color(theme.muted));
                            });
                        });
                    });
                });

                let body_h = (h - header_h).max(200.0);
                let rail_outer_w: f32 = if w < 520.0 { 120.0 } else { 164.0 };
                let rail_inner_w = (rail_outer_w - 16.0).max(80.0);
                let content_outer_w = (w - rail_outer_w).max(200.0);
                let content_inner_w = (content_outer_w - 36.0).max(160.0);
                ui.allocate_ui_with_layout(vec2(w, body_h), Layout::left_to_right(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    // Left tab rail.
                    ui.allocate_ui_with_layout(vec2(rail_outer_w, body_h), Layout::top_down(Align::Min), |ui| {
                        Frame::new().fill(theme.sidebar).inner_margin(Margin::symmetric(8, 10)).show(ui, |ui| {
                            ui.set_min_size(vec2(rail_inner_w, (body_h - 20.0).max(160.0)));
                            ui.set_max_width(rail_inner_w);
                            for (id, label) in &settings.tabs {
                                let active = settings.tab.id() == *id;
                                let (rect, r) = ui.allocate_exact_size(vec2(rail_inner_w, 30.0), Sense::click());
                                if active || r.hovered() {
                                    let fill = if active { theme.selection } else { theme.chip };
                                    ui.painter().rect_filled(rect, 6, fill);
                                }
                                ui.painter().text(
                                    rect.left_center() + vec2(10.0, 0.0),
                                    egui::Align2::LEFT_CENTER,
                                    *label,
                                    egui::FontId::proportional(BODY),
                                    if active { theme.text } else { theme.muted },
                                );
                                r.widget_info(|| WidgetInfo::selected(Role::Tab, true, active, *label));
                                if r.clicked() {
                                    act(actions, "settings.setTab", json!({"tab": id}));
                                }
                                ui.add_space(2.0);
                            }
                        });
                    });

                    // Right scrollable content pane.
                    ui.allocate_ui_with_layout(vec2(content_outer_w, body_h), Layout::top_down(Align::Min), |ui| {
                        Frame::new().fill(theme.surface).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
                            let scroll_w = (content_inner_w - 14.0).max(140.0);
                            ScrollArea::vertical()
                                .id_salt(("settings-pane", settings.tab.id()))
                                .max_width(content_inner_w)
                                .max_height((body_h - 28.0).max(160.0))
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                                    ui.set_width(scroll_w);
                                    ui.set_max_width(scroll_w);
                                    match settings.tab {
                                        SettingsTab::Account => draw_account_tab(ui, view, settings, &mut form, theme, actions),
                                        SettingsTab::Appearance => draw_appearance_tab(ui, view, settings, theme, actions),
                                        SettingsTab::Notifications => draw_notifications_tab(ui, view, &mut form, theme, actions),
                                        SettingsTab::Time => draw_time_tab(ui, view, &mut form, theme, actions),
                                        SettingsTab::Privacy => draw_privacy_tab(ui, view, settings, theme, actions),
                                    }
                                });
                        });
                    });
                });
            });
        });

    if modal.should_close() {
        act(actions, "settings.close", json!({}));
    }

    ctx.data_mut(|d| d.insert_temp(form_key, form));
}

fn draw_account_tab(ui: &mut Ui, view: &View, settings: &SettingsView, form: &mut SettingsFormState, theme: &Theme, actions: &mut Actions) {
    let account = &view.account;
    ui.horizontal(|ui| {
        ui.label(strong(ui, RichText::new("Accounts").size(15.0)).color(theme.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let add_btn = ui.button("+ Add account");
            add_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add another Microsoft account"));
            if add_btn.clicked() {
                form.start_add();
            }
        });
    });
    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            RichText::new("Sign in with Hallway's built-in app registration or configure a custom Microsoft Entra app per account.")
                .size(SMALL)
                .color(theme.muted),
        )
        .wrap(),
    );
    ui.add_space(8.0);

    // Inline error banner.
    if let Some(err) = account.error.as_deref().or(form.validation_error.as_deref()) {
        Frame::new().fill(theme.sidebar).stroke(Stroke::new(1.0, theme.error)).corner_radius(6).inner_margin(Margin::symmetric(10, 6)).show(
            ui,
            |ui| {
                ui.add(egui::Label::new(RichText::new(err).size(SMALL).color(theme.error)).wrap());
            },
        );
        ui.add_space(8.0);
    }

    // List all configured account profiles.
    let can_remove = account.profiles.len() > 1;
    for prof in &account.profiles {
        let is_active = prof.id == account.active_profile;
        let is_editing = !form.adding && form.loaded_profile.as_deref() == Some(prof.id.as_str());
        let border = if is_active { theme.accent } else { theme.rule };
        Frame::new().fill(theme.sidebar).stroke(Stroke::new(1.0, border)).corner_radius(6).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(strong(ui, RichText::new(&prof.label).size(BODY)).color(theme.text));
                        if is_active {
                            let badge = if account.mode == AccountMode::Demo { "Demo" } else { "Active" };
                            ui.label(RichText::new(badge).size(SMALL).color(theme.accent));
                        }
                    });
                    let identity = match (&prof.user_name, prof.signed_in) {
                        (Some(name), true) => format!("Signed in as {name}"),
                        (None, true) => "Signed in".to_string(),
                        (_, false) => "Not signed in".to_string(),
                    };
                    let reg = if prof.is_custom_app() {
                        format!("Custom app ({}) · tenant {}", prof.effective_client_id(), prof.effective_tenant())
                    } else {
                        format!("Built-in app · tenant {}", prof.effective_tenant())
                    };
                    ui.label(RichText::new(format!("{identity} · {reg}")).size(SMALL).color(theme.muted));
                    if let Some(st) = &prof.token_status {
                        ui.label(RichText::new(st).size(SMALL).color(theme.muted));
                    }
                });
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if !is_active && ui.button("Switch").clicked() {
                    act(actions, "account.switch", json!({"profile": prof.id}));
                }
                if prof.signed_in {
                    if ui.button("Re-authenticate").clicked() {
                        act(actions, "account.signIn", json!({"method": "browser", "profile": prof.id, "selectAccount": true}));
                    }
                    if ui.button(RichText::new("Sign out").color(theme.error)).clicked() {
                        act(actions, "account.signOut", json!({"profile": prof.id, "confirm": false}));
                    }
                } else {
                    if ui.button("Sign in").clicked() {
                        let select = account.profiles.len() > 1;
                        act(actions, "account.signIn", json!({"method": "browser", "profile": prof.id, "selectAccount": select}));
                    }
                    if ui.button("Device code").clicked() {
                        act(actions, "account.signIn", json!({"method": "deviceCode", "profile": prof.id}));
                    }
                }
                let edit_label = if is_editing { "Editing" } else { "Configure" };
                if ui.button(edit_label).clicked() {
                    form.load_from(prof);
                }
                if can_remove && ui.button(RichText::new("Remove").color(theme.muted)).clicked() {
                    act(actions, "account.remove", json!({"profile": prof.id, "confirm": false}));
                }
            });

            // Inline sign-out confirmation.
            if settings.confirm_sign_out.as_deref() == Some(prof.id.as_str()) {
                ui.add_space(6.0);
                Frame::new().fill(theme.surface).stroke(Stroke::new(1.0, theme.error)).corner_radius(4).inner_margin(Margin::symmetric(8, 6)).show(
                    ui,
                    |ui| {
                        ui.label(
                            RichText::new("Sign out and delete this account's keychain token and local offline cache?").size(SMALL).color(theme.text),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.button(RichText::new("Confirm sign out").color(theme.error)).clicked() {
                                act(actions, "account.signOut", json!({"profile": prof.id, "confirm": true}));
                            }
                            if ui.button("Cancel").clicked() {
                                act(actions, "settings.setTab", json!({"tab": "account"}));
                            }
                        });
                    },
                );
            }

            // Inline remove-profile confirmation.
            if settings.confirm_remove.as_deref() == Some(prof.id.as_str()) {
                ui.add_space(6.0);
                Frame::new().fill(theme.surface).stroke(Stroke::new(1.0, theme.error)).corner_radius(4).inner_margin(Margin::symmetric(8, 6)).show(
                    ui,
                    |ui| {
                        ui.label(RichText::new("Remove this account profile and forget its saved token?").size(SMALL).color(theme.text));
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.button(RichText::new("Confirm remove").color(theme.error)).clicked() {
                                act(actions, "account.remove", json!({"profile": prof.id, "confirm": true}));
                            }
                            if ui.button("Cancel").clicked() {
                                act(actions, "settings.setTab", json!({"tab": "account"}));
                            }
                        });
                    },
                );
            }
        });
        ui.add_space(6.0);
    }

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(10.0);

    // Profile & Custom App Registration editor.
    let heading = if form.adding { "Add account & app registration" } else { "App registration settings" };
    ui.label(strong(ui, RichText::new(heading).size(15.0)).color(theme.text));
    ui.add_space(6.0);

    let field_w = ui.available_width().clamp(160.0, 540.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Account label").size(SMALL).color(theme.muted));
    });
    ui.add(egui::TextEdit::singleline(&mut form.label).desired_width(field_w).hint_text("e.g. Primary work, Client org"));
    ui.add_space(8.0);

    ui.label(RichText::new("Microsoft Entra app registration").size(SMALL).color(theme.muted));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.selectable_label(!form.use_custom, "Hallway built-in (default)").clicked() {
            form.use_custom = false;
            form.validation_error = None;
        }
        if ui.selectable_label(form.use_custom, "Custom app registration").clicked() {
            form.use_custom = true;
            form.validation_error = None;
        }
    });
    ui.add_space(6.0);

    if form.use_custom {
        ui.label(RichText::new("Application (Client) ID").size(SMALL).color(theme.muted));
        let r = ui.add(
            egui::TextEdit::singleline(&mut form.client_id)
                .desired_width(field_w)
                .font(egui::TextStyle::Monospace)
                .hint_text("00000000-0000-0000-0000-000000000000"),
        );
        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Application Client ID"));
        if !form.client_id.trim().is_empty() {
            let valid = hallway_auth::is_valid_client_id(&form.client_id);
            let (msg, col) =
                if valid { ("Valid Entra UUID format", theme.available) } else { ("Expected a 36-character UUID (8-4-4-4-12 hex)", theme.error) };
            ui.label(RichText::new(msg).size(SMALL).color(col));
        }
    } else {
        ui.label(RichText::new(format!("Default Client ID: {}", account.built_in_client_id)).monospace().size(SMALL).color(theme.muted));
    }

    ui.add_space(8.0);
    ui.label(RichText::new("Tenant ID or domain (optional)").size(SMALL).color(theme.muted));
    let tr = ui.add(
        egui::TextEdit::singleline(&mut form.tenant)
            .desired_width(field_w)
            .hint_text(format!("Leave blank for {} (any work/school account)", account.default_tenant)),
    );
    tr.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Tenant ID or domain"));
    ui.add_space(8.0);

    ui.checkbox(
        &mut form.channel_edits,
        RichText::new("Request ChannelMessage.ReadWrite (edit/delete own channel messages; needs admin consent)").size(SMALL).color(theme.text),
    );
    ui.add_space(10.0);

    ui.horizontal_wrapped(|ui| {
        let save_label = if form.adding { "Add account" } else { "Save" };
        let save_sign_label = if form.adding { "Add & Sign in" } else { "Save & Sign in" };
        let save_clicked = ui.button(save_label).clicked();
        let save_sign_clicked = ui.add(egui::Button::new(RichText::new(save_sign_label).color(theme.on_accent)).fill(theme.accent)).clicked();
        if form.adding
            && ui.button("Cancel").clicked()
            && let Some(p) = account.profiles.iter().find(|p| p.id == account.active_profile).or_else(|| account.profiles.first())
        {
            form.load_from(p);
        }
        if save_clicked || save_sign_clicked {
            let cid = if form.use_custom { form.client_id.trim().to_string() } else { String::new() };
            if form.use_custom && !hallway_auth::is_valid_client_id(&cid) {
                form.validation_error = Some("Enter a valid Entra Application (Client) ID UUID before saving.".into());
            } else {
                form.validation_error = None;
                let tenant = form.tenant.trim().to_string();
                let label = form.label.trim().to_string();
                if form.adding {
                    act(
                        actions,
                        "account.add",
                        json!({
                            "label": label,
                            "clientId": cid,
                            "tenant": tenant,
                            "channelEdits": form.channel_edits,
                            "signIn": save_sign_clicked
                        }),
                    );
                    form.adding = false;
                    form.loaded_profile = None;
                } else if let Some(pid) = &form.loaded_profile {
                    act(
                        actions,
                        "account.saveProfile",
                        json!({
                            "profile": pid,
                            "label": label,
                            "clientId": cid,
                            "tenant": tenant,
                            "channelEdits": form.channel_edits,
                            "signIn": save_sign_clicked
                        }),
                    );
                }
            }
        }
    });

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(8.0);

    // Collapsible Custom App Registration Guide.
    let guide_title = if settings.show_guide {
        "Hide custom Microsoft Entra app registration guide"
    } else {
        "How to create your own Microsoft Entra app registration"
    };
    let gb = ui.add(egui::Button::new(strong(ui, RichText::new(guide_title).size(BODY)).color(theme.accent)).frame(false));
    gb.widget_info(|| WidgetInfo::labeled(Role::Button, true, guide_title));
    if gb.clicked() {
        act(actions, "settings.toggleGuide", json!({}));
    }

    if settings.show_guide {
        ui.add_space(6.0);
        Frame::new()
            .fill(theme.sidebar)
            .stroke(Stroke::new(1.0, theme.rule))
            .corner_radius(6)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new("1. In Microsoft Entra admin center, go to App registrations -> New registration. Choose \"Accounts in any organizational directory\" (multi-tenant) or single-tenant (then enter your Tenant ID above).")
                            .size(SMALL)
                            .color(theme.text),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("2. Under Authentication -> Add a platform -> Mobile and desktop applications, add the redirect URI below (any loopback port matches automatically) and turn on \"Allow public client flows\" for device-code sign-in.")
                            .size(SMALL)
                            .color(theme.text),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(settings.redirect_uri).monospace().size(SMALL).color(theme.accent));
                    if ui.small_button("Copy redirect URI").clicked() {
                        ui.ctx().copy_text(settings.redirect_uri.to_string());
                        act(actions, "notice.show", json!({"text": "Copied http://localhost to clipboard."}));
                    }
                });
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("3. Under API permissions -> Add a permission -> Microsoft Graph -> Delegated permissions, add the scopes below and grant admin consent for admin-required permissions:")
                            .size(SMALL)
                            .color(theme.text),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                if ui.small_button("Copy all required permission names").clicked() {
                    let list: Vec<&str> = settings.scopes.iter().filter(|s| !s.optional).map(|s| s.name).collect();
                    ui.ctx().copy_text(list.join(" "));
                    act(actions, "notice.show", json!({"text": "Copied Microsoft Graph permission list."}));
                }
                ui.add_space(6.0);
                for scope in &settings.scopes {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(scope.name).monospace().size(SMALL).color(theme.text));
                        if scope.admin_consent {
                            ui.label(RichText::new("[Admin consent]").size(SMALL).color(theme.mention));
                        }
                        if scope.optional {
                            ui.label(RichText::new("[Optional]").size(SMALL).color(theme.muted));
                        }
                        ui.label(RichText::new(format!("— {}", scope.purpose)).size(SMALL).color(theme.muted));
                    });
                }
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("4. Copy the Application (client) ID from the Overview page into the field above, then click Save & Sign in. No client secret is needed (public client PKCE flow).")
                            .size(SMALL)
                            .color(theme.text),
                    )
                    .wrap(),
                );
            });
    }
}

fn draw_appearance_tab(ui: &mut Ui, view: &View, settings: &SettingsView, theme: &Theme, actions: &mut Actions) {
    ui.label(strong(ui, RichText::new("Colour theme").size(15.0)).color(theme.text));
    ui.add_space(6.0);
    let current = view.appearance.theme.as_deref();
    ui.horizontal_wrapped(|ui| {
        let auto_selected = current.is_none();
        let auto_btn = egui::Button::new(RichText::new("Auto (system)").size(SMALL).color(if auto_selected { theme.on_accent } else { theme.text }))
            .fill(if auto_selected { theme.accent } else { theme.chip })
            .corner_radius(6);
        let r = ui.add(auto_btn);
        r.widget_info(|| WidgetInfo::selected(Role::Button, true, auto_selected, "Auto (system) theme"));
        if r.clicked() {
            act(actions, "appearance.set", json!({"theme": "auto"}));
        }

        for choice in &view.appearance.themes {
            let selected = current == Some(choice.id);
            let btn = egui::Button::new(RichText::new(choice.label).size(SMALL).color(if selected { theme.on_accent } else { theme.text }))
                .fill(if selected { theme.accent } else { theme.chip })
                .corner_radius(6);
            let r = ui.add(btn);
            r.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, choice.label));
            if r.clicked() {
                act(actions, "appearance.set", json!({"theme": choice.id}));
            }
        }
    });

    ui.add_space(14.0);
    ui.separator();
    ui.add_space(10.0);

    ui.label(strong(ui, RichText::new("Formatting & names").size(15.0)).color(theme.text));
    ui.add_space(6.0);
    let mut slugs = settings.slug_names;
    if ui.checkbox(&mut slugs, "Normalize channel names to #channel-slug style").changed() {
        act(actions, "channels.slugNames", json!({"on": slugs}));
    }
    let mut emoticons = settings.emoticons;
    if ui.checkbox(&mut emoticons, "Convert typed emoticons (:), <3) into emoji").changed() {
        act(actions, "composer.emoticons", json!({"on": emoticons}));
    }

    ui.add_space(10.0);
    ui.label(RichText::new("Emoji skin tone").size(SMALL).color(theme.muted));
    ui.add_space(4.0);
    let tones = [(0u8, "Default"), (1, "Light"), (2, "Medium-Light"), (3, "Medium"), (4, "Medium-Dark"), (5, "Dark")];
    ui.horizontal_wrapped(|ui| {
        for (tone, label) in tones {
            let selected = settings.skin_tone == tone;
            let btn = egui::Button::new(RichText::new(label).size(SMALL).color(if selected { theme.on_accent } else { theme.text }))
                .fill(if selected { theme.accent } else { theme.chip })
                .corner_radius(6);
            if ui.add(btn).clicked() {
                act(actions, "emoji.skinTone", json!({"tone": tone}));
            }
        }
    });
}

fn draw_notifications_tab(ui: &mut Ui, view: &View, form: &mut SettingsFormState, theme: &Theme, actions: &mut Actions) {
    let p = &view.notifications.prefs;
    ui.label(strong(ui, RichText::new("Notifications").size(15.0)).color(theme.text));
    ui.add_space(6.0);
    if let Some(d) = &view.notifications.delivery {
        ui.label(RichText::new(format!("Delivery: {d}")).size(SMALL).color(theme.muted));
    } else if let Some(u) = &view.notifications.unavailable {
        ui.add(egui::Label::new(RichText::new(format!("Unavailable: {u}")).size(SMALL).color(theme.mention)).wrap());
    }
    ui.add_space(8.0);

    let mut enabled = p.enabled;
    if ui.checkbox(&mut enabled, "Enable notifications").changed() {
        act(actions, "notifications.set", json!({"enabled": enabled}));
    }
    ui.add_enabled_ui(p.enabled, |ui| {
        let mut direct = p.direct;
        if ui.checkbox(&mut direct, "Notify on direct messages").changed() {
            act(actions, "notifications.set", json!({"direct": direct}));
        }
        let mut mentions = p.mentions;
        if ui.checkbox(&mut mentions, "Notify on @mentions").changed() {
            act(actions, "notifications.set", json!({"mentions": mentions}));
        }
        let mut preview = p.preview;
        if ui.checkbox(&mut preview, "Show message preview in notifications").changed() {
            act(actions, "notifications.set", json!({"preview": preview}));
        }
        let mut sound = p.sound;
        if ui.checkbox(&mut sound, "Play notification sound").changed() {
            act(actions, "notifications.set", json!({"sound": sound}));
        }
    });

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(10.0);

    draw_calls_section(ui, view, theme, actions);

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(10.0);

    draw_relay_section(ui, view, form, theme, actions);
}

fn draw_calls_section(ui: &mut Ui, view: &View, theme: &Theme, actions: &mut Actions) {
    let c = &view.calls;
    ui.label(strong(ui, RichText::new("Calls & meetings").size(15.0)).color(theme.text));
    ui.add_space(4.0);
    let detect_note = if c.has_teams_app {
        "Microsoft Teams app handler detected — Auto opens calls in the desktop app."
    } else {
        "No Teams desktop handler detected — Auto opens calls in your web browser."
    };
    ui.add(egui::Label::new(RichText::new(detect_note).size(SMALL).color(theme.muted)).wrap());
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Open calls in:").size(BODY).color(theme.text));
        for (id, label) in [("auto", "Auto"), ("app", "Teams app"), ("web", "Web browser")] {
            let selected = c.prefs.launcher.id() == id;
            let btn = egui::Button::new(RichText::new(label).size(SMALL).color(if selected { theme.on_accent } else { theme.text }))
                .fill(if selected { theme.accent } else { theme.chip })
                .corner_radius(4);
            if ui.add(btn).clicked() && !selected {
                act(actions, "calls.set", json!({"launcher": id}));
            }
        }
    });
    ui.add_space(4.0);
    let mut video = c.prefs.video;
    if ui.checkbox(&mut video, "Start /call with camera on (video call)").changed() {
        act(actions, "calls.set", json!({"video": video}));
    }
    let mut call_notifs = c.prefs.call_notifications;
    if ui.checkbox(&mut call_notifs, "Show floating alerts for incoming meeting links & started calls").changed() {
        act(actions, "calls.set", json!({"callNotifications": call_notifs}));
    }
    let mut reminders = c.prefs.meeting_reminders;
    if ui.checkbox(&mut reminders, "Remind 2 minutes before calendar Teams meetings start").changed() {
        act(actions, "calls.set", json!({"meetingReminders": reminders}));
    }
}

fn draw_relay_section(ui: &mut Ui, view: &View, form: &mut SettingsFormState, theme: &Theme, actions: &mut Actions) {
    if !form.relay_initialized {
        form.relay_url = view.account.relay_url.clone().unwrap_or_default();
        form.relay_token.clear();
        form.relay_initialized = true;
    }
    ui.label(strong(ui, RichText::new("Live updates (webhook relay)").size(15.0)).color(theme.text));
    ui.add_space(4.0);
    if let Some(status) = &view.account.relay_status {
        ui.label(RichText::new(format!("Status: {status}")).size(SMALL).color(theme.muted));
    }
    ui.add(
        egui::Label::new(
            RichText::new(
                "Uses hallway-relay for sub-second push delivery (default: https://hallway-relay.fly.dev, or your own self-hosted relay). Microsoft Graph encrypts payloads end-to-end to this client; the relay never sees your Microsoft Graph access token or message text.",
            )
            .size(SMALL)
            .color(theme.muted),
        )
        .wrap(),
    );
    ui.add_space(6.0);

    ui.label(RichText::new("Relay URL").size(SMALL).color(theme.muted));
    let url_edit = ui.add(
        egui::TextEdit::singleline(&mut form.relay_url)
            .desired_width(ui.available_width().min(380.0))
            .hint_text("https://hallway-relay.fly.dev (blank = manual F5 / on-open)"),
    );
    url_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Relay URL"));

    ui.add_space(6.0);
    ui.label(RichText::new("Relay bearer token (optional, saved in OS keychain)").size(SMALL).color(theme.muted));
    let token_hint = if view.account.relay_has_token {
        "Saved in OS keychain (leave blank to keep)"
    } else {
        "Leave blank for default relay (uses Microsoft sign-in)"
    };
    let token_edit =
        ui.add(egui::TextEdit::singleline(&mut form.relay_token).password(true).desired_width(ui.available_width().min(380.0)).hint_text(token_hint));
    token_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Relay bearer token"));

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let save = ui
            .add(egui::Button::new(RichText::new("Save relay").color(theme.on_accent)).fill(theme.accent).corner_radius(6))
            .on_hover_text("Apply relay URL and token");
        save.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save relay"));
        if save.clicked() {
            let mut params = serde_json::Map::new();
            params.insert("url".into(), json!(form.relay_url.trim()));
            if !form.relay_token.trim().is_empty() {
                params.insert("token".into(), json!(form.relay_token.trim()));
            }
            form.relay_token.clear();
            act(actions, "relay.set", serde_json::Value::Object(params));
        }
        if view.account.relay_url.is_some() {
            let disable = ui.button("Disable relay");
            disable.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Disable relay"));
            if disable.clicked() {
                form.relay_url.clear();
                form.relay_token.clear();
                act(actions, "relay.set", json!({"url": ""}));
            }
        }
        if view.account.relay_has_token {
            let clear = ui.button("Clear token");
            clear.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Clear token"));
            if clear.clicked() {
                form.relay_token.clear();
                act(actions, "relay.set", json!({"url": form.relay_url.trim(), "clearToken": true}));
            }
        }
    });
}

fn draw_time_tab(ui: &mut Ui, view: &View, form: &mut SettingsFormState, theme: &Theme, actions: &mut Actions) {
    use hallway_engine::time::{Dates, Hours};
    ui.label(strong(ui, RichText::new("Clock & date format").size(15.0)).color(theme.text));
    ui.add_space(8.0);

    ui.label(RichText::new("Clock").size(SMALL).color(theme.muted));
    ui.horizontal(|ui| {
        let cur = view.time.chosen.hours;
        for (val, label, chosen) in
            [("auto", "Auto (system)", cur.is_none()), ("12h", "12-hour", cur == Some(Hours::H12)), ("24h", "24-hour", cur == Some(Hours::H24))]
        {
            let btn = egui::Button::new(RichText::new(label).size(SMALL).color(if chosen { theme.on_accent } else { theme.text }))
                .fill(if chosen { theme.accent } else { theme.chip })
                .corner_radius(6);
            if ui.add(btn).clicked() {
                act(actions, "time.set", json!({"hours": val}));
            }
        }
    });

    ui.add_space(10.0);
    ui.label(RichText::new("Date order").size(SMALL).color(theme.muted));
    ui.horizontal(|ui| {
        let cur = view.time.chosen.dates;
        for (val, label, chosen) in [
            ("auto", "Auto (system)", cur.is_none()),
            ("month-day", "Month Day (Nov 3)", cur == Some(Dates::MonthDay)),
            ("day-month", "Day Month (3 Nov)", cur == Some(Dates::DayMonth)),
        ] {
            let btn = egui::Button::new(RichText::new(label).size(SMALL).color(if chosen { theme.on_accent } else { theme.text }))
                .fill(if chosen { theme.accent } else { theme.chip })
                .corner_radius(6);
            if ui.add(btn).clicked() {
                act(actions, "time.set", json!({"dates": val}));
            }
        }
    });

    ui.add_space(12.0);
    ui.label(RichText::new(format!("Time zone (currently {})", view.time.zone)).size(SMALL).color(theme.muted));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut form.tz_draft).desired_width(220.0).hint_text("e.g. America/New_York or UTC"));
        if ui.button("Apply").clicked() {
            let z = form.tz_draft.trim();
            act(actions, "time.set", json!({"zone": if z.is_empty() { "auto" } else { z }}));
        }
        if ui.button("Auto").clicked() {
            form.tz_draft.clear();
            act(actions, "time.set", json!({"zone": "auto"}));
        }
    });
}

fn draw_privacy_tab(ui: &mut Ui, view: &View, settings: &SettingsView, theme: &Theme, actions: &mut Actions) {
    ui.label(strong(ui, RichText::new("Privacy & local cache").size(15.0)).color(theme.text));
    ui.add_space(8.0);

    let mut ext = settings.external_previews;
    if ui.checkbox(&mut ext, "Fetch OpenGraph previews for non-Microsoft https:// links").changed() {
        act(actions, "previews.external", json!({"on": ext}));
    }
    ui.add(
        egui::Label::new(
            RichText::new("External link previews run without Microsoft tokens and block private/loopback addresses.").size(SMALL).color(theme.muted),
        )
        .wrap(),
    );

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(10.0);

    let mut keep = view.account.keep_saved;
    if ui.checkbox(&mut keep, "Keep a private local offline copy for instant startup").changed() {
        act(actions, "cache.setKeep", json!({"keep": keep}));
    }
    ui.add(
        egui::Label::new(
            RichText::new(
                "Stores recent messages and avatars with owner-only permissions (never stores auth tokens; those live strictly in your OS keychain).",
            )
            .size(SMALL)
            .color(theme.muted),
        )
        .wrap(),
    );
    if let Some(dir) = &view.account.cache_dir {
        ui.add_space(4.0);
        ui.label(RichText::new(format!("Cache folder: {dir}")).monospace().size(SMALL).color(theme.muted));
    }
    ui.add_space(8.0);
    let clear = ui.button(RichText::new("Clear local cache").color(theme.error));
    clear.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Clear local cache"));
    if clear.clicked() {
        act(actions, "cache.clear", json!({}));
    }

    ui.add_space(12.0);
    ui.separator();
    ui.add_space(8.0);
    let privacy = ui.link(RichText::new("Privacy statement & local data deletion").color(theme.accent));
    privacy.widget_info(|| WidgetInfo::labeled(Role::Link, true, "Privacy statement & local data deletion"));
    if privacy.clicked() {
        act(actions, "link.open", json!({"url": "https://github.com/CoreyKaylor/hallway/blob/main/PRIVACY.md"}));
    }
}

fn strong(ui: &Ui, text: RichText) -> RichText {
    crate::fonts::strong_text(ui.ctx(), text)
}
