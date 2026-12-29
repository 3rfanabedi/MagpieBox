//! Disk tools on a USB disk's page (owner 2026-11-21): the drive's own
//! SMART self-test, a read-only surface scan, a filesystem check or repair,
//! and an erase test that writes and reads back every sector and then
//! formats the disk again under the same name.
//!
//! The work runs in the disk helper (`mb-diskd`, or the hub itself as
//! root); the hub starts it, polls it every few seconds while it runs and
//! records the result in the disk's history, the audit log and an event.
//! While a check runs the disk is not available for backups (jobs wait as
//! for a disk that is away, no plug-in request is made) and cannot be
//! ejected. The filesystem check and the erase test unmount the disk; it
//! is identified and mounted again afterwards, as if plugged in.

use std::{collections::HashMap, sync::Arc, time::Duration};

use mb_core::{auth::Permission, events::EventType};
use mb_disk::{
    Filesystem, FormatOptions,
    checks::{Check, CheckState, CheckStatus},
    smart,
};
use serde::{Deserialize, Serialize};

use super::{AttachStatus, catalog, identity_file};
use crate::{
    audit::Actor,
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
};

/// How often a running check is asked for its progress.
const POLL: Duration = Duration::from_secs(2);
/// Failed status reads in a row before the check is given up.
const POLL_FAILURES: u32 = 30;

/// A check the hub is following.
#[derive(Debug, Clone)]
pub struct Running {
    pub devnode: String,
    pub name: String,
    pub check: Check,
    pub by: String,
    pub started_at: String,
    pub last: Option<CheckStatus>,
}

/// `POST /api/v1/disks/{id}/checks`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum Start {
    /// The drive tests itself (short: minutes; long: hours). Backups go on.
    SelfTest {
        #[serde(default)]
        long: bool,
    },
    SurfaceScan,
    /// A read-only sample in a minute or two; also on new and foreign
    /// disks, before they are formatted (owner 2026-12-25).
    QuickScan,
    /// `repair` needs `confirm: "repair"`.
    FilesystemCheck {
        #[serde(default)]
        repair: bool,
        #[serde(default)]
        confirm: Option<String>,
    },
    /// Needs `confirm: "erase <name>"`.
    EraseTest {
        confirm: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct RunView {
    pub check: Check,
    pub name: &'static str,
    pub by: String,
    pub started_at: String,
    pub status: Option<CheckStatus>,
    /// Over all passes, 0..1.
    pub percent: Option<f64>,
    pub bytes_per_second: Option<u64>,
    pub seconds_remaining: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChecksView {
    pub plugged: bool,
    pub running: Option<RunView>,
    /// The drive's self-test: running or the last result (read now).
    pub self_test: Option<smart::SelfTest>,
    /// Backup jobs whose newest backup is only on this disk: the erase
    /// test is refused until they have a copy elsewhere.
    pub only_copy: Vec<String>,
    /// Checks and self-tests from the disk's history, newest first.
    pub history: Vec<catalog::DiskEventRow>,
}

fn run_view(r: &Running) -> RunView {
    let (mut percent, mut speed, mut left) = (None, None, None);
    if let Some(s) = &r.last
        && s.total_bytes > 0
        && !matches!(r.check, Check::Filesystem { .. })
    {
        let all = s.total_bytes * u64::from(s.passes.max(1));
        let done = s.total_bytes * u64::from(s.pass.saturating_sub(1)) + s.bytes_done;
        percent = Some((done as f64 / all as f64).clamp(0.0, 1.0));
        if s.seconds_elapsed >= 5 && done > 0 {
            let v = done / s.seconds_elapsed;
            speed = Some(v);
            left = all.saturating_sub(done).checked_div(v);
        }
    }
    RunView {
        check: r.check.clone(),
        name: r.check.name(),
        by: r.by.clone(),
        started_at: r.started_at.clone(),
        status: r.last.clone(),
        percent,
        bytes_per_second: speed,
        seconds_remaining: left,
    }
}

/// Disks with a check running: disk id → what runs.
pub async fn checking(state: &Arc<AppState>) -> HashMap<String, &'static str> {
    state
        .disks
        .checks
        .lock()
        .await
        .iter()
        .map(|(id, r)| (id.clone(), r.check.name()))
        .collect()
}

pub(crate) async fn running_on(state: &Arc<AppState>, disk_id: &str) -> Option<&'static str> {
    state
        .disks
        .checks
        .lock()
        .await
        .get(disk_id)
        .map(|r| r.check.name())
}

