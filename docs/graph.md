# The Microsoft Graph provider

`crates/graph` answers the provider contract through Microsoft Graph v1.0, using only what
Microsoft documents. Sign-in is `crates/auth` (Microsoft identity platform, public client, no
secret). The desktop's network side is `crates/net`: HTTPS on worker threads, the OS keychain,
and an allowlist that lets requests reach `login.microsoftonline.com` and
`graph.microsoft.com`, and Microsoft's file hosts (`*.sharepoint.com`, `*.sharepoint.us`,
`*.svc.ms`) for downloads Graph redirects to: the settings file and a picture's preview. A
redirect is followed only for those, only over HTTPS, at most twice, and only to a file host;
the token goes to Graph and sign-in only, never to a file host (the redirect's address carries
its own short-lived permission). Nothing else is reached.

## Setting up

Nothing to set up: the app has its own registration, a multi-tenant public client (no secret,
`BUILT_IN_CLIENT_ID` in `crates/auth`), so anyone with a work or school account can sign in
directly from the desktop or terminal app:

```sh
hallway                           # opens Sign-In screen on first run, or straight into your account
hallway-tui                       # same in the terminal (browser or device-code sign-in)
```

You can also sign in, sign out, or inspect status from the CLI:

```sh
hallway-cli login                 # opens your browser (--profile ID for a named profile)
hallway-cli login --device-code   # or: a code to enter on any device
hallway-cli status
hallway-cli logout
```

To run offline against a built-in synthetic organisation instead of signing in, pass
`--scenario busy-org` (or choose **Try demo workspace** on the Sign-In screen).

The first sign-in in an organisation asks for consent to the permissions below.
`ChannelMessage.Read.All` always needs an administrator's consent; until an admin grants it,
chats work and channels are refused with a consent message. Editing and deleting in channels
needs `ChannelMessage.ReadWrite`, also admin-only, which the ordinary sign-in leaves out: a
sign-in that asks for an admin-only permission nobody has approved is refused outright. Once an
admin has consented, enable **Allow editing & deleting channel messages** in the Sign-In screen /
Settings → Account (or pass `hallway-cli login --channel-edits`). A renewal only
ever asks for what the sign-in was granted.
Microsoft shows the registration as from an **unverified publisher** until the publisher is
verified (Microsoft's publisher verification); some organisations' policies don't let people
consent to unverified apps at all, and an admin has to.

### Your own registration & multiple accounts

Microsoft Graph enforces per-app throttling budgets across all users of the same Entra application
ID. The built-in `BUILT_IN_CLIENT_ID` is convenient for individual trials, but organisations
rolling Hallway out to a team should register their own Entra app ID (and enable the webhook relay
in `docs/relay.md` so live updates use change notifications rather than background polling).

An organisation that wants its own registration (its own name, consent and policies) — or anyone
using multiple Microsoft work/school accounts — can configure profiles right inside **Settings →
Account** (`Ctrl+,` or **Custom app…** on the Sign-In screen), which also includes a built-in
step-by-step guide with copyable redirect URI and permissions list:

1. In the Microsoft Entra admin center, add an app registration. Choose "Accounts in any
   organizational directory" if more than one organisation will use it (or single-tenant and set
   your Tenant ID).
2. Under Authentication, add the platform "Mobile and desktop applications" with the redirect URI
   `http://localhost`. The port is not part of the match, so the app can listen on any free
   port. Turn on "Allow public client flows" (device code sign-in needs it).
3. Under API permissions, add the delegated Microsoft Graph permissions below. Grant admin consent
   for `ChannelMessage.Read.All` and `ChannelMessage.ReadWrite`: they always need it.
4. Paste the application (client) id in **Settings → Account** (stored under `[[accounts.profiles]]`
   in `config.toml`), or override temporarily with `HALLWAY_CLIENT_ID=<id>` / `--client-id`.

`--tenant` (or `HALLWAY_TENANT`, or a profile's `tenant`) signs in to one tenant; the default is
`organizations`.

Tokens go to the operating system's keychain (Keychain on macOS, Credential Manager on
Windows, the Secret Service on Linux), isolated per profile, client id, and tenant. Where there is
no keychain, signing in fails: tokens are never written to a file. Renewed tokens are saved back.
When renewal is refused, the saved sign-in is forgotten and the app offers a one-click **Sign in
again** prompt.

## Permissions

