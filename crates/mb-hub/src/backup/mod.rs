//! Local backup engine (plan Phase 3): sources on the hub itself are backed
//! up with restic to plugged-in MagpieBox disks, verified, pruned by
//! policy and restored into new directories.
//!
//! * One worker runs jobs one at a time, in the order they were requested.
//! * A disk is mounted read-write only while restic writes to it; everything
//!   else (verification, listing, restore) runs read-only with `--no-lock`.
//! * Every plug-in of a disk that holds repositories starts a maintenance
//!   job: `check --read-data-subset n/12` (rotating), catalog refresh, then
//!   forget + prune of snapshots the policy expired. A failed verification
//!   quarantines the disk.
//! * Repository passwords live in the vault (data tier), one per source;
//!   jobs need the vault unlocked when they start.

mod agent;
pub mod browse;
mod consolidate;
mod db;
pub mod drill;
pub mod estimate;
pub(crate) mod fallback;
pub mod store;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use mb_core::{
    auth::Permission,
    events::EventType,
    job::{JobEvent, JobKind, JobState},
};
use mb_restic::{BackupSpec, Lock, Repo, Restic, ResticError, Status, Subset};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use self::store::{JobRow, NewJob, PolicyInput, REPOS_DIR, RepoRow, SourceInput, SourceRow};
use crate::{
    destinations::{self, Located},
    disks::{self, catalog, label::human_size},
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    storage, util,
    vault::Tier,
};

/// The vault name of a backup job's repository password (for the
/// Recovery Kit).
pub(crate) fn password_secret_name(source_id: &str) -> String {
    password_secret(source_id)
}

fn password_secret(source_id: &str) -> String {
    format!("source/{source_id}/repo-password")
}

#[derive(Debug)]
struct Current {
    job_id: String,
    cancel: watch::Sender<bool>,
    live: Live,
}

/// What a running job is doing, for its page.
#[derive(Debug)]
struct Live {
    phase: String,
    step: Option<(u32, u32, String)>,
    since: std::time::Instant,
    since_at: String,
    progress: Option<Status>,
    /// The highest percentage shown in this phase (the bar never goes back).
    shown: f64,
    stopping: bool,
}

impl Live {
    fn new(phase: &str) -> Live {
        Live {
            phase: phase.to_string(),
            step: None,
            since: std::time::Instant::now(),
            since_at: util::now_str(),
            progress: None,
            shown: 0.0,
            stopping: false,
        }
    }

    fn set_phase(&mut self, phase: &str, step: Option<(u32, u32, String)>) {
        let stopping = self.stopping;
        *self = Live::new(phase);
        self.step = step;
        self.stopping = stopping;
    }

    fn set_progress(&mut self, s: &Status) {
        // A new restic run in the same phase (a retry): start the bar again.
        if let Some(old) = &self.progress
            && s.seconds_elapsed < old.seconds_elapsed
        {
            self.shown = 0.0;
        }
        if !s.counting() && s.total_bytes > 0 {
            self.shown = self.shown.max(s.percent_done.clamp(0.0, 1.0));
        }
        self.progress = Some(s.clone());
    }

    fn view(&self) -> LiveView {
        let p = self.progress.clone().unwrap_or_default();
        let elapsed = if p.seconds_elapsed > 0 {
            p.seconds_elapsed
        } else {
            self.since.elapsed().as_secs()
        };
        let counting = self.progress.is_some() && p.counting();
        // The speed so far in this run: an average, so it settles instead
        // of jumping with every file.
        let speed = (elapsed >= 3 && p.bytes_done > 0).then(|| p.bytes_done / elapsed);
        let left = match speed {
            Some(v) if v > 0 && !counting && p.total_bytes > p.bytes_done => {
                Some((p.total_bytes - p.bytes_done) / v)
            }
            Some(_) if !counting && p.total_bytes > 0 && p.bytes_done >= p.total_bytes => Some(0),
            _ => None,
        };
        LiveView {
            phase: self.phase.clone(),
            step: self.step.as_ref().map(|s| s.0),
            steps: self.step.as_ref().map(|s| s.1),
            item: self.step.as_ref().map(|s| s.2.clone()),
            phase_started_at: self.since_at.clone(),
            stopping: self.stopping,
            reading: self.progress.is_some(),
            counting,
            percent: (self.progress.is_some() && !counting && p.total_bytes > 0)
                .then_some(self.shown),
            bytes_done: p.bytes_done,
            total_bytes: p.total_bytes,
            files_done: p.files_done,
            total_files: p.total_files,
            error_count: p.error_count,
            seconds_elapsed: elapsed,
            bytes_per_second: speed,
            seconds_remaining: left,
            current_files: p.current_files,
        }
    }
}

/// A running job's live state (`GET /jobs/{id}` › `live`).
#[derive(Debug, Clone, Serialize)]
pub struct LiveView {
    /// What is happening now, in plain words.
    pub phase: String,
    /// Several parts (databases, guests): which one, of how many.
    pub step: Option<u32>,
    pub steps: Option<u32>,
    pub item: Option<String>,
    pub phase_started_at: String,
    /// A stop was asked for; the job ends as cancelled once restic stops.
    pub stopping: bool,
    /// restic is reading data in this phase (there are figures below).
    pub reading: bool,
    /// restic is still counting what there is (the total keeps growing).
    pub counting: bool,
    /// 0..1, never lower than before in this phase; none while counting.
    pub percent: Option<f64>,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub files_done: u64,
    pub total_files: u64,
    pub error_count: u64,
    pub seconds_elapsed: u64,
    /// Average so far in this phase.
    pub bytes_per_second: Option<u64>,
    /// From the average speed so far; none while restic is counting.
    pub seconds_remaining: Option<u64>,
    pub current_files: Vec<String>,
}

#[derive(Debug)]
pub struct Engine {
    restic: Mutex<Option<Result<Restic, String>>>,
    tx: mpsc::UnboundedSender<String>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    current: Mutex<Option<Current>>,
    idle: watch::Sender<bool>,
}

impl Default for Engine {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Engine {
            restic: Mutex::new(None),
            tx,
            rx: Mutex::new(Some(rx)),
            current: Mutex::new(None),
            idle: watch::channel(true).0,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

impl Engine {
    /// Hand a `ready` job to the worker.
    pub fn enqueue(&self, job_id: String) {
        let _ = self.tx.send(job_id);
    }

    pub fn restic(&self) -> HubResult<Restic> {
        match &*lock(&self.restic) {
            Some(Ok(r)) => Ok(r.clone()),
            Some(Err(e)) => Err(HubError::Conflict(format!("backups are unavailable: {e}"))),
            None => Err(HubError::Conflict("the backup engine is starting".into())),
        }
    }

    /// Live progress of a running backup.
    pub fn progress(&self, job_id: &str) -> Option<Status> {
        lock(&self.current)
            .as_ref()
            .filter(|c| c.job_id == job_id)
            .and_then(|c| c.live.progress.clone())
    }

    /// What a running job is doing now.
    pub fn live(&self, job_id: &str) -> Option<LiveView> {
        lock(&self.current)
            .as_ref()
            .filter(|c| c.job_id == job_id)
            .map(|c| c.live.view())
    }

    pub(crate) fn set_progress(&self, job_id: &str, s: &Status) {
        if let Some(c) = lock(&self.current).as_mut().filter(|c| c.job_id == job_id) {
            c.live.set_progress(s);
        }
    }

    pub(crate) fn set_phase(&self, job_id: &str, phase: &str, step: Option<(u32, u32, String)>) {
        if let Some(c) = lock(&self.current).as_mut().filter(|c| c.job_id == job_id) {
            c.live.set_phase(phase, step);
        }
    }

