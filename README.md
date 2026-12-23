<p align="center">
  <img src="docs/assets/logo.svg" alt="Hallway logo" width="112" height="112">
</p>

<h1 align="center">Hallway</h1>

<p align="center">
  <strong>Skip the maze. A fast, structured Rust client for Microsoft Teams.</strong>
</p>

<p align="center">
  Native desktop, terminal, and web — built in pure Rust on Microsoft Graph.
</p>

<p align="center">
  <a href="https://github.com/CoreyKaylor/hallway/actions/workflows/ci.yml">
    <img src="https://github.com/CoreyKaylor/hallway/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI">
  </a>
</p>

<p align="center">
  <img src="docs/assets/screenshots/hero-dark.png" alt="Hallway desktop app showing channels, unreads, inline mentions, and rich message cards" width="960">
</p>

---

Workplace chat shouldn't feel like fighting a browser tab. **Hallway** brings calm, keyboard-first order to Microsoft Teams without asking anyone else to switch: it connects strictly through official **Microsoft Graph** APIs, so teammates on the official Teams apps see ordinary messages, threads, reactions, and statuses.

## Highlights

### Calm, focus-first sidebar & 3-pane threads
Everything you actually need stays within reach, and noise stays out of the way:
- **Unreads** (`Ctrl+Shift+A`) and **Threads** (`Ctrl+Shift+T`) gather messages asking for attention — mentions first — so you can catch up without clicking through twenty channels.
- **Starred** chats, custom **Sections**, disambiguated `#channel` and `#team:channel` names, compact status badges beside teammates' names, and a collapsed, quiet **Meetings** group that only interrupts when someone mentions you.
- **Side-by-side Threads & Channel Details** keep replies, channel descriptions, members, and shared files in their own right-hand pane without losing your place in the main timeline.

<p align="center">
  <img src="docs/assets/screenshots/threads-dark.png" alt="Hallway three-pane view with sidebar, channel timeline, and open thread pane" width="900">
</p>

### Rich live-preview composer & Markdown
Write naturally in Markdown with clean, live formatting that delivers natively to Microsoft Teams:
- **Live-styled editing with clean hidden markers** — `**bold**`, `_italic_`, `~~strike~~`, `` `code` ``, quotes, lists, and `[links](url)` style as you type, with a formatting toolbar that expands on focus and adapts cleanly to narrow thread panes.
- **Clipboard & drag-and-drop media** — paste text or screenshots straight from the clipboard, or drag and drop images and files into a staged thumbnail tray; inline images upload via Graph `hostedContents` alongside your formatted caption.
- **Formatted Markdown everywhere** — pasted Markdown documents (headings, lists, code blocks, horizontal rules, and pipe tables) convert cleanly to Teams-compatible HTML, and `.md` file attachments render as compact inline previews with a full-width document viewer.

<p align="center">
  <img src="docs/assets/screenshots/rich-composer-dark.png" alt="Hallway live-preview rich composer with formatting toolbar and rendered Markdown table in the timeline" width="900">
</p>

### Keyboard-first speed everywhere
Every navigation step, message action, and search is built to stay on the keyboard (and works with the mouse whenever you prefer):
- **Instant Quick Switcher (`Ctrl+K`)** — jump across people, channels, and meetings in a couple of keystrokes, or pick multiple people to start a group chat directly from your organisation's directory.
- **Structured Search (`Ctrl+F`)** — filter with `from:@name`, `in:#channel`, `before:` / `after:` / `on:`, `has:file|link|image|reaction`, and `"exact phrases"`.
- **Slash Commands & Autocomplete** — `/status`, `/brb`, `/away`, `/busy`, `/dnd`, `/remind`, `/meet`, `/upload`, `/search`, `:shortcode:` emoji autocomplete with skin-tone preferences, `@mention` and `#channel` autocomplete, and customizable shortcuts.

<p align="center">
  <img src="docs/assets/screenshots/quick-switcher-dark.png" alt="Hallway Ctrl+K quick switcher filtering people, channels, and meetings" width="900">
</p>

### Expressive statuses that sync natively with Teams
Turn plain Teams availability into something genuinely useful — and readable at a glance:
- **Emoji status badges** appear beside teammates in the sidebar, message timelines, DM headers, and profile cards (with full status text and expiry on hover).
- **One-click Presets** (`🎧 Deep focus`, `📅 In a meeting`, `☕ Coffee break`, `🍲 Out for lunch`, `🏡 Working remotely`, `🌴 Vacationing`, plus your own custom presets synced via OneDrive) pair expressive statuses with Teams availability (`Do Not Disturb`, `Busy`, `Be Right Back`, `Away`, `Offline`) and automatic expiry.
- **Quick shortcuts** — press `Ctrl+Shift+Y` or type `/status` to open the editor, `/status 🎧 Deep focus for 2h` to set inline, or `/status clear` to clear your status and return availability to automatic.

<p align="center">
  <img src="docs/assets/screenshots/status-editor-dark.png" alt="Hallway status editor modal with emoji picker, auto-clear expiry, Teams availability pairing, and presets" width="900">
