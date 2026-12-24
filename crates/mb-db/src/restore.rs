//! Restoring a database backup: `restic dump` of the dump file piped
//! into the engine's tool, or written to a folder; for a point in time,
//! the saved change log replayed after it.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use mb_proto::db::{DbConn, DbItem, DbRestore, DbTarget, Engine, LogSnapshot};
use tokio::{io::AsyncReadExt, process::Command, sync::watch};

use crate::{Cmd, tool, wrap};

/// Creating or renaming a database; loading has no time limit.
const STEP: Duration = Duration::from_secs(600);
/// A step that copies a whole database.
const LOAD: Duration = Duration::from_secs(24 * 3600);

/// What a restore needs from its caller: `restic dump` of one file (or a
/// folder, as a tar) of a snapshot, stdout and stderr piped, killed when
/// dropped; and a private work folder for the change log.
pub struct RestoreCtx<'a> {
    pub dump: &'a (dyn Fn(&str, &str) -> Result<Command, String> + Sync),
    /// The snapshot the dump file is in.
    pub snapshot_id: &'a str,
    pub work: PathBuf,
    pub cancel: watch::Receiver<bool>,
    pub say: &'a (dyn Fn(String) + Sync),
}

impl std::fmt::Debug for RestoreCtx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestoreCtx")
            .field("snapshot_id", &self.snapshot_id)
            .finish_non_exhaustive()
    }
}

/// Never restore over existing files: the folder is new or empty.
pub fn check_folder(target: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(target);
    if !p.is_absolute() || target.split(['/', '\\']).any(|c| c == "..") {
        return Err(format!("{target} must be an absolute path"));
    }
    match std::fs::read_dir(&p).map(|mut d| d.next().is_some()) {
        Ok(true) => Err(format!("{target} is not empty; restore into a new folder")),
        Ok(false) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&p).map_err(|e| format!("could not create {target}: {e}"))?;
            Ok(p)
        }
        Err(e) => Err(format!("{target}: {e}")),
    }
}

fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// Restore `r.file` of the snapshot into a server or a folder.
pub async fn restore(ctx: &RestoreCtx<'_>, r: &DbRestore) -> Result<String, String> {
    let conn = r.conn.as_ref().ok_or("the hub sent no connection")?;
    let name = r
        .file
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .ok_or("the snapshot names no dump file")?;
    let item = crate::item_of(conn.engine, name);
    if conn.engine == Engine::Sqlserver && !matches!(r.target, DbTarget::Folder { .. }) {
        return crate::sqlserver::restore(ctx, conn, r, &item).await;
    }
    // Its backup is a folder: also restored to a folder by unpacking it.
    if conn.engine == Engine::Influxdb {
        return crate::influxdb::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Clickhouse {
        return crate::clickhouse::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Elasticsearch {
        return crate::elasticsearch::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Neo4j {
        return crate::neo4j::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Cassandra {
        return crate::cassandra::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Oracle && !matches!(r.target, DbTarget::Folder { .. }) {
        return crate::oracle::restore(ctx, conn, r, &item).await;
    }
    if conn.engine == Engine::Couchdb && !matches!(r.target, DbTarget::Folder { .. }) {
        return crate::couchdb::restore(ctx, conn, r).await;
    }
    if let Some(until) = &r.until {
        return match (conn.engine, &item, &r.target) {
            (Engine::Postgresql, DbItem::Server, DbTarget::Folder { path }) => {
                postgres_until(ctx, conn, r, path, until).await
            }
            (Engine::Mysql, DbItem::Database { name: orig }, DbTarget::Database { .. }) => {
                mysql_until(ctx, conn, r, orig, until).await
            }
            (Engine::Mongodb, DbItem::Database { name: orig }, DbTarget::Database { .. }) => {
                mongodb_until(ctx, conn, r, orig, until).await
            }
            _ => Err(
                "a point in time is restored from a PostgreSQL server backup into a folder, \
                 or from a MySQL, SQL Server or MongoDB database backup into a new database"
                    .into(),
            ),
        };
    }
    if let DbTarget::Folder { path } = &r.target {
        let dir = check_folder(path)?;
        let out = dir.join(name);
        (ctx.say)(format!("writing {name} to {}", dir.display()));
        dump_to_file(ctx, &r.file, &out).await?;
        let mut done = format!("{name} written to {}", dir.display());
        if conn.engine == Engine::Etcd
            && let Some(c) = crate::etcd::checked(conn, &out).await
        {
            done = format!("{done} ({c})");
        }
        return Ok(match crate::folder_next(conn.engine) {
            Some(next) => format!("{done}: {next}"),
            None => done,
        });
    }
    let stamp = time_stamp();
    let plan = crate::load(conn, &item, &r.target, &stamp)?;
    load_plan(ctx, conn, &r.file, &plan, None).await?;
    Ok(plan.message)
}

type Then<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>;

/// Before, load, `then` (more loading, not started yet), after; the undo
/// when any fails.
async fn load_plan(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    file: &str,
    plan: &crate::Load,
    then: Option<Then<'_>>,
) -> Result<(), String> {
    // Copying a whole database (SQLite) takes as long as loading it.
    let step = if plan.slow { LOAD } else { STEP };
    for c in &plan.before {
        crate::run(conn.engine, c, step).await?;
    }
    let name = file.rsplit('/').next().unwrap_or(file);
    (ctx.say)(format!("loading {name}"));
    let mut done = match (ctx.dump)(ctx.snapshot_id, file) {
        Ok(d) => pipe(ctx, conn.engine, d, "restic dump", &plan.load).await,
        Err(e) => Err(e),
    };
    if done.is_ok()
        && let Some(t) = then
    {
        done = t.await;
    }
    if done.is_ok() {
        for c in &plan.after {
            if let Err(e) = crate::run(conn.engine, c, step).await {
                done = Err(e);
                break;
            }
        }
    }
    if let Err(e) = done {
        for c in &plan.undo {
            if let Err(u) = crate::run(conn.engine, c, step).await {
                (ctx.say)(format!("could not undo the restore: {u}"));
            }
        }
        return Err(e);
    }
    Ok(())
}

/// `YYYYMMDDhhmmss` (UTC), for names a restore makes.
pub(crate) fn time_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub(crate) async fn cancelled(c: &mut watch::Receiver<bool>) {
    while !*c.borrow() {
        if c.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// A command from a [`Cmd`] (its own environment only).
fn command(c: &Cmd) -> Result<Command, String> {
    let (prog, args) = c.argv.split_first().ok_or("empty command")?;
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .env_clear()
        .envs(c.env.iter().map(|(k, v)| (k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(cmd)
}

/// `from | into`: the stream goes straight into the tool.
pub(crate) async fn pipe(
    ctx: &RestoreCtx<'_>,
    engine: Engine,
    mut from: Command,
    from_name: &str,
    into: &Cmd,
) -> Result<(), String> {
    let mut src = from
        .spawn()
        .map_err(|e| format!("could not start {from_name}: {e}"))?;
    let stdout = src.stdout.take().ok_or("no output to read")?;
    let stdin: Stdio = stdout.try_into().map_err(|e| format!("pipe: {e}"))?;
    let mut target = command(into)?
        .stdin(stdin)
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", into.argv[0]))?;
    let mut terr = target.stderr.take();
    let mut serr = src.stderr.take();
    // Read the errors while the programs run, so a chatty tool never
    // blocks on a full pipe.
    let read_t = async {
        let mut b = Vec::new();
        if let Some(e) = terr.as_mut() {
            let _ = e.take(256 << 10).read_to_end(&mut b).await;
        }
        b
    };
    let read_s = async {
        let mut b = Vec::new();
        if let Some(e) = serr.as_mut() {
            let _ = e.take(64 << 10).read_to_end(&mut b).await;
        }
        b
    };
    let mut cancel = ctx.cancel.clone();
    let waited = tokio::select! {
        r = async { tokio::join!(src.wait(), target.wait(), read_t, read_s) } => Some(r),
        _ = cancelled(&mut cancel) => None,
    };
    let Some((s, t, te, se)) = waited else {
        let _ = src.kill().await;
        let _ = target.kill().await;
        return Err("cancelled".into());
    };
    match (s, t) {
        (_, Ok(t)) if !t.success() => Err(crate::explain(engine, &String::from_utf8_lossy(&te))),
        (Ok(s), _) if !s.success() => Err(format!(
            "{from_name} failed: {}",
            String::from_utf8_lossy(&se).lines().last().unwrap_or("")
        )),
        (Ok(_), Ok(_)) => Ok(()),
        (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
    }
}

pub(crate) async fn dump_to_file(
    ctx: &RestoreCtx<'_>,
    file: &str,
    path: &Path,
) -> Result<(), String> {
    let out =
        create_private(path).map_err(|e| format!("could not create {}: {e}", path.display()))?;
    let mut child = (ctx.dump)(ctx.snapshot_id, file)?
        .stdout(out)
        .spawn()
        .map_err(|e| format!("could not start restic: {e}"))?;
    let mut err = child.stderr.take();
    let mut cancel = ctx.cancel.clone();
    let st = tokio::select! {
        s = child.wait() => s.map_err(|e| e.to_string())?,
        _ = cancelled(&mut cancel) => {
            let _ = child.kill().await;
            return Err("cancelled".into());
        }
    };
    if st.success() {
        return Ok(());
    }
    let mut b = Vec::new();
    if let Some(e) = err.as_mut() {
        let _ = e.take(64 << 10).read_to_end(&mut b).await;
    }
    Err(format!(
        "restic dump failed: {}",
        String::from_utf8_lossy(&b).lines().last().unwrap_or("")
    ))
}

/// `tar` on this machine (absolute path; never inside a container).
pub(crate) fn tar(conn: &DbConn, args: Vec<String>) -> Result<Cmd, String> {
    let local = DbConn {
        container: None,
        ..conn.clone()
    };
    let mut argv = vec![tool(&local, &["tar"], "tar")?];
    argv.extend(args);
    Ok(wrap(&local, argv, Vec::new()))
}

/// The files of each log snapshot's folder into `into` (flat).
pub(crate) async fn fetch_logs(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    logs: &[LogSnapshot],
    into: &Path,
) -> Result<(), String> {
    for (n, l) in logs.iter().enumerate() {
        if n == 0 || (n + 1) % 20 == 0 || n + 1 == logs.len() {
            (ctx.say)(format!(
                "fetching saved change log {}/{}",
                n + 1,
                logs.len()
            ));
        }
        // `restic dump` of a folder is a tar with its path below the root.
        let depth = Path::new(&l.dir).components().count().saturating_sub(1);
        let dump = (ctx.dump)(&l.snapshot_id, &l.dir)?;
        let untar = tar(
            conn,
            vec![
                "-x".into(),
                "-f".into(),
                "-".into(),
                "-C".into(),
                into.display().to_string(),
                format!("--strip-components={depth}"),
            ],
        )?;
        pipe(ctx, conn.engine, dump, "restic dump", &untar).await?;
    }
    Ok(())
}

async fn chown(conn: &DbConn, path: &Path, recursive: bool) -> Result<(), String> {
    if conn.os_user.is_empty() {
        return Ok(());
    }
    let local = DbConn {
        container: None,
        os_user: String::new(),
        ..conn.clone()
    };
    let mut argv = vec![tool(&local, &["chown"], "coreutils")?];
    if recursive {
        argv.push("-R".into());
    }
    argv.extend([format!("{}:", conn.os_user), path.display().to_string()]);
    crate::run(conn.engine, &wrap(&local, argv, Vec::new()), STEP)
        .await
        .map(drop)
}

/// PostgreSQL to a moment: the base backup into a new data directory, the
/// saved WAL beside it, and the recovery settings; PostgreSQL replays up
/// to `until` when it is started on the folder.
async fn postgres_until(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    path: &str,
    until: &str,
) -> Result<String, String> {
    if conn.container.is_some() {
        return Err("a point-in-time restore runs on the machine, not in a container".into());
    }
    let when = crate::postgres::recovery_time(until)?;
    let dir = check_folder(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    chown(conn, &dir, false).await?;
    (ctx.say)(format!("writing the base backup to {}", dir.display()));
    let untar = tar(
        conn,
        vec![
            "-x".into(),
            "-f".into(),
            "-".into(),
            "-C".into(),
            dir.display().to_string(),
        ],
    )?;
    let base = (ctx.dump)(ctx.snapshot_id, &r.file)?;
    pipe(ctx, conn.engine, base, "restic dump", &untar).await?;
    let wal = dir.join("magpiebox_wal");
    std::fs::create_dir(&wal).map_err(|e| format!("{}: {e}", wal.display()))?;
    chown(conn, &wal, false).await?;
    fetch_logs(ctx, conn, &r.logs, &wal).await?;
    let label = std::fs::read_to_string(dir.join("backup_label")).unwrap_or_default();
    let names = |d: &Path| -> Vec<String> {
        std::fs::read_dir(d)
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut have = names(&dir.join("pg_wal"));
    have.extend(names(&wal));
    if let Err(e) = crate::postgres::wal_continuous(&label, &have) {
        return Err(format!(
            "{e}: the saved change log cannot replay this far (a log run was lost); \
             restore to an earlier moment or from a newer full backup"
        ));
    }
    let settings = crate::postgres::recovery_settings(&wal, &when);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("postgresql.auto.conf"))
            .map_err(|e| format!("postgresql.auto.conf: {e}"))?;
        f.write_all(settings.as_bytes())
            .map_err(|e| format!("postgresql.auto.conf: {e}"))?;
        std::fs::File::create(dir.join("recovery.signal"))
            .map_err(|e| format!("recovery.signal: {e}"))?;
    }
    chown(conn, &dir, true).await?;
    Ok(format!(
        "a data directory that recovers to {until} is in {}: start PostgreSQL on it \
         (e.g. pg_ctl -D {} start, with its own port); it replays the saved WAL and opens",
        dir.display(),
        dir.display()
    ))
}

/// MySQL to a moment: the dump into a new database, then the binary log
/// from the dump's position up to `until`, only for the original database
/// and renamed to the new one (the original is never touched).
async fn mysql_until(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    orig: &str,
    until: &str,
) -> Result<String, String> {
    let DbTarget::Database { name, replace, .. } = &r.target else {
        return Err("a point in time is restored into a new database".into());
    };
    if *replace {
        return Err("a point in time is restored into a new database".into());
    }
    let stop = crate::mysql::stop_datetime(until)?;
    let (start_file, start_pos) = dump_position(ctx, &r.file).await?;
    let plan = crate::load(
        conn,
        &DbItem::Database {
            name: orig.to_string(),
        },
        &r.target,
        &time_stamp(),
    )?;
    let logs = ctx.work.join(format!("binlogs-{}", time_stamp()));
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let replay: Then<'_> = {
        let logs = logs.clone();
        Box::pin(async move {
            fetch_logs(ctx, conn, &r.logs, &logs).await?;
            let mut files: Vec<String> = std::fs::read_dir(&logs)
                .map_err(|e| e.to_string())?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|f| f.as_str() >= start_file.as_str() && !f.ends_with(".index"))
                .collect();
            files.sort();
            if files.first() != Some(&start_file) {
                return Err(format!(
                    "the saved binary logs do not include {start_file}, where the backup ends"
                ));
            }
            (ctx.say)(format!(
                "replaying {} binary log(s) up to {until}",
                files.len()
            ));
            let paths: Vec<String> = files
                .iter()
                .map(|f| logs.join(f).display().to_string())
                .collect();
            let reader = crate::mysql::replay(conn, orig, name, start_pos, &stop, paths)?;
            let into = crate::mysql::client_into(conn, name)?;
            pipe(ctx, conn.engine, command(&reader)?, "mysqlbinlog", &into).await
        })
    };
    let out = load_plan(ctx, conn, &r.file, &plan, Some(replay)).await;
    let _ = std::fs::remove_dir_all(&logs);
    out?;
    Ok(format!("restored as database {name}, as it was at {until}"))
}

/// MongoDB to a moment: the dump into a new database, then the saved
/// oplog after it, cut before `until` and with only the original
/// database's entries, renamed to the new one.
async fn mongodb_until(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    orig: &str,
    until: &str,
) -> Result<String, String> {
    let DbTarget::Database {
        name,
        replace: false,
        ..
    } = &r.target
    else {
        return Err("a point in time is restored into a new database".into());
    };
    let end = crate::mongodb::epoch(until)?;
    let plan = crate::load(
        conn,
        &DbItem::Database {
            name: orig.to_string(),
        },
        &r.target,
        &time_stamp(),
    )?;
    let work = ctx.work.join(format!("oplog-{}", time_stamp()));
    let logs = work.join("saved");
    let replay_dir = work.join("replay");
    for d in [&logs, &replay_dir] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let replay: Then<'_> = {
        let (logs, replay_dir) = (logs.clone(), replay_dir.clone());
        Box::pin(async move {
            fetch_logs(ctx, conn, &r.logs, &logs).await?;
            let files = crate::mongodb::chain(crate::mongodb::slices(&logs)?)?;
            let files: Vec<PathBuf> = files.into_iter().filter(|f| f.is_file()).collect();
            let n = crate::mongodb::cut(&files, orig, name, end, &replay_dir.join("oplog.bson"))?;
            (ctx.say)(format!("replaying {n} oplog entries up to {until}"));
            if n == 0 {
                return Ok(());
            }
            let mut keep = Vec::new();
            let cmd = crate::mongodb::replay(conn, &replay_dir, &mut keep)?;
            crate::run(conn.engine, &cmd, LOAD).await.map(drop)
        })
    };
    let out = load_plan(ctx, conn, &r.file, &plan, Some(replay)).await;
    let _ = std::fs::remove_dir_all(&work);
    out?;
    Ok(format!("restored as database {name}, as it was at {until}"))
}

/// The binary log file and position a MySQL dump was taken at, from its
/// first lines.
async fn dump_position(ctx: &RestoreCtx<'_>, file: &str) -> Result<(String, u64), String> {
    let mut child = (ctx.dump)(ctx.snapshot_id, file)?
        .spawn()
        .map_err(|e| format!("could not start restic: {e}"))?;
    let mut head = Vec::new();
    if let Some(o) = child.stdout.as_mut() {
        let _ = o.take(256 << 10).read_to_end(&mut head).await;
    }
    let _ = child.kill().await;
    crate::mysql::position(&String::from_utf8_lossy(&head)).ok_or_else(|| {
        "this backup does not record its binary log position (made without point in time)".into()
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn stamps_are_utc_digits() {
        let s = super::time_stamp();
        assert_eq!(s.len(), 14);
        assert!(s.starts_with("20"));
        assert!(s.chars().all(|c| c.is_ascii_digit()));
    }
}
