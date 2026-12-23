//! Wire protocol, stateless HMAC hook tokens, streaming SSE parser, and Microsoft Graph
//! end-to-end encrypted change-notification crypto for the Hallway relay (`docs/relay.md`).
//!
//! Pure data and cryptography with no I/O, no runtime, and no `unsafe`. Runs identically on the
//! relay server, the native desktop/terminal clients, and the browser WebAssembly build.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod crypto;
pub mod sse;
pub mod token;
pub mod validation;
pub mod wire;

pub use crypto::{CryptoError, EphemeralKey, client_state};
pub use sse::{SseFrame, SseParser, format_sse_frame};
pub use token::{ChannelId, HookSecret, KeyRing, TokenError, VerifiedHook, parse_secret};
pub use validation::{SIGNING_KEYS_URL, SigningKeys, ValidationError, VerifiedIdentity};
pub use wire::{
    CreateChannelRequest, CreateChannelResponse, GraphEncryptedContent, GraphNotification, GraphNotificationEnvelope, GraphResourceData,
    PROTOCOL_VERSION, PokePayload, ReconnectPayload, RenewChannelResponse, ResyncPayload, WatchConversationsRequest, parse_graph_conversation_id,
};

/// Default hosted zero-knowledge multi-tenant Hallway relay (`docs/relay.md`).
///
/// Authenticated via each signed-in user's Microsoft Entra OpenID Connect `id_token` (no shared
/// bearer token needed). Users can override this with a self-hosted relay or disable it cleanly.
pub const DEFAULT_RELAY_URL: &str = "https://hallway-relay.fly.dev";