    pub fn status(&self) -> EngineStatus {
        let (available, restic_version, error) = match &*lock(&self.restic) {
            Some(Ok(r)) => (true, Some(r.version().to_string()), None),
            Some(Err(e)) => (false, None, Some(e.clone())),
            None => (false, None, Some("starting".into())),
        };
        EngineStatus {
            available,
            restic_version,
            error,
            running_job: lock(&self.current).as_ref().map(|c| c.job_id.clone()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub available: bool,
    pub restic_version: Option<String>,
    pub error: Option<String>,
    pub running_job: Option<String>,
}

// ------------------------------------------------------------- worker

/// Find restic, then run queued jobs until the hub stops.
pub async fn run(state: Arc<AppState>) {
    let detected = if state.cfg.backup.enabled {
        detect(&state).await
    } else {
        Err("backups are disabled in the configuration ([backup] enabled = false)".into())
    };
    match &detected {
        Ok(r) => tracing::info!(version = %r.version(), "restic found"),
        Err(e) => tracing::warn!(error = %e, "backups unavailable"),
    }
    *lock(&state.backups.restic) = Some(detected);
    let Some(mut rx) = lock(&state.backups.rx).take() else {
        return;
    };
    while let Some(job_id) = rx.recv().await {
        // An upgrade is waiting for the hub to become idle: the job stays
        // `ready` and starts after the hold (or the restart) instead.
        while crate::upgrade::held() {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        }
        state.backups.idle.send_replace(false);
        execute(&state, &job_id).await;
        state.backups.idle.send_replace(true);
    }
}

async fn detect(state: &AppState) -> Result<Restic, String> {
    let base = state.cfg.storage.data_dir.join("restic");
    let (tmp, cache) = (base.join("tmp"), base.join("cache"));
    for d in [&base, &tmp, &cache] {
        util::create_private_dir(d).map_err(|e| format!("{}: {e:#}", d.display()))?;
    }
    let mut r = Restic::detect(&state.cfg.backup.restic, &tmp, &cache)
        .await
        .map_err(|e| format!("{} ({})", e, state.cfg.backup.restic.display()))?;
    let mut t = r.timeouts();
    t.probe = Duration::from_secs(state.cfg.connections.probe_seconds);
    t.unreachable = Duration::from_secs(state.cfg.connections.unreachable_minutes * 60);
    r.set_timeouts(t);
    Ok(r)
}

/// Cancel the running job and wait (bounded) for the worker to stop, so
/// disks are back to read-only before they are unmounted.
pub async fn shutdown(state: &Arc<AppState>) {
    if let Some(c) = lock(&state.backups.current).as_ref() {
        tracing::info!(job = %c.job_id, "cancelling job for shutdown");
        c.cancel.send_replace(true);
    }
    let mut idle = state.backups.idle.subscribe();
    let _ = tokio::time::timeout(Duration::from_secs(45), idle.wait_for(|i| *i)).await;
}

/// Why a job did not finish normally.
#[derive(Debug)]
enum Stop {
    Failed(String),
    Cancelled,
    /// Verification found damage: the disk gets quarantined.
    Damaged(String),
}

impl From<ResticError> for Stop {
    fn from(e: ResticError) -> Self {
        match e {
            ResticError::Cancelled => Stop::Cancelled,
            e => Stop::Failed(e.to_string()),
        }
    }
}

impl From<HubError> for Stop {
    fn from(e: HubError) -> Self {
        if let HubError::Internal(err) = &e {
            tracing::error!(
                error = format!("{err:#}"),
                "job failed with an internal error"
            );
        }
        Stop::Failed(e.to_string())
    }
}

#[derive(Debug)]
struct Done {
    partial: bool,
    summary: String,
    result: serde_json::Value,
}

type Run = Result<Done, Stop>;

struct Ctx {
    state: Arc<AppState>,
    job: JobRow,
    restic: Restic,
    cancel: watch::Receiver<bool>,
    title: String,
}

impl Ctx {
    async fn log(&self, level: &'static str, msg: impl Into<String>) {
        let (id, msg) = (self.job.id.clone(), msg.into());
        tracing::info!(job = %id, level, "{msg}");
        let _ = self
            .state
            .db
            .call(move |c| Ok(store::log(c, &id, level, &msg)?))
            .await;
    }

    async fn job_event(&self, ev: JobEvent) -> Result<(), Stop> {
        let id = self.job.id.clone();
        self.state
            .db
            .call(move |c| store::apply_job(c, &id, ev).map(drop))
            .await
            .map_err(Stop::from)
    }

    fn cancel(&self) -> Option<watch::Receiver<bool>> {
        Some(self.cancel.clone())
    }

    /// Say on the job's page what it is doing now (the figures restart).
    fn phase(&self, what: &str) {
        self.state.backups.set_phase(&self.job.id, what, None);
    }

    /// One part of several (a database, a guest): `n` counts from 1.
    fn step(&self, what: &str, n: usize, of: usize, item: &str) {
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        let of = u32::try_from(of).unwrap_or(u32::MAX);
        self.state
            .backups
            .set_phase(&self.job.id, what, Some((n, of, item.to_string())));
    }

    async fn password(&self, source_id: &str) -> Result<Repo, Stop> {
        let name = password_secret(source_id);
        let pw = self
            .state
            .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
            .await?
            .ok_or_else(|| {
                Stop::Failed("the repository password is missing from the vault".into())
            })?;
        let pw = String::from_utf8(pw.to_vec())
            .map_err(|_| Stop::Failed("the stored repository password is corrupt".into()))?;
        let limits = self.bandwidth(source_id).await;
        Ok(Repo::new(PathBuf::new(), Zeroizing::new(pw)).with_bandwidth(limits))
    }

    /// The job's speed limits over the network (none for a removed job).
    async fn bandwidth(&self, source_id: &str) -> store::Bandwidth {
        let id = source_id.to_string();
        self.state
            .db
            .call(move |c| Ok(store::source(c, &id)?))
            .await
            .ok()
            .flatten()
            .map(|s| s.bandwidth)
            .unwrap_or_default()
    }

    /// The limits for work an agent does for this job: its data always
    /// crosses the network to the hub.
    async fn agent_bandwidth(&self) -> store::Bandwidth {
        match &self.job.source_id {
            Some(id) => self.bandwidth(id).await,
            None => store::Bandwidth::default(),
        }
    }
}

async fn execute(state: &Arc<AppState>, job_id: &str) {
    let id = job_id.to_string();
    let Ok(Some(job)) = state.db.call(move |c| Ok(store::job(c, &id)?)).await else {
        return;
    };
    if job.state != JobState::Ready {
        return; // cancelled while queued
    }
    let (cancel_tx, cancel_rx) = watch::channel(false);
    *lock(&state.backups.current) = Some(Current {
        job_id: job.id.clone(),
        cancel: cancel_tx,
        live: Live::new("Starting"),
    });
    let title = describe_job(state, &job).await;
    let result = match state.backups.restic() {
        Err(e) => Err(Stop::Failed(e.to_string())),
        Ok(restic) => {
            let ctx = Ctx {
                state: state.clone(),
                job: job.clone(),
                restic,
                cancel: cancel_rx,
                title: title.clone(),
            };
            ctx.log(
                "info",
                format!("{title}: started (restic {})", ctx.restic.version()),
            )
            .await;
            match job.kind {
                JobKind::Backup => run_backup(&ctx).await,
                JobKind::Maintenance => run_maintenance(&ctx).await,
                JobKind::Restore => run_restore(&ctx).await,
                JobKind::Move => fallback::run_move(&ctx).await,
                JobKind::Drill => drill::run(&ctx).await,
                JobKind::Consolidate => consolidate::run(&ctx).await,
            }
        }
    };
    *lock(&state.backups.current) = None;
    if let (Err(Stop::Damaged(reason)), Some(disk)) = (&result, &job.destination_id) {
        disks::quarantine(state, disk, &format!("verification failed: {reason}")).await;
    }
    finish(state, &job, &title, result).await;
    after_job(state, &job).await;
}

/// "Eject after" (per schedule, decision 2026-10-25): once this job and any
/// job already queued for the same disk are done, the disk is ejected; runs
/// that become due later wait for the next plug-in. Then the scheduler
/// looks again (a disk may be free for waiting jobs).
async fn after_job(state: &Arc<AppState>, job: &JobRow) {
    let wants_eject = {
        let id = job.id.clone();
        state
            .db
            .call(move |c| {
                let Some(j) = store::job(c, &id)? else { return Ok(None) };
                let Some(dest) = j.destination_id.clone() else { return Ok(None) };
                let removable = catalog::get(c, &dest)?.is_some_and(|d| !d.is_online());
                // Any finished job of this plug-in session that asked for it.
                let asked: i64 = c.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE destination_id = ?1 AND eject_after = 1
                       AND finished_at >= COALESCE((SELECT last_plugged_at FROM destinations WHERE id = ?1), '')",
                    [&dest],
                    |r| r.get(0),
                )?;
                let busy = !store::active_jobs_on_destination(c, &dest)?.is_empty();
                Ok((removable && asked > 0 && !busy).then_some(dest))
            })
            .await
            .ok()
            .flatten()
    };
    if let Some(dest) = wants_eject {
        match disks::eject_as(
            state,
            crate::audit::Actor::System,
            "scheduler".into(),
            &dest,
        )
        .await
        {
            Ok(()) => tracing::info!(destination = %dest, "ejected after scheduled jobs"),
            Err(e) => tracing::warn!(destination = %dest, error = %e, "could not eject after jobs"),
        }
    }
    state.scheduler.kick.notify_one();
}

async fn describe_job(state: &Arc<AppState>, job: &JobRow) -> String {
    let j = job.clone();
    state
        .db
        .call(move |c| {
            let src = match &j.source_id {
                Some(s) => store::source(c, s)?.map(|s| s.name),
                None => None,
            };
            let disk = match &j.destination_id {
                Some(d) => catalog::get(c, d)?.map(|d| d.display()),
                None => None,
            };
            let (s, d) = (
                src.unwrap_or_else(|| "?".into()),
                disk.unwrap_or_else(|| "?".into()),
            );
            Ok(match j.kind {
                JobKind::Backup => format!("Backup of {s} to {d}"),
                JobKind::Maintenance => format!("Verification of {d}"),
                JobKind::Restore => format!("Restore of {s} from {d}"),
                JobKind::Move => format!("Move of waiting backups to {d}"),
                JobKind::Drill => format!("Restore drill of {s} from {d}"),
                JobKind::Consolidate => format!("Moving the backups off {d} before retiring it"),
            })
        })
        .await
        .unwrap_or_else(|_| "Job".into())
}

async fn finish(state: &Arc<AppState>, job: &JobRow, title: &str, result: Run) {
    let restic_version = state.backups.restic().ok().map(|r| r.version().to_string());
    let (j, t) = (job.clone(), title.to_string());
    let res = state
        .write(move |tx| {
            let current = store::job(tx.conn, &j.id)?.ok_or(HubError::NotFound)?.state;
            let (ev, etype, body, result, error) = match &result {
                Ok(d) if d.partial => (
                    JobEvent::Partial,
                    EventType::JobPartial,
                    d.summary.clone(),
                    Some(&d.result),
                    None,
                ),
                Ok(d) => (
                    JobEvent::Succeed,
                    if j.kind == JobKind::Restore {
                        EventType::RestoreDone
                    } else {
                        EventType::JobSucceeded
                    },
                    d.summary.clone(),
                    Some(&d.result),
                    None,
                ),
                Err(Stop::Cancelled) => (
                    JobEvent::Cancel,
                    EventType::JobCancelled,
                    "Cancelled.".to_string(),
                    None,
                    Some("cancelled"),
                ),
                Err(Stop::Failed(m)) => (
                    JobEvent::Fail,
                    EventType::JobFailed,
                    m.clone(),
                    None,
                    Some(m.as_str()),
                ),
                Err(Stop::Damaged(m)) => (
                    JobEvent::Fail,
                    EventType::VerifyFailed,
                    format!("{m}. The disk is quarantined."),
                    None,
                    Some(m.as_str()),
                ),
            };
            // Success needs Running/Verifying; a job that never started fails.
            let ev = match (ev, current) {
                (JobEvent::Succeed | JobEvent::Partial, JobState::Ready) => JobEvent::Fail,
                (e, _) => e,
            };
            store::apply_job(tx.conn, &j.id, ev)?;
            store::set_job_result(
                tx.conn,
                &j.id,
                result,
                error,
                restic_version.as_deref(),
                None,
                None,
            )?;
            store::log(
                tx.conn,
                &j.id,
                if error.is_some() { "error" } else { "info" },
                &body,
            )?;
            let title = match ev {
                JobEvent::Succeed => format!("{t} finished"),
                JobEvent::Partial => format!("{t} finished with warnings"),
                JobEvent::Cancel => format!("{t} cancelled"),
                _ if etype == EventType::VerifyFailed => format!("{t} found damage"),
                _ => format!("{t} failed"),
            };
            tx.emit(
                NewEvent::new(etype, title, body).with_payload(serde_json::json!({
                    "job_id": j.id, "kind": j.kind, "source_id": j.source_id, "destination_id": j.destination_id
                })),
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record job result");
    }
}

// ------------------------------------------------------- disk windows

/// Remount read-write for a write. The lifecycle moves first, so a disk in
/// the wrong state is never made writable.
async fn begin_write(ctx: &Ctx, destination_id: &str, at: &Located) -> Result<(), Stop> {
    destinations::begin_disk_write(&ctx.state, destination_id, at)
        .await
        .map_err(|e| match e {
            HubError::Internal(e) => Stop::Failed(format!("could not make the disk writable: {e}")),
            e => e.into(),
        })
}

/// Back to read-only (unless a linked hub is writing it too). Best effort:
/// the disk may have been unplugged.
async fn end_write(ctx: &Ctx, destination_id: &str, at: &Located) {
    if let Err(e) = destinations::end_disk_write(&ctx.state, destination_id, at).await {
        ctx.log("warning", format!("could not remount read-only: {e}"))
            .await;
    }
}

async fn disk_event(
    ctx: &Ctx,
    destination_id: &str,
    ev: mb_core::disk::DiskEvent,
) -> Result<(), Stop> {
    let id = destination_id.to_string();
    ctx.state
        .write(move |tx| catalog::apply(tx.conn, &id, ev).map(drop))
        .await
        .map_err(Stop::from)
}

/// Refresh the catalog from `restic snapshots`.
async fn ingest(
    ctx: &Ctx,
    repo: &RepoRow,
    restic_repo: &Repo,
    lock: Lock,
    created: Option<(&str, bool)>,
) -> Result<store::IngestResult, Stop> {
    let list = ctx.restic.snapshots(restic_repo, lock).await?;
    let (r, job_id) = (repo.clone(), ctx.job.id.clone());
    let created = created.map(|(s, p)| (s.to_string(), p));
    let res = ctx
        .state
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let res = store::ingest(
                &tx,
                &r,
                &list,
                created
                    .as_ref()
                    .map(|(s, p)| (s.as_str(), job_id.as_str(), *p)),
            )?;
            tx.commit()?;
            Ok(res)
        })
        .await?;
    if res.vanished > 0 {
        ctx.log(
            "info",
            format!("{} snapshot(s) no longer in the repository", res.vanished),
        )
        .await;
    }
    Ok(res)
}

/// Rewrite `/mb-catalog.json` with the repositories now on the disk (the
/// disk must be writable).
async fn write_catalog_file(ctx: &Ctx, destination_id: &str, at: &Located) {
    let mut doc: serde_json::Value = destinations::read_file(&ctx.state, at, mb_disk::CATALOG_FILE)
        .await
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({ "format": "magpiebox-catalog/1" }));
    let id = destination_id.to_string();
    let repos = ctx
        .state
        .db
        .call(move |c| {
            let mut out = Vec::new();
            for r in store::repos_on_destination(c, &id)? {
                let name = store::source(c, &r.source_id)?.map(|s| s.name);
                let snaps = store::snapshots(
                    c,
                    &store::SnapshotFilter {
                        repo_id: Some(r.id.clone()),
                        ..Default::default()
                    },
                )?;
                out.push(serde_json::json!({
                    "source_id": r.source_id,
                    "source_name": name,
                    "path": r.rel_path,
                    "snapshots": snaps.iter().map(|s| serde_json::json!({
                        "id": s.id, "time": s.time, "hostname": s.hostname, "paths": s.paths,
                        "status": s.status,
                    })).collect::<Vec<_>>(),
                }));
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();
    doc["exported_at"] = serde_json::json!(util::now_str());
    doc["repositories"] = serde_json::Value::Array(repos);
    let bytes = serde_json::to_vec_pretty(&doc).unwrap_or_default();
    if let Err(e) = destinations::write_file(&ctx.state, at, mb_disk::CATALOG_FILE, &bytes).await {
        ctx.log("warning", format!("could not update the catalog file: {e}"))
            .await;
    }
}

/// The hub's own backup (ADR-011) next to the job's repository, while the
/// destination is open and writable; then the local copy and the linked
/// hubs. A failure is announced but does not fail the job.
async fn save_hub_backup(ctx: &Ctx, destination_id: &str, at: &Located) {
    ctx.phase("Saving the hub's own backup");
    let id = destination_id.to_string();
    let name = ctx
        .state
        .db
        .call(move |c| Ok(crate::disks::catalog::get(c, &id)?.map(|d| d.display())))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| destination_id.to_string());
    if let Some(e) = crate::selfbackup::to_destination(
        &ctx.state,
        &ctx.restic,
        destination_id,
        &name,
        at,
        !at.online,
        &ctx.job.id,
    )
    .await
    {
        ctx.log(
            "warning",
            format!("the hub's own backup was not saved here: {e}"),
        )
        .await;
    }
    ctx.state.hub_backup.kick.notify_one();
}

/// Forget snapshots the policy expired and prune, on a writable disk.
/// Returns (forgotten, bytes freed).
async fn prune_repo(
    ctx: &Ctx,
    repo: &RepoRow,
    restic_repo: &Repo,
    at: &Located,
) -> Result<(usize, u64), Stop> {
    let rid = repo.id.clone();
    let expired = ctx
        .state
        .db
        .call(move |c| Ok(store::expired_in_repo(c, &rid)?))
        .await?;
    if expired.is_empty() {
        ctx.log(
            "info",
            String::from("retention: nothing expired, no prune needed"),
        )
        .await;
        return Ok((0, 0));
    }
    if at.append_only() {
        // restic's forget "succeeds" there without deleting anything (spike
        // 2026-10-25), so do not even try.
        ctx.log(
            "info",
            format!(
                "retention: {} snapshot(s) expired by policy; this rest-server is append-only, so its admin removes them",
                expired.len()
            ),
        )
        .await;
        return Ok((0, 0));
    }
    let before = destinations::space(&ctx.state, at).await.map_or(0, |s| s.0);
    ctx.log(
        "info",
        format!(
            "forgetting {} expired snapshot(s), then pruning",
            expired.len()
        ),
    )
    .await;
    ctx.phase("Removing old snapshots (keep rules)");
    ctx.restic.forget(restic_repo, &expired).await?;
    ctx.restic.prune(restic_repo, ctx.cancel()).await?;
    let res = ingest(ctx, repo, restic_repo, Lock::Normal, None).await?;
    let after = destinations::space(&ctx.state, at).await.map_or(0, |s| s.0);
    let freed = after.saturating_sub(before);
    ctx.log(
        "info",
        format!(
            "pruned: {} snapshot(s) removed, {} freed",
            res.vanished,
            human_size(freed)
        ),
    )
    .await;
    Ok((res.vanished, freed))
}

async fn mark_retention(ctx: &Ctx, source_id: &str) -> Result<store::MarkResult, Stop> {
    let sid = source_id.to_string();
    let m = ctx
        .state
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let m = store::mark_retention(&tx, &sid)?;
            tx.commit()?;
            Ok(m)
        })
        .await?;
    if m.newly_expired > 0 {
        ctx.log(
            "info",
            format!(
                "retention: {} snapshot(s) expired by policy",
                m.newly_expired
            ),
        )
        .await;
    }
    Ok(m)
}

async fn emit_pruned(ctx: &Ctx, destination_id: &str, count: usize, freed: u64) {
    if count == 0 {
        return;
    }
    let id = destination_id.to_string();
    let title = ctx.title.clone();
    let _ = ctx
        .state
        .write(move |tx| {
            let name = catalog::get(tx.conn, &id)?
                .map(|d| d.display())
                .unwrap_or_default();
            tx.emit(
                NewEvent::new(
                    EventType::RetentionPruned,
                    format!("{name}: old snapshots removed"),
                    format!(
                        "{title}: {count} expired snapshot(s) removed, {} freed.",
                        human_size(freed)
                    ),
                )
                .with_payload(
                    serde_json::json!({ "destination_id": id, "snapshots": count, "freed_bytes": freed }),
                ),
            )?;
            Ok(())
        })
        .await;
}

pub(crate) fn hub_hostname(state: &AppState) -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| state.site_name())
}

// ------------------------------------------------------------- backup

async fn load_source(ctx: &Ctx) -> Result<SourceRow, Stop> {
    let sid = ctx
        .job
        .source_id
        .clone()
        .ok_or_else(|| Stop::Failed("job has no source".into()))?;
    ctx.state
        .db
        .call(move |c| store::source(c, &sid)?.ok_or(HubError::NotFound))
        .await
        .map_err(Stop::from)
}

async fn run_backup(ctx: &Ctx) -> Run {
    let mut source = load_source(ctx).await?;
    let destination_id = ctx
        .job
        .destination_id
        .clone()
        .ok_or_else(|| Stop::Failed("job has no disk".into()))?;
    // This run's type: "full every N days" becomes full or incremental.
    let (s2, d2) = (source.clone(), destination_id.clone());
    source.backup_type = ctx
        .state
        .db
        .call(move |c| Ok(store::run_type(c, &s2, &d2)?))
        .await?;
    if source.backup_type == store::BackupType::Full {
        ctx.log("info", "full backup: every file is read again")
            .await;
    }
    let base = ctx.password(&source.id).await?;
    let at = locate(ctx, &destination_id, true).await?;
    // Sources on agents and command sources read nothing on the hub.
    let remote = source.agent_id.is_some()
        || matches!(
            source.producer,
            Some(
                mb_proto::agent::Producer::Command { .. } | mb_proto::agent::Producer::Databases(_)
            )
        );
    let opened = if remote {
        Ok(SourceAccess {
            paths: Vec::new(),
            ignore_inode: false,
            session: None,
        })
    } else {
        open_source(ctx, &source).await
    };
    let src = match opened {
        Ok(s) => s,
        Err(e) => {
            at.close(&ctx.state).await;
            return Err(e);
        }
    };
    let result = backup_job(ctx, &source, &destination_id, &at, base, &src).await;
    if let Some(mut s) = src.session {
        s.close(&ctx.state).await;
    }
    at.close(&ctx.state).await;
    result
}

/// [`destinations::locate`] for a job: an unreachable online destination
/// is recorded (health warning, `destination.unreachable`).
async fn locate(ctx: &Ctx, destination_id: &str, writable: bool) -> Result<Located, Stop> {
    match destinations::locate(&ctx.state, destination_id, writable).await {
        Ok(at) => Ok(at),
        Err(HubError::Unreachable(why)) => {
            destinations::record_reachability(&ctx.state, destination_id, Some(&why)).await;
            Err(Stop::Failed(format!("storage unreachable: {why}")))
        }
        Err(e) => Err(e.into()),
    }
}

/// Is a repository at `restic_repo`? On a directory: its config file; on a
/// backend: [`mb_restic::Restic::probe`], which also proves the storage is
/// reachable and accepts our credentials (recorded either way).
async fn repo_present(
    ctx: &Ctx,
    destination_id: &str,
    at: &Located,
    restic_repo: &Repo,
) -> Result<bool, Stop> {
    if at.dir().is_some() {
        if at.online {
            destinations::record_reachability(&ctx.state, destination_id, None).await;
        }
        return Ok(restic_repo.location.join("config").exists());
    }
    let probe = tokio::select! {
        p = ctx.restic.probe(restic_repo) => p,
        why = at.refusal() => {
            return Err(Stop::Failed(format!("the other site refused: {why}")));
        }
    };
    match probe {
        Ok(p) => {
            destinations::record_reachability(&ctx.state, destination_id, None).await;
            Ok(p == mb_restic::Probe::Repository)
        }
        Err(e) => {
            let why = match &e {
                ResticError::Unreachable(w) => w.clone(),
                e => e.to_string(),
            };
            destinations::record_reachability(&ctx.state, destination_id, Some(&why)).await;
            Err(Stop::Failed(format!("storage unreachable: {why}")))
        }
    }
}

/// What restic backs up: the source's folders, or a storage connection
/// mounted read-only for this job.
struct SourceAccess {
    paths: Vec<PathBuf>,
    /// Network mounts have no stable inodes: compare size and mtime only.
    ignore_inode: bool,
    session: Option<storage::Session>,
}

async fn open_source(ctx: &Ctx, source: &SourceRow) -> Result<SourceAccess, Stop> {
    let Some(storage_id) = source.storage_id.clone() else {
        return Ok(SourceAccess {
            paths: source.paths.iter().map(PathBuf::from).collect(),
            ignore_inode: false,
            session: None,
        });
    };
    let sid = storage_id.clone();
    let d = ctx
        .state
        .db
        .call(move |c| catalog::get(c, &sid)?.ok_or(HubError::NotFound))
        .await?;
    destinations::check_usable(&d)?;
    let spec = destinations::spec_of(&d)?;
    // Stable per source, so restic finds the previous snapshot's paths.
    let mount = ctx
        .state
        .cfg
        .connections
        .run_dir
        .join(format!("src-{}", source.id));
    ctx.phase("Connecting to the source storage");
    ctx.log("info", format!("connecting to {} (read-only)", d.display()))
        .await;
    let session = match storage::Session::open(
        &ctx.state,
        &storage_id,
        &spec,
        storage::Mode::Source,
        Some(&mount),
    )
    .await
    {
        Ok(s) => s,
        Err(HubError::Unreachable(why)) => {
            destinations::record_reachability(&ctx.state, &storage_id, Some(&why)).await;
            return Err(Stop::Failed(format!(
                "{} is unreachable: {why}",
                d.display()
            )));
        }
        Err(e) => return Err(e.into()),
    };
    destinations::record_reachability(&ctx.state, &storage_id, None).await;
    let root = match &session.access {
        storage::Access::Dir(d) => d.clone(),
        storage::Access::Backend { .. } => {
            return Err(Stop::Failed(
                "this storage cannot be read as a source".into(),
            ));
        }
    };
    let paths = if source.paths.is_empty() {
        vec![root.clone()]
    } else {
        source.paths.iter().map(|p| root.join(p)).collect()
    };
    Ok(SourceAccess {
        paths,
        ignore_inode: !matches!(spec, storage::Spec::LocalPath { .. }),
        session: Some(session),
    })
}

async fn backup_job(
    ctx: &Ctx,
    source: &SourceRow,
    destination_id: &str,
    at: &Located,
    base: Repo,
    src: &SourceAccess,
) -> Run {
    let missing: Vec<&PathBuf> = src.paths.iter().filter(|p| !p.exists()).collect();
    if !src.paths.is_empty() && missing.len() == src.paths.len() {
        return Err(Stop::Failed(format!(
            "none of the source paths exist: {}",
            src.paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    for m in &missing {
        ctx.log(
            "warning",
            format!("{} does not exist and is skipped", m.display()),
        )
        .await;
    }

    ctx.job_event(JobEvent::Start).await?;
    begin_write(ctx, destination_id, at).await?;
    let result = backup_on_disk(
        ctx,
        source,
        destination_id,
        at,
        base.with_location(base.location.clone()),
        src,
    )
    .await;
    if result.is_err() && ctx.job.move_to.is_some() {
        // Nothing half-written stays on the fallback.
        fallback::clean_up(ctx, &source.id, destination_id, at, &base).await;
    }
    end_write(ctx, destination_id, at).await;
    destinations::refresh_space(&ctx.state, destination_id, at).await;
    result
}

/// Existing repository row, or adopt/create one.
async fn ensure_repo(
    ctx: &Ctx,
    source: &SourceRow,
    destination_id: &str,
    at: &Located,
    base: &Repo,
    like: Option<&Repo>,
) -> Result<(RepoRow, Repo), Stop> {
    let (sid, did) = (source.id.clone(), destination_id.to_string());
    let existing = ctx
        .state
        .db
        .call(move |c| Ok(store::repo_for(c, &sid, &did)?))
        .await?;
    let rel = existing.as_ref().map_or_else(
        || at.repo_rel_path_in(&source.id, source.folder_on(destination_id)),
        |r| r.rel_path.clone(),
    );
    let restic_repo = at.repo(base, &rel);
    let present = repo_present(ctx, destination_id, at, &restic_repo).await?;
    // A repository with no backup recorded (its disk was erased by the
    // erase test, or its first backup never finished) is created again.
    let empty = existing
        .as_ref()
        .is_some_and(|r| r.last_backup_at.is_none());
    if let Some(r) = existing.clone()
        && (present || !empty)
    {
        if !present {
            return Err(Stop::Damaged(format!(
                "repository {rel} is missing from the destination"
            )));
        }
        return Ok((r, restic_repo));
    }
    if present {
        // A repository is already there (e.g. the hub database was rebuilt):
        // use it only if our password opens it.
        match ctx.restic.snapshots(&restic_repo, Lock::Normal).await {
            Ok(_) => {
                ctx.log(
                    "info",
                    "found an existing repository for this source; adopting it",
                )
                .await
            }
            Err(ResticError::WrongPassword) => {
                return Err(Stop::Failed(format!(
                    "{} holds a repository this installation cannot open; it is left untouched",
                    rel
                )));
            }
            Err(e) => return Err(e.into()),
        }
    } else {
        if at.dir().is_some()
            && let Some(parent) = restic_repo.location.parent()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| Stop::Failed(format!("could not create {}: {e}", parent.display())))?;
        }
        ctx.phase("Creating the repository");
        ctx.log("info", format!("creating repository {rel}")).await;
        match like {
            // Same chunker parameters, so `restic copy` between the two
            // stores shared data once.
            Some(l) => ctx.restic.init_like(&restic_repo, l).await?,
            None => ctx.restic.init(&restic_repo).await?,
        }
    }
    if let Some(r) = existing {
        return Ok((r, restic_repo));
    }
    let (sid, did) = (source.id.clone(), destination_id.to_string());
    let row = ctx
        .state
        .db
        .call(move |c| Ok(store::insert_repo(c, &sid, &did, &rel)?))
        .await?;
    Ok((row, restic_repo))
}

async fn backup_on_disk(
    ctx: &Ctx,
    source: &SourceRow,
    destination_id: &str,
    at: &Located,
    base: Repo,
    src: &SourceAccess,
) -> Run {
    let like = match &ctx.job.move_to {
        Some(meant) => fallback::template_for(ctx, &source.id, meant, &base).await,
        None => None,
    };
    let (repo, restic_repo) =
        ensure_repo(ctx, source, destination_id, at, &base, like.as_ref()).await?;
    let state = &ctx.state;
    let mut excludes = source.excludes.clone();
    // Never back up the destination into itself, the disks, restic's own
    // scratch space, or the per-job credential files of connections.
    excludes.push(state.disks.mount_root.display().to_string());
    if at.online
        && let Some(d) = at.dir()
    {
        excludes.push(d.display().to_string());
    }
    // A storage read as a source may hold MagpieBox repositories (it can
    // be this job's destination too, or overlap with another connection):
    // backup repositories and the hubs' own backups.
    if src.session.is_some() {
        for p in &src.paths {
            excludes.push(p.join("**").join(REPOS_DIR).display().to_string());
            excludes.push(
                p.join("**")
                    .join(crate::selfbackup::HUB_DIR)
                    .display()
                    .to_string(),
            );
        }
    }
    excludes.push(
        state
            .cfg
            .connections
            .run_dir
            .join("job-*")
            .display()
            .to_string(),
    );
    excludes.push(
        state
            .cfg
            .storage
            .data_dir
            .join("restic")
            .display()
            .to_string(),
    );
    let stdin = match &source.producer {
        Some(mb_proto::agent::Producer::Command { filename, command }) => {
            Some(mb_restic::StdinSource {
                filename: filename.clone(),
                env: Vec::new(),
                command: command.clone(),
            })
        }
        _ => None,
    };
    let full = source.backup_type == store::BackupType::Full;
    let mut tags = vec![
        format!("mb-source={}", source.id),
        format!("mb-job={}", ctx.job.id),
    ];
    if full {
        tags.push(store::FULL_TAG.into());
    }
    let spec = BackupSpec {
        paths: src.paths.clone(),
        excludes,
        tags,
        host: hub_hostname(state),
        one_file_system: source.one_file_system,
        ignore_inode: src.ignore_inode,
        stdin,
        force: full,
    };
    let what = match (&spec.stdin, &source.agent_id) {
        (Some(s), _) => format!("the output of {} as {}", s.command.join(" "), s.filename),
        (None, _)
            if matches!(
                source.producer,
                Some(mb_proto::agent::Producer::Databases(_))
            ) =>
        {
            "databases".to_string()
        }
        (None, Some(_)) => match &source.producer {
            Some(mb_proto::agent::Producer::Guests(sel)) => format!(
                "{} guests ({})",
                sel.platform.label(),
                if sel.all {
                    "all".to_string()
                } else {
                    sel.include.join(", ")
                }
            ),
            _ => source.paths.join(", "),
        },
        (None, None) => src
            .paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
    };
    ctx.phase("Backing up");
    ctx.log("info", format!("backing up {what}")).await;
    let engine = state.backups.clone();
    let job_id = ctx.job.id.clone();
    let mut progress = move |s: &Status| engine.set_progress(&job_id, s);
    let run = async {
        if let Some(mb_proto::agent::Producer::Databases(sel)) = &source.producer {
            return db::backup(ctx, source, &restic_repo, sel, &mut progress).await;
        }
        match &source.agent_id {
            Some(agent_id) => agent::backup(ctx, source, agent_id, &restic_repo).await,
            None => Ok(agent::Saved {
                items: vec![(
                    None,
                    ctx.restic
                        .backup(&restic_repo, &spec, &mut progress, ctx.cancel())
                        .await?,
                )],
                failed: Vec::new(),
            }),
        }
    };
    // A linked hub that refuses (its disk was pulled out, a quota, hours,
    // the link removed) stops the job at once, with its reason.
    let refused = at.refused();
    let stopper = refused.clone().map(|mut rx| {
        let (engine, jid) = (state.backups.clone(), ctx.job.id.clone());
        tokio::spawn(async move {
            if rx.wait_for(Option::is_some).await.is_ok()
                && let Some(c) = lock(&engine.current).as_ref().filter(|c| c.job_id == jid)
            {
                c.cancel.send_replace(true);
            }
        })
    });
    let saved = if ctx.job.move_to.is_some() {
        fallback::guarded(ctx, at, run).await
    } else {
        run.await
    };
    if let Some(t) = stopper {
        t.abort();
    }
    let saved = saved.map_err(
        |e| match refused.as_ref().and_then(|r| r.borrow().clone()) {
            Some(why) => Stop::Failed(format!("the other site refused: {why}")),
            None => e,
        },
    )?;
    let guests: Vec<(String, String, u64)> = saved
        .items
        .iter()
        .filter_map(|(n, o)| {
            Some((
                n.clone()?,
                o.snapshot_id.clone(),
                o.summary.data_added_packed,
            ))
        })
        .collect();
    let snapshot_ids: Vec<String> = saved
        .items
        .iter()
        .map(|(_, o)| o.snapshot_id.clone())
        .collect();
    let partials: Vec<(String, bool)> = saved
        .items
        .iter()
        .map(|(_, o)| (o.snapshot_id.clone(), o.partial))
        .collect();
    let failed_guests = saved.failed.clone();
    let out = merge(saved);
    let s = &out.summary;
    ctx.log(
        "info",
        format!(
            "snapshot {} saved: {} files ({} new, {} changed), {} added",
            &out.snapshot_id[..8.min(out.snapshot_id.len())],
            s.total_files_processed,
            s.files_new,
            s.files_changed,
            human_size(s.data_added_packed)
        ),
    )
    .await;
    for e in out.item_errors.iter().take(50) {
        ctx.log("warning", format!("{}: {}", e.item, e.message))
            .await;
    }
    for p in &out.missing_paths {
        ctx.log("warning", format!("{p} did not exist")).await;
    }

    ctx.job_event(JobEvent::StartVerify).await?;
    ctx.phase("Recording the new snapshot");
    let ingested = ingest(
        ctx,
        &repo,
        &restic_repo,
        Lock::Normal,
        Some((&partials[0].0, partials[0].1)),
    )
    .await?;
    let (rid, jid, more) = (repo.id.clone(), ctx.job.id.clone(), partials[1..].to_vec());
    state
        .db
        .call(move |c| {
            // The other guests' snapshots of this run.
            for (sid, partial) in &more {
                store::claim_snapshot(c, &rid, sid, &jid, *partial)?;
            }
            Ok(store::touch_backup(c, &rid)?)
        })
        .await?;
    ctx.phase("Checking the repository structure");
    ctx.log("info", "checking repository structure").await;
    let check = ctx
        .restic
        .check(&restic_repo, None, Lock::Normal, ctx.cancel())
        .await?;
    if !check.ok {
        let detail = check
            .messages
            .first()
            .cloned()
            .unwrap_or_else(|| "repository check found errors".into());
        return Err(Stop::Damaged(detail));
    }
    // Online destinations are never plugged in, so each run also reads the
    // next 1/12 of the data back (decision 2026-10-25), unless the
    // schedule turned that off.
    let mut verified = None;
    if at.online && check_data(ctx).await? {
        verified = Some(verify_repo(ctx, &repo, &restic_repo, Lock::Normal).await?);
    }

    let moves_to = match &ctx.job.move_to {
        Some(meant) => {
            let mut name = String::new();
            for sid in &snapshot_ids {
                name = fallback::mark_waiting(ctx, &repo, sid, meant).await?;
            }
            Some(name)
        }
        None => {
            fallback::ensure_template(ctx, &repo, &restic_repo).await;
            None
        }
    };
    mark_retention(ctx, &source.id).await?;
    let (pruned, freed) = prune_repo(ctx, &repo, &restic_repo, at).await?;
    index_files(ctx, &repo, &restic_repo).await;
    write_catalog_file(ctx, destination_id, at).await;
    emit_pruned(ctx, destination_id, pruned, freed).await;
    save_hub_backup(ctx, destination_id, at).await;

    let skipped =
        out.item_errors.len() as u64 + out.item_errors_dropped + out.missing_paths.len() as u64;
    let mut summary = format!(
        "{} files ({} new, {} changed), {} added. Snapshot {}.",
        s.total_files_processed,
        s.files_new,
        s.files_changed,
        human_size(s.data_added_packed),
        &out.snapshot_id[..8.min(out.snapshot_id.len())]
    );
    if !guests.is_empty() {
        let kind = match &source.producer {
            Some(mb_proto::agent::Producer::Databases(_)) => "database backup(s)",
            _ => "guest(s)",
        };
        summary = format!(
            "{} {kind} saved ({}), {} added.",
            guests.len(),
            guests
                .iter()
                .map(|g| match g.0.as_str() {
                    // Database items' keys (mb-db tags), in words.
                    "@server" => "the whole server",
                    "@globals" => "roles and tablespaces",
                    "@logs" => "the change log",
                    n => n,
                })
                .collect::<Vec<_>>()
                .join(", "),
            human_size(s.data_added_packed)
        );
    }
    if !failed_guests.is_empty() {
        summary.push_str(&format!(" Failed: {}.", failed_guests.join("; ")));
    } else if out.partial {
        summary.push_str(&format!(
            " {skipped} item(s) could not be saved; see the job log."
        ));
    }
    if let Some(v) = &verified {
        summary.push_str(&format!(" Data subset {v} verified."));
    }
    if pruned > 0 {
        summary.push_str(&format!(
            " {pruned} old snapshot(s) removed, {} freed.",
            human_size(freed)
        ));
    }
    if let Some(name) = &moves_to {
        summary.push_str(&format!(
            " Saved on the fallback; it moves to {name} the next time {name} is connected."
        ));
    }
    let id = ctx.job.id.clone();
    let (rid, sid) = (repo.id.clone(), out.snapshot_id.clone());
    state
        .db
        .call(move |c| {
            Ok(store::set_job_result(
                c,
                &id,
                None,
                None,
                None,
                Some(&rid),
                Some(&sid),
            )?)
        })
        .await?;
    Ok(Done {
        partial: out.partial,
        summary,
        result: serde_json::json!({
            "snapshot_id": out.snapshot_id,
            "summary": out.summary,
            "missing_paths": out.missing_paths,
            "unreadable": out.item_errors.len() as u64 + out.item_errors_dropped,
            "snapshots_in_repo": ingested.present,
            "pruned": pruned,
            "freed_bytes": freed,
            "verified_subset": verified,
            "move_to": ctx.job.move_to,
            "guests": guests.iter().map(|(n, id, added)| serde_json::json!({
                "name": n, "snapshot_id": id, "data_added_packed": added,
            })).collect::<Vec<_>>(),
            "failed_guests": failed_guests,
        }),
    })
}

/// One outcome for a run that saved several snapshots (one per guest):
/// the figures added up, the first snapshot as the job's, partial when any
/// guest was partial or failed.
fn merge(saved: agent::Saved) -> mb_restic::BackupOutcome {
    let failed = !saved.failed.is_empty();
    let mut it = saved.items.into_iter().map(|(_, o)| o);
    let Some(mut out) = it.next() else {
        unreachable!("a backup saves at least one snapshot");
    };
    for o in it {
        let (a, b) = (&mut out.summary, &o.summary);
        a.files_new += b.files_new;
        a.files_changed += b.files_changed;
        a.files_unmodified += b.files_unmodified;
        a.dirs_new += b.dirs_new;
        a.dirs_changed += b.dirs_changed;
        a.dirs_unmodified += b.dirs_unmodified;
        a.data_added += b.data_added;
        a.data_added_packed += b.data_added_packed;
        a.total_files_processed += b.total_files_processed;
        a.total_bytes_processed += b.total_bytes_processed;
        a.total_duration += b.total_duration;
        out.partial |= o.partial;
        out.missing_paths.extend(o.missing_paths);
        out.item_errors.extend(o.item_errors);
        out.item_errors_dropped += o.item_errors_dropped;
    }
    out.partial |= failed;
    out
}

// -------------------------------------------------------- maintenance

async fn run_maintenance(ctx: &Ctx) -> Run {
    let destination_id = ctx
        .job
        .destination_id
        .clone()
        .ok_or_else(|| Stop::Failed("job has no disk".into()))?;
    let at = locate(ctx, &destination_id, true).await?;
    let r = maintenance_on(ctx, &destination_id, &at).await;
    at.close(&ctx.state).await;
    r
}

async fn maintenance_on(ctx: &Ctx, destination_id: &str, at: &Located) -> Run {
    let destination_id = destination_id.to_string();
    let did = destination_id.clone();
    // A repository with no backup recorded (an erased disk's, or one whose
    // first backup never finished) has nothing to check yet.
    let repos: Vec<RepoRow> = ctx
        .state
        .db
        .call(move |c| Ok(store::repos_on_destination(c, &did)?))
        .await?
        .into_iter()
        .filter(|r| r.last_backup_at.is_some())
        .collect();
    ctx.job_event(JobEvent::Start).await?;
    if repos.is_empty() {
        return Ok(Done {
            partial: false,
            summary: "No repositories on this disk yet.".into(),
            result: serde_json::json!({ "repositories": 0 }),
        });
    }

    // 1. Verify a rotating data subset of every repository (read-only).
    disk_event(ctx, &destination_id, mb_core::disk::DiskEvent::StartVerify).await?;
    let verified = verify_repos(ctx, &destination_id, &repos, at).await;
    match &verified {
        Ok(_) => {
            disk_event(ctx, &destination_id, mb_core::disk::DiskEvent::VerifyPassed).await?;
        }
        Err(Stop::Damaged(_)) => {} // quarantined by execute()
        Err(_) => {
            // Cancelled or a tool error: not evidence of damage.
            let _ = disk_event(ctx, &destination_id, mb_core::disk::DiskEvent::VerifyPassed).await;
        }
    }
    let subsets = verified?;

    // 2. Apply retention and prune what the policies expired.
    let mut sources: Vec<String> = repos.iter().map(|r| r.source_id.clone()).collect();
    sources.dedup();
    for s in &sources {
        mark_retention(ctx, s).await?;
    }
    let did = destination_id.clone();
    let reclaimable = ctx
        .state
        .db
        .call(move |c| {
            let mut n = 0;
            for r in store::repos_on_destination(c, &did)? {
                n += store::expired_in_repo(c, &r.id)?.len();
            }
            Ok(n)
        })
        .await?;
    let (mut pruned, mut freed) = (0, 0);
    if reclaimable > 0 {
        begin_write(ctx, &destination_id, at).await?;
        let r = async {
            for repo in &repos {
                let restic_repo = at.repo(&ctx.password(&repo.source_id).await?, &repo.rel_path);
                let (p, f) = prune_repo(ctx, repo, &restic_repo, at).await?;
                pruned += p;
                freed += f;
            }
            write_catalog_file(ctx, &destination_id, at).await;
            Ok::<_, Stop>(())
        }
        .await;
        end_write(ctx, &destination_id, at).await;
        r?;
        emit_pruned(ctx, &destination_id, pruned, freed).await;
    }
    // Copies made before the file-name index existed (or whose newest
    // snapshot was not indexed): now, while the disk is here.
    for repo in &repos {
        let restic_repo = at.repo(&ctx.password(&repo.source_id).await?, &repo.rel_path);
        index_files(ctx, repo, &restic_repo).await;
    }
    destinations::refresh_space(&ctx.state, &destination_id, at).await;
    let mut summary = format!(
        "Verified {} repositor{} (data subset {}).",
        repos.len(),
        if repos.len() == 1 { "y" } else { "ies" },
        subsets.join(", ")
    );
    if pruned > 0 {
        summary.push_str(&format!(
            " {pruned} expired snapshot(s) removed, {} freed.",
            human_size(freed)
        ));
    }
    Ok(Done {
        partial: false,
        summary,
        result: serde_json::json!({ "repositories": repos.len(), "subsets": subsets, "pruned": pruned, "freed_bytes": freed }),
    })
}

/// Phase 8 file-name index: the newest snapshot's names, while the copy
/// can be read. A failure is only a warning: the backup itself is fine.
async fn index_files(ctx: &Ctx, repo: &RepoRow, restic_repo: &Repo) {
    ctx.phase("Indexing file names for search");
    match crate::index::index_newest(
        &ctx.state,
        &ctx.restic,
        &repo.id,
        &repo.source_id,
        restic_repo,
        ctx.cancel(),
    )
    .await
    {
        Ok(Some(n)) => {
            ctx.log(
                "info",
                format!("{n} file and folder names indexed for search"),
            )
            .await;
        }
        Ok(None) => {}
        Err(e) => {
            ctx.log("warning", format!("file names not indexed for search: {e}"))
                .await;
        }
    }
}

async fn verify_repos(
    ctx: &Ctx,
    destination_id: &str,
    repos: &[RepoRow],
    at: &Located,
) -> Result<Vec<String>, Stop> {
    let mut done = Vec::new();
    for repo in repos {
        let restic_repo = at.repo(&ctx.password(&repo.source_id).await?, &repo.rel_path);
        if !repo_present(ctx, destination_id, at, &restic_repo).await? {
            return Err(Stop::Damaged(format!(
                "repository {} is missing from the destination",
                repo.rel_path
            )));
        }
        // Removable disks are mounted read-only here: no lock.
        let lock = if at.online { Lock::Normal } else { Lock::None };
        done.push(verify_repo(ctx, repo, &restic_repo, lock).await?);
    }
    Ok(done)
}

/// Should this backup read data back? Scheduled runs follow their
/// schedule's setting; manual runs do.
async fn check_data(ctx: &Ctx) -> Result<bool, Stop> {
    let Some(sid) = ctx.job.schedule_id.clone() else {
        return Ok(true);
    };
    Ok(ctx
        .state
        .db
        .call(move |c| Ok(crate::scheduler::schedule(c, &sid)?.is_none_or(|s| s.check_data)))
        .await?)
}

/// `check --read-data-subset` of the repository's next subset; records the
/// result. Returns "n/m".
async fn verify_repo(
    ctx: &Ctx,
    repo: &RepoRow,
    restic_repo: &Repo,
    lock: Lock,
) -> Result<String, Stop> {
    let m = mb_planner::verify::SUBSETS;
    {
        let n = mb_planner::verify::next_subset(repo.last_verify_subset);
        ctx.phase(&format!(
            "Reading back part {n} of {m} of the data to check it"
        ));
        ctx.log(
            "info",
            format!("verifying {} (data subset {n}/{m})", repo.rel_path),
        )
        .await;
        let out = ctx
            .restic
            .check(restic_repo, Some(Subset { n, m }), lock, ctx.cancel())
            .await?;
        let detail = (!out.ok).then(|| {
            let packs = out.summary.broken_packs.as_ref().map_or(0, Vec::len);
            let first = out.messages.first().cloned().unwrap_or_default();
            format!(
                "{} error(s), {packs} damaged pack(s): {first}",
                out.summary.num_errors
            )
        });
        let (rid, jid, d, ok) = (repo.id.clone(), ctx.job.id.clone(), detail.clone(), out.ok);
        ctx.state
            .db
            .call(move |c| {
                Ok(store::record_verification(
                    c,
                    &rid,
                    n,
                    m,
                    ok,
                    d.as_deref(),
                    &jid,
                )?)
            })
            .await?;
        if let Some(d) = detail {
            ctx.log("error", format!("{}: {d}", repo.rel_path)).await;
            return Err(Stop::Damaged(format!("{}: {d}", repo.rel_path)));
        }
        ingest(ctx, repo, restic_repo, lock, None).await?;
        Ok(format!("{n}/{m}"))
    }
}

// ------------------------------------------------------------ restore

async fn run_restore(ctx: &Ctx) -> Run {
    let (Some(repo_id), Some(snap_id), Some(target)) = (
        ctx.job.repo_id.clone(),
        ctx.job.snapshot_id.clone(),
        ctx.job.target.clone(),
    ) else {
        return Err(Stop::Failed("incomplete restore job".into()));
    };
    let rid = repo_id.clone();
    let repo = ctx
        .state
        .db
        .call(move |c| store::repo(c, &rid)?.ok_or(HubError::NotFound))
        .await?;
    let base = ctx.password(&repo.source_id).await?;
    if let Some(r) = db::split_target(&target) {
        let sid = snap_id.clone();
        let rid = repo.id.clone();
        let s = ctx
            .state
            .db
            .call(move |c| store::snapshot(c, &rid, &sid)?.ok_or(HubError::NotFound))
            .await?;
        let (connection_id, _) = db::connection_of(&s.tags)
            .ok_or_else(|| Stop::Failed("the snapshot is not a database backup".into()))?;
        let at = locate(ctx, &repo.destination_id, false).await?;
        let restic_repo = at.repo(&base, &repo.rel_path);
        ctx.job_event(JobEvent::Start).await?;
        let r = db::restore(ctx, &restic_repo, &snap_id, &connection_id, r).await;
        at.close(&ctx.state).await;
        let message = r?;
        return Ok(Done {
            partial: false,
            summary: format!("Restore done: {message}."),
            result: serde_json::json!({ "message": message }),
        });
    }
    if let Some((agent_id, guest)) = agent::split_guest_target(&target) {
        let at = locate(ctx, &repo.destination_id, false).await?;
        let restic_repo = at.repo(&base, &repo.rel_path);
        ctx.job_event(JobEvent::Start).await?;
        let r = agent::restore_guest(ctx, agent_id, &restic_repo, &snap_id, guest).await;
        at.close(&ctx.state).await;
        let new_id = r?;
        // The agent restores first and starts the guest last; a guest that
        // would not start is there but not running, which the job must say.
        let jid = ctx.job.id.clone();
        let not_started = ctx
            .state
            .db
            .call(move |c| Ok(store::job_log(c, &jid)?))
            .await?
            .into_iter()
            .find_map(|l| {
                l.message
                    .split_once("not started: ")
                    .map(|(_, why)| why.to_string())
            });
        return Ok(match not_started {
            Some(why) => Done {
                partial: true,
                summary: format!(
                    "Restored as new guest {new_id} on the agent's host, but it did not start: {why}"
                ),
                result: serde_json::json!({ "new_guest": new_id, "not_started": why }),
            },
            None => Done {
                partial: false,
                summary: format!("Restored as new guest {new_id} on the agent's host."),
                result: serde_json::json!({ "new_guest": new_id }),
            },
        });
    }
    if let Some((agent_id, path)) = agent::split_target(&target) {
        let at = locate(ctx, &repo.destination_id, false).await?;
        let restic_repo = at.repo(&base, &repo.rel_path);
        ctx.job_event(JobEvent::Start).await?;
        let r = agent::restore(
            ctx,
            agent_id,
            &restic_repo,
            &snap_id,
            path,
            &ctx.job.include,
        )
        .await;
        at.close(&ctx.state).await;
        let out = r?;
        return Ok(Done {
            partial: false,
            summary: format!(
                "{} files and folders ({}) restored into {path} on the agent's machine.",
                out.files_restored,
                human_size(out.bytes_restored),
            ),
            result: serde_json::to_value(&out).unwrap_or_default(),
        });
    }
    let target = check_restore_target(&ctx.state, &target)?;
    let at = locate(ctx, &repo.destination_id, false).await?;
    let r = restore_from(ctx, &at, &base, &repo, &snap_id, &target).await;
    at.close(&ctx.state).await;
    r
}

async fn restore_from(
    ctx: &Ctx,
    at: &Located,
    base: &Repo,
    repo: &RepoRow,
    snap_id: &str,
    target: &Path,
) -> Run {
    std::fs::create_dir_all(target).map_err(|e| {
        Stop::Failed(format!(
            "could not create {}: {e}{}",
            target.display(),
            destinations::write_hint(&e)
        ))
    })?;
    let restic_repo = at.repo(base, &repo.rel_path);
    // Disks are read-only during a restore; online storage can be locked.
    let lock = if at.online { Lock::Normal } else { Lock::None };
    ctx.job_event(JobEvent::Start).await?;
    ctx.phase("Restoring");
    ctx.log(
        "info",
        format!(
            "restoring {} of snapshot {} into {}",
            if ctx.job.include.is_empty() {
                "all".to_string()
            } else {
                ctx.job.include.join(", ")
            },
            &snap_id[..8.min(snap_id.len())],
            target.display()
        ),
    )
    .await;
    let reserve = restore_reserve(target).await;
    if let Some((free, need)) = reserve
        && free < need
    {
        return Err(Stop::Failed(format!(
            "only {} free at {}; a restore leaves at least {} free",
            human_size(free),
            target.display(),
            human_size(need)
        )));
    }
    // Refuse a restore that does not fit (finding F-013). Its file sizes
    // are what it writes at most. A snapshot of sparse files (disk images)
    // can write far less, so the operator may restore it anyway: then only
    // its distinct data must fit and the watchdog below stops it in time.
    if let Some((free, need)) = reserve {
        let anyway = ctx
            .job
            .result
            .get("restore_anyway")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let room = free.saturating_sub(need);
        let fail = |what: &str, size: u64| {
            Stop::Failed(format!(
                "{what} {} but only {} is free at {} (a restore leaves {} free)",
                human_size(size),
                human_size(free),
                target.display(),
                human_size(need)
            ))
        };
        if !anyway {
            match ctx
                .restic
                .restore_size(&restic_repo, snap_id, &ctx.job.include, lock)
                .await
            {
                Ok(size) if size > room => {
                    let mut e = fail("the files to restore add up to", size);
                    if let Stop::Failed(m) = &mut e {
                        m.push_str("; restore to a larger file system or pick fewer files, or restore anyway if they are sparse files such as disk images");
                    }
                    return Err(e);
                }
                Ok(_) => {}
                Err(e) => {
                    return Err(Stop::Failed(format!(
                        "could not size the restore before starting it: {e}"
                    )));
                }
            }
        } else if ctx.job.include.is_empty() {
            match ctx
                .restic
                .unique_data_size(&restic_repo, snap_id, lock)
                .await
            {
                Ok(size) if size > room => {
                    return Err(fail("the snapshot holds at least", size));
                }
                Ok(_) => {}
                Err(e) => {
                    ctx.log(
                        "warning",
                        format!("could not size the snapshot before restoring: {e}"),
                    )
                    .await
                }
            }
            ctx.log(
                "warning",
                "restoring anyway, though the files may not fit; it stops when the free space runs low".to_string(),
            )
            .await;
        }
    }
    let restore = ctx.restic.restore(
        &restic_repo,
        snap_id,
        target,
        &ctx.job.include,
        lock,
        ctx.cancel(),
    );
    tokio::pin!(restore);
    // Stop before the target's file system is full (finding F-013):
    // dropping the restore stops restic.
    let out = loop {
        tokio::select! {
            r = &mut restore => break r?,
            () = tokio::time::sleep(std::time::Duration::from_millis(250)), if reserve.is_some() => {
                if let Ok((free, _)) = mb_disk::fs_space(target).await
                    && let Some((_, need)) = reserve
                    && free < need
                {
                    return Err(Stop::Failed(format!(
                        "stopped: less than {} was left free at {} ({} now); the files restored so far stay there",
                        human_size(need),
                        target.display(),
                        human_size(free)
                    )));
                }
            }
        }
    };
    let mut summary = format!(
        "{} files and folders ({}) restored into {}.",
        out.files_restored,
        human_size(out.bytes_restored),
        target.display()
    );
    let not_kept = &out.modes_not_kept;
    if !not_kept.is_empty() {
        // The hub's service may not create setuid/setgid files
        // (RestrictSUIDSGID); restic restores the contents without the mode.
        for item in not_kept.iter().take(20) {
            ctx.log(
                "warning",
                format!(
                    "{}: restored without its original permissions (setuid/setgid bits are not restored by the hub)",
                    item.escape_debug()
                ),
            )
            .await;
        }
        summary.push_str(&format!(
            " {} file(s) restored without their original permissions; see the job log.",
            not_kept.len()
        ));
    }
    let mut result = serde_json::to_value(&out).unwrap_or_default();
    if let Some(m) = result.as_object_mut() {
        m.insert("modes_not_kept".into(), serde_json::json!(not_kept));
    }
    Ok(Done {
        partial: !not_kept.is_empty(),
        summary,
        result,
    })
}

/// Free space at a restore target and what a restore leaves free there:
/// 5 % of the file system, at most 1 GiB. `None` when it cannot be read.
async fn restore_reserve(target: &Path) -> Option<(u64, u64)> {
    let (free, total) = mb_disk::fs_space(target).await.ok()?;
    Some((free, (total / 20).min(1 << 30)))
}

/// A restore goes into a new or empty directory, never over existing files,
/// and never into the disks or the hub's own data.
fn check_restore_target(state: &AppState, target: &str) -> HubResult<PathBuf> {
    let t = PathBuf::from(store::check_abs_path(target.trim())?);
    if t == Path::new("/") {
        return Err(HubError::BadRequest(
            "restore into a new directory, not /".into(),
        ));
    }
    for forbidden in [&state.disks.mount_root, &state.cfg.storage.data_dir] {
        if t.starts_with(forbidden) {
            return Err(HubError::BadRequest(format!(
                "the restore target must not be inside {}",
                forbidden.display()
            )));
        }
    }
    match t.parent() {
        Some(p) if p.is_dir() => {}
        _ => {
            return Err(HubError::BadRequest(
                "the parent directory of the restore target must exist".into(),
            ));
        }
    }
    if t.exists() {
        let empty = std::fs::read_dir(&t)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);
        if !t.is_dir() || !empty {
            return Err(HubError::BadRequest(format!(
                "{} already exists and is not an empty directory; restores never overwrite files",
                t.display()
            )));
        }
    }
    Ok(t)
}

// --------------------------------------------------------- operations

pub async fn disk_busy(state: &Arc<AppState>, destination_id: &str) -> HubResult<bool> {
    let id = destination_id.to_string();
    let active = state
        .db
        .call(move |c| Ok(store::active_jobs_on_destination(c, &id)?))
        .await?;
    Ok(!active.is_empty())
}

/// Once, after the first disk scan at start-up: start the jobs that were
/// queued when the hub stopped (their disks are known again by now; one
/// that is gone makes its job fail with the usual message).
pub async fn resume_ready(state: &Arc<AppState>) {
    let ids = match state.db.call(|c| Ok(store::ready_jobs(c)?)).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!(error = ?e, "could not list queued jobs");
            return;
        }
    };
    if !ids.is_empty() {
        tracing::info!(jobs = ids.len(), "starting jobs queued before the restart");
    }
    for id in ids {
        state.backups.enqueue(id);
    }
}

