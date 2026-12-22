# Control protocol

The running app opens a control channel with `--control [PORT]` (default 7990, or the next free
port). It is craft-control's protocol: loopback TCP, one JSON object per line, one reply line per
request.

## Authentication

Each launch makes a 256-bit token and writes it to a file only you can read:
`$XDG_DATA_HOME/hallway/control/` (else `~/.local/share/hallway/control/`). The path
is printed on stderr. You can choose the token yourself with the `HALLWAY_CONTROL_TOKEN`
environment variable (at least 32 non-whitespace characters; CLI argv flags are intentionally
not accepted so secrets do not appear in process listings). The first request on a connection
must carry the token. `hallway-cli send` and `mcp --connect` find it for you. There is no way
to turn authentication off.

## Requests

```json
{"id": 1, "token": "…", "method": "engine.execute", "params": {"command": "nav.quickSwitch", "params": {"query": "inc"}}}
{"id": 1, "ok": true, "result": {"result": null, "revision": 171}}
```

| Method | Params | Does |
|---|---|---|
| `engine.execute` | `{command, params?}` | Runs any command, then settles |
| `engine.commands` | `{search?}` | Commands with their keys, effect, whether each can run now and why not, and its schema |
| `keys.list` | `{search?}` | Every shortcut: command, parameters, label, pane, keys and default keys; conflicts; settings entries that couldn't be used |
| `keys.set` | `{command, params?, keys}` | Gives a command these keys (`["Ctrl+J"]`, `["Timeline: R"]` for one pane, `[]` for none); commands that held one lose it (`takenFrom`). The apps save it in the settings file |
| `keys.reset` | `{command?, params?}` | A command's default keys back, or every command's |
| `engine.journal` | `{redact?}` | Commands run so far, replayable by `run --script` |
| `ui.inspect` | | Revision, focus, the whole view, and the commands available now |
| `ui.render` | `{width?, height?}` | The screen as text (the desktop answers with the terminal rendering of the same view) |
| `ui.screenshot` | | Desktop app only: the window as `{width, height, revision, png}` (PNG in base64), from its next frame. Elsewhere it says so and points to `ui.render` |
| `ui.key` | `{key}` | Presses a key (`Ctrl+K`, `Alt+Shift+Down`, `Enter`, `a`). `Ctrl+Q` quits |
| `ui.text` | `{text}` | Types text, one key per character |
| `ui.memory` | | What pictures take in memory (`pictures: {count, bytes}`); the desktop app adds its textures, largest first, with their total |
| `data.messages` | `{conversation, limit?}` | A conversation's messages, open or not. With a network provider, a conversation not loaded yet answers an error saying it is still loading; ask again |
| `document.revision` | | The account and its revision |
| `provider.info` | | The provider's id, name, protocol version and capabilities |
| `methods.list` | | The methods every host answers: all of the above but `ui.render` and `ui.screenshot`, which `control.capabilities` lists with the rest |
| `control.capabilities`, `control.running`, `control.pending`, `control.cancel` | | craft-control's own methods |

The headless host (`hallway-cli mcp`), the terminal app and the desktop app
(`hallway --control`) answer the same methods; only `ui.screenshot` needs the desktop.
