//! Self-hostable, zero-knowledge Microsoft Graph webhook-to-SSE relay (`docs/relay.md`).
//!
//! The relay never holds Microsoft Graph OAuth tokens and never reads encrypted message payloads.
//! Webhook validation and ingest authenticate via stateless HMAC-SHA256 hook tokens and fan out
//! through a sharded [`broker::Broker`] (default [`broker::InMemoryBroker`]).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod broker;
pub mod config;
pub mod metrics;
pub mod oidc;
pub mod server;
pub mod tenant;
