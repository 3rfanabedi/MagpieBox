//! Database engines (ADR-008): the commands that list a server's databases,
//! dump one to standard output for restic, and load a dump back, built with
//! the tools installed next to the server. Secrets go to the tools through
//! their environment, never their arguments.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use mb_proto::db::{Container, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use tokio::io::AsyncReadExt;
use zeroize::Zeroizing;

mod bson;
mod cassandra;
mod clickhouse;
mod couchdb;
mod elasticsearch;
mod etcd;
mod firebird;
mod influxdb;
mod mongodb;
mod mysql;
mod neo4j;
mod oracle;
mod postgres;
mod redis;
mod restore;
mod sqlite;
mod sqlserver;

pub use restore::{RestoreCtx, check_folder, restore};

/// A fixed `PATH` for the tools (restic starts its command with an empty
/// environment).
pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Environment for a tool; values may be secrets.
pub type Env = Vec<(String, Zeroizing<String>)>;

/// One program run (no shell). `env` holds secrets; `Debug` hides them.
#[derive(Clone, Default)]
pub struct Cmd {
    pub argv: Vec<String>,
    pub env: Env,
}

impl Cmd {
    /// The engine's tool this runs, for messages: past `env -u …`,
    /// `runuser -u … --` and `docker exec …` (its last-but-one argument
    /// list is the container's command).
    pub fn program(&self) -> String {
        let a = &self.argv;
        let mut i = 0;
        if a.first().is_some_and(|p| p.ends_with("/env")) {
            i = 3;
        }
        if let Some(sep) = a[i.min(a.len())..].iter().position(|x| x == "--")
            && a.get(i)
                .is_some_and(|p| p.ends_with("runuser") || p.ends_with("kubectl"))
        {
            i += sep + 1;
        } else if a
            .get(i)
            .is_some_and(|p| p.ends_with("docker") || p.ends_with("podman"))
        {
            // exec -i [-u user] [-e NAME]… container program …
            let mut j = i + 3;
            while a.get(j).is_some_and(|x| x == "-u" || x == "-e") {
                j += 2;
            }
            i = j + 1;
        }
        a.get(i)
            .or(a.first())
            .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cmd")
            .field("argv", &self.argv)
            .field(
                "env",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// A dump for restic `--stdin-from-command`: the file name in the snapshot
/// and the command that writes it; `keep` (a tool's password file) is
/// removed when the dump is dropped, after the command ran.
#[derive(Debug, Default)]
pub struct Dump {
    pub filename: String,
    pub cmd: Cmd,
    pub keep: Vec<TempFile>,
}

/// A private file or folder in the temporary folder, removed when
/// dropped. Created new (never through an existing name or link).
#[derive(Debug)]
pub struct TempFile {
    path: PathBuf,
    dir: bool,
}

impl TempFile {
    fn name() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "magpiebox-{}-{nanos}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    /// A file holding `content`, readable only by this user.
    pub fn file(content: &str) -> Result<TempFile, String> {
        use std::io::Write;
        let path = TempFile::name();
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let t = TempFile { path, dir: false };
        let mut f = o
            .open(&t.path)
            .map_err(|e| format!("{}: {e}", t.path.display()))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("{}: {e}", t.path.display()))?;
        Ok(t)
    }

    /// An empty folder only this user can enter.
    pub fn dir() -> Result<TempFile, String> {
        let path = TempFile::name();
        // Only Unix sets a mode.
        #[allow(unused_mut)]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(TempFile { path, dir: true })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = if self.dir {
            std::fs::remove_dir_all(&self.path)
        } else {
            std::fs::remove_file(&self.path)
        };
    }
}

/// Loading a dump: commands before (create the database), the one that
/// reads the dump on standard input, commands after it worked (swap a
/// replaced database in), and the undo when something failed.
#[derive(Debug, Default)]
pub struct Load {
    pub before: Vec<Cmd>,
    pub load: Cmd,
    pub after: Vec<Cmd>,
    pub undo: Vec<Cmd>,
    /// Told to the user when it worked.
    pub message: String,
    /// The steps copy whole databases (hours on a big one), not rename.
    pub slow: bool,
    /// Removed when the load is dropped (a tool's password file).
    pub keep: Vec<TempFile>,
}

/// The engine's tool `name`, by absolute path (restic's command has no
/// `PATH`), or the package that provides it.
fn tool(conn: &DbConn, names: &[&str], package: &str) -> Result<String, String> {
    // Every program is in packaging/hub-tools.txt, which install.sh
    // installs on every hub: a new one is added there first.
    debug_assert!(
        names.iter().all(|n| mb_proto::tools::known(n)),
        "{names:?}: add the program to packaging/hub-tools.txt"
    );
    if conn.container.is_some() {
        // Inside the container: its own PATH finds it.
        return Ok(names[0].to_string());
    }
    for n in names {
        for dir in std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .chain(PATH.split(':'))
        {
            let p = Path::new(dir).join(n);
            if p.is_file() {
                return Ok(p.display().to_string());
            }
        }
    }
    Err(format!(
        "{} is not installed on this machine (package {package})",
        names[0]
    ))
}

/// `argv` as the connection runs it: as another OS user and/or inside a
/// container, never with the repository password in its environment.
fn wrap(conn: &DbConn, argv: Vec<String>, env: Vec<(String, Zeroizing<String>)>) -> Cmd {
    let mut out: Vec<String> = Vec::new();
    #[cfg(unix)]
    out.extend(["/usr/bin/env", "-u", "RESTIC_PASSWORD"].map(String::from));
    let mut env = env;
    match &conn.container {
        Some(c) => {
            let (prog, mut lead) = match c {
                Container::Docker { name } | Container::Podman { name } => {
                    let prog = if matches!(c, Container::Docker { .. }) {
                        "docker"
                    } else {
                        "podman"
                    };
                    let mut lead = vec!["exec".to_string(), "-i".into()];
                    if !conn.os_user.is_empty() {
                        lead.extend(["-u".into(), conn.os_user.clone()]);
                    }
                    // `-e NAME` passes the value from this environment.
                    for (k, _) in &env {
                        lead.extend(["-e".into(), k.clone()]);
                    }
                    lead.push(name.clone());
                    (prog, lead)
                }
                Container::Kubectl { namespace, pod } => (
                    "kubectl",
                    vec![
                        "exec".into(),
                        "-i".into(),
                        "-n".into(),
                        namespace.clone(),
                        pod.clone(),
                        "--".into(),
                    ],
                ),
            };
            let prog = tool(
                &DbConn {
                    container: None,
                    ..conn.clone()
                },
                &[prog],
                prog,
            )
            .unwrap_or_else(|_| prog.to_string());
            out.push(prog);
            out.append(&mut lead);
        }
        None if !conn.os_user.is_empty() => {
            out.extend([runuser(), "-u".into(), conn.os_user.clone(), "--".into()]);
        }
        None => {}
    }
    out.extend(argv);
    env.push(("PATH".into(), Zeroizing::new(PATH.into())));
    env.push(("LC_ALL".into(), Zeroizing::new("C".into())));
    Cmd { argv: out, env }
}

fn runuser() -> String {
    ["/usr/sbin/runuser", "/sbin/runuser"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or("runuser")
        .to_string()
}

fn unsupported(e: Engine) -> String {
    format!("{} backups are not available yet", e.label())
}

/// Log in and list the databases.
pub async fn inventory(conn: &DbConn) -> DbInventory {
    let r = match conn.engine {
        Engine::Postgresql => postgres::inventory(conn).await,
        Engine::Mysql => mysql::inventory(conn).await,
        Engine::Redis => redis::inventory(conn).await,
        Engine::Sqlite => sqlite::inventory(conn).await,
        Engine::Sqlserver => sqlserver::inventory(conn).await,
        Engine::Mongodb => mongodb::inventory(conn).await,
        Engine::Etcd => etcd::inventory(conn).await,
        Engine::Firebird => firebird::inventory(conn).await,
        Engine::Couchdb => couchdb::inventory(conn).await,
        Engine::Influxdb => influxdb::inventory(conn).await,
        Engine::Clickhouse => clickhouse::inventory(conn).await,
        Engine::Elasticsearch => elasticsearch::inventory(conn).await,
        Engine::Neo4j => neo4j::inventory(conn).await,
        Engine::Cassandra => cassandra::inventory(conn).await,
        Engine::Oracle => oracle::inventory(conn).await,
    };
    r.unwrap_or_else(|p| DbInventory {
        problems: vec![p],
        ..DbInventory::default()
    })
}

/// The dump of `item` for restic.
pub fn dump(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    options: &std::collections::BTreeMap<String, String>,
) -> Result<Dump, String> {
    match conn.engine {
        Engine::Postgresql => postgres::dump(conn, item, method),
        Engine::Mysql => mysql::dump(conn, item, method, options),
        Engine::Redis => redis::dump(conn, item, method),
        Engine::Sqlite => sqlite::dump(conn, item, method),
        Engine::Mongodb => mongodb::dump(conn, item, method),
        Engine::Firebird => firebird::dump(conn, item, method),
        Engine::Couchdb => couchdb::dump(conn, item, method),
        Engine::Sqlserver
        | Engine::Etcd
        | Engine::Influxdb
        | Engine::Clickhouse
        | Engine::Elasticsearch
        | Engine::Neo4j
        | Engine::Cassandra
        | Engine::Oracle => Err(format!(
            "{} writes its backups as files (stage)",
            conn.engine.label()
        )),
    }
}

/// The engine's server writes `item`'s backup as a file ([`stage`]), not
/// to standard output ([`dump`]).
pub fn staged(engine: Engine, item: &DbItem) -> bool {
    match engine {
        Engine::Sqlserver => matches!(item, DbItem::Database { .. }),
        Engine::Etcd => *item == DbItem::Server,
        Engine::Influxdb | Engine::Elasticsearch | Engine::Oracle => true,
        Engine::Clickhouse | Engine::Neo4j | Engine::Cassandra => {
            matches!(item, DbItem::Database { .. })
        }
        _ => false,
    }
}

/// Where a staged backup (or a staged change log) of one source is
/// written: a stable folder per `key`, so restic sees the same path every
/// run.
pub fn stage_dir(conn: &DbConn, key: &str) -> Result<PathBuf, String> {
    let key = safe_key(key)?;
    Ok(match conn.engine {
        // The server writes there: inside its allowed backups path.
        Engine::Clickhouse => clickhouse::stage_dir(conn, &key),
        Engine::Elasticsearch => elasticsearch::stage_dir(conn, &key),
        Engine::Neo4j => neo4j::stage_dir(&key),
        Engine::Cassandra => cassandra::stage_dir(conn, &key),
        Engine::Oracle => oracle::stage_dir(conn, &key),
        _ => sqlserver::stage_dir(conn, &key),
    })
}

/// Have the server write `item`'s backup into `dir` (emptied first);
/// returns the file to save. The caller removes `dir` afterwards.
pub async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    options: &std::collections::BTreeMap<String, String>,
    dir: &Path,
) -> Result<PathBuf, String> {
    match conn.engine {
        Engine::Sqlserver => sqlserver::stage(conn, item, method, options, dir).await,
        Engine::Etcd => etcd::stage(conn, item, method, dir).await,
        Engine::Influxdb => influxdb::stage(conn, item, method, dir).await,
        Engine::Clickhouse => clickhouse::stage(conn, item, method, dir).await,
        Engine::Elasticsearch => elasticsearch::stage(conn, item, method, dir).await,
        Engine::Neo4j => neo4j::stage(conn, item, options, dir).await,
        Engine::Cassandra => cassandra::stage(conn, item, method, dir).await,
        Engine::Oracle => oracle::stage(conn, item, method, dir).await,
        e => Err(format!("{} backups are not written as files", e.label())),
    }
}

fn safe_key(key: &str) -> Result<String, String> {
    let key: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if key.is_empty() {
        return Err("no name for the backup folder".into());
    }
    Ok(key)
}

/// How to load a dump of `item` into `target` (`Folder` is not a load:
/// the caller writes the file).
pub fn load(conn: &DbConn, item: &DbItem, target: &DbTarget, stamp: &str) -> Result<Load, String> {
    match conn.engine {
        Engine::Postgresql => postgres::load(conn, item, target, stamp),
        Engine::Mysql => mysql::load(conn, item, target, stamp),
        Engine::Redis => redis::load(conn, item, target, stamp),
        Engine::Sqlite => sqlite::load(conn, item, target, stamp),
        Engine::Mongodb => mongodb::load(conn, item, target, stamp),
        Engine::Etcd => etcd::load(conn, item, target, stamp),
        Engine::Firebird => firebird::load(conn, item, target, stamp),
        Engine::Couchdb => Err("CouchDB restores run through _bulk_docs (restore)".into()),
        Engine::Influxdb => Err("InfluxDB restores run influx restore (restore)".into()),
        Engine::Clickhouse => Err("ClickHouse restores run RESTORE (restore)".into()),
        Engine::Elasticsearch => Err("index restores run _restore (restore)".into()),
        Engine::Neo4j => Err("Neo4j restores run neo4j-admin load (restore)".into()),
        Engine::Cassandra => Err("Cassandra restores run nodetool import (restore)".into()),
        Engine::Oracle => Err("Oracle restores run impdp (restore)".into()),
        Engine::Sqlserver => Err("SQL Server restores run RESTORE DATABASE (restore)".into()),
    }
}

/// Where the change log of one run is gathered: `private/<key>`, or when
/// the tools run as another OS user (who cannot enter a private folder),
/// `/var/tmp/magpiebox-db-logs/<key>` (the parent can be passed through
/// but not listed; the folder is that user's alone).
pub fn logs_dir(conn: &DbConn, private: &Path, key: &str) -> Result<PathBuf, String> {
    let key = safe_key(key)?;
    // The server itself writes SQL Server's log backups.
    if conn.engine == Engine::Sqlserver {
        return Ok(sqlserver::stage_dir(conn, &format!("{key}_logs")));
    }
    if conn.os_user.is_empty() {
        return Ok(private.join(key));
    }
    let parent = Path::new("/var/tmp/magpiebox-db-logs");
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o711))
            .map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    Ok(parent.join(key))
}

