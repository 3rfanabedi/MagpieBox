//! Disk library: JSON API (`/api/v1/disks…`, `/api/v1/devices`,
//! `/api/v1/allow-rules`) and the minimal built-in UI pages.

// Form and template structs: no Debug, consistent with ui.rs.
#![allow(missing_debug_implementations)]

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use mb_core::{disk::DiskEvent, eligibility::AllowRule};
use mb_disk::Filesystem;
use serde::{Deserialize, Serialize};

use super::{
    auth::{ApiAuth, UiAuth},
    ui::err_to,
};
use crate::{
    disks::{self, ApproveInput, Attached, catalog, label},
    error::{HubError, HubResult},
    state::AppState,
};

// ---------------------------------------------------------------- API

#[derive(Debug, Serialize)]
pub struct DiskView {
    #[serde(flatten)]
    pub disk: catalog::Disk,
    /// Present while the disk is plugged in.
    pub attached: Option<Attached>,
}

async fn disk_views(state: &Arc<AppState>) -> HubResult<Vec<DiskView>> {
    let disks = state.db.call(|c| Ok(catalog::list(c)?)).await?;
    let attached = state.disks.attached().await;
    Ok(disks
        .into_iter()
        .map(|d| DiskView {
            attached: attached
                .iter()
                .find(|a| a.status.disk_id() == Some(d.id.as_str()))
                .cloned(),
            disk: d,
        })
        .collect())
}

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<DiskView>>> {
    Ok(Json(disk_views(&state).await?))
}