/// How long a passed quick scan lets a new disk be formatted.
pub const SCAN_VALID: Duration = Duration::from_secs(24 * 3600);

/// The newest finished read scan (quick or surface) of a disk: when, and
/// how it ended (`passed`, `found_problems`, `failed`, `stopped`).
pub(crate) fn last_read_scan(
    c: &rusqlite::Connection,
    disk_id: &str,
) -> rusqlite::Result<Option<(String, String, Option<String>)>> {
    Ok(catalog::history(c, disk_id, 500)?
        .into_iter()
        .find(|e| {
            e.kind == "check_finished"
                && matches!(
                    e.json["check"]["kind"].as_str(),
                    Some("quick_scan" | "surface_scan")
                )
        })
        .map(|e| {
            (
                e.at,
                e.json["state"].as_str().unwrap_or("").to_string(),
                e.json["summary"].as_str().map(str::to_string),
            )
        }))
}

/// Whether a new or foreign disk may be formatted now: a quick (or full
/// surface) scan passed within [`SCAN_VALID`] and SMART does not say the
/// drive is failing (owner 2026-12-25). `Err` says what to do.
pub(crate) fn may_format(
    c: &rusqlite::Connection,
    disk_id: &str,
    health: &str,
    name: &str,
) -> HubResult<()> {
    if health == "failing" {
        return Err(HubError::Conflict(format!(
            "SMART says {name} is failing: do not use it for backups"
        )));
    }
    match last_read_scan(c, disk_id)? {
        None => Err(HubError::Conflict(format!(
            "check {name} first: run the quick scan (a minute or two, it only reads) before formatting"
        ))),
        Some((_, st, why)) if st != "passed" => Err(HubError::Conflict(format!(
            "the last scan of {name} did not pass ({}): {}",
            st.replace('_', " "),
            why.unwrap_or_else(|| "run it again, or use another disk".into())
        ))),
        Some((at, _, _)) => {
            let fresh = util::parse_rfc3339(&at).is_some_and(|t| {
                util::now() - t < time::Duration::seconds(SCAN_VALID.as_secs() as i64)
            });
            if fresh {
                Ok(())
            } else {
                Err(HubError::Conflict(format!(
                    "the last quick scan of {name} is more than a day old: run it again before formatting"
                )))
            }
        }
    }
}