/// Save the change log since the last run as files in `dir` (emptied
/// first; made private and given to the OS user that runs the tools).
/// Returns how many files were saved.
pub async fn logs(
    conn: &DbConn,
    options: &std::collections::BTreeMap<String, String>,
    dir: &Path,
) -> Result<usize, String> {
    if conn.container.is_some() {
        return Err("point in time is not available for servers in containers yet".into());
    }
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        if !conn.os_user.is_empty() {
            let local = DbConn {
                os_user: String::new(),
                ..conn.clone()
            };
            let argv = vec![
                tool(&local, &["chown"], "coreutils")?,
                format!("{}:", conn.os_user),
                dir.display().to_string(),
            ];
            run(
                conn.engine,
                &wrap(&local, argv, Vec::new()),
                Duration::from_secs(60),
            )
            .await?;
        }
    }
    match conn.engine {
        Engine::Postgresql => postgres::logs(conn, options, dir).await,
        Engine::Mysql => mysql::logs(conn, dir).await,
        Engine::Sqlserver => sqlserver::logs(conn, options, dir).await,
        Engine::Mongodb => mongodb::logs(conn, dir).await,
        e => Err(format!("point in time is not available for {}", e.label())),
    }
}

/// `YYYY-MM-DD hh:mm:ss` from an RFC 3339 UTC time (`…Z`, seconds,
/// optional fraction dropped).
fn check_utc(t: &str) -> Result<String, String> {
    let b = t.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        r.into_iter()
            .all(|i| b.get(i).is_some_and(u8::is_ascii_digit))
    };
    let ok = b.len() >= 20
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19)
        && t.ends_with('Z')
        && (b.len() == 20 || (b[19] == b'.' && digits(20..b.len() - 1)));
    if !ok {
        return Err(format!("{t}: a UTC time like 2026-10-30T17:05:00Z"));
    }
    Ok(format!("{} {}", &t[..10], &t[11..19]))
}

