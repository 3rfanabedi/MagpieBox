//! Fallback storage (ADR-007 §4): a scheduled backup whose destination is
//! not there goes to an always-online storage, then moves on when its
//! destination is connected again.
//!
//! * The fallback repository gets the chunker parameters of the
//!   destination's repository (from a small template the hub keeps of every
//!   repository it writes to), so the move stores shared data only once.
//! * While a backup runs on a fallback directory, its free space is watched;
//!   the backup stops cleanly before the storage is full, and whatever it
//!   wrote is pruned.
//! * The move copies the waiting snapshots (`restic copy`), confirms every
//!   one arrived, checks the destination repository, and only then forgets
//!   them on the fallback and prunes there (audit `fallback.removed`).

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use mb_core::{events::EventType, job::JobEvent};
use mb_restic::{Lock, Repo};

use super::{
    Ctx, Done, Run, Stop, begin_write, end_write, ensure_repo, ingest, locate, lock,
    mark_retention,
    store::{self, RepoRow, SnapshotRow},
    write_catalog_file,
};
use crate::{
    audit::Actor,
    destinations::{self, Located},
    disks::{catalog, label::human_size},
    error::HubError,
    events::NewEvent,
};

/// How often free space is looked at during a fallback backup.
const SPACE_EVERY: Duration = Duration::from_secs(15);

/// Repository files a template does not need (only `config` and `keys`).
const TEMPLATE_UNUSED: [&str; 4] = ["data", "index", "snapshots", "locks"];

fn template_dir(ctx: &Ctx, repo_id: &str) -> PathBuf {
    ctx.state.cfg.storage.data_dir.join("chunker").join(repo_id)
}

async fn name_of(ctx: &Ctx, destination_id: &str) -> String {
    let id = destination_id.to_string();
    ctx.state
        .db
        .call(move |c| Ok(catalog::get(c, &id)?.map(|d| d.display())))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| destination_id.to_string())
}

