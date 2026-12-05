//! hallway on the desktop.
//!
//! `hallway --scenario busy-org --control 7990` runs on a fixture persona with the control
//! channel on port 7990 (docs/control-protocol.md): `hallway-cli send 7990 ui.screenshot`
//! returns a PNG of the window, and every other method works as it does in the terminal app.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use clap::Parser;
use hallway_notify::IconBadge;
use hallway_settings::manager::{AccountManager, LaunchOptions};
use hallway_ui_egui::{ChatApp, answer, screenshot_reply};

#[derive(Parser)]
#[command(version, about = "Hallway — Skip the maze. A fast, structured Rust client for Microsoft Teams.")]
struct Args {
    /// Run offline on a fixture persona (busy-org, new-user, rtl-long-names, flaky-network) or scenario file instead of signing in.
    #[arg(long, conflicts_with = "graph")]
    scenario: Option<String>,
    /// Connect to your Microsoft Teams account through Microsoft Graph (the default when --scenario is omitted).
    #[arg(long)]
    graph: bool,
    /// Another app registration's client id; without it, your saved profile or Hallway's built-in registration (docs/graph.md).
    #[arg(long, env = "HALLWAY_CLIENT_ID")]
    client_id: Option<String>,
    /// Tenant id or domain; `organizations` by default.
    #[arg(long, env = "HALLWAY_TENANT")]
    tenant: Option<String>,
    /// Dark colours (our dark theme, unless a theme is chosen).
    #[arg(long)]
    dark: bool,
    /// Colour theme: auto, light, dark, solarized-dark, catppuccin-mocha, nord, … Kept in the
    /// settings file, like `appearance.set`.
    #[arg(long)]
    theme: Option<String>,
    /// Open the control channel, on this port or the default one (7990, or the next free one).
    #[arg(long, num_args = 0..=1, default_missing_value = "0")]
    control: Option<u16>,
    /// Use this control token instead of making one (or set HALLWAY_CONTROL_TOKEN).
    #[arg(long)]
    control_token: Option<String>,
}

/// Platform-native dock/launcher badge updater supplementing the dynamic RGBA window icon:
/// - Linux: `com.canonical.Unity.LauncherEntry` D-Bus signal for `application://hallway.desktop`.
/// - macOS: `NSApplication.dockTile.badgeLabel` (`"1"`..`"99"` / `"99+"`, `"•"`, or cleared).
/// - Windows/other: handled directly by `egui::ViewportCommand::Icon`.
struct PlatformBadge {
    #[cfg(all(unix, not(target_os = "macos")))]
    launcher: Option<hallway_notify::desktop::LauncherBadge>,
}

impl PlatformBadge {
    fn new() -> Self {
        Self {
            #[cfg(all(unix, not(target_os = "macos")))]
            launcher: hallway_notify::desktop::LauncherBadge::connect().ok(),
        }
    }

    fn set(&mut self, badge: IconBadge) {
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.set(badge);
        }
        #[cfg(target_os = "macos")]
        set_macos_dock_badge(badge);
        #[cfg(not(any(unix, target_os = "macos")))]
        let _ = badge;
    }
}

#[cfg(target_os = "macos")]
fn set_macos_dock_badge(badge: IconBadge) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let label = match badge {
        IconBadge::None => None,
        IconBadge::Dot => Some(NSString::from_str("•")),
        IconBadge::Count(_) => badge.count_label().map(|s| NSString::from_str(&s)),
    };
    NSApplication::sharedApplication(mtm).dockTile().setBadgeLabel(label.as_deref());
}

struct Desktop {
    app: ChatApp,
    server: Option<hallway_control::Server>,
    manager: AccountManager,
    platform_badge: PlatformBadge,
    last_icon_badge: Option<IconBadge>,
}

