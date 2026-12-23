//! The web build's I/O, the browser counterpart of `crates/net`: Microsoft Graph through
//! `fetch`, sign-in by redirecting to Microsoft and back to the page (PKCE), and the browser's
//! clock and randomness. Requests reach only Microsoft's sign-in and Graph hosts
//! (`MicrosoftOnly`, the same allowlist as the desktop).
//!
//! Tokens stay in the page's memory: nothing is written to the browser's storage but the
//! one-time PKCE verifier and state, for the length of the redirect. Reloading signs in again
//! (Microsoft's own session usually makes that a quick redirect).
//!
//! The app registration needs the "Single-page application" platform with the page's address
//! as a redirect URI (docs/web.md): Microsoft answers token requests from a page only then.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(target_arch = "wasm32")]
mod relay;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(target_arch = "wasm32")]
pub use hallway_relay_protocol::DEFAULT_RELAY_URL;
#[cfg(target_arch = "wasm32")]
pub use relay::WebRelayFeed;
#[cfg(target_arch = "wasm32")]
pub use web::*;
