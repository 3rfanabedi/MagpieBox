//! Destinations (ADR-005): `/api/v1/destinations…` and the minimal page.

// Form and template structs: no Debug, consistent with ui.rs.
#![allow(missing_debug_implementations)]

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::auth::ApiAuth;
use crate::{
    backup::{self, store::JobRow},
    destinations::{
        self, Created, DestinationView, Edit, Folders, NewConnection, Trial, TrialResult,
    },
    error::{HubError, HubResult},
    state::AppState,
    storage::Spec,
};

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<DestinationView>>> {
    Ok(Json(destinations::list(&state).await?))
}

/// Phase 4 shape `{"kind": "local_path", "name", "path"}`, or a storage
/// connection `{"name", "spec": {"kind": …}, "secret"}`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum NewDestination {
    Connection(NewConnection),
    LocalPath(LegacyLocalPath),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyLocalPath {
    kind: LocalPathKind,
    name: String,
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LocalPathKind {
    LocalPath,
}

pub async fn api_create(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<NewDestination>,
) -> HubResult<(StatusCode, Json<Created>)> {
    let input = match req {
        NewDestination::Connection(c) => c,
        NewDestination::LocalPath(l) => {
            let LocalPathKind::LocalPath = l.kind;
            NewConnection {
                name: l.name,
                spec: Spec::LocalPath { path: l.path },
                secret: None,
                uses: None,
            }
        }
    };
    Ok((
        StatusCode::CREATED,
        Json(destinations::create(&state, &p.caller, input).await?),
    ))
}

pub async fn api_get(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<DestinationView>> {
    destinations::list(&state)
        .await?
        .into_iter()
        .find(|v| v.destination.id == id)
        .map(Json)
        .ok_or(HubError::NotFound)
}

pub async fn api_action(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((id, action)): Path<(String, String)>,
) -> HubResult<Response> {
    match action.as_str() {
        "enable" | "disable" => {
            destinations::set_enabled(&state, &p.caller, &id, action == "enable").await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "verify" => {
            let j: JobRow = backup::verify_now(&state, &p.caller, &id).await?;
            Ok((StatusCode::ACCEPTED, Json(j)).into_response())
        }
        "use-as-source" | "stop-as-source" => Ok(Json(
            destinations::set_source(&state, &p.caller, &id, action == "use-as-source").await?,
        )
        .into_response()),
        "test" => Ok(Json(destinations::test(&state, &p.caller, &id).await?).into_response()),
        "rescan-host-key" => {
            let fp = destinations::rescan_host_key(&state, &p.caller, &id).await?;
            Ok(Json(serde_json::json!({ "host_key_fingerprint": fp })).into_response())
        }
        _ => Err(HubError::NotFound),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostKeyConfirm {
    fingerprint: String,
}

pub async fn api_confirm_host_key(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<HostKeyConfirm>,
) -> HubResult<StatusCode> {
    destinations::confirm_host_key(&state, &p.caller, &id, &req.fingerprint).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretBody {
    secret: String,
}

pub async fn api_set_secret(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<SecretBody>,
) -> HubResult<StatusCode> {
    destinations::set_secret(&state, &p.caller, &id, &req.secret).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/destinations/{id}`: change a storage connection.
pub async fn api_update(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<Edit>,
) -> HubResult<Json<crate::disks::catalog::Disk>> {
    Ok(Json(
        destinations::update(&state, &p.caller, &id, req).await?,
    ))
}

pub async fn api_delete(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    destinations::delete(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/destinations/test`: try connection details before adding
/// them (nothing is saved).
pub async fn api_test_new(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<Trial>,
) -> HubResult<Json<TrialResult>> {
    Ok(Json(destinations::test_new(&state, &p.caller, req).await?))
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedBrowse {
    #[serde(default)]
    pub path: String,
}

/// `POST /api/v1/destinations/{id}/folders`: sub-folders of `path` inside
/// saved storage, for a backup job's folder.
pub async fn api_browse_saved(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<SavedBrowse>,
) -> HubResult<Json<Folders>> {
    Ok(Json(
        destinations::browse_saved(&state, &p.caller, &id, &req.path).await?,
    ))
}

/// `POST /api/v1/destinations/browse`: sub-folders of `path` on a cloud
/// drive being added, for the folder picker (nothing is saved).
pub async fn api_browse_new(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<Trial>,
) -> HubResult<Json<Folders>> {
    Ok(Json(
        destinations::browse_new(&state, &p.caller, req).await?,
    ))
}
