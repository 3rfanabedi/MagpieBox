//! Backup engine: JSON API (`/api/v1/backup`, `/policies`, `/backup-jobs`,
//! `/repositories`, `/snapshots`, `/jobs`) and the minimal built-in pages.
//! Every UI action has an API equivalent.

// Form and template structs: no Debug, consistent with ui.rs.
#![allow(missing_debug_implementations)]

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use super::auth::ApiAuth;
use crate::{
    backup::{
        self, EngineStatus, RepoView,
        store::{
            self, JobFilter, JobRow, PolicyInput, PolicyRow, SnapshotFilter, SnapshotRow,
            SourceInput, SourceRow,
        },
    },
    error::{HubError, HubResult},
    state::AppState,
};

// ---------------------------------------------------------------- API

pub async fn api_status(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> Json<EngineStatus> {
    Json(state.backups.status())
}

pub async fn api_policies(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<PolicyRow>>> {
    Ok(Json(state.db.call(|c| Ok(store::policies(c)?)).await?))
}

pub async fn api_create_policy(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<PolicyInput>,
) -> HubResult<(StatusCode, Json<PolicyRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(backup::create_policy(&state, &p.caller, input).await?),
    ))
}

pub async fn api_update_policy(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<PolicyInput>,
) -> HubResult<Json<PolicyRow>> {
    Ok(Json(
        backup::update_policy(&state, &p.caller, &id, input).await?,
    ))
}

