//! Error type for request handlers, mapped to HTTP status codes.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("not found")]
    NotFound,
    #[error("authentication required")]
    Unauthorized,
    #[error("you do not have permission to do this")]
    Forbidden,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("the vault is locked; an admin must unlock it first")]
    VaultLocked,
    #[error("too many attempts; try again later")]
    RateLimited,
    /// A disk operation failed; the message is meant for the admin.
    #[error("disk operation failed: {0}")]
    Disk(String),
    /// A storage connection could not be reached or refused us.
    #[error("storage unreachable: {0}")]
    Unreachable(String),
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
}

pub type HubResult<T> = Result<T, HubError>;

impl HubError {
    pub fn status(&self) -> StatusCode {
        match self {
            HubError::NotFound => StatusCode::NOT_FOUND,
            HubError::Unauthorized => StatusCode::UNAUTHORIZED,
            HubError::Forbidden => StatusCode::FORBIDDEN,
            HubError::BadRequest(_) => StatusCode::BAD_REQUEST,
            HubError::Conflict(_) => StatusCode::CONFLICT,
            HubError::VaultLocked => StatusCode::SERVICE_UNAVAILABLE,
            HubError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            HubError::Disk(_) | HubError::Unreachable(_) => StatusCode::BAD_GATEWAY,
            HubError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            HubError::NotFound => "not_found",
            HubError::Unauthorized => "unauthorized",
            HubError::Forbidden => "forbidden",
            HubError::BadRequest(_) => "bad_request",
            HubError::Conflict(_) => "conflict",
            HubError::VaultLocked => "vault_locked",
            HubError::RateLimited => "rate_limited",
            HubError::Disk(_) => "disk_error",
            HubError::Unreachable(_) => "storage_unreachable",
            HubError::Internal(_) => "internal",
        }
    }
}

impl From<rusqlite::Error> for HubError {
    fn from(e: rusqlite::Error) -> Self {
        HubError::Internal(e.into())
    }
}

impl From<mb_disk::DiskError> for HubError {
    fn from(e: mb_disk::DiskError) -> Self {
        tracing::warn!(error = %e, "disk operation failed");
        HubError::Disk(e.to_string())
    }
}

impl IntoResponse for HubError {
    fn into_response(self) -> Response {
        if let HubError::Internal(e) = &self {
            // Full detail goes to the log only, never to the client.
            tracing::error!(error = format!("{e:#}"), "internal error");
        }
        let body = serde_json::json!({ "error": self.code(), "message": self.to_string() });
        (self.status(), Json(body)).into_response()
    }
}