/// What to do with a backup restored to a folder, when that is the only
/// way it comes back.
pub fn folder_next(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::Redis => Some(redis::NEXT),
        Engine::Etcd => Some(etcd::NEXT),
        _ => None,
    }
}

/// The item a snapshot's dump file holds, from its name.
pub fn item_of(engine: Engine, filename: &str) -> DbItem {
    match engine {
        Engine::Postgresql => postgres::item_of(filename),
        Engine::Mysql => mysql::item_of(filename),
        Engine::Redis => redis::item_of(filename),
        Engine::Sqlite => sqlite::item_of(filename),
        Engine::Sqlserver => sqlserver::item_of(filename),
        Engine::Mongodb => mongodb::item_of(filename),
        Engine::Etcd => etcd::item_of(filename),
        Engine::Firebird => firebird::item_of(filename),
        Engine::Couchdb => couchdb::item_of(filename),
        Engine::Influxdb => influxdb::item_of(filename),
        Engine::Clickhouse => clickhouse::item_of(filename),
        Engine::Elasticsearch => elasticsearch::item_of(filename),
        Engine::Neo4j => neo4j::item_of(filename),
        Engine::Cassandra => cassandra::item_of(filename),
        Engine::Oracle => oracle::item_of(filename),
    }
}

/// A database name as a file name in a snapshot (restic refuses `/`).
fn file_name(db: &str, ext: &str) -> String {
    let safe: String = db
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = if safe.starts_with('.') || safe.is_empty() {
        format!("_{safe}")
    } else {
        safe
    };
    format!("{safe}.{ext}")
}

