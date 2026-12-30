//! Database backups and restores (ADR-008): the hub resolves a source's
//! selection against a fresh listing and saves one snapshot per database,
//! on the connection's agent or, without one, with the tools on the hub.

use mb_proto::{
    agent::{JobResult, Producer, RestoreTask, Task},
    db::{
        DbConn, DbInventory, DbItem, DbRestore, DbSelection, Engine, Method, TAG_DB, TAG_DB_ENGINE,
        TAG_DB_METHOD,
    },
};
use mb_restic::{BackupOutcome, BackupSpec, Repo, Status, StdinSource};

use super::{
    Ctx, Stop,
    agent::{self, Saved},
    store::SourceRow,
};
use crate::agents::{AgentRow, relay::Relay};

/// Where the tools run (one per job, so its size does not matter).
#[allow(clippy::large_enum_variant)]
enum Runner {
    Agent(AgentRow, Relay),
    Hub,
}

/// The items one run saves: each picked database (PostgreSQL also its
/// roles and tablespaces), or the whole server; with point in time, the
/// change log first (so the PostgreSQL slot is older than any base
/// backup it has to follow) and the full backup only when `full`.
fn items(engine: Engine, sel: &DbSelection, inv: &DbInventory, full: bool) -> Vec<DbItem> {
    if !sel.point_in_time {
        return full_items(engine, sel, inv);
    }
    let mut v = vec![DbItem::Logs];
    if full {
        v.extend(full_items(engine, sel, inv));
    }
    v
}

fn full_items(engine: Engine, sel: &DbSelection, inv: &DbInventory) -> Vec<DbItem> {
    if sel.method == Method::Physical {
        return vec![DbItem::Server];
    }
    let mut v: Vec<DbItem> = Vec::new();
    if engine == Engine::Postgresql {
        v.push(DbItem::Globals);
    }
    v.extend(
        inv.databases
            .iter()
            .filter(|d| sel.picks(d))
            .map(|d| DbItem::Database {
                name: d.name.clone(),
            }),
    );
    v
}

fn tags(sel: &DbSelection, engine: Engine, item: &DbItem) -> Vec<String> {
    vec![
        format!("{TAG_DB}{}/{}", sel.connection_id, item.key()),
        format!("{TAG_DB_ENGINE}{}", engine.as_str()),
        format!("{TAG_DB_METHOD}{}", sel.method.as_str()),
    ]
}

pub(super) async fn backup(
    ctx: &Ctx,
    source: &SourceRow,
    repo: &Repo,
    sel: &DbSelection,
    progress: &mut (dyn FnMut(&Status) + Send),
) -> Result<Saved, Stop> {
    let (conn, agent_id) = crate::databases::conn(&ctx.state, &sel.connection_id).await?;
    let runner = match &agent_id {
        Some(a) => {
            let agent = agent::usable_agent(ctx, a).await?;
            let relay = Relay::start(&ctx.state, a, repo).await?;
            Runner::Agent(agent, relay)
        }
        None => Runner::Hub,
    };
    let r = run(ctx, source, repo, sel, &conn, &runner, progress).await;
    if let Runner::Agent(_, relay) = runner {
        relay.stop().await;
    }
    r
}