/// A registered disk with repositories was plugged in and mounted: verify
/// and prune it. Jobs fail visibly (job.failed) when the vault is locked.
pub async fn on_disk_ready(state: &Arc<AppState>, destination_id: &str) {
    if !state.cfg.backup.enabled {
        return;
    }
    let id = destination_id.to_string();
    let res = state
        .write(move |tx| {
            if store::repos_on_destination(tx.conn, &id)?
                .iter()
                .all(|r| r.last_backup_at.is_none())
                || !store::active_jobs_on_destination(tx.conn, &id)?.is_empty()
            {
                return Ok(None);
            }
            let j = store::insert_job(
                tx.conn,
                JobKind::Maintenance,
                "system",
                &NewJob {
                    destination_id: Some(&id),
                    ..Default::default()
                },
            )?;
            Ok(Some(j.id))
        })
        .await;
    match res {
        Ok(Some(job)) => {
            let _ = state.backups.tx.send(job);
            state.scheduler.kick.notify_one();
        }
        Ok(None) => state.scheduler.kick.notify_one(),
        Err(e) => tracing::error!(error = ?e, "could not queue disk maintenance"),
    }
}

/// "Verify now": the plug-in maintenance (data subset check, catalog
/// refresh, prune) on demand, e.g. for online destinations, which are
/// never plugged in.
pub async fn verify_now(
    state: &Arc<AppState>,
    caller: &Caller,
    destination_id: &str,
) -> HubResult<JobRow> {
    caller.require(Permission::RunJobs)?;
    state.backups.restic()?;
    let _guard = state.disks.op.lock().await;
    destinations::precheck(state, destination_id, true).await?;
    let (actor, ip, id) = (
        caller.actor.clone(),
        caller.ip.clone(),
        destination_id.to_string(),
    );
    let job = state
        .write(move |tx| {
            if store::repos_on_destination(tx.conn, &id)?.is_empty() {
                return Err(HubError::Conflict(
                    "there are no backups on this destination yet".into(),
                ));
            }
            if !store::active_jobs_on_destination(tx.conn, &id)?.is_empty() {
                return Err(HubError::Conflict(
                    "a job is already queued or running here".into(),
                ));
            }
            let j = store::insert_job(
                tx.conn,
                JobKind::Maintenance,
                &actor.name(),
                &NewJob {
                    destination_id: Some(&id),
                    ..Default::default()
                },
            )?;
            tx.audit(
                &actor,
                "job.verify_requested",
                Some(&id),
                Some(&ip),
                serde_json::json!({ "job_id": j.id }),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

pub async fn create_policy(
    state: &Arc<AppState>,
    caller: &Caller,
    input: PolicyInput,
) -> HubResult<store::PolicyRow> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            let p = store::insert_policy(tx.conn, &input)?;
            tx.audit(
                &actor,
                "policy.created",
                Some(&p.name),
                Some(&ip),
                serde_json::to_value(&p).unwrap_or_default(),
            )?;
            Ok(p)
        })
        .await
}

pub async fn update_policy(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: PolicyInput,
) -> HubResult<store::PolicyRow> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let p = store::update_policy(tx.conn, &id, &input)?;
            // New rules apply at once to the catalog; disks are pruned when
            // they are next plugged in.
            for s in store::sources(tx.conn)?
                .into_iter()
                .filter(|s| s.policy_id == id)
            {
                store::mark_retention(tx.conn, &s.id)?;
            }
            tx.audit(
                &actor,
                "policy.updated",
                Some(&p.name),
                Some(&ip),
                serde_json::to_value(&p).unwrap_or_default(),
            )?;
            Ok(p)
        })
        .await
}