/// Standard output of `cmd`, or why it failed (the last lines of its
/// standard error, explained for `engine`). Killed after `limit`.
pub async fn run(engine: Engine, cmd: &Cmd, limit: Duration) -> Result<String, String> {
    let Some((prog, args)) = cmd.argv.split_first() else {
        return Err("empty command".into());
    };
    let mut c = tokio::process::Command::new(prog);
    c.args(args)
        .env_clear()
        .envs(cmd.env.iter().map(|(k, v)| (k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = c
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", cmd.program()))?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let read = async {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let ro = async {
            if let Some(s) = out.as_mut() {
                let _ = s.take(16 << 20).read_to_end(&mut o).await;
            }
        };
        let re = async {
            if let Some(s) = err.as_mut() {
                let _ = s.take(256 << 10).read_to_end(&mut e).await;
            }
        };
        tokio::join!(ro, re);
        let st = child.wait().await;
        (st, o, e)
    };
    let (st, o, e) = tokio::time::timeout(limit, read).await.map_err(|_| {
        format!(
            "{} did not finish within {} s",
            cmd.program(),
            limit.as_secs()
        )
    })?;
    let st = st.map_err(|e| e.to_string())?;
    let e = String::from_utf8_lossy(&e).into_owned();
    // redis-cli goes on as the default user when its login fails.
    let refused = engine == Engine::Redis && e.contains("AUTH failed");
    if st.success() && !refused {
        return Ok(String::from_utf8_lossy(&o).into_owned());
    }
    Err(failure(engine, e, &o))
}

/// The explained error of a failed tool, from its standard error and, for
/// the tools that print the server's reason there, its standard output.
fn failure(engine: Engine, mut e: String, out: &[u8]) -> String {
    match engine {
        // sqlcmd prints the server's errors on standard output.
        Engine::Sqlserver => e.push_str(&sqlserver::errors(&String::from_utf8_lossy(out))),
        // curl --fail-with-body: the server's reason is the body.
        Engine::Couchdb | Engine::Elasticsearch => {
            e.push('\n');
            e.push_str(String::from_utf8_lossy(out).trim());
        }
        _ => {}
    }
    explain(engine, &e)
}

/// A tool's error output as one line with its likely cause.
pub fn explain(engine: Engine, stderr: &str) -> String {
    let mut lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // etcdctl logs JSON lines around its own `Error:` line.
    if lines.iter().any(|l| l.starts_with("Error:")) {
        lines.retain(|l| !l.starts_with('{'));
    }
    let msg = lines
        .iter()
        .rev()
        .take(3)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join(" / ");
    let low = stderr.to_ascii_lowercase();
    let cause = match engine {
        Engine::Postgresql => postgres::cause(&low),
        Engine::Mysql => mysql::cause(&low),
        Engine::Redis => redis::cause(&low),
        Engine::Sqlite => sqlite::cause(&low),
        Engine::Sqlserver => sqlserver::cause(&low),
        Engine::Mongodb => mongodb::cause(&low),
        Engine::Etcd => etcd::cause(&low),
        Engine::Firebird => firebird::cause(&low),
        Engine::Couchdb => couchdb::cause(&low),
        Engine::Influxdb => influxdb::cause(&low),
        Engine::Clickhouse => clickhouse::cause(&low),
        Engine::Elasticsearch => elasticsearch::cause(&low),
        Engine::Neo4j => neo4j::cause(&low),
        Engine::Cassandra => cassandra::cause(&low),
        Engine::Oracle => oracle::cause(&low),
    }
    .or_else(|| {
        if low.contains("no space left on device") {
            Some("the disk is full")
        } else {
            None
        }
    });
    match cause {
        Some(c) if msg.is_empty() => c.to_string(),
        Some(c) => format!("{c}: {msg}"),
        None if msg.is_empty() => "failed without a message".into(),
        None => msg,
    }
}

/// The text to send to a tool that reads SQL on its standard input.
pub async fn run_sql(
    engine: Engine,
    cmd: &Cmd,
    sql: &str,
    limit: Duration,
) -> Result<String, String> {
    let Some((prog, args)) = cmd.argv.split_first() else {
        return Err("empty command".into());
    };
    let mut c = tokio::process::Command::new(prog);
    c.args(args)
        .env_clear()
        .envs(cmd.env.iter().map(|(k, v)| (k, v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = c
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", cmd.program()))?;
    let mut input = child.stdin.take().ok_or("no stdin")?;
    let sql = sql.to_string();
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let _ = input.write_all(sql.as_bytes()).await;
    });
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "{} did not finish within {} s",
                cmd.program(),
                limit.as_secs()
            )
        })?
        .map_err(|e| e.to_string())?;
    let _ = writer.await;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(failure(
            engine,
            String::from_utf8_lossy(&out.stderr).into_owned(),
            &out.stdout,
        ))
    }
}