async fn run(
    ctx: &Ctx,
    source: &SourceRow,
    repo: &Repo,
    sel: &DbSelection,
    conn: &DbConn,
    runner: &Runner,
    progress: &mut (dyn FnMut(&Status) + Send),
) -> Result<Saved, Stop> {
    let engine = conn.engine;
    let where_ = match runner {
        Runner::Agent(a, _) => format!("agent {}", a.name),
        Runner::Hub => "the hub".to_string(),
    };
    ctx.log(
        "info",
        format!("listing the {} databases from {where_}", engine.label()),
    )
    .await;
    let inv = match runner {
        Runner::Agent(a, _) => {
            match agent::run_on(ctx, a, Task::DbInventory { conn: conn.clone() }).await? {
                JobResult::DbInventory(i) => i,
                other => {
                    return Err(Stop::Failed(format!(
                        "unexpected answer from the agent: {other:?}"
                    )));
                }
            }
        }
        Runner::Hub => mb_db::inventory(conn).await,
    };
    if let Some(p) = inv.problems.first() {
        return Err(Stop::Failed(p.clone()));
    }
    crate::databases::remember(&sel.connection_id, inv.clone());
    for n in sel
        .include
        .iter()
        .filter(|n| !inv.databases.iter().any(|d| &d.name == *n))
    {
        ctx.log(
            "warning",
            format!("database {n} is not on the server any more"),
        )
        .await;
    }
    if sel.method == Method::Physical && !inv.methods.contains(&Method::Physical) {
        return Err(Stop::Failed(
            "physical backups need a login with REPLICATION".into(),
        ));
    }
    if sel.point_in_time && !inv.logs {
        return Err(Stop::Failed(match engine {
            Engine::Postgresql => "point in time needs a login with REPLICATION".into(),
            Engine::Mysql => "point in time needs the binary log (log_bin) on".into(),
            Engine::Mongodb => "point in time needs a replica set (its oplog)".into(),
            e => format!("point in time is not possible on this {} server", e.label()),
        }));
    }
    if full_items(engine, sel, &inv)
        .iter()
        .all(|i| !matches!(i, DbItem::Database { .. } | DbItem::Server))
    {
        return Err(Stop::Failed(
            "no database on the server matches this source".into(),
        ));
    }
    let full = !sel.point_in_time || full_due(ctx, source, sel).await?;
    if sel.point_in_time && !full {
        ctx.log(
            "info",
            "saving the change log (the full backup is not due yet)",
        )
        .await;
    }
    let items = items(engine, sel, &inv, full);
    // SQL Server backs up the log of each database, not the server's.
    let picked: Vec<String> = full_items(engine, sel, &inv)
        .iter()
        .filter_map(|i| match i {
            DbItem::Database { name } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let mut saved = Saved {
        items: Vec::new(),
        failed: Vec::new(),
    };
    for (n, item) in items.iter().enumerate() {
        let label = match item {
            DbItem::Database { name } => name.clone(),
            DbItem::Globals => "roles and tablespaces".into(),
            DbItem::Server => "the whole server".into(),
            DbItem::Logs => "the change log".into(),
        };
        ctx.step("Backing up a database", n + 1, items.len(), &label);
        ctx.log(
            "info",
            format!(
                "{}/{}: {label} ({})",
                n + 1,
                items.len(),
                sel.method.as_str()
            ),
        )
        .await;
        let options = task_options(source, sel, engine, &picked);
        let r = one(
            ctx, source, repo, sel, conn, item, &options, runner, progress,
        )
        .await;
        match r {
            Ok(o) => saved.items.push((Some(item.key().to_string()), o)),
            Err(Stop::Failed(m)) => {
                if items.len() > 1 {
                    ctx.log("error", format!("{label}: {m}")).await;
                }
                saved.failed.push(format!("{label}: {m}"));
            }
            Err(e) => return Err(e),
        }
    }
    if saved.items.is_empty() {
        return Err(Stop::Failed(saved.failed.join("; ")));
    }
    Ok(saved)
}

/// Is a point-in-time source's full backup due on this job's destination?
async fn full_due(ctx: &Ctx, source: &SourceRow, sel: &DbSelection) -> Result<bool, Stop> {
    let (sid, dest) = (source.id.clone(), ctx.job.destination_id.clone());
    let last: Option<String> = ctx
        .state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT MAX(time) FROM snapshots
                 WHERE source_id = ?1 AND destination_id = ?2 AND status = 'present'
                   AND tags LIKE '%\"mb-db=%' AND tags NOT LIKE '%/@logs\"%'
                   AND tags NOT LIKE '%/@globals\"%' AND partial = 0",
                rusqlite::params![sid, dest],
                |r| r.get(0),
            )?)
        })
        .await?;
    let Some(t) = last.as_deref().and_then(crate::util::parse_rfc3339) else {
        return Ok(true);
    };
    // A few minutes early is on time: schedules do not fire to the second.
    let every = time::Duration::hours(i64::from(sel.full_every())) - time::Duration::minutes(5);
    Ok(crate::util::now() - t >= every)
}

/// The replication slot of a point-in-time source (one per source: two
/// sources sharing a slot would take each other's WAL).
pub(super) fn slot_of(source_id: &str) -> String {
    let id: String = source_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    format!("magpiebox_{}", &id[id.len().saturating_sub(16)..])
}