/// Keep a copy of `repo`'s chunker parameters on the hub (a repository
/// with only `config` and `keys`, a few KB), made once per repository.
/// Best effort: without it, the first move to this repository may store
/// shared data twice.
pub(super) async fn ensure_template(ctx: &Ctx, repo: &RepoRow, restic_repo: &Repo) {
    let dir = template_dir(ctx, &repo.id);
    if dir.join("config").exists() {
        return;
    }
    if let Some(parent) = dir.parent() {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let _ = std::fs::remove_dir_all(&dir);
    let template = restic_repo.with_backend(dir.clone(), Vec::new(), Vec::new());
    match ctx.restic.init_like(&template, restic_repo).await {
        Ok(()) => {
            for d in TEMPLATE_UNUSED {
                let _ = std::fs::remove_dir_all(dir.join(d));
            }
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            tracing::warn!(repo = %repo.id, error = %e, "could not save the chunker template");
        }
    }
}

/// The template of the source's repository on `meant`, to create a new
/// fallback repository like it.
pub(super) async fn template_for(
    ctx: &Ctx,
    source_id: &str,
    meant: &str,
    base: &Repo,
) -> Option<Repo> {
    let (sid, did) = (source_id.to_string(), meant.to_string());
    let repo = ctx
        .state
        .db
        .call(move |c| Ok(store::repo_for(c, &sid, &did)?))
        .await
        .ok()
        .flatten()?;
    let dir = template_dir(ctx, &repo.id);
    if dir.join("config").exists() {
        Some(base.with_location(dir))
    } else {
        ctx.log(
            "warning",
            "no chunker template for the destination's repository yet; \
             the first move may store data twice",
        )
        .await;
        None
    }
}

/// Run a backup to a fallback; on a directory, stop it before the storage
/// fills up.
pub(super) async fn guarded<T>(
    ctx: &Ctx,
    at: &Located,
    run: impl Future<Output = Result<T, Stop>>,
) -> Result<T, Stop> {
    if at.dir().is_none() {
        return run.await;
    }
    tokio::pin!(run);
    let reserve = ctx.state.cfg.backup.fallback_reserve();
    let mut full = None;
    // The first tick is at once: a fallback already short of room stops now.
    let mut tick = tokio::time::interval(SPACE_EVERY);
    let result = loop {
        tokio::select! {
            r = &mut run => break r,
            _ = tick.tick(), if full.is_none() => {
                if let Some((free, _)) = destinations::space(&ctx.state, at).await
                    && free < reserve
                {
                    full = Some(free);
                    ctx.log("error", format!("the fallback has only {} free: stopping the backup", human_size(free))).await;
                    if let Some(c) = lock(&ctx.state.backups.current).as_ref().filter(|c| c.job_id == ctx.job.id) {
                        c.cancel.send_replace(true);
                    }
                }
            }
        }
    };
    match (result, full) {
        (Err(_), Some(_)) => Err(Stop::Failed(format!(
            "the fallback storage is nearly full (less than {} free), so this backup was stopped; \
             it runs when its destination is connected",
            human_size(reserve)
        ))),
        (r, _) => r,
    }
}

/// After a failed fallback backup: remove stale locks and the data the
/// backup wrote (a prune keeps every snapshot and drops the rest).
pub(super) async fn clean_up(
    ctx: &Ctx,
    source_id: &str,
    destination_id: &str,
    at: &Located,
    base: &Repo,
) {
    let (sid, did) = (source_id.to_string(), destination_id.to_string());
    let Ok(Some(repo)) = ctx
        .state
        .db
        .call(move |c| Ok(store::repo_for(c, &sid, &did)?))
        .await
    else {
        return;
    };
    let r = at.repo(base, &repo.rel_path);
    ctx.log(
        "info",
        "removing what the stopped backup wrote to the fallback",
    )
    .await;
    let res = async {
        ctx.restic.unlock(&r).await?;
        ctx.restic.prune(&r, None).await
    }
    .await;
    if let Err(e) = res {
        ctx.log("warning", format!("could not clean up the fallback: {e}"))
            .await;
    }
}

/// Record the new snapshot as waiting for `meant`; returns its name.
pub(super) async fn mark_waiting(
    ctx: &Ctx,
    repo: &RepoRow,
    snapshot_id: &str,
    meant: &str,
) -> Result<String, Stop> {
    let (rid, sid, did) = (repo.id.clone(), snapshot_id.to_string(), meant.to_string());
    ctx.state
        .db
        .call(move |c| Ok(store::set_move_to(c, &rid, &sid, Some(&did))?))
        .await?;
    Ok(name_of(ctx, meant).await)
}

// ---------------------------------------------------------------- move

pub(super) async fn run_move(ctx: &Ctx) -> Run {
    let dest = ctx
        .job
        .destination_id
        .clone()
        .ok_or_else(|| Stop::Failed("job has no destination".into()))?;
    let did = dest.clone();
    let waiting = ctx
        .state
        .db
        .call(move |c| Ok(store::waiting_for(c, &did)?))
        .await?;
    ctx.job_event(JobEvent::Start).await?;
    let dest_name = name_of(ctx, &dest).await;
    if waiting.is_empty() {
        return Ok(Done {
            partial: false,
            summary: format!("Nothing is waiting for {dest_name}."),
            result: serde_json::json!({ "moved": 0 }),
        });
    }
    let at = locate(ctx, &dest, true).await?;
    let need: u64 = waiting.iter().filter_map(|s| s.data_added_packed).sum();
    if let Some((free, _)) = destinations::space(&ctx.state, &at).await
        && need + ctx.state.cfg.backup.fallback_reserve() > free
    {
        at.close(&ctx.state).await;
        return Err(Stop::Failed(format!(
            "{dest_name} has {} free and the waiting backups need about {}; they stay on the fallback",
            human_size(free),
            human_size(need)
        )));
    }
    if let Err(e) = begin_write(ctx, &dest, &at).await {
        at.close(&ctx.state).await;
        return Err(e);
    }
    let mut groups: BTreeMap<String, Vec<SnapshotRow>> = BTreeMap::new();
    for s in waiting {
        groups.entry(s.repo_id.clone()).or_default().push(s);
    }
    let mut moved = 0;
    let mut sources = Vec::new();
    let mut result = Ok(());
    for (repo_id, snaps) in &groups {
        match move_group(ctx, &dest, &at, repo_id, snaps).await {
            Ok(name) => {
                moved += snaps.len();
                sources.push(name);
            }
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    if moved > 0 {
        write_catalog_file(ctx, &dest, &at).await;
    }
    end_write(ctx, &dest, &at).await;
    destinations::refresh_space(&ctx.state, &dest, &at).await;
    at.close(&ctx.state).await;
    if moved > 0 {
        let (title, body) = (
            format!("Backups moved to {dest_name}"),
            format!(
                "{moved} backup(s) of {} were copied to {dest_name}, checked, and removed from the fallback.",
                sources.join(", ")
            ),
        );
        let d = dest.clone();
        let _ = ctx
            .state
            .write(move |tx| {
                tx.emit(
                    NewEvent::new(EventType::SnapshotsMoved, title, body).with_payload(
                        serde_json::json!({ "destination_id": d, "snapshots": moved }),
                    ),
                )?;
                Ok(())
            })
            .await;
    }
    result?;
    Ok(Done {
        partial: false,
        summary: format!(
            "{moved} waiting backup(s) of {} moved to {dest_name} and removed from the fallback.",
            sources.join(", ")
        ),
        result: serde_json::json!({ "moved": moved }),
    })
}

/// Move one fallback repository's waiting snapshots. Returns the source's
/// name.
async fn move_group(
    ctx: &Ctx,
    dest: &str,
    at: &Located,
    repo_id: &str,
    snaps: &[SnapshotRow],
) -> Result<String, Stop> {
    let rid = repo_id.to_string();
    let (fb_repo, source) = ctx
        .state
        .db
        .call(move |c| {
            let r = store::repo(c, &rid)?.ok_or(HubError::NotFound)?;
            let s = store::source(c, &r.source_id)?.ok_or(HubError::NotFound)?;
            Ok((r, s))
        })
        .await?;
    let fb_name = name_of(ctx, &fb_repo.destination_id).await;
    let base = ctx.password(&source.id).await?;
    let fb_at = locate(ctx, &fb_repo.destination_id, true).await?;
    let r = async {
        let from = fb_at.repo(&base, &fb_repo.rel_path);
        let (dest_repo, restic_dest) =
            ensure_repo(ctx, &source, dest, at, &base, Some(&from)).await?;
        let ids: Vec<String> = snaps.iter().map(|s| s.id.clone()).collect();
        ctx.phase(&format!("Copying backups from {fb_name}"));
        ctx.log(
            "info",
            format!(
                "copying {} backup(s) of {} from {fb_name}",
                ids.len(),
                source.name
            ),
        )
        .await;
        ctx.restic
            .copy(&restic_dest, &from, &ids, ctx.cancel())
            .await?;

        // Every snapshot must be there before anything is removed.
        let list = ctx.restic.snapshots(&restic_dest, Lock::Normal).await?;
        let missing: Vec<&String> = ids
            .iter()
            .filter(|id| !list.iter().any(|s| s.original.as_ref() == Some(*id)))
            .collect();
        if !missing.is_empty() {
            return Err(Stop::Failed(format!(
                "{} snapshot(s) did not arrive on the destination; they stay on {fb_name}",
                missing.len()
            )));
        }
        ingest(ctx, &dest_repo, &restic_dest, Lock::Normal, None).await?;
        ctx.phase("Checking the repository structure");
        ctx.log("info", "checking the destination repository").await;
        let check = ctx
            .restic
            .check(&restic_dest, None, Lock::Normal, ctx.cancel())
            .await?;
        if !check.ok {
            let detail = check
                .messages
                .first()
                .cloned()
                .unwrap_or_else(|| "repository check found errors".into());
            return Err(Stop::Damaged(detail));
        }
        ensure_template(ctx, &dest_repo, &restic_dest).await;

        // Copied and checked: no longer waiting, then off the fallback.
        let (frid, ids_c) = (fb_repo.id.clone(), ids.clone());
        let (src_name, dest_id, fb_id) = (
            source.name.clone(),
            dest.to_string(),
            fb_repo.destination_id.clone(),
        );
        let audit_target = fb_name.clone();
        ctx.state
            .write(move |tx| {
                for id in &ids_c {
                    store::set_move_to(tx.conn, &frid, id, None)?;
                }
                tx.audit(
                    &Actor::System,
                    "fallback.removed",
                    Some(&audit_target),
                    None,
                    serde_json::json!({
                        "source": src_name, "snapshots": ids_c,
                        "moved_to": dest_id, "fallback_id": fb_id,
                    }),
                )?;
                Ok(())
            })
            .await?;
        if fb_at.append_only() {
            ctx.log(
                "info",
                format!("{fb_name} is append-only; its admin removes the moved snapshots there"),
            )
            .await;
        } else {
            ctx.phase(&format!("Removing the moved backups from {fb_name}"));
            ctx.log("info", format!("removing the moved backups from {fb_name}"))
                .await;
            ctx.restic.forget(&from, &ids).await?;
            ctx.restic.prune(&from, ctx.cancel()).await?;
            ingest(ctx, &fb_repo, &from, Lock::Normal, None).await?;
        }
        mark_retention(ctx, &source.id).await?;
        Ok(source.name.clone())
    }
    .await;
    destinations::refresh_space(&ctx.state, &fb_repo.destination_id, &fb_at).await;
    fb_at.close(&ctx.state).await;
    r
}