| Delegated permission | For | Admin consent |
|---|---|---|
| `offline_access` | Staying signed in (a refresh token) | No |
| `User.Read` | Who you are; your organisation's id (for read state) | No |
| `User.ReadBasic.All` | Names and profile photos of the people in your chats; finding anyone in your organisation by name | No |
| `Chat.ReadWrite` | Your chats: list, read, send, react, mark read, start a new one | No |
| `ChannelMessage.Read.All` | Messages and replies in your teams' channels | **Yes** |
| `ChannelMessage.Send` | Posting and reacting in channels | No |
| `ChannelMessage.ReadWrite` | Editing and deleting your own messages in channels; asked for only by `hallway-cli login --channel-edits` | **Yes** |
| `Team.ReadBasic.All` | The teams you belong to | No |
| `Channel.ReadBasic.All` | Their channels | No |
| `Presence.Read.All` | Other people's availability | No |
| `Presence.ReadWrite` | Setting your own availability and status message | No |
| `Tasks.ReadWrite` | `/remind`: a task with a reminder in your default To Do list | No |
| `OnlineMeetings.ReadWrite` | `/meet`: making a meeting to share | No |
| `Calendars.Read` | Including Teams meetings from your calendar under Meetings (best-effort; older sign-ins without it continue using chat-listed meetings) | No |
| `Files.ReadWrite.All` | Sharing files: uploading to your OneDrive (chats) or the channel's folder, and letting a chat's members read them | No |

A tenant's consent policy can require an admin for any of them. A refusal shows as "Microsoft
Graph refused … may need to consent" on the notice line, in `ui.inspect`, and in CLI and MCP
results.

## What each request does

