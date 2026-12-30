# The Hallway Graph Webhook Relay

`hallway-relay` is a lightweight, self-hostable, zero-knowledge webhook router that turns Microsoft
Graph's public HTTPS change notifications into sub-second Server-Sent Events (SSE) streams for
Hallway desktop, terminal, and web clients.

Without a relay, Hallway checks Microsoft Graph on an adaptive cadence (`docs/graph.md`). With a
relay configured, messages, edits, reactions, and presence changes arrive as Graph pushes them,
while the existing checks stay ready as an automatic fallback whenever the relay is unreachable or
a tenant restricts a delegated subscription.

## Security model

- **Zero Microsoft Graph access tokens on the relay.** Hallway never sends Microsoft Graph access
  or refresh tokens to the relay and never relaxes `MicrosoftOnly`. The client registers, renews,
  and deletes delegated subscriptions directly against `graph.microsoft.com/v1.0/subscriptions`.
  In org fan-out mode only, clients prove their Entra user identity (`oid`) to the relay with an
  OpenID Connect `id_token` (signed by Microsoft Entra ID; carries no Graph API permissions).
- **End-to-end encrypted payloads (`includeResourceData: true`).** Each client generates an
  ephemeral 2048-bit RSA keypair and self-signed X.509v3 certificate in memory. Microsoft Graph
  encrypts each notification's resource JSON (`RSA-OAEP-SHA1` symmetric key wrap, `HMAC-SHA256`
  signature, `AES-256-CBC` with PKCS#7 padding) to the client's public key. The relay forwards the
  opaque ciphertext verbatim and cannot read message bodies or presence states.
- **Pushed content must prove it comes from Graph.** The client checks every `validationTokens` JWT
  of a rich notification: Microsoft's signature (public keys from `login.microsoftonline.com`, read
  daily and when a new key appears), expiry, this app as audience, this tenant as issuer, and Microsoft
  Graph Change Tracking as the caller. If any check fails, the pushed content is discarded and the
  client asks Graph itself. The tokens don't cover the content, so they add to the per-subscription
  `clientState` check and the encryption rather than replacing them.
- **Stateless HMAC-signed webhook URLs.** Every channel's `hook_url` embeds a 42-byte signed token
  (`version || key_id || channel_id || expires_unix || hmac_sha256[..16]`). The relay validates
  both Graph's `?validationToken=` handshake and webhook POSTs in constant time without a database
  lookup, rejecting unknown or expired hooks with `404`.
- **Per-channel stream secrets, Entra OIDC auth & key rotation.** Creating a channel
  (`POST /v1/channels`) authenticates clients either with a bearer token from `RELAY_TOKENS`, with a
  signed Microsoft Entra OpenID Connect `id_token` across any tenant (`RELAY_AUTH_ENTRA_OIDC=true`,
  verified against Microsoft's `common` JWKS for `RELAY_ALLOWED_CLIENT_IDS` with per-user quotas
  keyed on `(tid, oid)`), or via `--allow-unauthenticated` on private networks/Tailscale. The relay
  returns a random 256-bit `stream_token` scoped strictly to that channel for SSE streaming,
  renewal, and deletion. To rotate `RELAY_SECRET` without dropping active webhooks, move the old
  value to `RELAY_PREVIOUS_SECRET`, set the new value in `RELAY_SECRET`, and bump `RELAY_KEY_ID`
  (with `RELAY_PREVIOUS_KEY_ID` set to the old id; if key ids are left at defaults, verification
  still falls back to `RELAY_PREVIOUS_SECRET`). Once all prior channels have expired or renewed,
  unset `RELAY_PREVIOUS_SECRET`.

## Wire protocol (`crates/relay-protocol`)