pub async fn delete_policy(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let p = store::delete_policy(tx.conn, &id)?;
            tx.audit(
                &actor,
                "policy.deleted",
                Some(&p.name),
                Some(&ip),
                serde_json::json!({ "id": id }),
            )?;
            Ok(())
        })
        .await
}

/// New sources get a random repository password in the vault, so the vault
/// must be unlocked.
pub async fn create_source(
    state: &Arc<AppState>,
    caller: &Caller,
    input: SourceInput,
) -> HubResult<SourceRow> {
    caller.require(Permission::ManageSources)?;
    let id = util::new_id();
    let secret = password_secret(&id);
    let pw = data_encoding::BASE64URL_NOPAD.encode(&util::random_bytes::<32>());
    let name = secret.clone();
    state
        .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
        .await?;
    let (actor, ip, sid) = (caller.actor.clone(), caller.ip.clone(), id.clone());
    let res = state
        .write(move |tx| {
            let s = store::insert_source(tx.conn, &sid, &input)?;
            tx.audit(
                &actor,
                "source.created",
                Some(&s.name),
                Some(&ip),
                serde_json::to_value(&s).unwrap_or_default(),
            )?;
            Ok(s)
        })
        .await;
    if res.is_err() {
        let _ = state
            .blocking(move |s| Ok(s.vault.delete_secret(&secret)?))
            .await;
    }
    res
}