/// Where a connection's address points: host and port, or a socket.
#[derive(Debug, PartialEq, Eq)]
enum Address {
    Default,
    Socket(PathBuf),
    Tcp { host: String, port: Option<u16> },
}

fn address(a: &str) -> Result<Address, String> {
    let a = a.trim();
    if a.is_empty() {
        return Ok(Address::Default);
    }
    if a.starts_with('/') {
        return Ok(Address::Socket(PathBuf::from(a)));
    }
    let bad = || format!("{a}: the address is host, host:port or a socket path");
    let (host, port) = match a.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => {
            (h, Some(p.parse::<u16>().map_err(|_| bad())?))
        }
        _ => (a, None),
    };
    let host = host.trim_matches(['[', ']']);
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c))
    {
        return Err(bad());
    }
    Ok(Address::Tcp {
        host: host.to_string(),
        port,
    })
}

/// Check a connection before it is saved (no I/O).
pub fn check(conn: &DbConn) -> Result<(), String> {
    if !conn.engine.supported() {
        return Err(unsupported(conn.engine));
    }
    address(&conn.address)?;
    let name_ok = |s: &str| {
        s.len() <= 128
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-@".contains(c))
    };
    if !name_ok(&conn.username) {
        return Err("user name: up to 128 letters, digits and . _ - @".into());
    }
    if !name_ok(&conn.os_user) {
        return Err("OS user: up to 128 letters, digits and . _ - @".into());
    }
    match &conn.container {
        Some(Container::Docker { name } | Container::Podman { name })
            if !name_ok(name) || name.is_empty() =>
        {
            return Err("container: its name or id".into());
        }
        Some(Container::Kubectl { namespace, pod })
            if !name_ok(namespace) || !name_ok(pod) || pod.is_empty() =>
        {
            return Err("pod: namespace and name".into());
        }
        Some(Container::Kubectl { .. }) if !conn.password.is_empty() => {
            return Err(
                "kubectl cannot pass a password safely: use a login without one inside the pod"
                    .into(),
            );
        }
        _ => {}
    }
    for (k, v) in &conn.options {
        if k.len() > 64 || v.len() > 1024 || v.contains('\0') {
            return Err(format!("option {k}: too long"));
        }
    }
    match conn.engine {
        Engine::Postgresql => postgres::check(conn),
        Engine::Mysql => mysql::check(conn),
        Engine::Redis => redis::check(conn),
        Engine::Sqlite => sqlite::check(conn),
        Engine::Sqlserver => sqlserver::check(conn),
        Engine::Mongodb => mongodb::check(conn),
        Engine::Etcd => etcd::check(conn),
        Engine::Firebird => firebird::check(conn),
        Engine::Couchdb => couchdb::check(conn),
        Engine::Influxdb => influxdb::check(conn),
        Engine::Clickhouse => clickhouse::check(conn),
        Engine::Elasticsearch => elasticsearch::check(conn),
        Engine::Neo4j => neo4j::check(conn),
        Engine::Cassandra => cassandra::check(conn),
        Engine::Oracle => oracle::check(conn),
    }
}