/// The newest backup of a job that is only on this disk: its name. Copies
/// on other in-service storage that are at least as new count.
pub(crate) fn only_copy(c: &rusqlite::Connection, disk_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT COALESCE(s.name, r.source_id) FROM repositories r LEFT JOIN sources s ON s.id = r.source_id
          WHERE r.destination_id = ?1
            AND EXISTS (SELECT 1 FROM snapshots n WHERE n.repo_id = r.id AND n.status != 'forgotten')
            AND NOT EXISTS (
                SELECT 1 FROM repositories o JOIN destinations d ON d.id = o.destination_id
                 WHERE o.source_id = r.source_id AND o.destination_id != r.destination_id
                   AND d.state NOT IN ('retired', 'lost', 'quarantine')
                   AND o.last_backup_at IS NOT NULL
                   AND o.last_backup_at >= COALESCE(r.last_backup_at, ''))
          ORDER BY 1",
    )?;
    let rows = st.query_map([disk_id], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// The erase test removes everything on the disk: its backups are gone
/// from the catalog (the jobs and their history stay; the next backup to
/// the disk starts a new repository).
fn forget_backups_on(c: &rusqlite::Connection, disk_id: &str) -> rusqlite::Result<usize> {
    let now = util::now_str();
    let n = c.execute(
        "UPDATE snapshots SET status = 'forgotten', forgotten_at = ?2
          WHERE status != 'forgotten'
            AND repo_id IN (SELECT id FROM repositories WHERE destination_id = ?1)",
        rusqlite::params![disk_id, now],
    )?;
    c.execute(
        "UPDATE repositories SET last_backup_at = NULL, last_verify_subset = NULL,
                last_verify_at = NULL, last_verify_ok = NULL WHERE destination_id = ?1",
        [disk_id],
    )?;
    let repos: Vec<String> = {
        let mut st = c.prepare("SELECT id FROM repositories WHERE destination_id = ?1")?;
        let rows = st.query_map([disk_id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for r in &repos {
        crate::index::prune(c, r)?;
    }
    c.execute(
        "DELETE FROM hub_backups WHERE place_kind = 'destination' AND place_id = ?1",
        [disk_id],
    )?;
    Ok(n)
}

pub async fn view(state: &Arc<AppState>, disk_id: &str, read_smart: bool) -> HubResult<ChecksView> {
    let id = disk_id.to_string();
    let (disk, history, only) = state
        .db
        .call(move |c| {
            let d = catalog::get(c, &id)?.ok_or(HubError::NotFound)?;
            let h: Vec<catalog::DiskEventRow> = catalog::history(c, &id, 200)?
                .into_iter()
                .filter(|e| e.kind.starts_with("check") || e.kind.starts_with("self_test"))
                .take(20)
                .collect();
            Ok((d, h, only_copy(c, &id)?))
        })
        .await?;
    if disk.is_online() {
        return Err(HubError::BadRequest("disk tools are for USB disks".into()));
    }
    let attached = state.disks.find_by_disk(disk_id).await;
    let running = state.disks.checks.lock().await.get(disk_id).map(run_view);
    let self_test = match (&attached, read_smart) {
        (Some(a), true) => state
            .disks
            .backend
            .smart(&a.device.devnode, disk.smart_device_type.as_deref())
            .await
            .ok()
            .and_then(|r| r.self_test),
        _ => None,
    };
    Ok(ChecksView {
        plugged: attached.is_some(),
        running,
        self_test,
        only_copy: only,
        history,
    })
}

pub async fn start(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    req: Start,
) -> HubResult<ChecksView> {
    caller.require(Permission::ManageDisks)?;
    if crate::upgrade::held() {
        return Err(HubError::Conflict(crate::upgrade::HELD_MESSAGE.into()));
    }
    let id = disk_id.to_string();
    let disk = state
        .db
        .call(move |c| Ok(catalog::get(c, &id)?))
        .await?
        .ok_or(HubError::NotFound)?;
    let quick = matches!(req, Start::QuickScan);
    if disk.is_online() || (disk.seq_number.is_none() && !quick) {
        return Err(HubError::BadRequest(
            "disk tools are for registered USB disks".into(),
        ));
    }
    let name = disk.display();
    let a =
        state.disks.find_by_disk(disk_id).await.ok_or_else(|| {
            HubError::Conflict(format!("{name} is not plugged in: plug it in first"))
        })?;
    let new_disk = matches!(
        a.status,
        AttachStatus::New { .. } | AttachStatus::Foreign { .. }
    );
    if !(matches!(
        a.status,
        AttachStatus::Ready { .. }
            | AttachStatus::HardwareChanged { .. }
            | AttachStatus::Quarantined { .. }
    ) || (quick && new_disk))
    {
        return Err(HubError::Conflict(format!(
            "{name} is not ready for a check (status {})",
            a.status.name()
        )));
    }
    if let Some(what) = running_on(state, disk_id).await {
        return Err(HubError::Conflict(format!(
            "a {what} is already running on {name}"
        )));
    }
    if crate::backup::disk_busy(state, disk_id).await? {
        return Err(HubError::Conflict(format!(
            "a job is using {name}; wait for it to finish or stop it first"
        )));
    }
    if disk.is_folder_disk()
        && matches!(req, Start::FilesystemCheck { .. } | Start::EraseTest { .. })
    {
        return Err(HubError::BadRequest(format!(
            "{name} is your own disk with a MagpieBox folder: MagpieBox never erases or repairs it. \
             Check its filesystem with your computer's own tools (chkdsk on Windows, fsck on Linux)."
        )));
    }
    let devnode = a.device.devnode.clone();
    let check = match &req {
        Start::SelfTest { long } => {
            state
                .disks
                .backend
                .self_test(&devnode, disk.smart_device_type.as_deref(), *long)
                .await
                .map_err(|e| {
                    HubError::Conflict(format!("the drive did not start its self-test: {e}"))
                })?;
            let (id, actor, ip, long) = (
                disk_id.to_string(),
                caller.actor.clone(),
                caller.ip.clone(),
                *long,
            );
            let n = name.clone();
            state
                .write(move |tx| {
                    let kind = if long { "long" } else { "short" };
                    catalog::record(
                        tx.conn,
                        &id,
                        "self_test_started",
                        serde_json::json!({ "kind": kind, "by": actor.name() }),
                    )?;
                    tx.audit(
                        &actor,
                        "disk.self_test_started",
                        Some(&n),
                        Some(&ip),
                        serde_json::json!({ "kind": kind }),
                    )?;
                    Ok(())
                })
                .await?;
            return view(state, disk_id, true).await;
        }
        Start::SurfaceScan => Check::SurfaceScan,
        Start::QuickScan => Check::QuickScan,
        Start::FilesystemCheck { repair, confirm } => {
            if *repair && confirm.as_deref().map(str::trim) != Some("repair") {
                return Err(HubError::BadRequest(
                    "type repair to confirm the repair".into(),
                ));
            }
            let part = a
                .device
                .magpiebox_partition()
                .map(|p| p.devnode.clone())
                .ok_or_else(|| HubError::Conflict(format!("{name} has no MagpieBox partition")))?;
            let filesystem = disk
                .filesystem
                .as_deref()
                .and_then(Filesystem::parse)
                .ok_or_else(|| HubError::Conflict(format!("{name}: unknown filesystem")))?;
            Check::Filesystem {
                part,
                filesystem,
                repair: *repair,
            }
        }
        Start::EraseTest { confirm } => {
            let want = format!("erase {name}");
            if confirm.trim() != want {
                return Err(HubError::BadRequest(format!("type {want} to confirm")));
            }
            let id = disk_id.to_string();
            let only = state.db.call(move |c| Ok(only_copy(c, &id)?)).await?;
            if !only.is_empty() {
                return Err(HubError::Conflict(format!(
                    "the newest backup of {} is only on {name}: back these jobs up to other storage \
                     first (or use Move backups and retire)",
                    only.join(", ")
                )));
            }
            let id = disk_id.to_string();
            if let Some(who) = state
                .db
                .call(move |c| Ok(crate::peers::keeping_backups(c, &id)?))
                .await?
            {
                return Err(HubError::Conflict(format!(
                    "linked hubs keep backups on {name}: {who}. Stop sharing it with them first (Sites page)"
                )));
            }
            Check::EraseTest
        }
    };

    // The filesystem check and the erase test need the disk unmounted.
    let _guard = state.disks.op.lock().await;
    let unmount = !check.read_only();
    if unmount && let Some(dir) = &a.mount_dir {
        state
            .disks
            .backend
            .unmount(dir)
            .await
            .map_err(|e| HubError::Conflict(format!("{name} could not be unmounted: {e}")))?;
        let mut entry = a.clone();
        entry.mount_dir = None;
        state.disks.set(entry).await;
    }
    let first = match state
        .disks
        .backend
        .check_start(&devnode, check.clone())
        .await
    {
        Ok(s) => s,
        Err(e) => {
            drop(_guard);
            if unmount {
                // Mount it again as if plugged in.
                state.disks.forget_attached(&a.device.name).await;
                state.disks.kick.notify_one();
            }
            return Err(HubError::Conflict(format!(
                "the {} could not start: {e}",
                check.name()
            )));
        }
    };
    let (id, actor, ip, n, chk) = (
        disk_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
        name.clone(),
        check.clone(),
    );
    state
        .write(move |tx| {
            if chk == Check::EraseTest {
                // From the first written sector on, its backups are gone.
                forget_backups_on(tx.conn, &id)?;
            }
            catalog::record(
                tx.conn,
                &id,
                "check_started",
                serde_json::json!({ "check": chk, "name": chk.name(), "by": actor.name() }),
            )?;
            tx.audit(
                &actor,
                "disk.check_started",
                Some(&n),
                Some(&ip),
                serde_json::json!({ "check": chk }),
            )?;
            Ok(())
        })
        .await?;
    state.disks.checks.lock().await.insert(
        disk_id.to_string(),
        Running {
            devnode,
            name,
            check,
            by: caller.actor.name(),
            started_at: util::now_str(),
            last: Some(first),
        },
    );
    drop(_guard);
    let (st, id) = (state.clone(), disk_id.to_string());
    tokio::spawn(async move { follow(st, id).await });
    view(state, disk_id, false).await
}

pub async fn stop(state: &Arc<AppState>, caller: &Caller, disk_id: &str) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let r = state
        .disks
        .checks
        .lock()
        .await
        .get(disk_id)
        .cloned()
        .ok_or_else(|| HubError::Conflict("no check is running on this disk".into()))?;
    state
        .disks
        .backend
        .check_stop(&r.devnode)
        .await
        .map_err(|e| HubError::Conflict(e.to_string()))?;
    let (id, actor, ip, n) = (
        disk_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
        r.name.clone(),
    );
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "disk.check_stop_requested",
                Some(&n),
                Some(&ip),
                serde_json::json!({ "disk_id": id }),
            )?;
            Ok(())
        })
        .await
}

