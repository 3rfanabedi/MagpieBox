//! Consolidation (Phase 8): before a disk is retired, every backup on it is
//! copied to another destination with `restic copy`, each snapshot is
//! confirmed to have arrived, and the copies are checked with all their data
//! read back (`check --read-data`). Only then is the old disk marked
//! retired (plan acceptance: "retiring a disk produces a verified copy
//! before the old disk is marked retired"); a USB disk is then ejected.
//! Anything that fails leaves the old disk as it was.

use mb_core::{disk::DiskEvent, job::JobEvent};
use mb_restic::{Lock, Subset};

use super::{
    Ctx, Done, Run, Stop, begin_write, end_write, ensure_repo, index_files, ingest, locate, store,
};
use crate::{audit::Actor, disks::catalog, error::HubError};

struct Copied {
    repos: usize,
    snapshots: usize,
}

pub(super) async fn run(ctx: &Ctx) -> Run {
    let from_id = ctx
        .job
        .destination_id
        .clone()
        .ok_or_else(|| Stop::Failed("no disk to retire".into()))?;
    let to_id = ctx
        .job
        .move_to
        .clone()
        .ok_or_else(|| Stop::Failed("no destination to copy to".into()))?;
    let fid = from_id.clone();
    let repos = ctx
        .state
        .db
        .call(move |c| Ok(store::repos_on_destination(c, &fid)?))
        .await?;
    let (fid, tid) = (from_id.clone(), to_id.clone());
    let (from_name, to_name) = ctx
        .state
        .db
        .call(move |c| {
            let f = catalog::get(c, &fid)?.ok_or(HubError::NotFound)?;
            let t = catalog::get(c, &tid)?.ok_or(HubError::NotFound)?;
            Ok((f.display(), t.display()))
        })
        .await?;
    // restic copy locks the repository it reads: the old disk is written
    // to for that (its lock files) while the job runs.
    let from_at = locate(ctx, &from_id, true).await?;
    let to_at = match locate(ctx, &to_id, true).await {
        Ok(a) => a,
        Err(e) => {
            from_at.close(&ctx.state).await;
            return Err(e);
        }
    };
    ctx.job_event(JobEvent::Start).await?;
    ctx.log(
        "info",
        format!(
            "copying the backups of {} job(s) from {from_name} to {to_name}, then retiring {from_name}",
            repos.len()
        ),
    )
    .await;
    let mut opened = Vec::new();
    let r = async {
        for (id, at) in [(&from_id, &from_at), (&to_id, &to_at)] {
            if !at.online {
                begin_write(ctx, id, at).await?;
                opened.push((id.clone(), at));
            }
        }
        copy_all(ctx, &repos, &from_at, &to_id, &to_at).await
    }
    .await;
    for (id, at) in opened {
        end_write(ctx, &id, at).await;
    }
    to_at.close(&ctx.state).await;
    from_at.close(&ctx.state).await;
    let copied = r?;

    // Everything is there and read back: now the old disk is retired.
    let (fid, tid, by, jid) = (
        from_id.clone(),
        to_id.clone(),
        ctx.job.requested_by.clone(),
        ctx.job.id.clone(),
    );
    let (n_repos, n_snaps) = (copied.repos, copied.snapshots);
    ctx.state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &fid)?.ok_or(HubError::NotFound)?;
            catalog::apply(tx.conn, &fid, DiskEvent::Retire)?;
            catalog::set_retired(tx.conn, &fid)?;
            // A USB disk is ejected once this job is done.
            tx.conn.execute(
                "UPDATE jobs SET eject_after = ?2 WHERE id = ?1",
                rusqlite::params![jid, !d.is_online()],
            )?;
            catalog::record(
                tx.conn,
                &fid,
                "retired",
                serde_json::json!({ "consolidated_to": tid }),
            )?;
            tx.audit(
                &Actor::System,
                "disk.retire",
                Some(&d.display()),
                None,
                serde_json::json!({
                    "consolidated_to": tid, "requested_by": by,
                    "repositories": n_repos, "snapshots": n_snaps,
                }),
            )?;
            Ok(())
        })
        .await?;
    ctx.log("info", format!("{from_name} is retired")).await;
    Ok(Done {
        partial: false,
        summary: format!(
            "{} job(s), {} snapshot(s) copied to {to_name} and read back in full; {from_name} is retired.",
            copied.repos, copied.snapshots,
        ),
        result: serde_json::json!({
            "repositories": copied.repos, "snapshots": copied.snapshots, "to": to_id,
        }),
    })
}

async fn copy_all(
    ctx: &Ctx,
    repos: &[store::RepoRow],
    from_at: &crate::destinations::Located,
    to_id: &str,
    to_at: &crate::destinations::Located,
) -> Result<Copied, Stop> {
    let mut out = Copied {
        repos: 0,
        snapshots: 0,
    };
    for repo in repos {
        let sid = repo.source_id.clone();
        let source = ctx
            .state
            .db
            .call(move |c| store::source(c, &sid)?.ok_or(HubError::NotFound))
            .await?;
        let base = ctx.password(&repo.source_id).await?;
        let from = from_at.repo(&base, &repo.rel_path);
        let list = ctx.restic.snapshots(&from, Lock::Normal).await?;
        if list.is_empty() {
            continue;
        }
        let (dest_repo, restic_dest) =
            ensure_repo(ctx, &source, to_id, to_at, &base, Some(&from)).await?;
        let ids: Vec<String> = list.iter().map(|s| s.id.clone()).collect();
        ctx.phase(&format!("{}: copying backups", source.name));
        ctx.log(
            "info",
            format!("{}: copying {} snapshot(s)", source.name, ids.len()),
        )
        .await;
        ctx.restic
            .copy(&restic_dest, &from, &ids, ctx.cancel())
            .await?;
        // Each snapshot must have arrived (restic gives copies new ids and
        // keeps the first one as `original`).
        let there = ctx.restic.snapshots(&restic_dest, Lock::Normal).await?;
        let first = |s: &mb_restic::Snapshot| s.original.clone().unwrap_or_else(|| s.id.clone());
        let missing = list
            .iter()
            .filter(|s| !there.iter().any(|d| first(d) == first(s)))
            .count();
        if missing > 0 {
            return Err(Stop::Failed(format!(
                "{}: {missing} snapshot(s) did not arrive; nothing is retired",
                source.name
            )));
        }
        ingest(ctx, &dest_repo, &restic_dest, Lock::Normal, None).await?;
        ctx.phase(&format!("{}: reading all copied data back", source.name));
        ctx.log(
            "info",
            format!("{}: reading all copied data back", source.name),
        )
        .await;
        let check = ctx
            .restic
            .check(
                &restic_dest,
                Some(Subset { n: 1, m: 1 }),
                Lock::Normal,
                ctx.cancel(),
            )
            .await?;
        if !check.ok {
            // The copy is bad, not the old disk: no quarantine of it.
            return Err(Stop::Failed(format!(
                "{}: the copy failed its check ({}); nothing is retired",
                source.name,
                check
                    .messages
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "errors found".into())
            )));
        }
        index_files(ctx, &dest_repo, &restic_dest).await;
        out.repos += 1;
        out.snapshots += list.len();
    }
    Ok(out)
}
