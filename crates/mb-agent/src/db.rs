//! Database restores on this machine (ADR-008); `mb_db` does the work.

use mb_proto::db::DbRestore;
use mb_restic::{Repo, Restic};
use tokio::sync::watch;

pub struct RestoreCtx<'a> {
    pub restic: &'a Restic,
    pub repo: &'a Repo,
    pub snapshot_id: &'a str,
    pub work: std::path::PathBuf,
    pub cancel: watch::Receiver<bool>,
    pub say: &'a (dyn Fn(String) + Sync),
}

pub async fn restore(ctx: &RestoreCtx<'_>, r: &DbRestore) -> Result<String, String> {
    let dump = |snapshot: &str, file: &str| {
        ctx.restic
            .dump_command(ctx.repo, snapshot, file)
            .map_err(|e| e.to_string())
    };
    let c = mb_db::RestoreCtx {
        dump: &dump,
        snapshot_id: ctx.snapshot_id,
        work: ctx.work.clone(),
        cancel: ctx.cancel.clone(),
        say: ctx.say,
    };
    mb_db::restore(&c, r).await
}