/// Follow a running check until it ends, then record it.
async fn follow(state: Arc<AppState>, disk_id: String) {
    let mut failures = 0u32;
    loop {
        tokio::time::sleep(POLL).await;
        let Some(devnode) = state
            .disks
            .checks
            .lock()
            .await
            .get(&disk_id)
            .map(|r| r.devnode.clone())
        else {
            return;
        };
        let status = match state.disks.backend.check_status(&devnode).await {
            Ok(Some(s)) => {
                failures = 0;
                s
            }
            Ok(None) | Err(_) => {
                failures += 1;
                if failures < POLL_FAILURES {
                    continue;
                }
                let r = state.disks.checks.lock().await.get(&disk_id).cloned();
                let mut s = r
                    .as_ref()
                    .and_then(|r| r.last.clone())
                    .unwrap_or_else(|| CheckStatus::new(Check::SurfaceScan, 0, 512));
                s.state = CheckState::Failed;
                s.message = Some(
                    "the disk helper stopped answering about the check (was the disk unplugged?)"
                        .into(),
                );
                s
            }
        };
        let done = status.state != CheckState::Running;
        if let Some(r) = state.disks.checks.lock().await.get_mut(&disk_id) {
            r.last = Some(status.clone());
        }
        if done {
            finish(&state, &disk_id, status).await;
            return;
        }
    }
}

