//! Restore drills (Phase 8): read a sample of a copy back and compare it.
//! Off by default, turned on per backup job (owner, 2026-11-03).
//!
//! A drill picks up to `files` files of the copy's newest snapshot at
//! random from the file-name index, within `max_bytes` (a file bigger than
//! what is left is read in part), and reads each back with `restic dump`
//! into a SHA-256: nothing is written to the hub's disk, and restic
//! authenticates every block it decrypts, so damage is an error. Each file
//! read whole must have its size in the snapshot; where the hub reads the
//! source itself and the file there is unchanged (same size and mtime),
//! its SHA-256 must match the source's too. Damage quarantines the
//! destination, as a failed verification does; any failure raises
//! `drill.failed` (critical). The scheduler queues due drills whenever the
//! copy can be read (shelf disks: when plugged in).

use mb_core::{events::EventType, job::JobEvent};
use mb_restic::{Repo, Restic};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use super::{Ctx, Done, Run, Stop, store};
use crate::{error::HubError, events::NewEvent, util};

/// What a job's drills do (`sources.drill`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillSettings {
    /// A drill per copy at least this often.
    #[serde(default = "every")]
    pub every_days: u32,
    /// Files read back per drill.
    #[serde(default = "files")]
    pub files: u32,
    /// Bytes read back per drill, at most.
    #[serde(default = "max_bytes")]
    pub max_bytes: u64,
}

fn every() -> u32 {
    30
}
fn files() -> u32 {
    20
}
fn max_bytes() -> u64 {
    1 << 30
}

impl Default for DrillSettings {
    fn default() -> Self {
        DrillSettings {
            every_days: every(),
            files: files(),
            max_bytes: max_bytes(),
        }
    }
}

impl DrillSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=365).contains(&self.every_days) {
            return Err("drill every 1 to 365 days".into());
        }
        if !(1..=500).contains(&self.files) {
            return Err("read back 1 to 500 files per drill".into());
        }
        if !(1 << 20..=1 << 40).contains(&self.max_bytes) {
            return Err("read back 1 MiB to 1 TiB per drill".into());
        }
        Ok(())
    }
}

/// One file to read back.
#[derive(Debug, Clone)]
struct Pick {
    path: String,
    size: u64,
    mtime: i64,
}

/// A random sample of the files of the snapshot at `time` in the index.
fn sample(
    c: &Connection,
    repo_id: &str,
    time: i64,
    s: &DrillSettings,
) -> rusqlite::Result<Vec<Pick>> {
    let mut st = c.prepare(
        "SELECT n.id, v.size, v.mtime FROM file_versions v
           JOIN file_repos fr ON fr.id = v.repo JOIN file_names n ON n.id = v.name
         WHERE fr.repo_id = ?1 AND n.kind = 0 AND v.size > 0
           AND v.first_seen <= ?2 AND v.last_seen >= ?2
         ORDER BY random() LIMIT ?3",
    )?;
    let rows: Vec<(i64, i64, i64)> = st
        .query_map(params![repo_id, time, i64::from(s.files) * 4], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut picks = Vec::new();
    let mut budget = s.max_bytes;
    let mut cache = std::collections::HashMap::new();
    for (id, size, mtime) in rows {
        if picks.len() as u32 >= s.files || budget == 0 {
            break;
        }
        let size = u64::try_from(size).unwrap_or(0);
        // Whole files first; one bigger than what is left is read in part.
        if size > budget && !picks.is_empty() {
            continue;
        }
        budget = budget.saturating_sub(size);
        picks.push(Pick {
            path: crate::index::path_of(c, id, &mut cache)?,
            size,
            mtime,
        });
    }
    Ok(picks)
}

/// What reading one file back gave.
struct Read {
    bytes: u64,
    sha256: [u8; 32],
    whole: bool,
}

/// `restic dump` of one file into a SHA-256, at most `limit` bytes.
async fn read_back(
    restic: &Restic,
    repo: &Repo,
    snap: &str,
    path: &str,
    limit: u64,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Read, Stop> {
    let mut cmd = restic
        .dump_command(repo, snap, path)
        .map_err(|e| Stop::Failed(e.to_string()))?;
    let mut child = cmd
        .spawn()
        .map_err(|e| Stop::Failed(format!("could not run restic: {e}")))?;
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| Stop::Failed("no output".into()))?;
    let mut err = child
        .stderr
        .take()
        .ok_or_else(|| Stop::Failed("no output".into()))?;
    let errors = tokio::spawn(async move {
        let mut s = String::new();
        let _ = (&mut err).take(16 * 1024).read_to_string(&mut s).await;
        s
    });
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut bytes = 0u64;
    let deadline = tokio::time::Instant::now() + restic.timeouts.restore;
    loop {
        let n = tokio::select! {
            r = out.read(&mut buf) => r.map_err(|e| Stop::Failed(format!("reading {path}: {e}")))?,
            _ = cancel.changed() => return Err(Stop::Cancelled),
            () = tokio::time::sleep_until(deadline) => return Err(Stop::Failed(format!("reading {path} back took too long"))),
        };
        if n == 0 {
            break;
        }
        let room = usize::try_from(limit - bytes).unwrap_or(usize::MAX);
        if n > room {
            // Past what this drill may read: the rest is not read.
            h.update(&buf[..room]);
            bytes += room as u64;
            let _ = child.start_kill();
            let _ = child.wait().await;
            errors.abort();
            return Ok(Read {
                bytes,
                sha256: h.finalize().into(),
                whole: false,
            });
        }
        h.update(&buf[..n]);
        bytes += n as u64;
    }
    let status = child
        .wait()
        .await
        .map_err(|e| Stop::Failed(format!("restic: {e}")))?;
    let said = errors.await.unwrap_or_default();
    if !status.success() {
        let line = said
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("restic dump failed");
        // restic prints its fatal error as JSON with --json: its message.
        let why = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| line.to_string());
        let why = why.trim_start_matches("Fatal: ").to_string();
        let damaged = [
            "ciphertext verification failed",
            "does not match",
            "corrupt",
            "invalid data",
            "unexpected EOF",
        ]
        .iter()
        .any(|w| said.contains(w));
        return Err(if damaged {
            Stop::Damaged(format!("{path} could not be read back: {why}"))
        } else {
            Stop::Failed(format!("{path} could not be read back: {why}"))
        });
    }
    Ok(Read {
        bytes,
        sha256: h.finalize().into(),
        whole: true,
    })
}

