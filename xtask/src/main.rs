//! Workspace tooling: `cargo xtask ci | layers | wasm | web | emoji | licenses`.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, ExitCode};

use serde_json::Value;

/// Each workspace crate's layer. A crate may depend only on crates of a lower layer (or the same
/// layer where listed in SAME_LAYER_OK).
const LAYERS: &[(&str, u8)] = &[
    ("hallway-model", 0),
    ("hallway-provider", 1),
    ("hallway-fixtures", 1),
    ("hallway-http", 1),
    ("hallway-relay-protocol", 1),
    ("hallway-auth", 2),
    ("hallway-graph", 3),
    ("hallway-net", 4),
    ("hallway-web", 4),
    ("hallway-notify", 4),
    ("hallway-engine", 5),
    ("hallway-automation", 5),
    ("hallway-control", 6),
    ("hallway-tui", 6),
    ("hallway-mcp", 6),
    ("hallway-settings", 6),
    ("hallway-cli", 7),
    ("hallway-tui-app", 7),
    ("hallway-ui-egui", 6),
    ("hallway-desktop", 7),
    ("hallway-web-app", 7),
    ("hallway-relay", 7),
];
const SAME_LAYER_OK: &[(&str, &str)] = &[
    ("hallway-fixtures", "hallway-provider"),
    ("hallway-automation", "hallway-engine"),
    ("hallway-mcp", "hallway-tui"),
    ("hallway-mcp", "hallway-control"),
    // The desktop answers `ui.render` with the terminal's text rendering of the same view.
    ("hallway-ui-egui", "hallway-tui"),
];
/// UI toolkits nothing below L6 may depend on.
const UI_CRATES: &[&str] = &["ratatui", "crossterm", "egui", "eframe", "winit", "wgpu"];
/// Crates that must build for wasm32-unknown-unknown (the web build).
const WASM_CRATES: &[&str] = &[
    "hallway-model",
    "hallway-provider",
    "hallway-fixtures",
    "hallway-http",
    "hallway-relay-protocol",
    "hallway-auth",
    "hallway-graph",
    "hallway-engine",
    "hallway-automation",
    "hallway-ui-egui",
    "hallway-web",
    "hallway-notify",
    "hallway-web-app",
];

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let result = match task.as_str() {
        "layers" => layers(),
        "wasm" => wasm(),
        "ci" => ci(),
        "web" => web(),
        "emoji" => emoji(std::env::args().nth(2), std::env::args().nth(3)),
        "licenses" => licenses(std::env::args().nth(2).as_deref() == Some("--check")),
        _ => Err("usage: cargo xtask ci | layers | wasm | web | emoji <emoji.json> <commit> | licenses [--check]".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask {task}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cargo(args: &[&str]) -> Result<(), String> {
    eprintln!("» cargo {}", args.join(" "));
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())).args(args).status().map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("cargo {} failed", args.join(" "))) }
}

fn metadata() -> Result<Value, String> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

