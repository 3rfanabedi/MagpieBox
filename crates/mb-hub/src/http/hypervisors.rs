//! `/api/v1/hypervisors`: connections to hypervisors reached over the
//! network (XCP-ng pools), their certificate fingerprints and their VMs.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use super::{agents::InventoryQuery, auth::ApiAuth};
use crate::{
    error::HubResult,
    hypervisors::{self, HypervisorInput, HypervisorRow},
    state::AppState,
};

/// `POST /api/v1/hypervisors/test[?id=]`: try the details, save nothing.
pub async fn api_test(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Query(q): Query<super::databases::TrialQuery>,
    Json(input): Json<HypervisorInput>,
) -> HubResult<Json<hypervisors::Trial>> {
    Ok(Json(
        hypervisors::test(&state, &p.caller, input, q.id.as_deref()).await?,
    ))
}

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Vec<HypervisorRow>>> {
    p.caller.require(mb_core::auth::Permission::Read)?;
    Ok(Json(state.db.call(|c| Ok(hypervisors::list(c)?)).await?))
}

/// `POST /api/v1/hypervisors`: logs in through the agent first, so a
/// wrong address, fingerprint or password is never saved.
pub async fn api_create(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<HypervisorInput>,
) -> HubResult<(StatusCode, Json<HypervisorRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(hypervisors::create(&state, &p.caller, input).await?),
    ))
}

/// `PUT /api/v1/hypervisors/{id}`: an empty password keeps the stored one.
pub async fn api_update(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<HypervisorInput>,
) -> HubResult<Json<HypervisorRow>> {
    Ok(Json(
        hypervisors::update(&state, &p.caller, &id, input).await?,
    ))
}

pub async fn api_delete(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    hypervisors::delete(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FingerprintReq {
    agent_id: String,
    /// `xcpng` (default), `hyperv` or `vmware` (`ssh://` or `https://`).
    #[serde(default)]
    kind: String,
    url: String,
}

/// `POST /api/v1/hypervisors/fingerprint`: the server's certificate
/// fingerprint (XCP-ng, vSphere) or SSH host key (Hyper-V, ESXi) as
/// `agent_id` sees it,
/// for the user to compare.
pub async fn api_fingerprint(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(r): Json<FingerprintReq>,
) -> HubResult<Json<serde_json::Value>> {
    Ok(Json(
        hypervisors::fingerprint(&state, &p.caller, &r.agent_id, &r.kind, &r.url).await?,
    ))
}

/// `GET /api/v1/hypervisors/{id}/setup-script`: an SSH host's setup
/// script with its existing key (safe to run again).
pub async fn api_setup_script(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<serde_json::Value>> {
    let s = hypervisors::setup_script_of(&state, &p.caller, &id).await?;
    Ok(Json(serde_json::json!({ "setup_script": s })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyReq {
    /// `hyperv` (default) or `vmware` (an ESXi host's shell).
    #[serde(default)]
    kind: String,
    /// Hyper-V: the local account the setup script creates (default
    /// `magpiebox`). ESXi: the account (default `root`).
    #[serde(default)]
    username: String,
}

/// `POST /api/v1/hypervisors/keys`: a key pair for a Hyper-V or ESXi host being
/// set up, its public key and the setup script. The private key stays in
/// the hub's memory until the connection is saved (at most an hour).
pub async fn api_new_key(
    ApiAuth(p): ApiAuth,
    Json(r): Json<KeyReq>,
) -> HubResult<(StatusCode, Json<hypervisors::NewKey>)> {
    Ok((
        StatusCode::CREATED,
        Json(hypervisors::new_key(&p.caller, &r.kind, &r.username)?),
    ))
}

/// `GET /api/v1/hypervisors/{id}/inventory[?refresh=true]`: the pool's VMs.
pub async fn api_inventory(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Query(q): Query<InventoryQuery>,
) -> HubResult<Json<serde_json::Value>> {
    Ok(Json(
        hypervisors::inventory(&state, &p.caller, &id, q.refresh).await?,
    ))
}