/// A backup job set up in one step (the job wizard): the job, a retention
/// of its own or a named preset, and its schedule, stored together so a
/// failed step leaves nothing half made.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupInput {
    pub job: SourceInput,
    /// Its own retention; without it, `job.policy_id` names a preset.
    #[serde(default)]
    pub retention: Option<PolicyInput>,
    /// A `ScheduleInput` without `source_id` (filled in here).
    #[serde(default)]
    pub schedule: Option<serde_json::Value>,
}

pub async fn setup_job(
    state: &Arc<AppState>,
    caller: &Caller,
    input: SetupInput,
) -> HubResult<serde_json::Value> {
    caller.require(Permission::ManageSources)?;
    let id = util::new_id();
    let secret = password_secret(&id);
    let pw = data_encoding::BASE64URL_NOPAD.encode(&util::random_bytes::<32>());
    let name = secret.clone();
    state
        .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
        .await?;
    let (actor, ip, sid) = (caller.actor.clone(), caller.ip.clone(), id.clone());
    let res = state
        .write(move |tx| {
            let SetupInput {
                mut job,
                retention,
                schedule,
            } = input;
            let policy = match retention {
                Some(r) => {
                    let p = store::insert_policy(tx.conn, &r)?;
                    job.policy_id = p.id.clone();
                    Some(p)
                }
                None => None,
            };
            let s = store::insert_source(tx.conn, &sid, &job)?;
            let sched = match schedule {
                Some(mut v) => {
                    v["source_id"] = serde_json::Value::String(sid.clone());
                    let si: crate::scheduler::ScheduleInput = serde_json::from_value(v)
                        .map_err(|e| HubError::BadRequest(format!("schedule: {e}")))?;
                    Some(crate::scheduler::insert_schedule(tx.conn, &si)?)
                }
                None => None,
            };
            let out = serde_json::json!({ "job": s, "policy": policy, "schedule": sched });
            tx.audit(
                &actor,
                "source.created",
                Some(&s.name),
                Some(&ip),
                out.clone(),
            )?;
            Ok(out)
        })
        .await;
    match res {
        Ok(v) => {
            state.scheduler.kick.notify_one();
            Ok(v)
        }
        Err(e) => {
            let _ = state
                .blocking(move |s| Ok(s.vault.delete_secret(&secret)?))
                .await;
            Err(e)
        }
    }
}