| Endpoint | Auth | Purpose |
|---|---|---|
| `POST /v1/channels` | `Bearer <RELAY_TOKEN>`, Entra `id_token` (`RELAY_AUTH_ENTRA_OIDC`), or unauthenticated | Register a channel; returns `channelId`, `hookToken`, `hookUrl`, `streamUrl`, `streamToken`, `expiresAt`, `orgFanout`. |
| `POST /v1/channels/{id}/renew` | `Bearer <streamToken>` | Extend channel expiry and mint a fresh `hookToken` without dropping the SSE stream. |
| `PUT /v1/channels/{id}/watch` | `Bearer <streamToken>` | Register canonical conversation IDs (`chat_id` or `team_id/channel_id`) to receive org fan-out `poke` events for. |
| `DELETE /v1/channels/{id}` | `Bearer <streamToken>` | Tear down the channel and free memory immediately. |
| `GET /v1/stream/{id}` | `Bearer <streamToken>` | SSE stream (`text/event-stream`). Supports `Last-Event-ID` replay from the channel's bounded ring buffer; sends `: keepalive` every 25s. |
| `POST /hook/{hookToken}` | HMAC signature on `hookToken` | Public Microsoft Graph webhook and lifecycle endpoint for per-client subscriptions (`200 text/plain` for `?validationToken=`, `202 Accepted` for deliveries). |
| `POST /hook/tenant/{token}` | Startup random secret path + `clientState` | Org-wide Graph webhook endpoint when tenant fan-out mode is enabled (`includeResourceData: false`). |
| `GET /healthz`, `GET /readyz` | None | Liveness and readiness probes. |
| `GET /metrics` | Separate internal listener (`--metrics-addr`) | Prometheus text metrics (active channels, streams, webhook rate, pokes sent, lag/resync count, rate-limit hits). |

SSE event types:

- `notification` (`id: <u64>`): Raw Microsoft Graph webhook JSON envelope (delegated subscriptions such as presence).
- `poke` (`id: <u64>`): Lightweight org fan-out signal (`{ "conversation": "...", "changeType": "created" }`) carrying no message body; clients immediately fetch the conversation delta directly from Microsoft Graph using their own delegated token.
- `resync`: Sent when a client's `Last-Event-ID` aged out of the ring buffer, a slow consumer lagged behind, or Graph reported a `missed` / `subscriptionRemoved` lifecycle event; tells the client to run one immediate catch-up check.
- `reconnect`: Sent during graceful shutdown so connected clients reconnect promptly.

## Multi-user organization fan-out mode

Microsoft Graph enforces a hard limit of **1 active subscription per `(app, chat)` or `(app, channel)`** across a tenant, plus a cumulative **10,000 Teams subscription** tenant cap. For an organization where multiple people share channels or chats, configure `hallway-relay` with an internal Entra app registration holding admin-consented Application permissions (`Chat.Read.All`, `ChannelMessage.Read.All`, and `ChannelMember.Read.All` for verifying channel watch membership):

```sh
RELAY_PUBLIC_URL=https://relay.example.com \
RELAY_TOKENS=replace-with-a-random-token \
RELAY_SECRET=$(openssl rand -hex 32) \
RELAY_TENANT_ID=<tenant-id> \
RELAY_CLIENT_ID=<app-id> \
RELAY_CLIENT_SECRET=<app-secret> \
RELAY_ALLOWED_CLIENT_IDS=<client-app-id> \
RELAY_GRAPH_SUB_TTL_MINUTES=1440 \
hallway-relay --listen 0.0.0.0:8080
```

For local testing over Tailscale Funnel, use a shorter TTL (e.g., `RELAY_GRAPH_SUB_TTL_MINUTES=60`); `hallway-relay` reconciles any stale `/chats/getAllMessages` or `/teams/getAllMessages` subscriptions owned by its app on startup and deletes them on graceful shutdown.

In org fan-out mode:

- `hallway-relay` maintains just **2** Graph subscriptions for the entire organization (`/chats/getAllMessages` and `/teams/getAllMessages`) with **`includeResourceData: false`** so message bodies never touch the relay.
- Each connecting Hallway client sends its Microsoft Entra OpenID Connect `id_token` in `POST /v1/channels` (never its Graph `access_token`). The relay verifies the JWT signature against `login.microsoftonline.com/{tenant}/discovery/v2.0/keys`, checks `tid` and `aud` (against `RELAY_ALLOWED_CLIENT_IDS`, defaulting to `RELAY_CLIENT_ID` plus Hallway's built-in client ID), and binds the channel to the verified user `oid`. If the 1-hour `id_token` expires before a reconnect, a `401`/`403` triggers an automatic token refresh and retry.
- When the client registers watched conversation IDs via `PUT /v1/channels/{id}/watch` (retried automatically on transient errors), the relay checks Microsoft Graph membership (`/chats/{id}/members` and `/teams/{t}/channels/{c}/members`, cached per conversation in memory so one lookup serves every member, and failing closed on errors) and delivers `poke` events **only** for conversations that verified user belongs to.
- When a webhook arrives for a conversation that a connected, verified member has not watched yet — such as a brand-new 1:1 DM, a new group or meeting chat, a newly created channel, or a chat beyond the initial watch list — the relay proactively looks up the conversation's membership in the background (bounded and cached) and fans out the `poke` to connected verified members, without leaking metadata to non-members.
- Events published between `POST /v1/channels` and the client's first `GET /v1/stream/{id}` are replayed from the channel's ring buffer rather than dropped, and the client performs a one-shot catch-up check when the relay first reports `Ready` to close the startup window.
- Each connected Hallway client receives `orgFanout: true`, skips creating per-chat and per-channel Graph subscriptions, and keeps its **1** delegated E2E-encrypted presence subscription (up to 650 watched people).
- Total Graph subscriptions for a 680-user org stay at **682** (`2` message + `680` presence), with zero collisions, per-user membership isolation, and sub-second delivery.

## Hosting & deployment (`deploy/relay/`)

`hallway-relay` is a single static Rust binary with zero external runtime dependencies. All options
can be set by CLI flags or environment variables:

```sh
RELAY_PUBLIC_URL=https://relay.example.com \
RELAY_TOKENS=replace-with-a-random-token \
RELAY_SECRET=$(openssl rand -hex 32) \
hallway-relay --listen 0.0.0.0:8080
```

Ready-to-use deployment templates live in `deploy/relay/`:

- **`Dockerfile`**: Multi-stage build into a distroless non-root static image (`amd64`/`arm64`).
- **`docker-compose.yml` + `Caddyfile`**: Relay plus automatic Let's Encrypt HTTPS via Caddy.
- **Tailscale Funnel**: Zero firewall ports and zero certificate setup:
  `hallway-relay --listen 127.0.0.1:8080 --public-url https://<host>.<tailnet>.ts.net --allow-unauthenticated`
  alongside `tailscale funnel 8080`.
- **`hallway-relay.service`**: Hardened `systemd` unit (`DynamicUser=yes`, `ProtectSystem=strict`).
- **`fly.toml`** and **`k8s.yaml`**: Fly.io, Cloud Run, and Kubernetes manifests (with SSE proxy
  buffering disabled).
- **Native TLS**: Pass `--tls-cert` and `--tls-key` (PEM) to terminate HTTPS directly via `rustls`.

## Client configuration

By default, Hallway connects to the hosted multi-tenant zero-knowledge relay at
`https://hallway-relay.fly.dev` (authenticated automatically with your Microsoft Entra OpenID
Connect `id_token`; no bearer token required).

To point Hallway at your own self-hosted relay in `config.toml` (or via the `relay.set` command /
Settings):

```toml
[relay]
url = "https://relay.example.com"
# Optional: store the token in the OS keychain via Settings / `relay.set`, pass
# HALLWAY_RELAY_TOKEN in the environment, or set `token = "..."` here for headless hosts.
```

To disable the relay and stay in manual-refresh (`F5`) and debounced on-open refresh mode with no
background Teams API polling, click **Disable relay** in Settings, set `url = ""` under `[relay]`
in `config.toml`, or pass `HALLWAY_RELAY_URL=off` (or `?relay=off` on the web build).

## Graph subscription behaviour and limits

- **Presence**: One delegated subscription on `/communications/presences?$filter=id in (...)`
  (up to 650 watched people, 55-minute TTL renewed at 40 minutes). Resizes serialize `DELETE`
  before `POST`, conflicts reconcile any orphaned presence subscription via `GET /subscriptions`,
  active subscriptions are deleted on clean exit, and user-driven focus/open/profile interactions
  run debounced one-shot `getPresencesByUserId` reconciliations with zero background timers.
- **Chats**: Probes `/users/{me}/chats/getAllMessages`; if Graph refuses delegated access on that
  path, falls back to subscribing to the open chat and recently active chats (`/chats/{id}/messages`,
  capped to protect tenant quotas).
- **Channels**: Subscribes to the open and sidebar-watched channels
  (`/teams/{team}/channels/{channel}/messages`, capped) when `ChannelMessage.Read.All` is granted.
  In org fan-out mode, a poke for a newly created channel in a known team triggers a rate-limited
  `/teams/{team}/allChannels` discovery so the channel appears and loads immediately.
- **No background polling fallback**: Any resource Graph refuses to subscribe to refreshes on
  open (debounced) and on manual `F5` (`app.sync`), and is reported honestly in the client's
  diagnostics. When a live relay disconnects and reconnects, a single catch-up resync runs so no
  messages are lost across the gap.
