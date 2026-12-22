//! JSON wire types exchanged between Hallway clients, `hallway-relay`, and Microsoft Graph
//! change notifications.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::token::ChannelId;

/// Relay HTTP/SSE wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum webhook body accepted by the relay and forwarded in a single SSE notification frame.
pub const MAX_WEBHOOK_BYTES: usize = 256 * 1024;

/// Maximum `validationToken` length echoed during a Graph subscription handshake.
pub const MAX_VALIDATION_TOKEN_BYTES: usize = 1024;

/// Request body for `POST /v1/channels`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateChannelRequest {
    /// Requested channel lifetime in seconds; the relay clamps this to its configured bounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// OpenID Connect `id_token` JWT proving the signed-in Microsoft Entra user (`oid` / `tid`).
    /// Required by relays running in org fan-out mode so watched conversations can be checked
    /// against Microsoft Graph membership. Never a Microsoft Graph access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_token: Option<String>,
}

/// Response body from `POST /v1/channels`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateChannelResponse {
    pub protocol_version: u32,
    pub channel_id: ChannelId,
    /// Stateless HMAC-signed token embedded in `hook_url`.
    pub hook_token: String,
    /// Full public HTTPS URL to pass to Microsoft Graph as `notificationUrl` and
    /// `lifecycleNotificationUrl`.
    pub hook_url: String,
    /// Relative or absolute SSE stream URL (`GET /v1/stream/{channel_id}`).
    pub stream_url: String,
    /// Per-channel bearer token used to authenticate `GET /v1/stream/{id}`, `renew`, and `DELETE`.
    pub stream_token: String,
    /// When the channel and its `hook_token` expire unless renewed.
    pub expires_at: DateTime<Utc>,
    /// True when the relay maintains org-wide Graph message subscriptions (`/chats/getAllMessages`
    /// and `/teams/getAllMessages`) and fans out lightweight `poke` events instead of per-client
    /// chat/channel subscriptions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub org_fanout: bool,
}

/// Request body for `PUT /v1/channels/{id}/watch`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchConversationsRequest {
    /// Canonical conversation IDs (`chat_id` or `team_id/channel_id`) to receive `poke` events for.
    #[serde(default)]
    pub conversations: Vec<String>,
}

/// Payload for SSE `event: poke`: lightweight notification that a conversation changed on Graph
/// without passing message bodies through the relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PokePayload {
    /// Canonical conversation ID (`chat_id` or `team_id/channel_id`).
    pub conversation: String,
    /// Graph change type (`"created"`, `"updated"`, `"deleted"`), if supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_type: Option<String>,
}

/// Response body from `POST /v1/channels/{id}/renew`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenewChannelResponse {
    pub hook_token: String,
    pub hook_url: String,
    pub expires_at: DateTime<Utc>,
}

/// Payload for SSE `event: resync`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResyncPayload {
    pub reason: String,
}

/// Payload for SSE `event: reconnect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconnectPayload {
    pub reason: String,
}

/// Outer Microsoft Graph change-notification / lifecycle-notification webhook body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNotificationEnvelope {
    #[serde(default)]
    pub value: Vec<GraphNotification>,
    /// JWTs that prove Microsoft Graph sent this ([`crate::validation`]). Graph says `null` when it
    /// couldn't make them.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub validation_tokens: Vec<String>,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Option::unwrap_or_default)
}

/// One notification item inside [`GraphNotificationEnvelope::value`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNotification {
    #[serde(default)]
    pub subscription_id: String,
    #[serde(default)]
    pub client_state: Option<String>,
    #[serde(default)]
    pub change_type: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub lifecycle_event: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub resource_data: Option<GraphResourceData>,
    #[serde(default)]
    pub encrypted_content: Option<GraphEncryptedContent>,
}

/// Unencrypted metadata accompanying a notification (`resourceData`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphResourceData {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(rename = "@odata.type", default)]
    pub odata_type: Option<String>,
    #[serde(rename = "@odata.id", default)]
    pub odata_id: Option<String>,
}