pub async fn update_source(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: SourceInput,
) -> HubResult<SourceRow> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let policy_changed =
                store::source(tx.conn, &id)?.is_some_and(|s| s.policy_id != input.policy_id);
            let s = store::update_source(tx.conn, &id, &input)?;
            if policy_changed {
                store::mark_retention(tx.conn, &id)?;
            }
            tx.audit(
                &actor,
                "source.updated",
                Some(&s.name),
                Some(&ip),
                serde_json::to_value(&s).unwrap_or_default(),
            )?;
            Ok(s)
        })
        .await
}

pub async fn delete_source(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, sid) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let s = store::delete_source(tx.conn, &sid)?;
            tx.audit(
                &actor,
                "source.deleted",
                Some(&s.name),
                Some(&ip),
                serde_json::json!({ "id": sid }),
            )?;
            Ok(())
        })
        .await?;
    let secret = password_secret(id);
    let _ = state
        .blocking(move |s| Ok(s.vault.delete_secret(&secret)?))
        .await;
    Ok(())
}

pub async fn backup_now(
    state: &Arc<AppState>,
    caller: &Caller,
    source_id: &str,
    destination_id: &str,
) -> HubResult<JobRow> {
    caller.require(Permission::RunJobs)?;
    state.backups.restic()?;
    let sid = source_id.to_string();
    let source = state
        .db
        .call(move |c| store::source(c, &sid)?.ok_or(HubError::NotFound))
        .await?;
    if !source.enabled {
        return Err(HubError::Conflict(format!("{} is disabled", source.name)));
    }
    // Fail fast when the password is not available (locked vault).
    let name = password_secret(source_id);
    state
        .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
        .await?
        .ok_or_else(|| {
            HubError::Conflict("the repository password is missing from the vault".into())
        })?;
    // Under the disk lock, so an eject cannot slip in between.
    let _guard = state.disks.op.lock().await;
    destinations::precheck(state, destination_id, true).await?;
    let (actor, ip, sid, did) = (
        caller.actor.clone(),
        caller.ip.clone(),
        source_id.to_string(),
        destination_id.to_string(),
    );
    let src_name = source.name.clone();
    let job = state
        .write(move |tx| {
            if store::active_jobs_on_destination(tx.conn, &did)?
                .iter()
                .any(|j| j.kind == JobKind::Backup && j.source_id.as_deref() == Some(&sid))
            {
                return Err(HubError::Conflict(
                    "this backup is already queued or running".into(),
                ));
            }
            let j = store::insert_job(
                tx.conn,
                JobKind::Backup,
                &caller_name(&actor),
                &NewJob {
                    source_id: Some(&sid),
                    destination_id: Some(&did),
                    ..Default::default()
                },
            )?;
            let disk = catalog::get(tx.conn, &did)?
                .map(|d| d.display())
                .unwrap_or_default();
            tx.audit(
                &actor,
                "job.backup_requested",
                Some(&src_name),
                Some(&ip),
                serde_json::json!({ "job_id": j.id, "disk": disk }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::JobStarted,
                    format!("Backup of {src_name} to {disk} queued"),
                    "The backup starts as soon as the disk is free.",
                )
                .with_payload(
                    serde_json::json!({ "job_id": j.id, "source_id": sid, "destination_id": did }),
                ),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

/// Move every backup off a disk and retire it (Phase 8): typed
/// confirmation `retire <disk>`, a job that copies, verifies and only then
/// retires; a USB disk is ejected after.
pub async fn consolidate(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    to: &str,
    confirm: &str,
) -> HubResult<JobRow> {
    caller.require(Permission::ManageDisks)?;
    if disk_id == to {
        return Err(HubError::BadRequest(
            "choose another destination to copy to".into(),
        ));
    }
    let (did, tid, by, actor, ip) = (
        disk_id.to_string(),
        to.to_string(),
        caller_name(&caller.actor),
        caller.actor.clone(),
        caller.ip.clone(),
    );
    let confirm = confirm.trim().to_string();
    let j = state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &did)?.ok_or(HubError::NotFound)?;
            let t = catalog::get(tx.conn, &tid)?.ok_or(HubError::NotFound)?;
            if confirm != format!("retire {}", d.display()) {
                return Err(HubError::BadRequest(format!(
                    "type \"retire {}\" to confirm",
                    d.display()
                )));
            }
            if d.state == mb_core::disk::DiskState::Retired {
                return Err(HubError::Conflict(format!(
                    "{} is retired already",
                    d.display()
                )));
            }
            if !t.enabled || t.state == mb_core::disk::DiskState::Retired {
                return Err(HubError::Conflict(format!(
                    "{} cannot be used",
                    t.display()
                )));
            }
            if let Some(who) = crate::peers::keeping_backups(tx.conn, &did)? {
                return Err(HubError::Conflict(format!(
                    "linked hubs keep backups on {}: {who}. Stop sharing it with them first (Sites page): their copies cannot be moved from here",
                    d.display()
                )));
            }
            if store::repos_on_destination(tx.conn, &did)?.is_empty() {
                return Err(HubError::Conflict(format!(
                    "{} holds no backups: retire it directly",
                    d.display()
                )));
            }
            let pending: i64 = tx.conn.query_row(
                "SELECT COUNT(*) FROM jobs WHERE kind = 'consolidate' AND destination_id = ?1
                   AND state NOT IN ('succeeded', 'failed', 'cancelled', 'missed', 'partial')",
                [&did],
                |r| r.get(0),
            )?;
            if pending > 0 {
                return Err(HubError::Conflict(
                    "a move off this disk is already waiting".into(),
                ));
            }
            let j = store::insert_job(
                tx.conn,
                JobKind::Consolidate,
                &by,
                &store::NewJob {
                    destination_id: Some(&did),
                    ..Default::default()
                },
            )?;
            // Ejected only once retired (the job sets eject_after then): a
            // failed move leaves the disk plugged in for another try.
            tx.conn.execute(
                "UPDATE jobs SET move_to = ?2 WHERE id = ?1",
                rusqlite::params![j.id, tid],
            )?;
            tx.audit(
                &actor,
                "disk.consolidate_requested",
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "to": t.display(), "job_id": j.id }),
            )?;
            Ok(j)
        })
        .await?;
    state.backups.enqueue(j.id.clone());
    Ok(j)
}