| Provider request | Graph |
|---|---|
| `snapshot` | `GET /me`, `GET /organization`, `GET /me/joinedTeams?$select=id,displayName,internalId` (every page; a team's `internalId` matches the id of its main channel, which goes by the team's name; where Graph leaves it out, the channel called General is taken as the main one) and the first page of chats: `GET /me/chats?$expand=members,lastMessagePreview&$orderby=lastMessagePreview/createdDateTime desc`, or, where Graph refuses that, `GET /me/chats?$expand=members` and `GET /me/chats?$expand=lastMessagePreview`. Availability follows on its own: `POST /communications/getPresencesByUserId` (650 ids per request). |
| `watchPresence` | `POST /communications/getPresencesByUserId` fetched once on demand when newly watched people appear on screen, on debounced user-triggered actions (regaining window focus, switching conversations, or opening a person's profile), and on `F5`, alongside live `/communications/presences` change notifications through `hallway-relay` (`docs/relay.md`). No periodic timer polls presence. |
| `watchConversations` | Event-driven refresh (`docs/relay.md`). Without a live relay covering a conversation, switching to an already-loaded conversation performs one debounced check (at most once every 15 seconds per conversation, widened under Graph throttling): chats use `GET /chats/{id}/messages?$orderby=lastModifiedDateTime desc&$filter=lastModifiedDateTime gt {newest change seen}` (falling back to the newest 20 when the filter is refused), and channels use `GET /teams/{t}/channels/{c}/messages?$top=10&$expand=replies`. With a live relay connected, messages arrive via Graph change notifications or org fan-out pokes (including automatic team-channel discovery when poked for a newly created channel in a known team), and one-shot catch-up checks run only on initial connect, reconnect, `resync`, or wake from sleep. No periodic background polling timers run against Teams APIs. |
| `listConversations` | `GET /teams/{id}/channels` for each team, two teams at a time (the teams of channels kept in the sidebar first), the chat lists' later pages back to `since` (newest first, stopping at the first page whose last messages go back further — the engine asks from just before the saved copy, at most 30 days back, so a start reads a page or two instead of every chat), and best-effort `GET /me/calendarView` (30 days back through 14 days ahead, `Prefer: outlook.timezone="UTC"`, up to 10 pages) to fill in Teams meetings whose chat hasn't been listed or never had a message (recurring meetings collapse to the soonest active/upcoming occurrence or most recent past one; channel meetings and cancelled events are skipped; a refusal without `Calendars.Read` is ignored quietly). A channel's id is `{team}/{channel}`, so one kept in the sidebar opens before its team is listed. |
| `moreChats` | The next page where the list stopped, when the person looks further back in the chat history (moving on past its end, or its "look further back" line). Picking a person needs no listing: `startChat` finds the one-to-one chat with them however old. |
| `loadMessages` | Chats: `GET /chats/{id}/messages?$top=50&$orderby=createdDateTime desc`. Channels: `GET /teams/{t}/channels/{c}/messages?$top=50&$expand=replies`. Earlier pages (`before`) follow `@odata.nextLink`. |
| `send` | `POST /chats/{id}/messages`, `POST /teams/{t}/channels/{c}/messages`, or `…/messages/{root}/replies` |
| `react` | `POST …/messages/{id}/setReaction` or `unsetReaction` (thread replies: `…/messages/{root}/replies/{id}/…`) |
| `markUnread` | Chats: `POST /chats/{id}/markChatUnreadForUser` with `lastMessageReadDateTime` just before the message it is unread from; a read still waiting to go is dropped so it can't undo it. Channels: this computer only. Capability `markRead`. |
| `markRead` | Chats: `POST /chats/{id}/markChatReadForUser`, so the official clients' unread counts agree with what was read here: on opening a chat, on Esc, and as messages arrive in the chat in front of you. At most one per chat every 10 seconds (what is read meanwhile goes with the next), and at once when you leave the chat or the window. |
| `editMessage` | `PATCH /chats/{id}/messages/{m}`, `/teams/{t}/channels/{c}/messages/{m}` or `…/messages/{root}/replies/{m}` with the new body (HTML and mentions, as for sending); 204 |
| `deleteMessage` | `POST /users/{me}/chats/{id}/messages/{m}/softDelete`, or the channel message's or reply's `…/softDelete`; 204 |
| `setPresence` | `POST /me/presence/setUserPreferredPresence` (`availability`, `activity`, `expirationDuration` — including `BeRightBack`), or `clearUserPreferredPresence` for automatic |
| `setStatus` | `POST /me/presence/setStatusMessage` (plain UTF-8 text with optional leading emoji and `expiryDateTime`, empty text clears it); `getPresencesByUserId` reads back `statusMessage` and `activity` for you and teammates |
| `loadSettings` / `saveSettings` | `GET` / `PUT /me/drive/special/approot:/settings.json:/content`: the app's own folder in your OneDrive, holding custom sections, starred conversations and collapsed sections, and which threads were looked at (and since when threads are followed, as Graph keeps no read state for channels). A 404 means none kept yet. Nothing is saved until the kept settings have arrived, so a failed load never overwrites them. |
| `createMeeting` | `POST /me/onlineMeetings` (now to an hour from now, with the subject); its `joinWebUrl` opens to join and goes into the message box to share. A meeting chat's own link comes from the chat's `onlineMeetingInfo`. Joining always hands the link to the official client or a browser: calls inside the app need a plug-in. |
| `findPeople` | `GET /users?$search="displayName:{typed}"&$select=id,displayName&$top=10` with `ConsistencyLevel: eventual` (Graph searches the directory only so), once per query of two letters or more typed in the quick switcher or the chat history. |
| `startChat` | `POST /chats` with `chatType` `oneOnOne` (or `group`) and the members (you and them) as owners; for one person Graph answers with the chat you already have, so none is made twice. The chat is reported and opened. |
| `createReminder` | `GET /me/todo/lists`, then `POST /me/todo/lists/{default}/tasks` with `isReminderOn` and `reminderDateTime` (UTC) |
| `search` | `POST /search/query` with entity type `chatMessage` and KQL built from the typed query: words and "phrases" as they are, `from:` as `from:"name"`, `before:`/`after:`/`on:` as `sent<`/`sent>`/`sent=`, `has:file` as `hasattachment:true` (`crates/graph/src/search.rs`). `in:` and the other `has:` are applied to the hits by the engine. Hits name authors by address, so they show under their names as search gives them. |
| `sendFile` | Chats: `PUT /me/drive/root:/Microsoft Teams Chat Files/{name}:/content`, then `POST /me/drive/items/{id}/invite` (read, sign-in required, no email) for the other members. Channels: `GET /teams/{t}/channels/{c}/filesFolder`, then `PUT /drives/{d}/items/{folder}:/{name}:/content`. Then the message, with the file as a `reference` attachment. Names that clash are renamed by OneDrive. |
| `loadImage` | `GET /{id}`, where the id is a hosted content path (`chats/…/hostedContents/{h}/$value` or the channel equivalent) a profile photo (`users/{id}/photos/48x48/$value`, asked for 20 at a time in `POST /$batch`), or the preview of a file attached by link: a picture, or a document's first page (PDF, Word, PowerPoint, Excel, HTML, OpenDocument, RTF, CSV) (`shares/u!{link}/driveItem/thumbnails/0/large/content`, which Graph redirects to a file host; a document Graph can't render answers an error and shows no preview), checked again before sending. People without a photo answer 404 and get a plain picture. |
| `loadPreview` | OneDrive/SharePoint links (attached files missing size, or pasted `*.sharepoint.com` / `*.sharepoint.us` / `1drv.ms` / `onedrive.live.com` links in message bodies): `GET /shares/u!{link}/driveItem?$select=name,size,file,folder,webUrl,lastModifiedBy&$expand=thumbnails` (returns file name, type, byte size, editor, and thumbnail dimensions when Graph has rendered one). Teams message deep links (`https://teams.microsoft.com/l/message/...`): `GET /chats/{c}/messages/{m}` or `/teams/{t}/channels/{c}/messages/{m}` (or `…/replies/{m}`) for an inline quoted-message preview. On desktop and terminal, non-Microsoft `https://` links also fetch OpenGraph/`<title>` previews and `og:image` thumbnails through a separate unauthenticated, SSRF-guarded pool in `crates/net` (never sending Microsoft tokens; toggleable via `previews.external` or `[previews] external = false` in `config.toml`). |