pub async fn api_delete_policy(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    backup::delete_policy(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn api_sources(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<SourceRow>>> {
    Ok(Json(state.db.call(|c| Ok(store::sources(c)?)).await?))
}

pub async fn api_source(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<serde_json::Value>> {
    let v = state
        .db
        .call(move |c| {
            let s = store::source(c, &id)?.ok_or(HubError::NotFound)?;
            let repos = backup::repo_views(c, store::repos_of_source(c, &id)?)?;
            Ok(serde_json::json!({ "source": s, "repositories": repos }))
        })
        .await?;
    Ok(Json(v))
}

/// `POST /api/v1/backup-jobs/setup`: a job with its retention and
/// schedule, in one step.
pub async fn api_setup_job(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<backup::SetupInput>,
) -> HubResult<(StatusCode, Json<serde_json::Value>)> {
    Ok((
        StatusCode::CREATED,
        Json(backup::setup_job(&state, &p.caller, input).await?),
    ))
}

pub async fn api_create_source(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(input): Json<SourceInput>,
) -> HubResult<(StatusCode, Json<SourceRow>)> {
    Ok((
        StatusCode::CREATED,
        Json(backup::create_source(&state, &p.caller, input).await?),
    ))
}

pub async fn api_update_source(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(input): Json<SourceInput>,
) -> HubResult<Json<SourceRow>> {
    Ok(Json(
        backup::update_source(&state, &p.caller, &id, input).await?,
    ))
}

pub async fn api_delete_source(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    backup::delete_source(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct BackupReq {
    pub destination_id: String,
}

pub async fn api_backup_now(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<BackupReq>,
) -> HubResult<(StatusCode, Json<JobRow>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(backup::backup_now(&state, &p.caller, &id, &req.destination_id).await?),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct RepoFilter {
    pub destination_id: Option<String>,
    pub source_id: Option<String>,
}

pub async fn api_repositories(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(f): Query<RepoFilter>,
) -> HubResult<Json<Vec<RepoView>>> {
    let v = state
        .db
        .call(move |c| {
            let repos = match (&f.destination_id, &f.source_id) {
                (Some(d), _) => store::repos_on_destination(c, d)?,
                (None, Some(s)) => store::repos_of_source(c, s)?,
                (None, None) => {
                    let mut all = Vec::new();
                    for s in store::sources(c)? {
                        all.extend(store::repos_of_source(c, &s.id)?);
                    }
                    all
                }
            };
            let repos = repos
                .into_iter()
                .filter(|r| f.source_id.as_ref().is_none_or(|s| &r.source_id == s))
                .collect();
            Ok(backup::repo_views(c, repos)?)
        })
        .await?;
    Ok(Json(v))
}

pub async fn api_snapshots(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(f): Query<SnapshotFilter>,
) -> HubResult<Json<Vec<SnapshotRow>>> {
    Ok(Json(
        state.db.call(move |c| Ok(store::snapshots(c, &f)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RestoreReq {
    pub target: String,
    /// Restore onto this agent's machine instead of the hub.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Only these paths of the snapshot (each with what is below it).
    #[serde(default)]
    pub include: Vec<String>,
    /// Restore even if the files look larger than the free space (sparse
    /// files such as disk images); the restore still stops before it fills up.
    #[serde(default)]
    pub restore_anyway: bool,
}

pub async fn api_restore(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((repo_id, snap_id)): Path<(String, String)>,
    Json(req): Json<RestoreReq>,
) -> HubResult<(StatusCode, Json<JobRow>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(
            backup::restore(
                &state,
                &p.caller,
                &repo_id,
                &snap_id,
                &req.target,
                req.agent_id.as_deref(),
                &req.include,
                req.restore_anyway,
            )
            .await?,
        ),
    ))
}

#[derive(Debug, Deserialize)]
pub struct FilesQuery {
    #[serde(default)]
    pub path: String,
}

/// `GET /api/v1/repositories/{repo}/snapshots/{id}/files?path=/srv`: one
/// folder of a snapshot.
pub async fn api_snapshot_files(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((repo_id, snap_id)): Path<(String, String)>,
    Query(q): Query<FilesQuery>,
) -> HubResult<Json<mb_proto::fs::Listing>> {
    Ok(Json(
        backup::browse::list(&state, &p.caller, &repo_id, &snap_id, &q.path).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct FindQuery {
    pub q: String,
}

/// `GET /api/v1/repositories/{repo}/find?q=report`: files and folders by
/// name in every snapshot of a repository.
pub async fn api_find(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(repo_id): Path<String>,
    Query(q): Query<FindQuery>,
) -> HubResult<Json<backup::browse::FindResult>> {
    Ok(Json(
        backup::browse::find(&state, &p.caller, &repo_id, &q.q).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct GuestRestoreReq {
    /// New VMID (Proxmox) or name (libvirt, Incus); must not exist yet.
    pub new_id: String,
    /// Proxmox: storage for the new guest's disks (empty: as backed up).
    #[serde(default)]
    pub storage: String,
    #[serde(default)]
    pub start: bool,
}

/// `POST /api/v1/repositories/{repo}/snapshots/{id}/restore-guest`: a VM
/// or container backup restored as a new guest on its agent's host.
pub async fn api_restore_guest(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((repo_id, snap_id)): Path<(String, String)>,
    Json(req): Json<GuestRestoreReq>,
) -> HubResult<(StatusCode, Json<JobRow>)> {
    let j = backup::restore_guest(
        &state,
        &p.caller,
        &repo_id,
        &snap_id,
        &req.new_id,
        &req.storage,
        req.start,
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(j)))
}

#[derive(Debug, Deserialize)]
pub struct DbRestoreReq {
    pub target: mb_proto::db::DbTarget,
    /// Replacing a database: its name, typed by the user.
    #[serde(default)]
    pub confirm: String,
}

/// `POST /api/v1/repositories/{repo}/snapshots/{id}/restore-database`: a
/// database backup into a server (a new database unless `replace` with
/// `confirm`), PostgreSQL roles onto the server, or the dump into a folder.
pub async fn api_restore_database(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path((repo_id, snap_id)): Path<(String, String)>,
    Json(req): Json<DbRestoreReq>,
) -> HubResult<(StatusCode, Json<JobRow>)> {
    let j = backup::restore_database(
        &state,
        &p.caller,
        &repo_id,
        &snap_id,
        req.target,
        &req.confirm,
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(j)))
}

#[derive(Debug, Deserialize)]
pub struct PointInTimeReq {
    /// RFC 3339, UTC (`…Z`).
    pub until: String,
    #[serde(default)]
    pub destination_id: Option<String>,
    /// MySQL: the database to restore.
    #[serde(default)]
    pub database: Option<String>,
    pub target: mb_proto::db::DbTarget,
}

/// `POST /api/v1/backup-jobs/{id}/restore-point-in-time`: a database source
/// with point in time restored as it was at `until`.
pub async fn api_restore_point_in_time(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    Json(req): Json<PointInTimeReq>,
) -> HubResult<(StatusCode, Json<JobRow>)> {
    let j = backup::restore_point_in_time(
        &state,
        &p.caller,
        &id,
        &req.until,
        req.destination_id.as_deref(),
        req.database.as_deref(),
        req.target,
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(j)))
}

pub async fn api_jobs(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Query(f): Query<JobFilter>,
) -> HubResult<Json<Vec<JobRow>>> {
    Ok(Json(state.db.call(move |c| Ok(store::jobs(c, &f)?)).await?))
}

pub async fn api_job(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<serde_json::Value>> {
    let progress = state.backups.progress(&id);
    let mut live = state.backups.live(&id);
    let (job, log) = state
        .db
        .call(move |c| {
            let j = store::job(c, &id)?.ok_or(HubError::NotFound)?;
            let log = store::job_log(c, &id)?;
            Ok((j, log))
        })
        .await?;
    // A job's end is stored a moment before its live state is dropped: a
    // finished job has none, whenever it is asked.
    if job.state.is_final() {
        live = None;
    }
    Ok(Json(
        serde_json::json!({ "job": job, "progress": progress, "live": live, "log": log }),
    ))
}

pub async fn api_cancel_job(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<JobRow>> {
    Ok(Json(backup::cancel_job(&state, &p.caller, &id).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DismissReq {
    /// Why, for the job log and the audit log.
    #[serde(default)]
    pub note: Option<String>,
    /// Take a dismissal back: the run needs attention again.
    #[serde(default)]
    pub undo: bool,
}

/// `POST /api/v1/jobs/{id}/dismiss`: a failed, partial or missed run no
/// longer needs attention.
pub async fn api_dismiss_job(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    body: Option<Json<DismissReq>>,
) -> HubResult<Json<JobRow>> {
    let r = body.map(|Json(r)| r).unwrap_or_default();
    Ok(Json(
        backup::dismiss_job(&state, &p.caller, &id, r.note, r.undo).await?,
    ))
}