</p>

### Desktop, Terminal & Web — one consistent experience
- **Native Desktop (`hallway`)** — GPU-accelerated Rust UI (`egui` + `wgpu`) with inline images, document previews, link cards, desktop notifications, and instant startup from a private local cache.
- **Terminal App (`hallway-tui`)** — the same sidebar, threads, reactions, search, and keybindings right in your terminal, with inline image rendering (`kitty`, `sixel`, or Unicode blocks) and full kitty keyboard protocol support.
- **Web Build (`hallway-web`)** — the same desktop front-end compiled to WebAssembly (`docs/web.md`).
- **14 Built-in Themes** — Light, Dark (follows system), Solarized, Catppuccin, Gruvbox, Nord, Dracula, Tokyo Night, and Rosé Pine.

<p align="center">
  <img src="docs/assets/screenshots/hero-light.png" alt="Hallway desktop app in Light theme" width="900">
</p>

---

## Quick Start

### 1. Sign in directly in the app
Launch Hallway to sign in with your Microsoft work or school account right from the welcome screen (browser PKCE or device-code sign-in, no CLI step required). Tokens are stored strictly in your operating system keychain (macOS Keychain, Windows Credential Manager, or Linux Secret Service).

```sh
cargo run -p hallway-desktop                               # desktop app (--dark or --theme nord)
cargo run -p hallway-tui-app                               # terminal app (--images kitty|sixel|blocks|off)
```

To use your organisation's own Microsoft Entra app registration or add multiple work/school accounts, open **Settings → Account** (`Ctrl+,` / `Cmd+,`) or click **Custom app…** on the Sign-In screen for a built-in step-by-step setup guide. You can also sign in via the CLI (`cargo run -p hallway-cli -- login`).

### 2. Try it offline (no account needed)
Launch Hallway on a built-in synthetic organisation — or click **Try demo workspace** on the Sign-In screen:

```sh
cargo run -p hallway-desktop -- --scenario busy-org        # desktop demo
cargo run -p hallway-tui-app -- --scenario busy-org        # terminal demo
```

> **Note on sync & permissions:** Hallway uses documented Microsoft Graph v1.0 endpoints only and runs no periodic background polling timers against Teams APIs. Without a relay, conversations refresh on open (debounced) and on `F5`. For real-time push updates via Microsoft Graph change notifications, configure the self-hosted webhook relay ([docs/relay.md](docs/relay.md)) and your organisation's own Entra app registration. See [docs/graph.md](docs/graph.md) for the exact permissions and admin-consent requirements.

---

## Customization

Press `Ctrl+,` (`Cmd+,` on macOS) or click the gear icon in the sidebar to open **Settings** (Accounts & App Registration, Appearance & Themes, Notifications, Time & Dates, Privacy & Cache). Everything is saved cleanly to `~/.config/hallway/config.toml` (or your platform's standard config folder):

```toml
[appearance]
theme = "catppuccin-mocha"

[time]
hours = "12h"
dates = "month-day"

[[shortcuts]]
command = "nav.quickSwitch"
keys = ["Ctrl+P"]
```

---

## Key Shortcuts

| Action | Shortcut |
|---|---|
| Quick switcher (jump to any chat, channel, or meeting) | `Ctrl+K` |
| Settings (accounts, app registration, themes, notifications) | `Ctrl+,` |
| Search messages | `Ctrl+F` |
| Set status | `Ctrl+Shift+Y` or `/status` |
| Unreads / Threads reader | `Ctrl+Shift+A` / `Ctrl+Shift+T` |
| Browse all channels / DMs / Meetings | `Ctrl+Shift+L` / `Ctrl+Shift+K` / `Ctrl+Shift+M` |
| Previous / next conversation | `Alt+↑` / `Alt+↓` |
| Previous / next unread | `Alt+Shift+↑` / `Alt+Shift+↓` |
| Mark conversation / everything read | `Esc` / `Shift+Esc` |
| Open thread / react / edit / delete (in timeline) | `Enter` / `+` / `e` / `Delete` |

Run `hallway-cli commands` to see the complete command and shortcut catalog.

---

## For Developers & AI Agents

Hallway is **automation- and agent-friendly by design**: every user action is a registered command, everything visible on screen is inspectable as JSON, running apps expose an authenticated loopback control channel (`--control`), and `hallway-cli mcp` serves an MCP server over stdio.

- [Architecture & layer boundaries](docs/architecture.md)
- [Microsoft Graph integration & offline cache](docs/graph.md)
- [CLI reference](docs/cli.md)
- [MCP server & agent control protocol](docs/mcp.md) · [Control channel](docs/control-protocol.md)
- [Web build](docs/web.md) · [Notifications](docs/notifications.md)
- [Privacy & local data deletion](PRIVACY.md) · [Security policy](SECURITY.md)
- [Roadmap](ROADMAP.md) · [Daily workflow gaps](docs/design/ux-gaps.md)

## Licence

MIT or Apache-2.0, at your option. Not affiliated with Microsoft; see [NOTICE](NOTICE).