/// What a task adds to the source's options: the folder name for files
/// the server writes, and with point in time the slot for the change log,
/// the MySQL binary log position in dumps and the SQL Server databases
/// whose logs to back up.
fn task_options(
    source: &SourceRow,
    sel: &DbSelection,
    engine: Engine,
    picked: &[String],
) -> std::collections::BTreeMap<String, String> {
    let mut o = sel.options.clone();
    o.insert("stage".into(), slot_of(&source.id));
    if sel.point_in_time {
        o.insert("slot".into(), slot_of(&source.id));
        o.insert("point_in_time".into(), "true".into());
        if engine == Engine::Mysql {
            o.insert("source_data".into(), "true".into());
        }
        if engine == Engine::Sqlserver {
            o.insert("databases".into(), picked.join("\n"));
        }
    }
    o
}

#[allow(clippy::too_many_arguments)]
async fn one(
    ctx: &Ctx,
    source: &SourceRow,
    repo: &Repo,
    sel: &DbSelection,
    conn: &DbConn,
    item: &DbItem,
    options: &std::collections::BTreeMap<String, String>,
    runner: &Runner,
    progress: &mut (dyn FnMut(&Status) + Send),
) -> Result<BackupOutcome, Stop> {
    let extra = tags(sel, conn.engine, item);
    match runner {
        Runner::Agent(a, relay) => {
            let what = Producer::Database {
                conn: conn.clone(),
                item: item.clone(),
                method: sel.method,
                options: options.clone(),
            };
            let t = agent::task(ctx, source, a, relay, repo, what, extra);
            agent::one(ctx, a, t).await
        }
        Runner::Hub => {
            let mut tags = vec![
                format!("mb-source={}", source.id),
                format!("mb-job={}", ctx.job.id),
            ];
            tags.extend(extra);
            let mut spec = BackupSpec {
                paths: Vec::new(),
                excludes: Vec::new(),
                tags,
                host: super::hub_hostname(&ctx.state),
                one_file_system: false,
                ignore_inode: false,
                stdin: None,
                force: false,
            };
            if *item == DbItem::Logs {
                let dir = mb_db::logs_dir(
                    conn,
                    &ctx.state.cfg.storage.data_dir.join("db-logs"),
                    &slot_of(&source.id),
                )
                .map_err(Stop::Failed)?;
                let n = mb_db::logs(conn, options, &dir)
                    .await
                    .map_err(Stop::Failed)?;
                ctx.log("info", format!("{n} change log file(s) fetched"))
                    .await;
                spec.paths = vec![dir.clone()];
                let r = ctx.restic.backup(repo, &spec, progress, ctx.cancel()).await;
                let _ = std::fs::remove_dir_all(&dir);
                return Ok(r?);
            }
            if mb_db::staged(conn.engine, item) {
                let dir = mb_db::stage_dir(conn, &slot_of(&source.id)).map_err(Stop::Failed)?;
                let r = match mb_db::stage(conn, item, sel.method, options, &dir).await {
                    Ok(file) => {
                        spec.paths = vec![file];
                        ctx.restic
                            .backup(repo, &spec, progress, ctx.cancel())
                            .await
                            .map_err(Stop::from)
                    }
                    Err(e) => Err(Stop::Failed(e)),
                };
                let _ = std::fs::remove_dir_all(&dir);
                return r;
            }
            let d = mb_db::dump(conn, item, sel.method, options).map_err(Stop::Failed)?;
            spec.stdin = Some(StdinSource {
                filename: d.filename,
                command: d.cmd.argv,
                env: d.cmd.env,
            });
            Ok(ctx
                .restic
                .backup(repo, &spec, progress, ctx.cancel())
                .await?)
        }
    }
}

/// The prefix of a restore job's target that restores a database backup:
/// `db:<DbRestore as JSON>` (without its connection).
pub(super) const DB_PREFIX: &str = "db:";

pub(super) fn split_target(target: &str) -> Option<DbRestore> {
    serde_json::from_str(target.strip_prefix(DB_PREFIX)?).ok()
}

/// The database connection a snapshot was taken from, from its tags.
pub(super) fn connection_of(tags: &[String]) -> Option<(String, String)> {
    let v = tags.iter().find_map(|t| t.strip_prefix(TAG_DB))?;
    let (c, item) = v.split_once('/')?;
    Some((c.to_string(), item.to_string()))
}

