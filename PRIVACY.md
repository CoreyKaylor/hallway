# Privacy Statement & Local Data Deletion

Hallway is an open-source Microsoft Teams client built on Microsoft Graph. There is **no analytics
and no telemetry**. By default, Hallway connects to a lightweight, zero-knowledge webhook relay
(`https://hallway-relay.fly.dev`) for sub-second push notifications; you can switch to your own
self-hosted relay or disable it at any time so all traffic stays strictly between your device and
Microsoft (plus any third-party sites you preview).

## What Hallway reads from Microsoft Graph

When you sign in with a Microsoft work or school account, Hallway requests delegated Microsoft
Graph permissions to provide chat and channel features:

- **Identity & directory:** your profile, tenant ID, and teammates' display names and avatars.
- **Conversations & messages:** your teams, channels, chats, messages, replies, reactions, and
  read state.
- **Presence & status:** teammates' availability and status messages, and updating your own.
- **Meetings & reminders:** Teams meetings from your calendar, creating online meeting links
  (`/meet`), and creating Microsoft To Do reminders (`/remind`).
- **Files & app settings:** uploading/sharing files in chats and channels, fetching previews of
  Microsoft-hosted files, and storing your Hallway sidebar/preset preferences in your OneDrive
  app folder.

See [docs/graph.md](docs/graph.md#permissions) for the complete list of Microsoft Graph scopes and
endpoints.

## What is kept on your computer

- **Private offline cache (desktop & terminal):** when enabled (the default), Hallway keeps a
  local copy so the app opens immediately and stays readable offline. It contains:
  - people, teams, and sidebar conversations;
  - up to the newest 50 messages for each conversation you opened, and unsent drafts;
  - avatars and message pictures (`pictures/`, capped at 300 files / 96 MiB total, 16 MiB each).

  Cache files are written with owner-only filesystem permissions (`0600` / `0700` on Unix) and
  **never contain OAuth tokens or relay secrets**. Disable caching anytime in **Settings → Privacy
  & Cache** or by setting `[saved] keep = false` in `config.toml`.
- **Settings (`config.toml`):** appearance/theme, keyboard shortcuts, time/date preferences,
  notification preferences, optional self-hosted relay URL, and account profile metadata (label,
  Entra application ID, tenant — no secrets).
- **OS keychain (service `hallway`):** Microsoft OAuth access/refresh tokens (isolated per profile,
  client ID, and tenant) and an optional self-hosted relay bearer token (`relay:token`). Tokens are
  never written to plain files.
- **Web build (`hallway-web`):** OAuth tokens live strictly in browser page memory and are cleared
  on reload. `sessionStorage` stores only the one-time PKCE verifier and OAuth `state` during the
  sign-in redirect and deletes them immediately upon return. No offline cache is stored.
- **CLI & MCP (`hallway-cli`):** headless commands do not read or write the offline cache or
  `config.toml`. MCP file access is confined to the directories you pass via
  `--automation-read-root` and `--automation-write-root`.

## What is saved to your OneDrive app folder

Hallway stores a small `settings.json` file in your personal Microsoft OneDrive app folder
(`/me/drive/special/approot:/settings.json`) so sidebar sections, starred conversations, collapsed
sections, channel thread-read state, and custom status presets roam across your devices.

## External link previews

On desktop and terminal, Hallway optionally fetches OpenGraph/`<title>` metadata and `og:image`
thumbnails for non-Microsoft `https://` URLs appearing in messages. Those requests go **directly**
to the linked website from your device without Microsoft tokens and with strict SSRF guards. Turn
this off anytime in **Settings → Privacy & Cache** or with `[previews] external = false` in
`config.toml`. (External previews are always off in the web build.)

## Webhook relay (`hallway-relay`)

By default, Hallway uses the hosted zero-knowledge relay at `https://hallway-relay.fly.dev` (which
you can override with a self-hosted relay or disable anytime via **Settings → Account → Disable
relay**, `[relay] url = ""` in `config.toml`, `HALLWAY_RELAY_URL=off`, or `?relay=off` on web):

- Hallway **never sends Microsoft Graph access or refresh tokens** to a relay. On the default
  relay (and in org fan-out mode), clients send their signed Microsoft Entra OpenID Connect
  `id_token` (which proves user identity only and grants zero Graph API access) so the relay can
  authenticate signed-in Hallway users and enforce per-user channel quotas.
- In delegated mode (`includeResourceData: true`, used by the default relay), Microsoft Graph
  encrypts notification payloads to an ephemeral RSA key generated in your client's memory; the
  relay forwards opaque ciphertext only and cannot read message bodies or presence states.
- In organization fan-out mode (`includeResourceData: false`, self-hosted), the relay receives only
  opaque conversation IDs and change types from Microsoft Graph and forwards lightweight `poke`
  signals; your client fetches message content directly from Microsoft Graph using your own
  delegated token.
- As with any server you connect to, a relay operator can observe connection metadata (IP address,
  timestamps, and in org fan-out mode the list of conversation IDs you watch).

## Revoking Microsoft access

You can revoke Hallway's access to your Microsoft account at any time:

- **Personal / work account:** open <https://myapps.microsoft.com>, locate **Hallway** (or your
  organisation's custom Entra app registration), and choose **Remove** / revoke consent.
- **Organisation administrator:** remove or revoke the enterprise application in the Microsoft
  Entra admin center.

## Deleting all local data and uninstalling

### 1. Sign out and clear cached data in Hallway

1. Sign out of every account profile in **Settings → Account → Sign out** (or run
   `hallway-cli logout`). Signing out deletes that profile's OS keychain token and local account
   cache.
2. In **Settings → Privacy & Cache**, click **Clear local cache** to remove all cached account
   files and pictures.

### 2. Remove remaining folders (including custom paths)

If you are uninstalling Hallway completely, remove both the cache folder and the config folder:

| Platform | Cache folder | Config folder |
|---|---|---|
| **Linux** | `~/.cache/hallway` (or `$XDG_CACHE_HOME/hallway`) | `~/.config/hallway` (or `$XDG_CONFIG_HOME/hallway`) |
| **macOS** | `~/Library/Caches/hallway` | `~/Library/Application Support/hallway` |
| **Windows** | `%LOCALAPPDATA%\hallway` | `%APPDATA%\hallway` |

If you set `HALLWAY_CACHE_DIR` or `HALLWAY_CONFIG_DIR`, delete those custom directories as well.
If you used portable mode (a `portable` marker file next to the executable), delete the `config/`
folder beside the executable.

### 3. Verify OS keychain entries are removed

Hallway stores all credentials under the service name **`hallway`**:

- **macOS:** open **Keychain Access**, search for `hallway`, and delete any remaining entries (or
  run `security delete-generic-password -s hallway`).
- **Windows:** open **Credential Manager → Windows Credentials**, locate entries beginning with
  `hallway` (or target `*.hallway`), and remove them.
- **Linux (Secret Service / GNOME Keyring / KWallet):** open your keyring manager (e.g. Seahorse)
  and remove entries with service `hallway`, or run `secret-tool clear service hallway`.

### 4. Remove OneDrive roamed settings (optional)

To delete your roamed sidebar sections and presets from OneDrive, open Microsoft OneDrive and
delete `Apps/Hallway/settings.json` (if present).