pub(crate) fn caller_name(actor: &crate::audit::Actor) -> String {
    actor.name()
}

#[allow(clippy::too_many_arguments)]
pub async fn restore(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
    snapshot_id: &str,
    target: &str,
    on_agent: Option<&str>,
    include: &[String],
    restore_anyway: bool,
) -> HubResult<JobRow> {
    caller.require(Permission::Restore)?;
    state.backups.restic()?;
    if include.len() > 1000 {
        return Err(HubError::BadRequest(
            "at most 1000 paths per restore".into(),
        ));
    }
    let include = include
        .iter()
        .map(|p| browse::clean(p))
        .collect::<HubResult<Vec<_>>>()?;
    if include.iter().any(|p| p == "/") {
        return Err(HubError::BadRequest(
            "to restore everything, leave the paths out".into(),
        ));
    }
    // On an agent: `agent:<id>:<path>`; the agent refuses a non-empty folder.
    let target = match on_agent.filter(|a| !a.is_empty()) {
        Some(aid) => {
            let a = aid.to_string();
            let agent = state
                .db
                .call(move |c| Ok(crate::agents::get(c, &a)?))
                .await?
                .filter(|x| x.revoked_at.is_none())
                .ok_or_else(|| HubError::BadRequest("unknown or revoked agent".into()))?;
            let path = store::check_agent_path(target, &agent.host.os)?;
            PathBuf::from(format!("{}{}:{path}", agent::TARGET_PREFIX, agent.id))
        }
        None => check_restore_target(state, target)?,
    };
    let (rid, snap) = (repo_id.to_string(), snapshot_id.to_string());
    let (repo, s) = state
        .db
        .call(move |c| {
            let r = store::repo(c, &rid)?.ok_or(HubError::NotFound)?;
            let s = store::snapshot(c, &rid, &snap)?.ok_or(HubError::NotFound)?;
            Ok((r, s))
        })
        .await?;
    if s.status == "forgotten" {
        return Err(HubError::Conflict(
            "this snapshot was removed from the disk".into(),
        ));
    }
    destinations::precheck(state, &repo.destination_id, false).await?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let t = target.display().to_string();
    let job = state
        .write(move |tx| {
            let j = store::insert_job(
                tx.conn,
                JobKind::Restore,
                &caller_name(&actor),
                &NewJob {
                    source_id: Some(&repo.source_id),
                    destination_id: Some(&repo.destination_id),
                    repo_id: Some(&repo.id),
                    snapshot_id: Some(&s.id),
                    target: Some(&t),
                },
            )?;
            let mut j = j;
            if restore_anyway {
                // Read when the restore starts; the result replaces it.
                let v = serde_json::json!({ "restore_anyway": true });
                tx.conn.execute(
                    "UPDATE jobs SET result = ?2 WHERE id = ?1",
                    rusqlite::params![j.id, v.to_string()],
                )?;
                j.result = v;
            }
            if !include.is_empty() {
                tx.conn.execute(
                    "UPDATE jobs SET include = ?2 WHERE id = ?1",
                    rusqlite::params![j.id, serde_json::to_string(&include).unwrap_or_default()],
                )?;
                j.include = include.clone();
            }
            tx.audit(
                &actor,
                "job.restore_requested",
                Some(&s.short_id),
                Some(&ip),
                serde_json::json!({ "job_id": j.id, "target": t, "repo_id": repo.id, "include": include, "restore_anyway": restore_anyway }),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

/// Restore a database backup into a server (a new database by default),
/// apply PostgreSQL roles, or write the dump to a folder. Replacing an
/// existing database needs `confirm` to be its name; the old one is kept
/// under another name where the engine can rename.
pub async fn restore_database(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
    snapshot_id: &str,
    target: mb_proto::db::DbTarget,
    confirm: &str,
) -> HubResult<JobRow> {
    use mb_proto::db::DbTarget;
    caller.require(Permission::Restore)?;
    state.backups.restic()?;
    let (rid, snap) = (repo_id.to_string(), snapshot_id.to_string());
    let (repo, s) = state
        .db
        .call(move |c| {
            let r = store::repo(c, &rid)?.ok_or(HubError::NotFound)?;
            let s = store::snapshot(c, &rid, &snap)?.ok_or(HubError::NotFound)?;
            Ok((r, s))
        })
        .await?;
    if s.status == "forgotten" {
        return Err(HubError::Conflict("this snapshot was removed".into()));
    }
    let Some((connection_id, item)) = db::connection_of(&s.tags) else {
        return Err(HubError::BadRequest(
            "this snapshot is not a database backup".into(),
        ));
    };
    let cid = connection_id.clone();
    let conn = state
        .db
        .call(move |c| Ok(crate::databases::get(c, &cid)?))
        .await?
        .ok_or_else(|| {
            HubError::Conflict("the database connection this backup came from was removed".into())
        })?;
    let file = s
        .paths
        .first()
        .cloned()
        .ok_or_else(|| HubError::BadRequest("the snapshot holds no dump".into()))?;
    let target = match target {
        DbTarget::Folder { path } => {
            let path = match &conn.agent_id {
                Some(aid) => {
                    let a = aid.clone();
                    let agent = state
                        .db
                        .call(move |c| Ok(crate::agents::get(c, &a)?))
                        .await?
                        .ok_or_else(|| HubError::BadRequest("unknown agent".into()))?;
                    store::check_agent_path(&path, &agent.host.os)?
                }
                None => check_restore_target(state, &path)?.display().to_string(),
            };
            DbTarget::Folder { path }
        }
        DbTarget::Database {
            name,
            replace,
            tables,
            no_owner,
        } => {
            let name = name.trim().to_string();
            // Up to a file path (SQLite); each engine checks its own names.
            if name.is_empty() || name.len() > 1024 || name.contains('\0') {
                return Err(HubError::BadRequest(
                    "the database name: 1-1024 characters".into(),
                ));
            }
            if tables.len() > 100 || tables.iter().any(|t| t.is_empty() || t.len() > 128) {
                return Err(HubError::BadRequest("up to 100 table names".into()));
            }
            if replace && confirm != name {
                return Err(HubError::BadRequest(format!(
                    "replacing {name}: type its name to confirm"
                )));
            }
            DbTarget::Database {
                name,
                replace,
                tables,
                no_owner,
            }
        }
        DbTarget::Globals => DbTarget::Globals,
    };
    destinations::precheck(state, &repo.destination_id, false).await?;
    let r = mb_proto::db::DbRestore {
        conn: None,
        target: target.clone(),
        file,
        until: None,
        logs: Vec::new(),
    };
    let t = format!(
        "{}{}",
        db::DB_PREFIX,
        serde_json::to_string(&r).map_err(|e| HubError::Internal(e.into()))?
    );
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let job = state
        .write(move |tx| {
            let j = store::insert_job(
                tx.conn,
                JobKind::Restore,
                &caller_name(&actor),
                &NewJob {
                    source_id: Some(&repo.source_id),
                    destination_id: Some(&repo.destination_id),
                    repo_id: Some(&repo.id),
                    snapshot_id: Some(&s.id),
                    target: Some(&t),
                },
            )?;
            tx.audit(
                &actor,
                "job.database_restore_requested",
                Some(&s.short_id),
                Some(&ip),
                serde_json::json!({
                    "job_id": j.id, "connection": conn.name, "item": item,
                    "target": target, "repo_id": repo.id,
                }),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

/// Restore a point-in-time database source as it was at `until`: the
/// newest full backup before it and the change log saved after that, on
/// one destination (`destination_id`, or the one with the newest log).
/// PostgreSQL: into a new data directory (`target` a folder); MySQL:
/// `database` into a new database.
pub async fn restore_point_in_time(
    state: &Arc<AppState>,
    caller: &Caller,
    source_id: &str,
    until: &str,
    destination_id: Option<&str>,
    database: Option<&str>,
    target: mb_proto::db::DbTarget,
) -> HubResult<JobRow> {
    use mb_proto::db::{DbItem, DbTarget, Engine, LogSnapshot, TAG_DB};
    caller.require(Permission::Restore)?;
    state.backups.restic()?;
    let until_t = crate::util::parse_rfc3339(until)
        .filter(|_| until.ends_with('Z'))
        .ok_or_else(|| {
            HubError::BadRequest("until: a UTC time like 2026-10-30T17:05:00Z".into())
        })?;
    let sid = source_id.to_string();
    let (src, snaps) = state
        .db
        .call(move |c| {
            let src = store::source(c, &sid)?.ok_or(HubError::NotFound)?;
            let snaps = store::snapshots(
                c,
                &store::SnapshotFilter {
                    source_id: Some(sid.clone()),
                    ..Default::default()
                },
            )?;
            Ok((src, snaps))
        })
        .await?;
    let Some(mb_proto::agent::Producer::Databases(sel)) = &src.producer else {
        return Err(HubError::BadRequest(
            "this source does not back up databases".into(),
        ));
    };
    let cid = sel.connection_id.clone();
    let conn = state
        .db
        .call(move |c| Ok(crate::databases::get(c, &cid)?))
        .await?
        .ok_or_else(|| HubError::Conflict("the source's database connection was removed".into()))?;
    let engine = Engine::parse(&conn.engine);
    let base_key = match (engine, database, &target) {
        (Some(Engine::Postgresql), _, DbTarget::Folder { .. }) => DbItem::Server.key().to_string(),
        (
            Some(Engine::Mysql | Engine::Sqlserver | Engine::Mongodb),
            Some(db),
            DbTarget::Database { replace: false, .. },
        ) => db.to_string(),
        (Some(Engine::Mysql | Engine::Sqlserver | Engine::Mongodb), None, _) => {
            return Err(HubError::BadRequest(
                "database: which database to restore".into(),
            ));
        }
        _ => {
            return Err(HubError::BadRequest(
                "PostgreSQL is restored to a point in time into a folder; MySQL, SQL Server and \
                 MongoDB into a new database"
                    .into(),
            ));
        }
    };
    let tag = |k: &str| format!("{TAG_DB}{}/{k}", sel.connection_id);
    let present = |s: &&store::SnapshotRow| s.status == "present" && !s.partial;
    let timed = |s: &store::SnapshotRow| crate::util::parse_rfc3339(&s.time);
    // The destination: as asked, or the one whose change log is newest.
    let dest = match destination_id.filter(|d| !d.is_empty()) {
        Some(d) => d.to_string(),
        None => snaps
            .iter()
            .filter(present)
            .filter(|s| s.tags.contains(&tag("@logs")))
            .max_by(|a, b| a.time.cmp(&b.time))
            .map(|s| s.destination_id.clone())
            .ok_or_else(|| HubError::Conflict("no change log has been saved yet".into()))?,
    };
    let on_dest: Vec<&store::SnapshotRow> = snaps
        .iter()
        .filter(present)
        .filter(|s| s.destination_id == dest)
        .collect();
    let base = on_dest
        .iter()
        .filter(|s| s.tags.contains(&tag(&base_key)))
        .filter(|s| timed(s).is_some_and(|t| t <= until_t))
        .max_by(|a, b| a.time.cmp(&b.time))
        .copied()
        .ok_or_else(|| {
            HubError::Conflict(format!(
                "no full backup of {base_key} before {until} on that destination"
            ))
        })?;
    let base_t = timed(base).ok_or(HubError::NotFound)?;
    let mut logs: Vec<&store::SnapshotRow> = on_dest
        .iter()
        .filter(|s| s.tags.contains(&tag("@logs")))
        .filter(|s| timed(s).is_some_and(|t| t >= base_t))
        .copied()
        .collect();
    logs.sort_by(|a, b| a.time.cmp(&b.time));
    // Up to the first log saved at or after the moment: it holds it.
    let Some(cover) = logs
        .iter()
        .position(|s| timed(s).is_some_and(|t| t >= until_t))
    else {
        let last = logs.last().map_or(base.time.as_str(), |s| s.time.as_str());
        return Err(HubError::Conflict(format!(
            "the saved change log ends at {last}: choose a moment up to then"
        )));
    };
    logs.truncate(cover + 1);
    let mut log_snaps = Vec::new();
    for s in &logs {
        let dir = s.paths.first().cloned().ok_or_else(|| {
            HubError::Conflict(format!("log snapshot {} has no folder", s.short_id))
        })?;
        log_snaps.push(LogSnapshot {
            snapshot_id: s.id.clone(),
            dir,
        });
    }
    let target = match target {
        DbTarget::Folder { path } => DbTarget::Folder {
            path: match &conn.agent_id {
                Some(aid) => {
                    let a = aid.clone();
                    let agent = state
                        .db
                        .call(move |c| Ok(crate::agents::get(c, &a)?))
                        .await?
                        .ok_or_else(|| HubError::BadRequest("unknown agent".into()))?;
                    store::check_agent_path(&path, &agent.host.os)?
                }
                None => check_restore_target(state, &path)?.display().to_string(),
            },
        },
        DbTarget::Database { name, .. } => {
            let name = name.trim().to_string();
            if name.is_empty() || name.len() > 64 {
                return Err(HubError::BadRequest(
                    "the new database's name: 1-64 characters".into(),
                ));
            }
            DbTarget::Database {
                name,
                replace: false,
                tables: Vec::new(),
                no_owner: false,
            }
        }
        DbTarget::Globals => {
            return Err(HubError::BadRequest(
                "roles are not restored to a point in time".into(),
            ));
        }
    };
    if let DbTarget::Folder { path } = &target
        && path.contains(['\'', '"', '$', '`', '\\'])
    {
        return Err(HubError::BadRequest(
            "the folder's path: no quotes, $, ` or \\".into(),
        ));
    }
    let rid = base.repo_id.clone();
    let repo = state
        .db
        .call(move |c| store::repo(c, &rid)?.ok_or(HubError::NotFound))
        .await?;
    destinations::precheck(state, &repo.destination_id, false).await?;
    let r = mb_proto::db::DbRestore {
        conn: None,
        target: target.clone(),
        file: base.paths.first().cloned().unwrap_or_default(),
        until: Some(until.to_string()),
        logs: log_snaps,
    };
    let t = format!(
        "{}{}",
        db::DB_PREFIX,
        serde_json::to_string(&r).map_err(|e| HubError::Internal(e.into()))?
    );
    let (actor, ip, base_id, base_short, n_logs) = (
        caller.actor.clone(),
        caller.ip.clone(),
        base.id.clone(),
        base.short_id.clone(),
        logs.len(),
    );
    let until = until.to_string();
    let job = state
        .write(move |tx| {
            let j = store::insert_job(
                tx.conn,
                JobKind::Restore,
                &caller_name(&actor),
                &NewJob {
                    source_id: Some(&repo.source_id),
                    destination_id: Some(&repo.destination_id),
                    repo_id: Some(&repo.id),
                    snapshot_id: Some(&base_id),
                    target: Some(&t),
                },
            )?;
            tx.audit(
                &actor,
                "job.database_point_in_time_requested",
                Some(&base_short),
                Some(&ip),
                serde_json::json!({
                    "job_id": j.id, "connection": conn.name, "until": until,
                    "logs": n_logs, "target": target, "repo_id": repo.id,
                }),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

/// Restore a guest backup (a VM or container snapshot) as a new guest on
/// the host of the agent that made it. The agent refuses an id or name that
/// is already taken, so nothing is overwritten.
pub async fn restore_guest(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
    snapshot_id: &str,
    new_id: &str,
    storage: &str,
    start: bool,
) -> HubResult<JobRow> {
    caller.require(Permission::Restore)?;
    state.backups.restic()?;
    let new_id = new_id.trim().to_string();
    let storage = storage.trim().to_string();
    // Not starting with '-': each platform passes them to a command.
    let ok = |x: &str| {
        x.len() <= 64
            && !x.starts_with('-')
            && x.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    const RULE: &str = "letters, digits, '-' and '_' (up to 64), not starting with '-'";
    if new_id.is_empty() || !ok(&new_id) {
        return Err(HubError::BadRequest(format!(
            "the new guest id or name: {RULE}"
        )));
    }
    if !ok(&storage) {
        return Err(HubError::BadRequest(format!("the storage: {RULE}")));
    }
    let (rid, snap) = (repo_id.to_string(), snapshot_id.to_string());
    let (repo, s, src) = state
        .db
        .call(move |c| {
            let r = store::repo(c, &rid)?.ok_or(HubError::NotFound)?;
            let s = store::snapshot(c, &rid, &snap)?.ok_or(HubError::NotFound)?;
            let src = store::source(c, &r.source_id)?.ok_or(HubError::NotFound)?;
            Ok((r, s, src))
        })
        .await?;
    if s.status == "forgotten" {
        return Err(HubError::Conflict("this snapshot was removed".into()));
    }
    let Some((platform, old_id, kind)) = mb_proto::guest::guest_of(&s.tags) else {
        return Err(HubError::BadRequest(
            "this snapshot is not a virtual machine or container backup".into(),
        ));
    };
    let Some(agent_id) = src.agent_id.clone() else {
        return Err(HubError::BadRequest("the source has no agent".into()));
    };
    if platform == mb_proto::guest::Platform::Proxmox && !new_id.chars().all(|c| c.is_ascii_digit())
    {
        return Err(HubError::BadRequest(
            "a Proxmox guest needs a numeric VMID".into(),
        ));
    }
    destinations::precheck(state, &repo.destination_id, false).await?;
    let g = mb_proto::guest::GuestRestore {
        platform,
        kind,
        new_id: new_id.clone(),
        storage,
        start,
        paths: s.paths.clone(),
        remote: None,
    };
    let t = format!(
        "{}{agent_id}:{}",
        agent::GUEST_PREFIX,
        serde_json::to_string(&g).map_err(|e| HubError::Internal(e.into()))?
    );
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let job = state
        .write(move |tx| {
            let j = store::insert_job(
                tx.conn,
                JobKind::Restore,
                &caller_name(&actor),
                &NewJob {
                    source_id: Some(&repo.source_id),
                    destination_id: Some(&repo.destination_id),
                    repo_id: Some(&repo.id),
                    snapshot_id: Some(&s.id),
                    target: Some(&t),
                },
            )?;
            tx.audit(
                &actor,
                "job.guest_restore_requested",
                Some(&s.short_id),
                Some(&ip),
                serde_json::json!({ "job_id": j.id, "platform": platform, "from": old_id, "new_id": new_id, "repo_id": repo.id }),
            )?;
            Ok(j)
        })
        .await?;
    let _ = state.backups.tx.send(job.id.clone());
    Ok(job)
}

pub async fn cancel_job(state: &Arc<AppState>, caller: &Caller, job_id: &str) -> HubResult<JobRow> {
    caller.require(Permission::RunJobs)?;
    let running = lock(&state.backups.current)
        .as_mut()
        .filter(|c| c.job_id == job_id)
        .map(|c| {
            c.live.stopping = true;
            c.cancel.send_replace(true)
        })
        .is_some();
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), job_id.to_string());
    state
        .write(move |tx| {
            let j = store::job(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if j.state.is_final() {
                return Err(HubError::Conflict(format!("the job already {}", j.state)));
            }
            // A running job is moved to "cancelled" by the worker once restic
            // has stopped; a queued one right now.
            let j = if running {
                j
            } else {
                store::apply_job(tx.conn, &id, JobEvent::Cancel)?
            };
            if running {
                store::log(
                    tx.conn,
                    &id,
                    "info",
                    &format!(
                        "stop asked for by {}: waiting for the current step to stop",
                        actor.name()
                    ),
                )?;
            }
            tx.audit(
                &actor,
                "job.cancel_requested",
                Some(&id),
                Some(&ip),
                serde_json::json!({ "running": running }),
            )?;
            Ok(j)
        })
        .await
}

/// Set a failed, partial or missed backup aside: someone looked at it and
/// it no longer needs attention (owner 2026-12-25). Nothing else changes:
/// the run, its log and error stay, and the next scheduled run goes ahead
/// as usual. Audited; `undo` takes it back.
pub async fn dismiss_job(
    state: &Arc<AppState>,
    caller: &Caller,
    job_id: &str,
    note: Option<String>,
    undo: bool,
) -> HubResult<JobRow> {
    caller.require(Permission::RunJobs)?;
    let note = note
        .map(|n| n.trim().chars().take(500).collect::<String>())
        .filter(|n| !n.is_empty());
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), job_id.to_string());
    state
        .write(move |tx| {
            let j = store::job(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if !matches!(j.state, JobState::Failed | JobState::Partial | JobState::Missed) {
                return Err(HubError::Conflict(format!(
                    "only failed, partial or missed runs can be dismissed; this one is {}",
                    j.state
                )));
            }
            if undo {
                if j.dismissed_at.is_none() {
                    return Ok(j);
                }
                tx.conn.execute(
                    "UPDATE jobs SET dismissed_at = NULL, dismissed_by = NULL, dismiss_note = NULL WHERE id = ?1",
                    [&id],
                )?;
                store::log(tx.conn, &id, "info", &format!("needs attention again ({})", actor.name()))?;
                tx.audit(&actor, "job.undismissed", Some(&id), Some(&ip), serde_json::json!({}))?;
            } else {
                if j.dismissed_at.is_some() {
                    return Ok(j);
                }
                tx.conn.execute(
                    "UPDATE jobs SET dismissed_at = ?2, dismissed_by = ?3, dismiss_note = ?4 WHERE id = ?1",
                    rusqlite::params![id, util::now_str(), actor.name(), note],
                )?;
                store::log(
                    tx.conn,
                    &id,
                    "info",
                    &format!(
                        "dismissed by {}{}",
                        actor.name(),
                        note.as_deref().map(|n| format!(": {n}")).unwrap_or_default()
                    ),
                )?;
                tx.audit(
                    &actor,
                    "job.dismissed",
                    Some(&id),
                    Some(&ip),
                    serde_json::json!({ "state": j.state.as_str(), "note": note }),
                )?;
            }
            store::job(tx.conn, &id)?.ok_or(HubError::NotFound)
        })
        .await
}

/// Coverage and space figures for a disk page.
#[derive(Debug, Clone, Serialize)]
pub struct RepoView {
    #[serde(flatten)]
    pub repo: RepoRow,
    pub source_name: Option<String>,
    pub snapshots: usize,
    pub expired: usize,
    pub subsets_verified: u32,
    pub fully_verified_since: Option<String>,
}

pub fn repo_views(
    c: &rusqlite::Connection,
    repos: Vec<RepoRow>,
) -> rusqlite::Result<Vec<RepoView>> {
    let mut out = Vec::new();
    let ids: Vec<&str> = repos.iter().map(|r| r.id.as_str()).collect();
    let counts = store::snapshot_counts(c, &ids)?;
    for r in repos {
        let (present, expired) = counts.get(&r.id).copied().unwrap_or_default();
        let cov = mb_planner::verify::coverage(&store::passed_subsets(c, &r.id)?);
        out.push(RepoView {
            source_name: store::source(c, &r.source_id)?.map(|s| s.name),
            snapshots: present,
            expired,
            subsets_verified: cov.verified,
            fully_verified_since: cov.all_read_since.map(util::rfc3339),
            repo: r,
        });
    }
    Ok(out)
}
