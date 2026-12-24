//! The hub's own backup (ADR-011): `/api/v1/hub-backup*` for admins, and
//! `PUT /api/v1/peer/hub-backup`, where a linked hub leaves its own.

use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use super::{auth::ApiAuth, peers::PeerAuth};
use crate::{error::HubResult, selfbackup, state::AppState};

pub async fn api_status(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<selfbackup::Status>> {
    Ok(Json(selfbackup::status(&state, &p.caller).await?))
}

pub async fn api_run(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<selfbackup::Status>> {
    Ok(Json(selfbackup::run_now(&state, &p.caller).await?))
}

/// `GET /hub-backup/{local|received}/{file}`: an `.mbhub` file.
pub async fn api_download(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((which, file)): Path<(String, String)>,
) -> HubResult<Response> {
    let (path, len) = selfbackup::download(&state, &p.caller, &which, &file).await?;
    let f = tokio::fs::File::open(&path)
        .await
        .map_err(|e| crate::error::HubError::Internal(e.into()))?;
    let stream = futures_util::stream::unfold(f, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(buf), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{file}\""),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub async fn peer_put(
    State(state): State<Arc<AppState>>,
    PeerAuth(p): PeerAuth,
    req: Request,
) -> HubResult<StatusCode> {
    let len = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    selfbackup::receive(&state, &p, len, req.into_body()).await?;
    Ok(StatusCode::NO_CONTENT)
}