fn sha256_file(path: &std::path::Path) -> std::io::Result<[u8; 32]> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// The file on the source, if the hub reads it itself and it is unchanged
/// since the snapshot (same size and modification time).
fn source_file(p: &Pick) -> Option<std::path::PathBuf> {
    let f = std::path::PathBuf::from(&p.path);
    let m = std::fs::symlink_metadata(&f).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    (m.is_file() && m.len() == p.size && i64::try_from(mtime).ok() == Some(p.mtime)).then_some(f)
}

pub(super) async fn run(ctx: &Ctx) -> Run {
    let repo_id = ctx
        .job
        .repo_id
        .clone()
        .ok_or_else(|| Stop::Failed("the drill names no copy".into()))?;
    let rid = repo_id.clone();
    let repo = ctx
        .state
        .db
        .call(move |c| store::repo(c, &rid)?.ok_or(HubError::NotFound))
        .await?;
    let sid = repo.source_id.clone();
    let source = ctx
        .state
        .db
        .call(move |c| store::source(c, &sid)?.ok_or(HubError::NotFound))
        .await?;
    let settings: DrillSettings = ctx
        .state
        .db
        .call({
            let sid = source.id.clone();
            move |c| {
                Ok(
                    c.query_row("SELECT drill FROM sources WHERE id = ?1", [&sid], |r| {
                        r.get::<_, Option<String>>(0)
                    })?,
                )
            }
        })
        .await?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    let base = ctx.password(&repo.source_id).await?;
    let at = super::locate(ctx, &repo.destination_id, false).await?;
    let restic_repo = at.repo(&base, &repo.rel_path);
    ctx.job_event(JobEvent::Start).await?;
    let r = drill_on(ctx, &repo, &source, &settings, &restic_repo).await;
    at.close(&ctx.state).await;
    if let Err(e) = &r {
        let why = match e {
            Stop::Failed(m) | Stop::Damaged(m) => m.clone(),
            Stop::Cancelled => return r,
        };
        let (name, sid, rid) = (source.name.clone(), source.id.clone(), repo.id.clone());
        let _ = ctx
            .state
            .write(move |tx| {
                tx.emit(
                    NewEvent::new(
                        EventType::DrillFailed,
                        format!("Restore drill of {name} failed"),
                        format!("{why}. A backup that cannot be read back is not a backup: find the cause before relying on this copy."),
                    )
                    .with_payload(serde_json::json!({ "source_id": sid, "repo_id": rid })),
                )?;
                Ok(())
            })
            .await;
    }
    r
}

