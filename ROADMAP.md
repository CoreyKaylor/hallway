# Roadmap

The plan behind this file is the core-plus-plugin design. The core is Graph-only and follows the
Craft standards. Everything else lives in out-of-tree provider plug-ins.

## Phase 0: spikes (open)
- [x] Multi-tenant Entra app registration and consent in a test tenant
- [x] Graph: list chats and send, native and wasm
- [ ] Craft Link (craft-ipc) handshake with a fake provider process

## Phase 1: feedback harness (this change)
- [x] Workspace, layers (`cargo xtask layers`), AGENTS.md, licences
- [x] Provider contract v0 as data (`crates/provider`), capability flags, network seam
- [x] Fixtures: four synthetic personas, scenario files, fixture provider, fixed clock
- [x] Engine: command registry (35 commands), never-crash rollback, replayable and redactable journal, full view
- [x] Behaviour tests through the command contract (22, ~0.03 s)
- [x] Terminal UI drawn only from the view; keymap → commands; text rendering for agents
- [x] Control channel in the running app (craft-control): `ui.inspect`, `ui.render`, `ui.key`, `engine.*`
- [x] CLI: `run`, `send`, `commands`, `mcp` (headless or `--connect`), `shots`, `gallery`, `metrics`
- [x] MCP (craft-mcp-server) with automation roots
- [x] Journeys with action budgets (6)
- [x] Design rubric v0 and first decisions from the review loop
- [x] Offscreen PNG snapshots (phase 2)
- [x] `cargo xtask wasm`: engine and below build for wasm32 (checked locally; CI runners need the target)
- [x] CI, Pages, and multi-platform release workflows (`.github/workflows/`)

## Phase 2: core chat (in progress)
- [x] Entra sign-in as data (`crates/auth`): PKCE with a loopback redirect, device code, renewal
- [x] Graph provider (`crates/graph`): teams, channels, chats, messages and threads, send, reactions,
      chat read state, presence; renewal, throttling and consent errors; 12 behaviour tests on a
      scripted transport (docs/graph.md)
- [x] Desktop network (`crates/net`): HTTPS on worker threads, Microsoft-only allowlist, OS keychain
- [x] `hallway-cli login | logout | status`, `hallway-tui --graph`
- [x] Conversation summaries: only unread conversations load at start
- [x] A built-in app registration: the app's own multi-tenant public client; publisher
      verification is still to do (until then Microsoft shows it as unverified)
- [x] egui desktop front-end (`crates/ui-egui`, `apps/hallway`) drawing the same view, one shared keymap,
      `ui.screenshot` over the control channel and an MCP `screenshot` tool