pub async fn api_get(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<serde_json::Value>> {
    let view = disk_views(&state)
        .await?
        .into_iter()
        .find(|v| v.disk.id == id)
        .ok_or(HubError::NotFound)?;
    let history = state
        .db
        .call(move |c| Ok(catalog::history(c, &id, 100)?))
        .await?;
    Ok(Json(
        serde_json::json!({ "disk": view, "history": history }),
    ))
}

/// Everything plugged in, including devices that are not allowed or ignored
/// (system disks are listed with their reason so the admin sees why).
pub async fn api_devices(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> Json<Vec<Attached>> {
    Json(state.disks.attached().await)
}

#[derive(Debug, Serialize)]
pub struct RescanReply {
    pub devices: Vec<Attached>,
    /// Why the system could not be asked to probe the USB disks again
    /// (the hub still looked at every device).
    pub probe_error: Option<String>,
}

/// "Check for new disks": probe the USB disks again and look at every
/// device MagpieBox does not use yet. Reads only.
pub async fn api_rescan_devices(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<RescanReply>> {
    p.caller.require(mb_core::auth::Permission::OperateDisks)?;
    let probe_error = disks::rescan(&state).await?;
    Ok(Json(RescanReply {
        devices: state.disks.attached().await,
        probe_error,
    }))
}

#[derive(Debug, Deserialize)]
pub struct ApproveReq {
    pub serial: String,
    pub size: String,
    #[serde(default)]
    pub erase: String,
    #[serde(default = "default_fs")]
    pub filesystem: Filesystem,
}

fn default_fs() -> Filesystem {
    Filesystem::Ext4
}

pub async fn api_approve(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<ApproveReq>,
) -> HubResult<StatusCode> {
    disks::approve_format(
        &state,
        &p.caller,
        &id,
        ApproveInput {
            serial_confirm: req.serial,
            size_confirm: req.size,
            erase_confirm: req.erase,
            filesystem: req.filesystem,
        },
    )
    .await?;
    Ok(StatusCode::ACCEPTED)
}

/// The partitions of a disk with data, for "use a folder on it".
pub async fn api_partitions(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<Vec<disks::folder::PartitionView>>> {
    Ok(Json(
        disks::folder::partitions(&state, &p.caller, &id).await?,
    ))
}

/// The folders at a path of one of those partitions.
pub async fn api_folders(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<disks::folder::ListReq>,
) -> HubResult<Json<disks::folder::FolderList>> {
    Ok(Json(
        disks::folder::list(&state, &p.caller, &id, req).await?,
    ))
}

/// Keep the disk's files and give MagpieBox one folder on it.
pub async fn api_use_folder(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<disks::folder::UseReq>,
) -> HubResult<StatusCode> {
    disks::folder::use_folder(&state, &p.caller, &id, req).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn api_eject(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    disks::eject(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn api_confirm_hardware(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    disks::confirm_hardware(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn admin_event(action: &str) -> HubResult<DiskEvent> {
    Ok(match action {
        "release" => DiskEvent::Release,
        "retire" => DiskEvent::Retire,
        "mark-lost" => DiskEvent::MarkLost,
        "found" => DiskEvent::Found,
        _ => return Err(HubError::NotFound),
    })
}

pub async fn api_admin_action(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((id, action)): Path<(String, String)>,
) -> HubResult<Json<serde_json::Value>> {
    let to = disks::admin_transition(&state, &p.caller, &id, admin_event(&action)?).await?;
    Ok(Json(serde_json::json!({ "state": to.as_str() })))
}

#[derive(Debug, Deserialize)]
pub struct ChecksQuery {
    /// Read SMART now (the drive's self-test status).
    #[serde(default)]
    pub smart: bool,
}

/// `GET /api/v1/disks/{id}/checks`: disk tools (running, self-test, history).
pub async fn api_checks(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
    Query(q): Query<ChecksQuery>,
) -> HubResult<Json<disks::checks::ChecksView>> {
    Ok(Json(disks::checks::view(&state, &id, q.smart).await?))
}

/// `POST /api/v1/disks/{id}/checks`: start a disk tool.
pub async fn api_check_start(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<disks::checks::Start>,
) -> HubResult<Json<disks::checks::ChecksView>> {
    Ok(Json(
        disks::checks::start(&state, &p.caller, &id, req).await?,
    ))
}

/// `POST /api/v1/disks/{id}/checks/stop`.
pub async fn api_check_stop(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    disks::checks::stop(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/disks/{id}/smart-accept`: accept the disk's current SMART
/// media error counts; `DELETE` stops accepting them.
pub async fn api_smart_accept(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<catalog::Disk>> {
    Ok(Json(
        disks::accept_smart(&state, &p.caller, &id, true).await?,
    ))
}

pub async fn api_smart_accept_clear(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<catalog::Disk>> {
    Ok(Json(
        disks::accept_smart(&state, &p.caller, &id, false).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct LabelQuery {
    #[serde(default)]
    pub size: Option<String>,
}

fn label_size(q: &LabelQuery) -> HubResult<label::Size> {
    label::size(q.size.as_deref()).map_err(|e| HubError::BadRequest(e.to_string()))
}

/// `GET /api/v1/disks/label-sizes`: the sizes a label can be printed in.
pub async fn api_label_sizes(ApiAuth(_p): ApiAuth) -> Json<Vec<label::Size>> {
    Json(label::SIZES.to_vec())
}

pub async fn label_svg(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
    Query(q): Query<LabelQuery>,
) -> HubResult<Response> {
    let sz = label_size(&q)?;
    let d = state
        .db
        .call(move |c| Ok(catalog::get(c, &id)?))
        .await?
        .ok_or(HubError::NotFound)?;
    let svg = label::svg(&d, &state.site_name(), sz)?;
    Ok(([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response())
}

pub async fn api_rules(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<catalog::RuleRow>>> {
    Ok(Json(state.db.call(|c| Ok(catalog::rules(c)?)).await?))
}

pub async fn api_add_rule(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(rule): Json<AllowRule>,
) -> HubResult<(StatusCode, Json<catalog::RuleRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(disks::add_rule(&state, &p.caller, rule).await?),
    ))
}

pub async fn api_delete_rule(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    disks::delete_rule(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------- label page

/// The printable label: its own small page with the print CSS inline.
pub async fn page_label(
    State(state): State<Arc<AppState>>,
    UiAuth(_p): UiAuth,
    Path(id): Path<String>,
    Query(q): Query<LabelQuery>,
) -> Response {
    let sz = match label_size(&q) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let d = match state.db.call(move |c| Ok(catalog::get(c, &id)?)).await {
        Ok(Some(d)) => d,
        Ok(None) => return err_to("/disks", &HubError::NotFound),
        Err(e) => return e.into_response(),
    };
    match label::svg(&d, &state.site_name(), sz) {
        Ok(svg) => Html(label::page(&format!("Label {}", d.display()), &[svg], sz)).into_response(),
        Err(e) => HubError::Internal(e).into_response(),
    }
}

/// Labels of every registered disk on one page (an A4 sheet by default).
pub async fn page_labels(
    State(state): State<Arc<AppState>>,
    UiAuth(_p): UiAuth,
    Query(q): Query<LabelQuery>,
) -> Response {
    let sz = match label::size(Some(q.size.as_deref().unwrap_or(label::SHEET))) {
        Ok(s) => s,
        Err(e) => return HubError::BadRequest(e.to_string()).into_response(),
    };
    let disks = match state.db.call(|c| Ok(catalog::list(c)?)).await {
        Ok(d) => d,
        Err(e) => return e.into_response(),
    };
    let site = state.site_name();
    let labels: Result<Vec<String>, _> = disks
        .iter()
        .filter(|d| d.seq_number.is_some() && d.retired_at.is_none())
        .map(|d| label::svg(d, &site, sz))
        .collect();
    match labels {
        Ok(l) => Html(label::page("Disk labels", &l, sz)).into_response(),
        Err(e) => HubError::Internal(e).into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveReq {
    /// `remove <name>`.
    pub confirm: String,
}

/// `DELETE /api/v1/disks/{id}`: take a USB disk that is not plugged in
/// out of the inventory (see [`disks::remove`]).
pub async fn api_remove(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(r): Json<RemoveReq>,
) -> HubResult<Json<serde_json::Value>> {
    let how = disks::remove(&state, &p.caller, &id, &r.confirm).await?;
    Ok(Json(serde_json::json!({ "removed": how })))
}