The chat list asks for members and the last message preview in one request; Microsoft documents
`$expand` with each on its own, so where Graph refuses both at once the provider falls back to two
lists for the rest of the session.

## How answers become what you see

- Bodies are HTML. Bold, italic, strikethrough, code and code blocks, quotes, lists, line
  breaks, mentions and emoji become the shared markup (`hallway_model::markup`) (`crates/graph/src/body.rs`); links keep their address. Pictures Graph hosts
  (`…/hostedContents/{id}/$value` on `graph.microsoft.com`) become the message's images
  (docs/images.md); an `<img>` anywhere else shows as `[alt]` or `[image]` and is never fetched.
  What you type is escaped and sent as HTML: the same markup becomes `<b>`, `<i>`, `<s>`,
  `<code>`, `<pre>`, `<blockquote>`, `<ul>`/`<ol>` and links, and `@Name` for a person the app
  knows becomes a Graph mention (`<at id>` with a `mentions` entry).
- Attachments: file references (`contentType: reference`, an https `contentUrl`) become files;
  adaptive, hero and thumbnail cards become a title, lines of text and their https links
  (`crates/graph/src/cards.rs`). Buttons that answer a bot are left out. Opening a file or link
  (`chat.open`, `o`; `link.open`) hands the https address to the browser.
- System events (members added, renames) are not messages and are left out.
- A channel post's subject leads its body in bold.
- Reactions named with words (`like`, `heart`, …) show as their emoji. Reactions with different
  skin tones of the same base emoji group into one pill showing all tones (`👍👍🏻👍🏽 3`); note
  however that Microsoft Graph's `chatMessageReaction` (both `v1.0` and `beta`, confirmed with
  `hallway-cli shape`) returns untoned reaction types for reactions made in Teams, without
  a skin-tone field, so Teams skin tones can't be recovered through Graph alone. The
  organisation's own emoji (`custom`) show as `:name:` with their picture (`reactionContentUrl`,
  fetched only when Graph hosts it); `setReaction` takes Unicode only, so they can't be added or
  taken back.
- Authors you have no chat with are learned from the messages (`people` events), so names never
  show as ids.

## The saved copy

The apps keep a copy of what your account showed on this computer, so they open at once and still
show it without a network. It holds the people, teams and conversations in the sidebar, the
newest 50 messages of each conversation you had opened, unsent drafts, and people's photos (and
who has none); no files or tokens. It is one file per account in the cache folder
(`~/.cache/hallway/` on Linux, `HALLWAY_CACHE_DIR` to move it), readable only by
you, written atomically about once a minute while something changes and on quit
(`crates/settings/src/saved.rs`). The pictures in those messages (at most 300, 96 MB together,
16 MB each) are kept beside it in `pictures/`, one file each written once, and removed when no
copy names them; they show at once at the next start. Photos shown from the copy are asked for
again in the background, in case they changed.

While it is on screen, the top of the sidebar (the top bar in the terminal) and `view.saved` say
"Saved copy from … · connecting…", or "· offline; F5 tries again" when Graph can't be reached.
Microsoft Graph's answer replaces it. Sending while offline fails like any send, with `r` to send
it again. `hallway-cli logout` deletes the copies; `[saved] keep = false` in the settings
file stops keeping one. The headless host (CLI, MCP) never reads or writes it.

## Limits (all said in the app, none hidden)

- **Unread counts.** Chats report when their last message arrived and when you last read them,
  so unread chats load at start and the rest load when opened. Only a message someone posted
  counts (the preview's `messageType` is `message` and it isn't deleted): an event (a meeting
  scheduled, someone added, a call ended) doesn't make a chat recent or unread, so old chats with
  no messages left stay in the chat history. In a meeting's chat the event is the meeting, and
  orders the Meetings section. Graph keeps no read state for
  channels: a channel's unread count is known only after it is opened (until then the view says
  `unreadKnown: false`, and a screen reader hears "unread not known until opened"), and its read
  marker stays on this computer, kept across refreshes.
