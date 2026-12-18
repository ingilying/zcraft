//! Mojang session server client (`hasJoined`) for online-mode authentication.

use serde::Deserialize;
use uuid::Uuid;

use crate::protocol::packets::ProfileProperty;
use crate::protocol::{ProtocolError, Result};

/// Default Mojang session server base URL.
pub const DEFAULT_SESSION_SERVER_URL: &str = "https://sessionserver.mojang.com";

/// Authenticated player profile returned by Mojang's `hasJoined` endpoint.
#[derive(Debug, Clone)]
pub struct VerifiedProfile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
}

#[derive(Debug, Deserialize)]
struct HasJoinedResponse {
    id: String,
    name: String,
    #[serde(default)]
    properties: Vec<ProfileProperty>,
}

/// Async HTTP client for verifying online-mode logins against a Mojang/Yggdrasil session server.
#[derive(Debug, Clone)]
pub struct MojangAuthClient {
    http: reqwest::Client,
    base_url: String,
}

impl MojangAuthClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }

    /// Calls `GET {base_url}/session/minecraft/hasJoined?username=<name>&serverId=<hash>`.
    pub async fn verify_has_joined(
        &self,
        username: &str,
        server_hash: &str,
    ) -> Result<VerifiedProfile> {
        let url = format!("{}/session/minecraft/hasJoined", self.base_url);
        let resp = self
            .http
            .get(&url)
            .query(&[("username", username), ("serverId", server_hash)])
            .send()
            .await
            .map_err(|e| {
                ProtocolError::AuthFailed(format!("session server request failed: {e}"))
            })?;

        if resp.status().as_u16() == 204 {
            return Err(ProtocolError::AuthFailed(
                "invalid session (Mojang returned 204 No Content)".to_owned(),
            ));
        }

        if !resp.status().is_success() {
            return Err(ProtocolError::AuthFailed(format!(
                "session server returned HTTP {}",
                resp.status()
            )));
        }

        let body: HasJoinedResponse = resp
            .json()
            .await
            .map_err(|e| ProtocolError::AuthFailed(format!("invalid session JSON: {e}")))?;

        let uuid = Uuid::parse_str(&body.id)
            .map_err(|e| ProtocolError::AuthFailed(format!("invalid UUID in response: {e}")))?;

        Ok(VerifiedProfile {
            uuid,
            name: body.name,
            properties: body.properties,
        })
    }
}
