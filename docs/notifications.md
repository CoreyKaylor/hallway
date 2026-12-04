# Notifications

The engine decides what notifies and what it says (`crates/engine/src/notify.rs`). Each
front-end only shows it, through `crates/notify`. The same rules hold on the desktop, in the
browser and in the terminal, and `ui.inspect` lists what was shown lately
(`view.notifications.recent`), so agents and tests see what a person saw.

## What notifies

| | Notifies |
|---|---|
| One-to-one chat | Every new message |
| Group chat | Only messages that mention you |
| Channel | Only messages that mention you |

Group chats still count unread like one-to-one chats in the sidebar; only notifying differs.

Nothing notifies for:

- your own messages;
- a muted conversation;
- anything while you show as Do not disturb;
- the conversation open in front of you, while the window is in front (`app.window`);
- messages already there when the app opened: only what arrives after the first answer from
  Microsoft Graph notifies;
- a message that notified before.

New messages in one conversation within a minute replace its notification: "Bo Lindqvist (3
new)". The title names the sender, and the group or channel when it isn't a one-to-one chat
("Bo Lindqvist in #Glazes"). The text is the message as plain text, up to 120 characters, with
pictures as "[image]" and files as "📎 name".

The window title (the page's title in the browser, the terminal's title in the terminal app)
starts with what waits for you: unread one-to-one messages plus mentions elsewhere, "(3)
Hallway". `view.badge` has the number and `view.hasUnread` says whether any non-muted sidebar
conversation has unread messages.

On the desktop app, the application icon reflects both:

- a red numbered badge (`1`–`99`, `99+`) when `view.badge > 0` (unread one-to-one messages and
  @mentions);
- a subtle unread dot when `view.badge == 0` and `view.hasUnread` is true (unread messages in
  non-muted channels or group chats);
- the plain Hallway icon when everything is read.

This updates the dynamic window icon (`ViewportCommand::Icon` on Windows and X11), emits
`com.canonical.Unity.LauncherEntry` D-Bus updates for `application://hallway.desktop` on Linux
docks (Wayland and X11), and sets the native `NSDockTile` badge on macOS (`"•"` for the dot,
the count for numbered badges).

## Choosing

`notifications.set` over the control channel or MCP, or the settings file:

```toml
[notifications]
enabled = true
direct = true     # every message in a one-to-one chat
mentions = true   # mentions in group chats and channels
preview = true    # false: "New message", no words (screens others can see)
sound = true
via = "auto"      # terminal app only: auto, terminal, desktop or bell
```

## Where they show

| Where | How | Clicking one |
|---|---|---|
| Desktop app on Linux | The desktop's notification service over D-Bus (`org.freedesktop.Notifications`: GNOME, KDE, mako, dunst…) | Opens the conversation and brings the window forward |
| Web app | The browser's Notification API; the browser asks to allow them at your first click or key | Opens the conversation |
| Terminal app | The terminal's own notifications: OSC 99 (kitty), OSC 777 (foot, WezTerm, Ghostty, rxvt), OSC 9 (iTerm2, Windows Terminal). These reach you over SSH too. Inside tmux they are passed through (`set -g allow-passthrough on`). Where the terminal has none: the desktop's notifications if this machine has a desktop session, else the bell | Opens the conversation (desktop notifications only) |
| Desktop app on macOS and Windows | Not yet: both show notifications only for an installed app, and there is no installer yet. `view.notifications.unavailable` says so | |

What a message says can't escape the terminal's escape sequence: control characters become
spaces, and kitty's are base64.

`crates/notify` lives in this repository rather than in craft-libs: a departure from AGENTS.md
rule 9 the project chose, not a move still to make.