impl eframe::App for Desktop {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.logic(ctx);
        if let Some(server) = &self.server {
            for req in server.requests.try_iter() {
                req.started.store(true, Ordering::SeqCst);
                if req.method == "ui.screenshot" {
                    // Answered from the next frame, by the renderer.
                    let reply = req.reply.clone();
                    let revision = self.app.host.session.revision();
                    ctx.request_screenshot(move |image| {
                        let _ = reply.send(hallway_control::reply(screenshot_reply(&image, revision)));
                    });
                    ctx.request_repaint();
                    continue;
                }
                let mut outcome = answer(&mut self.app.host, &req.method, &req.params);
                if req.method == "ui.memory"
                    && let Ok(v) = &mut outcome
                {
                    v["textures"] = textures(ctx);
                }
                self.app.quit |= outcome.as_ref().is_ok_and(|v| v.get("quit") == Some(&serde_json::Value::Bool(true)));
                let _ = req.reply.send(hallway_control::reply(outcome));
            }
        }
        if self.manager.tick(&mut self.app.host) {
            self.app.reset_account_cache();
        }
        let icon_badge = self.app.icon_badge();
        if self.last_icon_badge != Some(icon_badge) {
            self.last_icon_badge = Some(icon_badge);
            self.platform_badge.set(icon_badge);
        }
        if self.app.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // The provider or background sign-in answers between frames: look again soon while active.
        let soon = self.app.host.working() || self.manager.signing_in();
        ctx.request_repaint_after(Duration::from_millis(if soon { 100 } else { 1000 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
    }

    fn on_exit(&mut self) {
        self.platform_badge.set(IconBadge::None);
        self.manager.shutdown(&mut self.app.host);
    }
}

/// The window's textures, largest first, with their total: what `ui.memory` adds on the desktop.
fn textures(ctx: &egui::Context) -> serde_json::Value {
    let manager = ctx.tex_manager();
    let manager = manager.read();
    let mut list: Vec<(usize, serde_json::Value)> = manager
        .allocated()
        .map(|(_, meta)| {
            let bytes = meta.bytes_used();
            (bytes, serde_json::json!({"name": meta.name, "size": meta.size, "bytes": bytes}))
        })
        .collect();
    list.sort_by_key(|t| std::cmp::Reverse(t.0));
    let total: usize = list.iter().map(|t| t.0).sum();
    serde_json::json!({"count": list.len(), "bytes": total, "list": list.into_iter().map(|t| t.1).collect::<Vec<_>>()})
}

fn main() {
    if let Err(e) = run(Args::parse()) {
        eprintln!("hallway: {e}");
        std::process::exit(1);
    }
}

/// Ask the operating system's native file chooser for one or more files to stage in the composer.
fn pick_files() -> Vec<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let script = r#"set chosen to choose file with prompt "Attach files" with multiple selections allowed
set out to ""
repeat with f in chosen
    set out to out & POSIX path of f & linefeed
end repeat
return out"#;
        let Ok(out) = std::process::Command::new("osascript").args(["-e", script]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        return String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(std::path::PathBuf::from).collect();
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) =
            std::process::Command::new("zenity").args(["--file-selection", "--multiple", "--separator=\n", "--title=Attach files"]).output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(std::path::PathBuf::from).collect();
        }
        if let Ok(out) = std::process::Command::new("kdialog").args(["--getopenfilename", ".", "--multiple", "--separate-output"]).output()
            && out.status.success()
        {
            return String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(std::path::PathBuf::from).collect();
        }
        Vec::new()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

fn run(args: Args) -> Result<(), String> {
    // The window, once it exists: relay pushes and control requests wake it immediately instead
    // of waiting for the idle repaint timer.
    let window: Arc<OnceLock<egui::Context>> = Arc::default();
    let relay_window = window.clone();
    let relay_wake: hallway_net::WakeCallback = Arc::new(move || {
        if let Some(ctx) = relay_window.get() {
            ctx.request_repaint();
        }
    });
    let (manager, host, _) = AccountManager::start(LaunchOptions {
        scenario: args.scenario,
        client_id: args.client_id,
        tenant: args.tenant,
        theme: args.theme,
        wake: Some(relay_wake),
    })?;
    let server = match args.control {
        Some(port) => {
            let w = window.clone();
            let wake = move || {
                if let Some(ctx) = w.get() {
                    ctx.request_repaint();
                }
            };
            let s = hallway_control::start((port != 0).then_some(port), args.control_token, wake).map_err(|e| format!("control channel: {e}"))?;
            match &s.token_path {
                Some(p) => eprintln!("hallway: control channel on 127.0.0.1:{}; token in {}", s.port, p.display()),
                None => eprintln!("hallway: control channel on 127.0.0.1:{} (token you chose)", s.port),
            }
            Some(s)
        }
        None => None,
    };
    let mut app = ChatApp::new(host);
    app.dark = args.dark;
    app.follow_system = !args.dark;
    app.macos_titlebar = cfg!(target_os = "macos");
    app.set_file_picker(pick_files);
    app.set_url_opener(hallway_net::open_url);
    // The desktop's notifications, or why there are none (macOS and Windows need the installed app).
    app.set_notifier(hallway_notify::native());
    let viewport = egui::ViewportBuilder::default()
        .with_app_id("hallway")
        .with_title("Hallway")
        .with_icon(hallway_ui_egui::app_icon())
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([480.0, 360.0]);
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false);
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Wgpu, ..Default::default() };
    eframe::run_native(
        "Hallway",
        options,
        Box::new(move |cc| {
            // Before the first frame, so the installed fonts start indexing at once.
            hallway_ui_egui::fonts::install(&cc.egui_ctx, hallway_ui_egui::fonts::Installed::Background);
            let _ = window.set(cc.egui_ctx.clone());
            Ok(Box::new(Desktop { app, server, manager, platform_badge: PlatformBadge::new(), last_icon_badge: None }))
        }),
    )
    .map_err(|e| e.to_string())
}
