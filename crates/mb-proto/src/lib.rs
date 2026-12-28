//! API, event and peer-protocol types shared by hub, agent and CLI.
//!
//! Phase 1 covers the hub API endpoints that `mbctl` calls. All paths are
//! under `/api/v1`.

pub mod agent;
pub mod db;
pub mod fs;
pub mod guest;
pub mod peer;
pub mod release;
pub mod tools;

use serde::{Deserialize, Serialize};

/// `POST /api/v1/auth/token` — exchange username + password (+ TOTP) for an
/// API token. The token is returned once and never again.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRequest {
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<String>,
    /// Shown in the UI's token list and the audit log.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub token: String,
    pub id: String,
    pub name: String,
    pub role: String,
    pub expires_at: Option<String>,
}

/// `GET /api/v1/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub version: String,
    pub site_id: String,
    pub site_name: String,
    /// `uninitialized`, `locked` or `unlocked`.
    pub vault: String,
    pub vault_mode: Option<String>,
    pub uptime_seconds: u64,
    pub last_event_seq: i64,
    pub pending_deliveries: i64,
    pub failed_deliveries: i64,
}

/// `POST /api/v1/events/test`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestEventRequest {
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestEventResponse {
    pub seq: i64,
}

/// `POST /api/v1/vault/unlock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultUnlockRequest {
    pub passphrase: String,
}

/// Error body for every non-2xx API response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub message: String,
}