/// SQL string literal: `'…'` with quotes doubled.
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address("").unwrap(), Address::Default);
        assert_eq!(
            address("/run/postgresql").unwrap(),
            Address::Socket("/run/postgresql".into())
        );
        assert_eq!(
            address("db1:5433").unwrap(),
            Address::Tcp {
                host: "db1".into(),
                port: Some(5433)
            }
        );
        assert_eq!(
            address("[fe80::1]:5432").unwrap(),
            Address::Tcp {
                host: "fe80::1".into(),
                port: Some(5432)
            }
        );
        assert_eq!(
            address("fe80::1").unwrap(),
            Address::Tcp {
                host: "fe80::1".into(),
                port: None
            }
        );
        for bad in ["-oProxy", "a b", "h:x", "h;rm"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file_names_have_no_folders() {
        assert_eq!(file_name("app", "pgdump"), "app.pgdump");
        assert_eq!(file_name("a/b", "sql"), "a_b.sql");
        assert_eq!(file_name(".x", "sql"), "_.x.sql");
    }

    #[test]
    fn messages_name_the_tool() {
        let c = |a: &[&str]| Cmd {
            argv: a.iter().map(|s| (*s).to_string()).collect(),
            env: Vec::new(),
        };
        let env = ["/usr/bin/env", "-u", "RESTIC_PASSWORD"];
        assert_eq!(
            c(&[&env[..], &["/usr/bin/sqlite3", "x"]].concat()).program(),
            "sqlite3"
        );
        let ru = [
            &env[..],
            &[
                "/usr/sbin/runuser",
                "-u",
                "postgres",
                "--",
                "/usr/bin/pg_dump",
            ],
        ]
        .concat();
        assert_eq!(c(&ru).program(), "pg_dump");
        let dk = [
            &env[..],
            &[
                "/usr/bin/docker",
                "exec",
                "-i",
                "-u",
                "pg",
                "-e",
                "PGPASSWORD",
                "db",
                "pg_dump",
            ],
        ]
        .concat();
        assert_eq!(c(&dk).program(), "pg_dump");
        assert_eq!(c(&["/bin/ln"]).program(), "ln");
    }

    #[test]
    fn the_repository_password_never_reaches_a_tool() {
        let conn = DbConn {
            engine: Engine::Postgresql,
            address: String::new(),
            username: String::new(),
            password: String::new(),
            os_user: "postgres".into(),
            container: None,
            options: Default::default(),
        };
        let c = wrap(&conn, vec!["/usr/bin/pg_dump".into()], Vec::new());
        assert_eq!(&c.argv[..3], ["/usr/bin/env", "-u", "RESTIC_PASSWORD"]);
        assert!(c.argv.contains(&"postgres".to_string()));
        let docker = DbConn {
            container: Some(Container::Docker { name: "pg".into() }),
            os_user: String::new(),
            ..conn
        };
        let c = wrap(
            &docker,
            vec!["pg_dump".into()],
            vec![("PGPASSWORD".into(), Zeroizing::new("s3cret".into()))],
        );
        assert!(c.argv.windows(2).any(|w| w == ["-e", "PGPASSWORD"]));
        assert!(!c.argv.iter().any(|a| a.contains("s3cret")));
        assert!(!format!("{c:?}").contains("s3cret"));
    }

    #[test]
    fn errors_are_explained() {
        let e = explain(
            Engine::Postgresql,
            "pg_dump: error: connection to server at \"db\" failed: FATAL:  password authentication failed for user \"app\"\n",
        );
        assert!(e.starts_with("the server refused the login"), "{e}");
        let e = explain(
            Engine::Etcd,
            "{\"level\":\"info\",\"msg\":\"fetching snapshot\"}\nError: rpc error: code = Unknown desc = auth: permission denied\n",
        );
        assert_eq!(
            e,
            "the user lacks the root role (a snapshot needs it): Error: rpc error: code = Unknown desc = auth: permission denied"
        );
        let e = explain(Engine::Postgresql, "write failed: No space left on device");
        assert!(e.starts_with("the disk is full"), "{e}");
    }
}