/// Restore a database backup where its connection's tools run.
pub(super) async fn restore(
    ctx: &Ctx,
    repo: &Repo,
    snapshot_id: &str,
    connection_id: &str,
    mut r: DbRestore,
) -> Result<String, Stop> {
    let (conn, agent_id) = crate::databases::conn(&ctx.state, connection_id).await?;
    r.conn = Some(conn);
    match agent_id {
        Some(a) => {
            let agent = agent::usable_agent(ctx, &a).await?;
            let relay = Relay::start(&ctx.state, &a, repo).await?;
            ctx.log(
                "info",
                format!("agent {} restores the database backup", agent.name),
            )
            .await;
            let limits = ctx.agent_bandwidth().await;
            let task = RestoreTask {
                repo_path: relay.path(),
                password: repo.password().to_string(),
                snapshot_id: snapshot_id.to_string(),
                target: String::new(),
                include: Vec::new(),
                guest: None,
                database: Some(r),
                limit_upload_kib: limits.upload_kib,
                limit_download_kib: limits.download_kib,
            };
            let result = agent::run_on(ctx, &agent, Task::Restore(task)).await;
            relay.stop().await;
            match result? {
                JobResult::DbRestored { message } => Ok(message),
                other => Err(Stop::Failed(format!(
                    "unexpected answer from the agent: {other:?}"
                ))),
            }
        }
        None => {
            ctx.log("info", "the hub restores the database backup")
                .await;
            let restic = ctx.restic.clone();
            let dump = |snapshot: &str, file: &str| {
                restic
                    .dump_command(repo, snapshot, file)
                    .map_err(|e| e.to_string())
            };
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let say = move |m: String| {
                let _ = tx.send(m);
            };
            let cancel = ctx
                .cancel()
                .unwrap_or_else(|| tokio::sync::watch::channel(false).1);
            let c = mb_db::RestoreCtx {
                dump: &dump,
                snapshot_id,
                work: ctx.state.cfg.storage.data_dir.join("tmp"),
                cancel,
                say: &say,
            };
            let out = mb_db::restore(&c, &r).await;
            drop(c);
            drop(say);
            while let Ok(m) = rx.try_recv() {
                ctx.log("info", m).await;
            }
            out.map_err(Stop::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_proto::db::Database;

    #[test]
    fn a_run_saves_each_database_and_the_globals() {
        let inv = DbInventory {
            databases: vec![
                Database {
                    name: "app".into(),
                    bytes: None,
                    system: false,
                },
                Database {
                    name: "postgres".into(),
                    bytes: None,
                    system: true,
                },
            ],
            ..DbInventory::default()
        };
        let mut sel = DbSelection {
            connection_id: "c1".into(),
            all: true,
            include: vec![],
            exclude: vec![],
            system: false,
            method: Method::Logical,
            options: Default::default(),
            point_in_time: false,
            full_every_hours: None,
        };
        let v = items(Engine::Postgresql, &sel, &inv, true);
        assert_eq!(
            v,
            vec![DbItem::Globals, DbItem::Database { name: "app".into() }]
        );
        assert_eq!(items(Engine::Mysql, &sel, &inv, true).len(), 1);
        sel.method = Method::Physical;
        assert_eq!(
            items(Engine::Postgresql, &sel, &inv, true),
            vec![DbItem::Server]
        );
        // Point in time: the change log every run, the full backup when due.
        sel.point_in_time = true;
        assert_eq!(
            items(Engine::Postgresql, &sel, &inv, true),
            vec![DbItem::Logs, DbItem::Server]
        );
        assert_eq!(
            items(Engine::Postgresql, &sel, &inv, false),
            vec![DbItem::Logs]
        );
        assert_eq!(
            slot_of("01a18db8-da33-714f-ba4d-82daf35b79bf"),
            "magpiebox_ba4d82daf35b79bf"
        );
        let t = tags(&sel, Engine::Postgresql, &DbItem::Server);
        assert_eq!(t[0], "mb-db=c1/@server");
        assert_eq!(
            connection_of(&t),
            Some(("c1".to_string(), "@server".to_string()))
        );
    }
}