async fn finish(state: &Arc<AppState>, disk_id: &str, status: CheckStatus) {
    let Some(run) = state.disks.checks.lock().await.get(disk_id).cloned() else {
        return;
    };
    let name = run.name.clone();
    let summary = summary(&run.check, &status);
    // The erase test leaves the disk blank: it gets its filesystem and
    // identity back under the same name, whatever the result.
    let mut reformat_error = None;
    if run.check == Check::EraseTest
        && let Err(e) = reformat(state, disk_id, &run.devnode).await
    {
        reformat_error = Some(e);
    }
    let failing = run.check == Check::EraseTest && status.state == CheckState::FoundProblems;
    let (id, st, chk, sum, rerr) = (
        disk_id.to_string(),
        status.clone(),
        run.check.clone(),
        summary.clone(),
        reformat_error.clone(),
    );
    let n = name.clone();
    let res = state
        .write(move |tx| {
            let mut json = serde_json::json!({
                "check": chk,
                "name": chk.name(),
                "state": st.state,
                "bad_count": st.bad_count,
                "bad_sectors": st.bad_sectors.iter().take(100).collect::<Vec<_>>(),
                "sector_size": st.sector_size,
                "seconds": st.seconds_elapsed,
                "message": st.message,
                "summary": sum,
                "output": st.output,
            });
            if let Some(e) = &rerr {
                json["reformat_error"] = serde_json::json!(e);
            }
            catalog::record(tx.conn, &id, "check_finished", json)?;
            tx.audit(
                &Actor::System,
                "disk.check_finished",
                Some(&n),
                None,
                serde_json::json!({ "check": chk.name(), "state": st.state, "bad_count": st.bad_count }),
            )?;
            let severity = match (st.state, &rerr) {
                (_, Some(_)) | (CheckState::FoundProblems | CheckState::Failed, _) => mb_core::events::Severity::Warning,
                _ => mb_core::events::Severity::Info,
            };
            let body = match &rerr {
                Some(e) => format!("{sum} Formatting it again failed: {e}. Approve and format it again from its page."),
                None => sum.clone(),
            };
            tx.emit(
                NewEvent::new(EventType::DiskCheckFinished, format!("{n}: {} {}", chk.name(), state_word(st.state)), body)
                    .with_severity(severity)
                    .with_payload(serde_json::json!({ "disk_id": id })),
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record the disk check");
    }
    state.disks.checks.lock().await.remove(disk_id);
    if failing {
        super::quarantine(
            state,
            disk_id,
            &format!(
                "the erase test found {} sectors that cannot be written and read back",
                status.bad_count
            ),
        )
        .await;
    }
    match run.check {
        // The disk stayed mounted: a fresh SMART reading (a scan that hit
        // bad sectors makes the drive count them).
        Check::SurfaceScan | Check::QuickScan => super::refresh_smart(state, disk_id).await,
        // Unmounted: identify and mount it again, as if plugged in.
        _ => {
            if let Some(a) = state.disks.find_by_disk(disk_id).await {
                state.disks.forget_attached(&a.device.name).await;
            }
            state.disks.kick.notify_one();
        }
    }
}

fn state_word(s: CheckState) -> &'static str {
    match s {
        CheckState::Running => "running",
        CheckState::Passed => "passed",
        CheckState::Repaired => "repaired the filesystem",
        CheckState::FoundProblems => "found problems",
        CheckState::Failed => "failed",
        CheckState::Stopped => "stopped",
    }
}

fn summary(check: &Check, s: &CheckStatus) -> String {
    let n = s.bad_count;
    let sectors = |n: u64| format!("{n} sector{}", if n == 1 { "" } else { "s" });
    match (check, s.state) {
        (Check::SurfaceScan, CheckState::Passed) => "Every sector could be read.".into(),
        (Check::QuickScan, CheckState::Passed) => format!(
            "The sample ({}) could be read without errors. The disk can be formatted.",
            super::label::human_size(s.total_bytes)
        ),
        (Check::QuickScan, CheckState::FoundProblems) => format!(
            "{} Do not use this disk for backups; the full surface scan shows how much of it is affected.",
            s.message
                .as_deref()
                .unwrap_or("The sample could not be read without errors.")
        ),
        (Check::SurfaceScan, CheckState::FoundProblems) => format!(
            "{} could not be read. Check the backups on the disk; the erase test makes the drive rewrite or \
             replace them (after its backups have a copy elsewhere). If the number grows, retire the disk.",
            sectors(n)
        ),
        (Check::EraseTest, CheckState::Passed) => {
            "Every sector was written and read back. The disk was formatted again and is empty."
                .into()
        }
        (Check::EraseTest, CheckState::FoundProblems) => format!(
            "{} could not be written and read back: the disk is quarantined. Retire it.",
            sectors(n)
        ),
        (Check::EraseTest, _) => format!(
            "The erase test did not finish ({}). The disk was formatted again and is empty.",
            s.message.as_deref().unwrap_or("stopped")
        ),
        (Check::Filesystem { repair: false, .. }, CheckState::Passed) => {
            "The filesystem has no errors.".into()
        }
        (Check::Filesystem { repair: true, .. }, CheckState::Passed) => {
            "The filesystem had no errors to fix.".into()
        }
        (Check::Filesystem { .. }, CheckState::Repaired) => {
            "Errors were found and fixed. A check of the backups on the disk runs next.".into()
        }
        (_, CheckState::Stopped) => "Stopped before the end.".into(),
        (_, _) => s
            .message
            .clone()
            .unwrap_or_else(|| "The check did not finish.".into()),
    }
}

/// Give an erased disk its filesystem, identity file and catalog file back
/// under the same name and id (a new filesystem UUID).
async fn reformat(state: &Arc<AppState>, disk_id: &str, devnode: &str) -> Result<(), String> {
    let _guard = state.disks.op.lock().await;
    let id = disk_id.to_string();
    let d = state
        .db
        .call(move |c| Ok(catalog::get(c, &id)?))
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the disk is no longer in the catalog")?;
    let (Some(seq), Some(name)) = (d.seq_number, d.name.clone()) else {
        return Err("the disk is not registered".into());
    };
    let fs = d
        .filesystem
        .as_deref()
        .and_then(Filesystem::parse)
        .unwrap_or(Filesystem::Ext4);
    let fs_uuid = uuid::Uuid::new_v4().to_string();
    let key = super::signing_key(state).map_err(|e| e.to_string())?;
    let backend = state.disks.backend.clone();
    let dir = state.disks.mount_root.join(disk_id);
    let opts = FormatOptions {
        filesystem: fs,
        label: name.clone(),
        fs_uuid: fs_uuid.clone(),
    };
    let part = backend
        .format(devnode, &opts)
        .await
        .map_err(|e| e.to_string())?;
    backend
        .mount(&part, &dir, fs, false)
        .await
        .map_err(|e| e.to_string())?;
    let written = async {
        let payload = identity_file::Payload {
            disk_id: disk_id.to_string(),
            seq_number: seq,
            name: name.clone(),
            site_id: state.site_id.clone(),
            fs_uuid: fs_uuid.clone(),
            serial: d.serial.clone(),
            wwn: d.wwn.clone(),
            model: d.model.clone(),
            size_bytes: d.size_bytes,
            created_at: util::now_str(),
        };
        let bytes = identity_file::encode(&payload, &key).map_err(|e| e.to_string())?;
        backend
            .write_file(&dir, mb_disk::IDENTITY_FILE, &bytes)
            .await
            .map_err(|e| e.to_string())?;
        let catalog_export = serde_json::json!({
            "format": "magpiebox-catalog/1",
            "exported_at": util::now_str(),
            "site": { "id": state.site_id, "name": state.site_name() },
            "disk": payload,
            "repositories": [],
            "restore": "Repositories on this disk are plain restic repositories under magpiebox/repos/. \
                        The Recovery Kit holds their passwords.",
        });
        backend
            .write_file(
                &dir,
                mb_disk::CATALOG_FILE,
                &serde_json::to_vec_pretty(&catalog_export).unwrap_or_default(),
            )
            .await
            .map_err(|e| e.to_string())
    }
    .await;
    let _ = backend.unmount(&dir).await;
    written?;
    let (id, n, f, u) = (disk_id.to_string(), name, fs.as_str().to_string(), fs_uuid);
    state
        .write(move |tx| {
            catalog::set_registration(
                tx.conn,
                &id,
                &catalog::Registration {
                    seq,
                    name: &n,
                    filesystem: &f,
                    fs_uuid: &u,
                },
            )?;
            catalog::record(
                tx.conn,
                &id,
                "reformatted",
                serde_json::json!({ "after": "erase test" }),
            )?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())
}

/// After a hub restart: a check that the helper still runs on a plugged-in
/// disk is followed again.
pub async fn adopt(state: &Arc<AppState>, disk_id: &str, devnode: &str) {
    if state.disks.checks.lock().await.contains_key(disk_id) {
        return;
    }
    if let Ok(Some(s)) = state.disks.backend.check_status(devnode).await
        && s.state == CheckState::Running
    {
        let id = disk_id.to_string();
        let name = state
            .db
            .call(move |c| Ok(catalog::get(c, &id)?))
            .await
            .ok()
            .flatten()
            .map(|d| d.display())
            .unwrap_or_else(|| disk_id.to_string());
        state.disks.checks.lock().await.insert(
            disk_id.to_string(),
            Running {
                devnode: devnode.to_string(),
                name,
                check: s.check.clone(),
                by: "(before the hub restarted)".into(),
                started_at: util::now_str(),
                last: Some(s),
            },
        );
        let (st, id) = (state.clone(), disk_id.to_string());
        tokio::spawn(async move { follow(st, id).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_both_passes_of_the_erase_test() {
        let mut s = CheckStatus::new(Check::EraseTest, 1000, 512);
        s.pass = 2;
        s.bytes_done = 500;
        s.seconds_elapsed = 150;
        let r = Running {
            devnode: "/dev/sdz".into(),
            name: "MBX-01".into(),
            check: Check::EraseTest,
            by: "admin".into(),
            started_at: "t".into(),
            last: Some(s),
        };
        let v = run_view(&r);
        assert_eq!(v.percent, Some(0.75));
        assert_eq!(v.bytes_per_second, Some(10));
        assert_eq!(v.seconds_remaining, Some(50));
    }
}