- **Live updates and Microsoft's Teams API polling rule.** Microsoft's
  [Teams API overview](https://learn.microsoft.com/en-us/graph/api/resources/teams-api-overview)
  ("Polling requirements") states that apps polling to see whether a resource changed should poll
  at most once per day and use Microsoft Graph change notifications for anything more frequent,
  noting that non-compliant polling may be throttled, suspended, or terminated under the Microsoft
  APIs Terms of Use.

  Hallway runs **no periodic background polling timers** against Teams APIs (chats, channels,
  messages, or presence):

  - **With `hallway-relay` configured (`docs/relay.md`):** Messages, edits, reactions, replies,
    newly created chats and channels, and presence changes arrive in real time via Microsoft Graph
    change notifications (or org fan-out pokes). A one-shot catch-up check runs only on initial
    relay connect, reconnect recovery, a relay `resync` event, or a laptop sleep/wake clock jump
    (> 3 minutes). When a poke names a newly created channel in a known team, Hallway runs a
    rate-limited `/teams/{team}/allChannels` discovery and loads the channel's messages.
  - **Without a relay configured:** Conversations refresh on demand when you switch to them
    (debounced to at most once every 15 seconds per conversation; widened to 30 seconds for ten
    minutes after a 429/503/504) and when you press `F5` (`app.sync`), which reloads the open
    conversation, chat list, teams/channels, and presence. Newly watched people on screen have
    their presence fetched once on demand.

  For ongoing or team-wide use, configure the self-hosted webhook relay (`docs/relay.md`) and
  register your organisation's own Microsoft Entra application ID rather than sharing
  `BUILT_IN_CLIENT_ID`.

  Messages arriving in the open conversation are read as they arrive only while the window is in
  front; otherwise they wait, unread, until you are back. A conversation Graph refuses (403 or
  404: you were removed, or it is closed to this account) is no longer checked and says why when
  opened. Chats loaded in the background that Graph refuses are marked the same way, without a
  notice. `F5` reloads everything at once (including the currently open conversation).
- **Read state in Teams.** Reading a chat here marks it read for the official clients too.
  Microsoft documents no read state for channels and no way to the activity feed's count, so
  reading a channel here doesn't change its unread count in Teams. Marking read covers the whole
  chat, which is what was seen: the newest message is read once you have seen it.
- **Editing and deleting** your own messages: chats need nothing new; channels need
  `ChannelMessage.ReadWrite`, with admin consent, and a sign-in with `login --channel-edits`.
  Without it, a channel edit or deletion is refused with Graph's consent message and the edited
  words stay in the message box.
- **Quoting in chats.** Microsoft documents no way to point at a quoted chat message, so a quote
  is sent as the quoted words in a block quote above yours.
- **Threads** show up to 200 replies, as Graph returns them with their post.
- **Hidden chats** stay hidden.
- **Throttling.** On 429, 503 and 504, a request waits for `Retry-After` (delta-seconds or HTTP-date,
  at most five minutes, with small jitter) and is tried up to four times. Network failures back off
  the same way. Non-idempotent creations (sending messages, uploading files, starting chats,
  creating tasks/meetings/subscriptions) are not retried on ambiguous 503/504 or transport errors
  to prevent duplicate side effects; a 429 (which guarantees the request was not applied) is still
  retried. Failed sends show as not sent, with a note to refresh before sending again (`chat.retry`,
  `r` on the message, sends it again; `chat.discard`, `x`, puts its text back in the draft).
- **A team whose channels can't be listed** (you were just removed, say) is skipped with a notice;
  the rest of the account loads.
- **Large organisations.** The sidebar shows the channels you keep there (open one, or add it
  from Browse channels), what you starred or put in sections, unread chats and the dozen newest from the last week. Every
  other chat is in the chat history ("All direct messages", `Ctrl+Shift+K`), newest first with
  who is in it, the last message and when. Everything else is a `Ctrl+K` or a browse away, and is listed in
  the background after the first screen ("Finding channels…" until it is done). A conversation
  opens with its newest 50 messages; earlier pages load as you scroll up (or move up past the
  first message), 50 at a time.

## Tests

`crates/graph/tests/it` drives a real session against a scripted transport
(`hallway_http::Scripted`) that answers with synthetic Graph JSON written from
Microsoft's documented shapes. No test reaches the network: the transport is scripted, and
`DenyNetwork` proves the provider asks before it sends. A nightly run against a test tenant is a
phase 0 item.