/// Encrypted resource payload delivered when `includeResourceData: true`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEncryptedContent {
    /// Base64-encoded AES-256-CBC ciphertext of the UTF-8 resource JSON.
    pub data: String,
    /// Base64-encoded HMAC-SHA256 over the decoded `data` bytes using the decrypted `data_key`.
    pub data_signature: String,
    /// Base64-encoded symmetric key wrapped with RSA-OAEP-SHA1 using the subscription certificate.
    pub data_key: String,
    /// Identifier matching the subscription's `encryptionCertificateId`.
    #[serde(default)]
    pub encryption_certificate_id: Option<String>,
    /// Optional thumbprint reported by Graph.
    #[serde(default)]
    pub encryption_certificate_thumbprint: Option<String>,
}

/// Extract Hallway's canonical conversation ID (`chat_id` or `team_id/channel_id`) from a
/// Microsoft Graph notification `resource` or `resourceData.@odata.id` string.
///
/// Recognizes OData parenthesized (`chats('id')/...`, `teams('t')/channels('c')/...`) and
/// slash-delimited (`chats/id/...`, `teams/t/channels/c/...`) forms, with or without a leading
/// `https://graph.microsoft.com/v1.0/` or `users('...')/` prefix.
#[must_use]
pub fn parse_graph_conversation_id(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if let Some((_, after)) = s.split_once("/v1.0/") {
        s = after;
    } else if let Some((_, after)) = s.split_once("/beta/") {
        s = after;
    }
    s = s.trim_start_matches('/');
    // Strip optional `users('...')/` or `users/.../` prefix.
    if let Some(rest) = s.strip_prefix("users('") {
        let (_, after) = rest.split_once("')/")?;
        s = after;
    } else if let Some(rest) = s.strip_prefix("users/") {
        let (_, after) = rest.split_once('/')?;
        s = after;
    }

    if let Some((chat_id, _)) = take_odata_segment(s, "chats") {
        return (!chat_id.is_empty()).then_some(chat_id);
    }
    if let Some((team_id, rest)) = take_odata_segment(s, "teams")
        && let Some((channel_id, _)) = take_odata_segment(rest, "channels")
        && !team_id.is_empty()
        && !channel_id.is_empty()
    {
        return Some(format!("{team_id}/{channel_id}"));
    }
    None
}

fn take_odata_segment<'a>(input: &'a str, name: &str) -> Option<(String, &'a str)> {
    let rest = input.strip_prefix(name)?;
    if let Some(after_open) = rest.strip_prefix("('") {
        let (id, tail) = after_open.split_once("')")?;
        let next = tail.strip_prefix('/').unwrap_or(tail);
        return Some((percent_decode(id), next));
    }
    if let Some(after_slash) = rest.strip_prefix('/') {
        let (id, next) = match after_slash.split_once('/') {
            Some((id, tail)) => (id, tail),
            None => (after_slash, ""),
        };
        return Some((percent_decode(id), next));
    }
    None
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_graph_conversation_id;

    #[test]
    fn parses_chat_and_channel_odata_and_slash_resources() {
        assert_eq!(parse_graph_conversation_id("chats('19:abc@thread.v2')/messages('123')").as_deref(), Some("19:abc@thread.v2"));
        assert_eq!(parse_graph_conversation_id("/chats/19:abc@thread.v2/messages/123").as_deref(), Some("19:abc@thread.v2"));
        assert_eq!(parse_graph_conversation_id("users('u-1')/chats('19:abc%40thread.v2')/messages('1')").as_deref(), Some("19:abc@thread.v2"));
        assert_eq!(
            parse_graph_conversation_id("teams('team-1')/channels('19:chan@thread.tacv2')/messages('m1')/replies('r1')").as_deref(),
            Some("team-1/19:chan@thread.tacv2")
        );
        assert_eq!(parse_graph_conversation_id("https://graph.microsoft.com/v1.0/teams/t1/channels/c1/messages/m1").as_deref(), Some("t1/c1"));
        assert_eq!(parse_graph_conversation_id("communications/presences/u-1"), None);
    }
}