- [x] Offscreen PNG shots (light and dark) in the gallery; accessibility-tree tests; token contrast tests
- [x] Embedded Inter Variable (v4.1, OFL-1.1) for regular (400), semibold (600), and bold (700) weights across desktop, web, and tests, backed by `craft-ui`'s `system_fonts` fallback on desktop and `WidgetPalette` widget states.
- [x] craft-keymap for the shared keymap: panes as scopes, user overrides in the settings file (`crates/settings`, craft-settings), `keys.list|set|reset` and MCP `list_shortcuts`/`set_shortcut`
- [x] Web build (docs/web.md): the egui front-end on a canvas (`apps/hallway-web`, Trunk), Graph through `fetch` and sign-in redirected back to the page (`crates/web`), tokens in memory only; personas without an account
- [x] Local store, so the app opens instantly and offline: a saved copy per account (sidebar, opened conversations' newest messages, drafts), shown until Graph answers and said on screen, deleted at sign-out
- [x] Time zone and locale settings: IANA zones (chrono-tz) that follow daylight saving, 12/24-hour clock, date order; auto from the system's zone and locale; `time.set`, `[time]` in the settings file

## Phase 3: depth (done)
- [x] Images (docs/images.md), in slices:
  - [x] Image references in the model, read from Graph bodies, shown as alt text in both front-ends
  - [x] `loadImage` request, Graph hosted content and fixture pictures, the engine's decoding cache
  - [x] Desktop textures with placeholders
  - [x] Terminal: half blocks, kitty graphics and sixel (kept in this repository)
  - [x] Profile photos as avatars
- [x] Retry for failed sends (`chat.retry`, `chat.discard`)
- [x] mrkdwn ↔ Teams HTML, mentions included, drawn the same in both front-ends
- [x] Files and cards: shown, opened, and shared (drop on the desktop, `send_file` over MCP, `chat.sendFile`)
- [x] Search with modifiers (`Ctrl+F`; Microsoft Search through Graph, loaded messages otherwise)
- [x] Slash commands (`/status`, presence, `/search`, `/open`, `/remind` as a To Do task, `/upload`, `/shrug`, `/me`, `/help`)
- [x] Presence and status (`presence.set`, `status.set`, `status.clear`)
- [x] Sections roamed through the OneDrive app folder (sections, starred, collapsed)
- [x] Edit and delete your own messages (`e`, `↑`, `Delete` after asking); reading here marks chats
      read for the official clients too, batched (channel edits need `ChannelMessage.ReadWrite`)
- [x] Meeting links that open in the official client or a browser (`meeting.join`, `j`; `/meet` makes one to share)

## Experience pass: daily workflow polish (2026-11-26)
Driven by daily use on a real account; what is still missing is ranked in docs/design/ux-gaps.md.
- [x] Sidebar ordered for focus: Threads, Unreads (mentions first), Starred, your sections,
      Channels, Direct messages, Meetings
- [x] Meeting chats apart under Meetings: collapsed and dimmed, last two weeks, unread only when
      they mention you
- [x] Unreads gathers what asks for attention; the conversation opened from there stays until you
      move on; `sidebar.unreadsSection` turns it off
- [x] Threads view (`Ctrl+Shift+T`): channel threads you started, replied to or were mentioned
      in, newest reply first, new until you look (from channels opened here: Graph lists none)
- [x] Direct messages by real recency: only posted messages count (events don't make a chat
      recent or unread), up to 15 from two weeks; a chat opened ages out with the rest; starring
      keeps one; nothing-left-to-read chats don't linger as unread
- [x] Search results grouped (people, channels, group chats, meetings), best name match first;
      Tab or a click jumps between groups
- [x] Pictures: photos and initials with availability on the avatar in the terminal (kitty or
      sixel asked of the terminal itself), a plain head and shoulders for people without one;
      photos in `$batch` calls; photos and message pictures kept with the saved copy; pictures
      attached as files shown from their preview; a click shows a picture big, right-click opens
      its file
- [x] The mouse in the terminal, as on the desktop: the wheel scrolls without selecting, clicks
      do what they do there (`--no-mouse` leaves it to the terminal)
- [x] Downloads Graph redirects (the settings file, previews) followed to Microsoft's file hosts
      only, without the token; the last chat opens before the chat list arrives
- [x] Channel slug naming (`#channel-name-convention`, opt-outable via `channels.slugNames`),
      `@mention` autocomplete with Backspace-to-first-name, and `#channel` autocomplete (current
      channel notifies, other channels link with native Teams labels and no link preview)
- [x] Drafts in the sidebar and Drafts reader, full date/time tooltip on hover, scrolled-up
      viewport anchoring with "new messages below" jump control, copy message link (`chat.copyLink`),
      remind me about a message (`chat.remind`), roamed conversation mute (`sidebar.mute`),
      hide chat in Teams (`chat.hide` / `hideForUser`), people profile cards (`profile.open`),
      and pinned chat messages (`pinned.open`)
- [x] Meetings from the calendar (`/me/calendarView`, `Calendars.Read` requested on sign-in and
      used best-effort during listing) so unlisted or messageless Teams meetings appear under
      Meetings and "All meetings", recurring occurrences collapse to the soonest upcoming or most
      recent past one, and existing meeting chats are enriched without false unreads
- [x] Visual and accessibility review of desktop picture viewer and grouped search (light and dark
      offscreen PNGs; scrollable quick switcher, pill group tabs, viewer viewport fit & roles)

## Phase 4: live updates
- [x] Checking without a relay (`watchConversations`, the `checks` capability): the open
      conversation every 5–30 s by how lively it is, the chat list every 30 s, loaded channels in
      turns; slower while the window is behind or hidden and after Graph asks to wait; messages
      arriving out of sight stay unread (`app.window`)
- [x] Self-hosted Graph webhook relay (`apps/hallway-relay`, `crates/relay-protocol`, `docs/relay.md`, `deploy/relay/`): zero-knowledge stateless HMAC webhook router over SSE with client-side E2E encrypted rich notifications (`includeResourceData: true`), native & browser SSE clients, Settings UI + `relay.set` command, and automatic polling fallback
- [x] Notifications (docs/notifications.md): every one-to-one message, mentions in group chats
      and channels; on the Linux desktop (D-Bus), in the browser and in terminals (OSC 99/777/9 or
      the bell); the unread badge in the window title. macOS and Windows wait for an installer

## Phase 5: provider contract v1
IPC proxy over craft-ipc, a consent UI, merging with provenance, a `provider check` conformance
suite, and a call UI driven by a fake provider.