async fn drill_on(
    ctx: &Ctx,
    repo: &store::RepoRow,
    source: &store::SourceRow,
    s: &DrillSettings,
    restic_repo: &Repo,
) -> Run {
    // The newest snapshot, indexed (the drill samples from the index).
    let rid = repo.id.clone();
    let newest: Option<(String, String)> = ctx
        .state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT id, time FROM snapshots WHERE repo_id = ?1 AND status = 'present'
                 ORDER BY time DESC LIMIT 1",
                [&rid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok())
        })
        .await?;
    let Some((snap, time)) = newest else {
        return Err(Stop::Failed("the copy has no snapshot to read back".into()));
    };
    if let Err(e) = crate::index::index_newest(
        &ctx.state,
        &ctx.restic,
        &repo.id,
        &repo.source_id,
        restic_repo,
        ctx.cancel(),
    )
    .await
    {
        return Err(Stop::Failed(format!("could not list the snapshot: {e}")));
    }
    let t = util::parse_rfc3339(&time).map_or(0, |t| t.unix_timestamp());
    let (rid, ss) = (repo.id.clone(), s.clone());
    let picks = ctx
        .state
        .db
        .call(move |c| Ok(sample(c, &rid, t, &ss)?))
        .await?;
    if picks.is_empty() {
        return Err(Stop::Failed(
            "the snapshot has no files to read back".into(),
        ));
    }
    let on_hub =
        source.agent_id.is_none() && source.storage_id.is_none() && source.producer.is_none();
    ctx.phase("Restore drill: reading files back");
    ctx.log(
        "info",
        format!(
            "reading {} file(s) of snapshot {} back{}",
            picks.len(),
            &snap[..8.min(snap.len())],
            if on_hub {
                " and comparing them with the source where unchanged"
            } else {
                ""
            }
        ),
    )
    .await;
    let mut cancel = ctx.cancel.clone();
    let (mut read, mut bytes, mut compared, mut partly) = (0u32, 0u64, 0u32, 0u32);
    let mut budget = s.max_bytes;
    let mut problems = Vec::new();
    for p in &picks {
        let limit = budget.max(1);
        let r = read_back(&ctx.restic, restic_repo, &snap, &p.path, limit, &mut cancel).await?;
        read += 1;
        bytes += r.bytes;
        budget = budget.saturating_sub(r.bytes);
        if !r.whole {
            partly += 1;
            continue;
        }
        if r.bytes != p.size {
            problems.push(format!(
                "{}: {} bytes read back, the snapshot says {}",
                p.path, r.bytes, p.size
            ));
            continue;
        }
        if on_hub && let Some(f) = source_file(p) {
            match tokio::task::spawn_blocking(move || sha256_file(&f)).await {
                Ok(Ok(h)) if h == r.sha256 => compared += 1,
                Ok(Ok(_)) => {
                    compared += 1;
                    problems.push(format!(
                        "{}: the copy differs from the source, which has not changed since the snapshot",
                        p.path
                    ));
                }
                _ => {} // could not read the source file: not compared
            }
        }
    }
    let ok = problems.is_empty();
    let detail = if ok {
        format!(
            "{read} file(s), {} read back{}; {compared} compared with the source",
            super::human_size(bytes),
            if partly > 0 {
                format!(" ({partly} in part)")
            } else {
                String::new()
            }
        )
    } else {
        problems.join("; ")
    };
    let (id, jid, sid, rid, sn, dt) = (
        util::new_id(),
        ctx.job.id.clone(),
        source.id.clone(),
        repo.id.clone(),
        snap.clone(),
        detail.clone(),
    );
    let (name, src) = (source.name.clone(), source.id.clone());
    ctx.state
        .write(move |tx| {
            tx.conn.execute(
                "INSERT INTO restore_drills (id, job_id, source_id, repo_id, snapshot_id, at, files, bytes, compared, ok, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![id, jid, sid, rid, sn, util::now_str(), read, i64::try_from(bytes).unwrap_or(i64::MAX), compared, ok, dt],
            )?;
            if ok {
                tx.emit(
                    NewEvent::new(
                        EventType::DrillPassed,
                        format!("Restore drill of {name} passed"),
                        dt.clone(),
                    )
                    .with_payload(serde_json::json!({ "source_id": src, "repo_id": rid })),
                )?;
            }
            Ok(())
        })
        .await?;
    if !ok {
        return Err(Stop::Failed(detail));
    }
    Ok(Done {
        partial: false,
        summary: format!("Restore drill passed: {detail}."),
        result: serde_json::json!({ "files": read, "bytes": bytes, "compared": compared, "partly": partly }),
    })
}

/// Drills due now: jobs with drills on, copies not drilled for
/// `every_days`, with no drill waiting. Whether the copy can be read is
/// the caller's check.
pub fn due(c: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut st = c.prepare(
        "SELECT s.id, r.id, r.destination_id, s.drill FROM sources s JOIN repositories r ON r.source_id = s.id
         WHERE s.drill IS NOT NULL AND s.enabled = 1
           AND EXISTS (SELECT 1 FROM snapshots x WHERE x.repo_id = r.id AND x.status = 'present')
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'drill' AND j.repo_id = r.id
                           AND j.state NOT IN ('succeeded', 'failed', 'cancelled', 'missed', 'partial'))",
    )?;
    let rows: Vec<(String, String, String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let now = util::now();
    let mut out = Vec::new();
    for (sid, rid, did, json) in rows {
        let Ok(s) = serde_json::from_str::<DrillSettings>(&json) else {
            continue;
        };
        let last: Option<String> = c.query_row(
            "SELECT MAX(at) FROM restore_drills WHERE repo_id = ?1",
            [&rid],
            |r| r.get(0),
        )?;
        // A failed drill job (no drill row) is retried after a day.
        let tried: Option<String> = c.query_row(
            "SELECT MAX(created_at) FROM jobs WHERE kind = 'drill' AND repo_id = ?1",
            [&rid],
            |r| r.get(0),
        )?;
        let old = |t: &Option<String>, d: i64| {
            t.as_deref()
                .and_then(util::parse_rfc3339)
                .is_none_or(|t| now - t >= time::Duration::days(d))
        };
        if old(&last, i64::from(s.every_days)) && old(&tried, 1) {
            out.push((sid, rid, did));
        }
    }
    Ok(out)
}