/// Every crate's dependencies respect the layers, and nothing below L6 uses a UI toolkit.
fn layers() -> Result<(), String> {
    let layer: BTreeMap<&str, u8> = LAYERS.iter().copied().collect();
    let meta = metadata()?;
    let mut problems = Vec::new();
    for pkg in meta["packages"].as_array().into_iter().flatten() {
        let name = pkg["name"].as_str().unwrap_or("");
        if name == "xtask" {
            continue;
        }
        let Some(&mine) = layer.get(name) else {
            problems.push(format!("{name} has no layer: add it to LAYERS in xtask/src/main.rs"));
            continue;
        };
        for dep in pkg["dependencies"].as_array().into_iter().flatten() {
            if dep["kind"].as_str() == Some("dev") {
                continue;
            }
            let d = dep["name"].as_str().unwrap_or("");
            if mine < 6 && UI_CRATES.contains(&d) {
                problems.push(format!("{name} (L{mine}) depends on UI toolkit {d}"));
            }
            if let Some(&theirs) = layer.get(d) {
                let same_ok = SAME_LAYER_OK.contains(&(name, d));
                if theirs > mine || (theirs == mine && !same_ok) {
                    problems.push(format!("{name} (L{mine}) depends on {d} (L{theirs})"));
                }
            }
        }
    }
    if problems.is_empty() {
        eprintln!("layers: ok");
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// The engine and below build for the web.
fn wasm() -> Result<(), String> {
    let installed = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("wasm32-unknown-unknown"));
    if !installed.unwrap_or(false) {
        return Err("the wasm32-unknown-unknown target is not installed (rustup target add wasm32-unknown-unknown); not checked".into());
    }
    let mut args = vec!["check", "--target", "wasm32-unknown-unknown"];
    for c in WASM_CRATES {
        args.push("-p");
        args.push(c);
    }
    cargo(&args)
}

/// The web build into `out/web` with Trunk (`cargo install trunk --locked`), which writes the
/// page's loader; serve that folder over HTTPS or from localhost (docs/web.md).
fn web() -> Result<(), String> {
    let status = Command::new("trunk")
        .current_dir("apps/hallway-web")
        .args(["build", "--release", "--public-url", "./", "--dist", "../../out/web", "index.html"])
        .status()
        .map_err(|e| format!("trunk: {e} (install it with `cargo install trunk --locked`)"))?;
    if status.success() { Ok(()) } else { Err("trunk build failed".into()) }
}

/// Where the generated emoji table goes.
const EMOJI_TABLE: &str = "crates/engine/src/emoji/table.rs";

/// The engine's emoji table from github/gemoji's `db/emoji.json` (MIT): every emoji with its
/// `:names:`, the words that find it and what it is, in gemoji's order.
fn emoji(path: Option<String>, commit: Option<String>) -> Result<(), String> {
    let (Some(path), Some(commit)) = (path, commit) else {
        return Err("usage: cargo xtask emoji <path to gemoji's db/emoji.json> <gemoji commit it came from>".into());
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let list: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    let mut categories: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for e in list.as_array().ok_or("emoji.json is not a list")? {
        let field = |k: &str| e[k].as_str().unwrap_or_default().to_string();
        let words =
            |k: &str| e[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| format!("{s:?}")).collect::<Vec<_>>().join(", ");
        let category = field("category");
        let index = categories.iter().position(|c| *c == category).unwrap_or_else(|| {
            categories.push(category.clone());
            categories.len() - 1
        });
        rows.push(format!(
            "    Emoji {{ emoji: {:?}, names: &[{}], tags: &[{}], description: {:?}, category: {index}, tones: {} }},",
            field("emoji"),
            words("aliases"),
            words("tags"),
            field("description"),
            e["skin_tones"].as_bool().unwrap_or(false)
        ));
    }
    let out = format!(
        "//! Generated by `cargo xtask emoji` from github/gemoji's db/emoji.json (MIT, Copyright (c) 2019\n\
         //! GitHub, Inc.), commit {commit}. Do not edit; regenerate.\n\n\
         use super::Emoji;\n\n\
         /// The categories, in order.\n\
         pub(crate) const CATEGORIES: &[&str] = &[{}];\n\n\
         /// Every emoji, in gemoji's order.\n\
         pub(crate) const TABLE: &[Emoji] = &[\n{}\n];\n",
        categories.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>().join(", "),
        rows.join("\n")
    );
    std::fs::write(EMOJI_TABLE, out).map_err(|e| format!("{EMOJI_TABLE}: {e}"))?;
    let status = Command::new("rustfmt").args(["--edition", "2024", EMOJI_TABLE]).status().map_err(|e| format!("rustfmt: {e}"))?;
    if !status.success() {
        return Err("rustfmt failed".into());
    }
    eprintln!("emoji: {} emoji in {EMOJI_TABLE}", rows.len());
    Ok(())
}

/// Where the generated third-party license bundle goes.
const THIRD_PARTY_LICENSES: &str = "THIRD_PARTY_LICENSES.txt";

fn full_metadata() -> Result<Value, String> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["metadata", "--locked", "--format-version", "1"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("cargo metadata failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

fn normalize_text(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

fn is_license_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("license")
        || lower.starts_with("licence")
        || lower.starts_with("copying")
        || lower.starts_with("notice")
        || lower.starts_with("unlicense")
}

fn collect_crate_license_files(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_license_filename(n))
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        if let Ok(text) = std::fs::read_to_string(dir.join(&name)) {
            let norm = normalize_text(&text);
            if !norm.is_empty() {
                out.push((name, norm));
            }
        }
    }
    out
}

fn append_asset_license(out: &mut String, title: &str, path: &Path) -> Result<(), String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    out.push_str(&format!("--- {title} ---\n\n{}\n\n", normalize_text(&raw)));
    Ok(())
}

fn append_bundled_assets(out: &mut String, epaint_fonts_dir: Option<&Path>) -> Result<(), String> {
    out.push_str("================================================================================\n");
    out.push_str("SECTION 1: EMBEDDED FONTS, EMOJI DATA, AND COLOUR THEMES\n");
    out.push_str("================================================================================\n\n");
    append_asset_license(out, "Inter Variable (v4.1) — SIL Open Font License 1.1", Path::new("crates/ui-egui/fonts/Inter-OFL.txt"))?;
    append_asset_license(out, "Noto Color Emoji (v2.051) — SIL Open Font License 1.1", Path::new("crates/ui-egui/fonts/Noto-COLRv1-OFL.txt"))?;

    let fonts_dir = epaint_fonts_dir.ok_or("epaint_default_fonts crate not found in cargo metadata")?;
    for (title, file) in [
        ("Ubuntu Light (epaint_default_fonts) — Ubuntu Font Licence 1.0", "UFL.txt"),
        ("Hack (epaint_default_fonts) — MIT / Bitstream Vera", "Hack-Regular.txt"),
        ("Noto Emoji (epaint_default_fonts) — SIL Open Font License 1.1", "OFL.txt"),
        ("emoji-icon-font (epaint_default_fonts) — MIT", "emoji-icon-font-mit-license.txt"),
        ("egui-icons (epaint_default_fonts)", "egui-icons.txt"),
    ] {
        append_asset_license(out, title, &fonts_dir.join(file))?;
    }

    out.push_str("--- Emoji data & Colour themes (MIT) ---\n\n");
    out.push_str("The following third-party data and colour palettes are used under the MIT License:\n");
    out.push_str("- github/gemoji db/emoji.json — Copyright (c) 2019 GitHub, Inc.\n");
    out.push_str("- Solarized — Copyright (c) 2011 Ethan Schoonover\n");
    out.push_str("- Catppuccin — Copyright (c) 2021 Catppuccin\n");
    out.push_str("- Gruvbox — Copyright (c) 2012 Pavel Pertsev\n");
    out.push_str("- Nord — Copyright (c) 2016 Arctic Ice Studio and Sven Greb\n");
    out.push_str("- Dracula — Copyright (c) 2016 Dracula Theme\n");
    out.push_str("- Tokyo Night — Copyright (c) 2018 enkia\n");
    out.push_str("- Rosé Pine — Copyright (c) 2023 Rosé Pine\n\n");
    out.push_str("Permission is hereby granted, free of charge, to any person obtaining a copy\n");
    out.push_str("of this software and associated documentation files (the \"Software\"), to deal\n");
    out.push_str("in the Software without restriction, including without limitation the rights\n");
    out.push_str("to use, copy, modify, merge, publish, distribute, sublicense, and/or sell\n");
    out.push_str("copies of the Software, and to permit persons to whom the Software is\n");
    out.push_str("furnished to do so, subject to the following conditions:\n\n");
    out.push_str("The above copyright notice and this permission notice shall be included in all\n");
    out.push_str("copies or substantial portions of the Software.\n\n");
    out.push_str("THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR\n");
    out.push_str("IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,\n");
    out.push_str("FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE\n");
    out.push_str("AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER\n");
    out.push_str("LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,\n");
    out.push_str("OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE\n");
    out.push_str("SOFTWARE.\n\n");
    Ok(())
}

fn generate_licenses() -> Result<String, String> {
    let meta = full_metadata()?;
    let mut pkgs: Vec<(&str, &str, &str, &str, &Path)> = Vec::new();
    let mut epaint_fonts_dir = None;

    for pkg in meta["packages"].as_array().into_iter().flatten() {
        if pkg["source"].is_null() {
            continue;
        }
        let name = pkg["name"].as_str().unwrap_or("");
        let version = pkg["version"].as_str().unwrap_or("");
        let license = pkg["license"].as_str().or_else(|| pkg["license_file"].as_str()).unwrap_or("UNSPECIFIED");
        let url = pkg["repository"].as_str().or_else(|| pkg["homepage"].as_str()).unwrap_or("");
        let manifest = pkg["manifest_path"].as_str().unwrap_or("");
        let dir = Path::new(manifest).parent().unwrap_or_else(|| Path::new(""));
        if name == "epaint_default_fonts" {
            epaint_fonts_dir = Some(dir.join("fonts"));
        }
        pkgs.push((name, version, license, url, dir));
    }
    pkgs.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));

    let mut out = String::with_capacity(256 * 1024);
    out.push_str("Hallway — Third-Party Licenses and Notices\n");
    out.push_str("Generated by `cargo xtask licenses` from Cargo.lock and bundled assets.\n");
    out.push_str("See also LICENSE-MIT, LICENSE-APACHE, NOTICE, and ATTRIBUTION.md.\n\n");

    append_bundled_assets(&mut out, epaint_fonts_dir.as_deref())?;

    out.push_str("================================================================================\n");
    out.push_str("SECTION 2: THIRD-PARTY RUST CRATE INVENTORY\n");
    out.push_str("================================================================================\n\n");
    let mut by_text: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, version, license, url, dir) in &pkgs {
        if url.is_empty() {
            out.push_str(&format!("- {name} {version} | {license}\n"));
        } else {
            out.push_str(&format!("- {name} {version} | {license} | {url}\n"));
        }
        for (fname, text) in collect_crate_license_files(dir) {
            by_text.entry(text).or_default().push(format!("{name} {version} ({fname})"));
        }
    }
    out.push('\n');

    out.push_str("================================================================================\n");
    out.push_str("SECTION 3: THIRD-PARTY CRATE LICENSE AND NOTICE TEXTS\n");
    out.push_str("================================================================================\n\n");
    let mut groups: Vec<(Vec<String>, String)> = by_text
        .into_iter()
        .map(|(text, mut crates)| {
            crates.sort();
            crates.dedup();
            (crates, text)
        })
        .collect();
    groups.sort_by(|a, b| a.0.cmp(&b.0));

    for (crates, text) in groups {
        out.push_str("--- Applies to: ");
        out.push_str(&crates.join(", "));
        out.push_str(" ---\n\n");
        out.push_str(&text);
        out.push_str("\n\n");
    }

    for marker in ["SIL OPEN FONT LICENSE", "UBUNTU FONT LICENCE", "BoringSSL", "Community Data License Agreement", "UNICODE LICENSE V3"] {
        if !out.contains(marker) {
            return Err(format!("generated license bundle is missing expected section: {marker}"));
        }
    }
    Ok(out)
}

fn licenses(check: bool) -> Result<(), String> {
    let generated = generate_licenses()?;
    if check {
        let existing = std::fs::read_to_string(THIRD_PARTY_LICENSES)
            .map_err(|e| format!("{THIRD_PARTY_LICENSES}: {e} (run `cargo xtask licenses` to generate)"))?;
        if normalize_text(&existing) != normalize_text(&generated) {
            return Err(format!("{THIRD_PARTY_LICENSES} is out of date; run `cargo xtask licenses`"));
        }
        eprintln!("licenses: ok");
        return Ok(());
    }
    std::fs::write(THIRD_PARTY_LICENSES, &generated).map_err(|e| format!("{THIRD_PARTY_LICENSES}: {e}"))?;
    eprintln!("licenses: wrote {} bytes to {THIRD_PARTY_LICENSES}", generated.len());
    Ok(())
}

fn ci() -> Result<(), String> {
    cargo(&["fmt", "--all", "--check"])?;
    layers()?;
    licenses(true)?;
    cargo(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    cargo(&["test", "--workspace"])?;
    match wasm() {
        Err(e) if e.contains("not installed") => eprintln!("wasm: skipped: {e}"),
        other => other?,
    }
    Ok(())
}
