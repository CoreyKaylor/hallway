# Attribution

Direct dependencies and their licences. All are on the Craft licence allowlist
(storytold/craft-contrib `standards/licences.md`). Run `cargo tree -e normal --prefix none` for the
full graph before a release and update this table.

| Crate | Used for | Licence |
|---|---|---|
| craft-control, craft-mcp-server, craft-html (storytold/craft-libs) | Control channel, MCP server, reading message HTML | MIT OR Apache-2.0 |
| sha2, base64 | PKCE sign-in | MIT OR Apache-2.0 |
| ureq | HTTPS on the desktop | MIT OR Apache-2.0 |
| rustls, ring, webpki-roots (through ureq) | TLS, its cryptography and root certificates | Apache-2.0 OR ISC OR MIT; Apache-2.0 AND ISC; CDLA-Permissive-2.0 |
| getrandom | Randomness for sign-in | MIT OR Apache-2.0 |
| keyring (zbus on Linux) | Tokens in the OS keychain | MIT OR Apache-2.0; MIT |
| serde, serde_json | Data and wire formats | MIT OR Apache-2.0 |
| chrono | Dates and times | MIT OR Apache-2.0 |
| chrono-tz (IANA tz database), iana-time-zone | Time zones that follow daylight saving; the system's zone for "auto" | MIT OR Apache-2.0; tz data LicenseRef-Public-Domain |
| ratatui | Terminal UI | MIT |
| egui, eframe, egui-wgpu, egui-winit, winit (storytold forks), wgpu, accesskit | Desktop UI, its window and renderer, accessibility | MIT OR Apache-2.0 |
| Inter Variable (rsms/inter v4.1, `InterVariable.ttf`, in `crates/ui-egui/fonts` with its licence) | UI typeface for desktop and web across regular (400), semibold (600), and bold (700) weights | OFL-1.1 |
| Noto Color Emoji (googlefonts/noto-emoji v2.051, `Noto-COLRv1.ttf`, in `crates/ui-egui/fonts` with its licence) | Every emoji in colour on the desktop and the web, drawn through epaint's `color_fonts` (vello_cpu) | OFL-1.1; vello_cpu MIT OR Apache-2.0 |
| github/gemoji `db/emoji.json` (commit fadaeaf, generated into `crates/engine/src/emoji/table.rs` by `cargo xtask emoji`) | The emoji set and the shared `:names:` typed for them | MIT (Copyright (c) 2019 GitHub, Inc.) |
| epaint_default_fonts (through egui) | Bundled fonts: Ubuntu Light, Hack, Noto Emoji, emoji-icon-font | (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0; Hack is MIT with Bitstream Vera; emoji-icon-font is MIT |
| craft-png (storytold/craft-libs), png | Screenshots as PNG; fixture pictures | MIT OR Apache-2.0 |
| craft-image-codecs (storytold/craft-libs), with image, tiff, exr, image-webp, zune-jpegxl, jpeg-encoder, gif, qoi | Reading pictures in messages | MIT OR Apache-2.0; exr BSD-3-Clause; jpeg-encoder (MIT OR Apache-2.0) AND IJG |
| craft-ui, craft-i18n (storytold/craft-libs), with fontique, skrifa, read-fonts, unicode-script, icu4x | The desktop's font stack (installed fonts for scripts Inter lacks) and widget styling | MIT OR Apache-2.0; icu4x Unicode-3.0 |
| craft-keymap, craft-settings (storytold/craft-libs), with toml_edit, dirs | Shortcuts and their overrides; the settings file | MIT OR Apache-2.0 |
| wasm-bindgen, wasm-bindgen-futures, js-sys, web-sys, egui_glow, glow (web build) | The browser: fetch, storage, crypto, the canvas and WebGL | MIT OR Apache-2.0 |
| Colour themes (`crates/engine/src/appearance.rs`): Solarized (Ethan Schoonover), Catppuccin, Gruvbox (Pavel Pertsev), Nord (Arctic Ice Studio), Dracula, Tokyo Night (enkia), Rosé Pine | Their palettes, mapped onto this app's surfaces; colours too faint to read on a surface are adjusted toward black or white | MIT each |
| egui_kittest (tests and the shots example) | Driving the desktop UI headlessly; offscreen rendering | MIT OR Apache-2.0 |
| crossterm | Terminal input and output | MIT |
| unicode-width | Text width | MIT OR Apache-2.0 |
| clap | Command lines | MIT OR Apache-2.0 |
| insta (tests) | Snapshot review | Apache-2.0 |

Assets: Inter Variable and Noto Color Emoji above, each unmodified and under its own name with its OFL-1.1 licence beside it. Data: the gemoji emoji list above, as a generated table. Fixtures: original synthetic data, provenance in each scenario's `provenance` field.
