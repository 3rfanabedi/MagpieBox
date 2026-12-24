//! Microsoft SQL Server on Linux: `BACKUP DATABASE` / `BACKUP LOG` through
//! `sqlcmd` into a folder the server writes (it cannot write to a pipe),
//! saved by restic and removed; restored with `RESTORE … WITH MOVE`, to a
//! point in time with the log backups and `STOPAT`. The files are on the
//! server's disk, so its tools run on the server's machine.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, Env, address, file_name,
    restore::{RestoreCtx, dump_to_file, fetch_logs, time_stamp},
    run, tool, wrap,
};

const PACKAGE: &str = "mssql-tools18 or sqlcmd";
/// Where Microsoft's packages put `sqlcmd` (not on `PATH`).
const DIRS: [&str; 2] = ["/opt/mssql-tools18/bin", "/opt/mssql-tools/bin"];
const QUICK: Duration = Duration::from_secs(60);
/// A backup or restore of a whole database.
const LONG: Duration = Duration::from_secs(24 * 3600);
const SYSTEM: [&str; 3] = ["master", "model", "msdb"];
/// The backup files' folder unless the connection names one: the server
/// writes there as its own OS user, so not the agent's private folder.
pub(crate) const STAGE: &str = "/var/tmp/magpiebox-db-stage";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if cfg!(windows) {
        return Err("SQL Server on Windows is not available yet".into());
    }
    if conn.container.is_some() {
        return Err(
            "SQL Server in a container is not available yet: its backup files stay inside it"
                .into(),
        );
    }
    if conn.username.is_empty() {
        return Err("SQL Server needs a login (user name and password)".into());
    }
    if !conn.os_user.is_empty() {
        return Err("sqlcmd logs in over the network: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("SQL Server is reached by host and port".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "verify" || v == "trust" => {}
            "folder" => check_folder(v)?,
            _ => {
                return Err(format!(
                    "SQL Server has no option {k}={v} (tls=verify|trust, folder=/path)"
                ));
            }
        }
    }
    Ok(())
}

fn check_folder(p: &str) -> Result<(), String> {
    if !p.starts_with('/')
        || p.split('/').any(|s| s == "..")
        || !p
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    {
        return Err(format!(
            "folder {p}: an absolute path of letters, digits and / . _ -"
        ));
    }
    Ok(())
}

fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty() || db.chars().count() > 128 || db.chars().any(char::is_control) {
        return Err(format!(
            "{db}: a SQL Server database name has 1-128 characters"
        ));
    }
    Ok(())
}

/// `[name]` with `]` doubled.
fn ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

/// `N'…'` with quotes doubled.
fn lit(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

fn sqlcmd(conn: &DbConn) -> Result<String, String> {
    for d in DIRS {
        let p = Path::new(d).join("sqlcmd");
        if p.is_file() {
            return Ok(p.display().to_string());
        }
    }
    tool(conn, &["sqlcmd"], PACKAGE)
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let server = match address(&conn.address)? {
        Address::Default => "tcp:127.0.0.1".to_string(),
        Address::Tcp { host, port: None } => format!("tcp:{host}"),
        Address::Tcp {
            host,
            port: Some(p),
        } => format!("tcp:{host},{p}"),
        Address::Socket(_) => return Err("SQL Server is reached by host and port".into()),
    };
    let mut args = vec![
        "-S".into(),
        server,
        "-U".into(),
        conn.username.clone(),
        // Stop at the first error, with a failing exit code.
        "-b".into(),
        "-l".into(),
        "30".into(),
    ];
    // The tools run on the server's machine, whose certificate is
    // usually self-signed; `tls=verify` checks it.
    if conn.options.get("tls").is_none_or(|v| v != "verify") {
        args.push("-C".into());
    }
    let env = vec![(
        "SQLCMDPASSWORD".to_string(),
        Zeroizing::new(conn.password.clone()),
    )];
    Ok((args, env))
}

/// `sqlcmd` running `sql`: tab-separated, trimmed, with a header line
/// when `headers`.
fn query(conn: &DbConn, sql: &str, headers: bool) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![sqlcmd(conn)?];
    argv.append(&mut args);
    argv.extend(["-W".into(), "-s".into(), "\t".into()]);
    if !headers {
        argv.extend(["-h".into(), "-1".into()]);
    }
    argv.extend(["-Q".into(), format!("SET NOCOUNT ON; {sql}")]);
    Ok(wrap(conn, argv, env))
}

async fn rows(conn: &DbConn, sql: &str, limit: Duration) -> Result<Vec<Vec<String>>, String> {
    let out = run(Engine::Sqlserver, &query(conn, sql, false)?, limit).await?;
    Ok(out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split('\t').map(|f| f.trim().to_string()).collect())
        .collect())
}

/// Rows of a `RESTORE …ONLY` statement, by column name.
async fn named_rows(conn: &DbConn, sql: &str) -> Result<Vec<BTreeMap<String, String>>, String> {
    let out = run(Engine::Sqlserver, &query(conn, sql, true)?, QUICK).await?;
    Ok(parse_named(&out))
}

fn parse_named(out: &str) -> Vec<BTreeMap<String, String>> {
    let mut lines = out.lines().filter(|l| !l.trim().is_empty());
    let Some(head) = lines.next() else {
        return Vec::new();
    };
    let names: Vec<&str> = head.split('\t').map(str::trim).collect();
    lines
        .filter(|l| !l.starts_with("--"))
        .map(|l| {
            names
                .iter()
                .zip(l.split('\t'))
                .map(|(k, v)| ((*k).to_string(), v.trim().to_string()))
                .collect()
        })
        .collect()
}

const VERSION_SQL: &str = "SELECT 'v', CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(50)), \
     CAST(SERVERPROPERTY('Edition') AS nvarchar(100)), \
     CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS nvarchar(260)), \
     CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS nvarchar(260))";

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let tool = sqlcmd(conn)?;
    let out = rows(
        conn,
        &format!(
            "{VERSION_SQL}; \
             SELECT 'd', d.name, d.recovery_model_desc, d.state_desc, \
             (SELECT SUM(CAST(f.size AS bigint)) * 8192 FROM sys.master_files f \
              WHERE f.database_id = d.database_id) \
             FROM sys.databases d WHERE d.name <> 'tempdb' ORDER BY d.name"
        ),
        QUICK,
    )
    .await?;
    let mut inv = parse_inventory(&out);
    inv.tools_version = tool;
    if let Some(data) = out.iter().find(|r| r.first().is_some_and(|v| v == "v")) {
        let path = data.get(3).cloned().unwrap_or_default();
        if !Path::new(&path).is_dir() {
            return Err(format!(
                "the server's data folder {path} is not on this machine: SQL Server writes its \
                 backups on its own disk, so back it up with an agent on its machine"
            ));
        }
    }
    Ok(inv)
}

fn parse_inventory(rows: &[Vec<String>]) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Logical],
        logs: true,
        ..DbInventory::default()
    };
    let mut simple = Vec::new();
    for r in rows {
        let f: Vec<&str> = r.iter().map(String::as_str).collect();
        match f.as_slice() {
            ["v", version, edition, ..] => {
                let year = match version.split('.').next() {
                    Some("17") => "2025 ",
                    Some("16") => "2022 ",
                    Some("15") => "2019 ",
                    Some("14") => "2017 ",
                    _ => "",
                };
                let edition = edition.trim_end_matches(" (64-bit)");
                inv.server_version = format!("SQL Server {year}{version} {edition}");
            }
            ["d", name, model, state, bytes] => {
                if *state != "ONLINE" {
                    inv.notes.push(format!("{name} is {state} and is left out"));
                    continue;
                }
                let system = SYSTEM.contains(name);
                if *model != "FULL" && !system {
                    simple.push(format!("{name} ({model})"));
                }
                inv.databases.push(Database {
                    name: (*name).to_string(),
                    bytes: bytes.parse().ok(),
                    system,
                });
            }
            _ => {}
        }
    }
    if !simple.is_empty() {
        inv.notes.push(format!(
            "point in time needs the FULL recovery model, not used by {}",
            simple.join(", ")
        ));
    }
    inv
}

/// The server's data and log folders and their owner (the server's OS
/// user, who must read and write the backup files).
struct Server {
    data: String,
    log: String,
    #[cfg(unix)]
    owner: (u32, u32),
}

async fn server(conn: &DbConn) -> Result<Server, String> {
    let r = rows(conn, VERSION_SQL, QUICK).await?;
    let v = r
        .iter()
        .find(|r| r.first().is_some_and(|v| v == "v"))
        .ok_or("the server did not say where its data is")?;
    let data = v.get(3).cloned().unwrap_or_default();
    let log = v
        .get(4)
        .cloned()
        .filter(|l| !l.is_empty())
        .unwrap_or(data.clone());
    let meta = std::fs::metadata(&data).map_err(|_| {
        format!(
            "the server's data folder {data} is not on this machine: back SQL Server up with an \
             agent on its machine"
        )
    })?;
    #[cfg(unix)]
    let owner = {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let _ = meta;
    Ok(Server {
        data,
        log,
        #[cfg(unix)]
        owner,
    })
}

/// The folder of one source's (or restore's) backup files.
pub(crate) fn stage_dir(conn: &DbConn, key: &str) -> PathBuf {
    Path::new(conn.options.get("folder").map_or(STAGE, String::as_str)).join(key)
}

/// `dir`, new and empty, the server's own (the parent can be passed
/// through, not listed).
fn prepare(dir: &Path, s: &Server) -> Result<(), String> {
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let parent = dir.parent().ok_or("no parent folder")?;
    std::fs::create_dir_all(parent).map_err(|x| e(parent, x))?;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir(dir).map_err(|x| e(dir, x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o711))
            .map_err(|x| e(parent, x))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|x| e(dir, x))?;
        give(dir, s)?;
    }
    #[cfg(not(unix))]
    let _ = s;
    Ok(())
}

#[cfg(unix)]
fn give(p: &Path, s: &Server) -> Result<(), String> {
    std::os::unix::fs::chown(p, Some(s.owner.0), Some(s.owner.1))
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// Back up `item` into a file in `dir`; the file to save.
pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    options: &BTreeMap<String, String>,
    dir: &Path,
) -> Result<PathBuf, String> {
    let DbItem::Database { name } = item else {
        return Err("SQL Server backups are per database (logins are in master)".into());
    };
    if method != Method::Logical {
        return Err("SQL Server backups are per database".into());
    }
    check_name(name)?;
    let s = server(conn).await?;
    prepare(dir, &s)?;
    let file = dir.join(file_name(name, "bak"));
    // Without point in time a copy: the log chain and the differential
    // base stay another tool's. With it, the full backup starts the chain.
    let copy = if options.get("point_in_time").is_some_and(|v| v == "true") {
        ""
    } else {
        "COPY_ONLY, "
    };
    run(
        Engine::Sqlserver,
        &query(
            conn,
            &format!(
                "BACKUP DATABASE {} TO DISK = {} WITH {copy}CHECKSUM, FORMAT, INIT",
                ident(name),
                lit(&file.display().to_string())
            ),
            false,
        )?,
        LONG,
    )
    .await?;
    if !file.is_file() {
        return Err(format!(
            "the server wrote no backup file in {}: is it on another machine?",
            dir.display()
        ));
    }
    Ok(file)
}

/// `BACKUP LOG` of each database in `options["databases"]` into `dir`.
/// A database without a full backup yet is skipped (this run's full
/// backup starts its chain).
pub(crate) async fn logs(
    conn: &DbConn,
    options: &BTreeMap<String, String>,
    dir: &Path,
) -> Result<usize, String> {
    let s = server(conn).await?;
    prepare(dir, &s)?;
    let names: Vec<&str> = options
        .get("databases")
        .map(|d| d.lines().filter(|l| !l.is_empty()).collect())
        .unwrap_or_default();
    let stamp = time_stamp();
    let models = rows(
        conn,
        "SELECT name, recovery_model_desc FROM sys.databases",
        QUICK,
    )
    .await?;
    let mut n = 0;
    for name in names {
        check_name(name)?;
        // master cannot use FULL: the system databases get full backups.
        if SYSTEM.contains(&name) {
            continue;
        }
        match models.iter().find(|r| r.first().is_some_and(|m| m == name)) {
            Some(r) if r.get(1).is_some_and(|m| m == "FULL") => {}
            Some(r) => {
                return Err(format!(
                    "{name} uses the {} recovery model: point in time needs FULL \
                     (ALTER DATABASE {} SET RECOVERY FULL)",
                    r.get(1).map_or("", String::as_str),
                    ident(name)
                ));
            }
            None => continue,
        }
        let file = dir.join(format!("{stamp}-{}", file_name(name, "trn")));
        let r = run(
            Engine::Sqlserver,
            &query(
                conn,
                &format!(
                    "BACKUP LOG {} TO DISK = {} WITH CHECKSUM, FORMAT, INIT",
                    ident(name),
                    lit(&file.display().to_string())
                ),
                false,
            )?,
            LONG,
        )
        .await;
        match r {
            Ok(_) => n += 1,
            // "no current database backup": the full backup comes next.
            Err(e) if e.contains("no current database backup") => {}
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
    Ok(n)
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    DbItem::Database {
        name: filename
            .strip_suffix(".bak")
            .unwrap_or(filename)
            .to_string(),
    }
}

/// `name` with a suffix, within the 128 characters of a name.
fn derived(name: &str, suffix: &str) -> String {
    let keep = 127usize.saturating_sub(suffix.len());
    let head: String = name.chars().take(keep).collect();
    format!("{head}_{suffix}")
}

/// A name part of a file the server makes.
fn file_part(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect()
}

/// `MOVE` clauses putting each file of the backup in the server's
/// folders under names of the new database.
fn moves(files: &[BTreeMap<String, String>], into: &str, s: &Server) -> Result<String, String> {
    let mut out = Vec::new();
    let mut first_data = true;
    for f in files {
        let logical = f.get("LogicalName").ok_or("the backup lists no files")?;
        let kind = f.get("Type").map_or("D", String::as_str);
        let (dir, ext) = match kind {
            "L" => (&s.log, "ldf"),
            "S" => (&s.data, "fs"),
            _ if first_data => {
                first_data = false;
                (&s.data, "mdf")
            }
            _ => (&s.data, "ndf"),
        };
        let sep = if dir.ends_with('/') { "" } else { "/" };
        out.push(format!(
            "MOVE {} TO {}",
            lit(logical),
            lit(&format!(
                "{dir}{sep}{}_{}.{ext}",
                file_part(into),
                file_part(logical)
            ))
        ));
    }
    if out.is_empty() {
        return Err("the backup lists no files".into());
    }
    Ok(out.join(", "))
}

async fn exists(conn: &DbConn, name: &str) -> Result<bool, String> {
    let r = rows(
        conn,
        &format!("SELECT COALESCE(DB_ID({}), 0)", lit(name)),
        QUICK,
    )
    .await?;
    Ok(r.first().and_then(|r| r.first()).is_some_and(|v| v != "0"))
}

async fn exec(conn: &DbConn, sql: &str, limit: Duration) -> Result<(), String> {
    run(Engine::Sqlserver, &query(conn, sql, false)?, limit)
        .await
        .map(drop)
}

/// The LSN ranges of the log backups in `dir` for database `db`, in
/// order, with their files.
async fn log_chain(
    conn: &DbConn,
    dir: &Path,
    db: &str,
    after: u128,
) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "trn"))
        .collect();
    entries.sort();
    for p in entries {
        let h = named_rows(
            conn,
            &format!(
                "RESTORE HEADERONLY FROM DISK = {}",
                lit(&p.display().to_string())
            ),
        )
        .await?;
        let Some(h) = h.first() else { continue };
        if h.get("DatabaseName").is_none_or(|n| n != db)
            || h.get("BackupType").is_none_or(|t| t != "2")
        {
            continue;
        }
        let lsn = |k: &str| h.get(k).and_then(|v| v.parse::<u128>().ok()).unwrap_or(0);
        found.push((lsn("FirstLSN"), lsn("LastLSN"), p));
    }
    chain(found, after)
}

/// The log backups that follow a full backup ending at `after`, without
/// a gap.
fn chain(mut logs: Vec<(u128, u128, PathBuf)>, after: u128) -> Result<Vec<PathBuf>, String> {
    logs.sort_by_key(|l| l.0);
    let mut out = Vec::new();
    let mut at: Option<u128> = None;
    for (first, last, p) in logs {
        if last <= after {
            continue;
        }
        match at {
            None if first > after => {
                return Err("the saved log backups start after the full backup".into());
            }
            Some(a) if first != a => {
                return Err(
                    "a log backup is missing between two saved ones (a log run was lost)".into(),
                );
            }
            _ => {}
        }
        at = Some(last);
        out.push(p);
    }
    Ok(out)
}

/// `DECLARE @at` as the server's local time of the UTC `until` (STOPAT
/// takes local time).
fn stop_at(until: &str) -> Result<String, String> {
    let t = crate::check_utc(until)?.replace(' ', "T");
    Ok(format!(
        "DECLARE @at datetime2 = DATEADD(minute, DATEPART(TZOFFSET, SYSDATETIMEOFFSET()), \
         CONVERT(datetime2, {}, 126));",
        lit(&t)
    ))
}

/// Restore a database backup into a new database, or in place of one
/// (the old one is kept under another name); with `until`, replay the
/// saved log backups up to that moment.
pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    let DbItem::Database { name: orig } = item else {
        return Err("not a SQL Server database backup".into());
    };
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = &r.target
    else {
        return Err("a SQL Server backup is restored into a database or a folder".into());
    };
    check_name(name)?;
    if !tables.is_empty() {
        return Err("SQL Server backups are restored whole".into());
    }
    if r.until.is_some() && *replace {
        return Err("a point in time is restored into a new database".into());
    }
    let at = r.until.as_deref().map(stop_at).transpose()?;
    let s = server(conn).await?;
    let present = exists(conn, name).await?;
    if present && !*replace {
        return Err(format!(
            "database {name} exists: restore under a new name, or replace it"
        ));
    }
    let stamp = time_stamp();
    let into = if present {
        derived(name, &format!("mb{stamp}"))
    } else {
        name.clone()
    };
    let dir = stage_dir(conn, &format!("restore-{stamp}"));
    prepare(&dir, &s)?;
    let out = restore_in(ctx, conn, r, orig, &into, &dir, &s, at.as_deref()).await;
    if out.is_err() {
        let _ = exec(
            conn,
            &format!(
                "IF DB_ID({l}) IS NOT NULL DROP DATABASE {i}",
                l = lit(&into),
                i = ident(&into)
            ),
            QUICK,
        )
        .await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    out?;
    if !present {
        return Ok(match &r.until {
            Some(u) => format!("restored as database {name}, as it was at {u}"),
            None => format!("restored as database {name}"),
        });
    }
    // Replace: swap the names; the old database is kept.
    let old = derived(name, &format!("before_{stamp}"));
    let swap = format!(
        "BEGIN TRY \
         ALTER DATABASE {n} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         ALTER DATABASE {n} MODIFY NAME = {o}; \
         END TRY BEGIN CATCH \
         IF DB_ID({nl}) IS NOT NULL ALTER DATABASE {n} SET MULTI_USER; \
         THROW; END CATCH; \
         ALTER DATABASE {o} SET MULTI_USER; \
         ALTER DATABASE {f} MODIFY NAME = {n};",
        n = ident(name),
        nl = lit(name),
        o = ident(&old),
        f = ident(&into),
    );
    if let Err(e) = exec(conn, &swap, QUICK).await {
        return Err(format!(
            "{e}; the backup is restored as {into}, {name} is unchanged unless it is now {old}"
        ));
    }
    Ok(format!(
        "restored as database {name}; the previous one is kept as {old} \
         (drop it when you no longer need it)"
    ))
}

#[allow(clippy::too_many_arguments)]
async fn restore_in(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    orig: &str,
    into: &str,
    dir: &Path,
    s: &Server,
    at: Option<&str>,
) -> Result<(), String> {
    let bak = dir.join("full.bak");
    (ctx.say)(format!("writing the backup of {orig} for the server"));
    dump_to_file(ctx, &r.file, &bak).await?;
    #[cfg(unix)]
    give(&bak, s)?;
    let disk = lit(&bak.display().to_string());
    let files = named_rows(conn, &format!("RESTORE FILELISTONLY FROM DISK = {disk}")).await?;
    let moves = moves(&files, into, s)?;
    let recovery = if at.is_some() {
        "NORECOVERY"
    } else {
        "RECOVERY"
    };
    (ctx.say)(format!("restoring {into}"));
    exec(
        conn,
        &format!(
            "RESTORE DATABASE {} FROM DISK = {disk} WITH CHECKSUM, {moves}, {recovery}",
            ident(into)
        ),
        LONG,
    )
    .await?;
    let Some(at) = at else { return Ok(()) };
    let head = named_rows(conn, &format!("RESTORE HEADERONLY FROM DISK = {disk}")).await?;
    let base_last = head
        .first()
        .and_then(|h| h.get("LastLSN"))
        .and_then(|v| v.parse::<u128>().ok())
        .ok_or("the full backup has no LSN")?;
    let _ = std::fs::remove_file(&bak);
    let logs = dir.join("logs");
    std::fs::create_dir(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    fetch_logs(ctx, conn, &r.logs, &logs).await?;
    #[cfg(unix)]
    for e in std::fs::read_dir(&logs)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        give(&e.path(), s)?;
    }
    #[cfg(unix)]
    give(&logs, s)?;
    let chain = log_chain(conn, &logs, orig, base_last).await?;
    (ctx.say)(format!(
        "replaying {} log backup(s) up to {}",
        chain.len(),
        r.until.as_deref().unwrap_or("")
    ));
    for f in &chain {
        exec(
            conn,
            &format!(
                "{at} RESTORE LOG {} FROM DISK = {} WITH CHECKSUM, NORECOVERY, STOPAT = @at",
                ident(into),
                lit(&f.display().to_string())
            ),
            LONG,
        )
        .await?;
    }
    exec(
        conn,
        &format!("RESTORE DATABASE {} WITH RECOVERY", ident(into)),
        LONG,
    )
    .await
}

/// The server's error messages in `sqlcmd` output (the line after each
/// `Msg n, Level 11+` header), without the generic "terminating
/// abnormally" that follows a BACKUP or RESTORE error.
pub(crate) fn errors(out: &str) -> String {
    let mut msgs = Vec::new();
    let mut lines = out.lines();
    while let Some(l) = lines.next() {
        let Some(rest) = l.strip_prefix("Msg ") else {
            continue;
        };
        let level = rest
            .split(", ")
            .find_map(|p| p.strip_prefix("Level "))
            .and_then(|n| n.trim().parse::<u32>().ok())
            .unwrap_or(16);
        if let Some(text) = lines.next()
            && level > 10
            && !text.contains("terminating abnormally")
        {
            msgs.push(text.trim().to_string());
        }
    }
    msgs.join("\n")
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(if low.contains("login failed for user") {
        "the server refused the login (user or password)"
    } else if low.contains("permission denied") || low.contains("does not have permission") {
        "the login lacks a permission (backups: db_backupoperator; restores: dbcreator)"
    } else if low.contains("certificate verify failed")
        || low.contains("certificate chain")
        || low.contains("ssl provider")
    {
        "the server's certificate is not trusted: set tls=trust for its own self-signed one"
    } else if low.contains("cannot open backup device") || low.contains("operating system error") {
        "the server could not use the backup file (its folder must be on the server's machine)"
    } else if low.contains("insufficient space") || low.contains("no space left") {
        "the disk is full"
    } else if low.contains("login timeout expired")
        || low.contains("tcp provider")
        || low.contains("server is not found")
    {
        "the server could not be reached"
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> DbConn {
        DbConn {
            username: "mb".into(),
            password: "pw".into(),
            ..DbConn::new(Engine::Sqlserver)
        }
    }

    #[test]
    fn logins_keep_the_password_out_of_the_arguments() {
        let (args, env) = login(&DbConn {
            address: "db1:1434".into(),
            ..conn()
        })
        .unwrap();
        assert_eq!(&args[..4], ["-S", "tcp:db1,1434", "-U", "mb"]);
        assert!(args.contains(&"-C".to_string()));
        assert!(!args.iter().any(|a| a == "pw"));
        assert_eq!(env[0].0, "SQLCMDPASSWORD");
        let verify = DbConn {
            options: [("tls".into(), "verify".into())].into(),
            ..conn()
        };
        assert!(!login(&verify).unwrap().0.contains(&"-C".to_string()));
        assert!(check(&conn()).is_ok());
        assert!(
            check(&DbConn {
                username: String::new(),
                ..conn()
            })
            .is_err()
        );
        for bad in ["rel/x", "/a/../b", "/a b"] {
            assert!(check_folder(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn quoting() {
        assert_eq!(ident("a]b"), "[a]]b]");
        assert_eq!(lit("o'k"), "N'o''k'");
        assert_eq!(item_of("app.bak"), DbItem::Database { name: "app".into() });
        assert_eq!(derived("app", "before_1"), "app_before_1");
        assert_eq!(derived(&"x".repeat(200), "mb1").chars().count(), 128);
        assert!(
            stop_at("2026-10-31T09:00:00Z")
                .unwrap()
                .contains("N'2026-10-31T09:00:00'")
        );
        assert!(stop_at("yesterday").is_err());
    }

    #[test]
    fn inventory_rows() {
        let r = |s: &str| s.split('\t').map(String::from).collect::<Vec<_>>();
        let inv = parse_inventory(&[
            r(
                "v\t17.0.5035.5\tEnterprise Developer Edition (64-bit)\t/var/opt/mssql/data/\t/var/opt/mssql/data/",
            ),
            r("d\tapp\tFULL\tONLINE\t16777216"),
            r("d\tlegacy\tSIMPLE\tONLINE\t8388608"),
            r("d\tmaster\tSIMPLE\tONLINE\t5000000"),
            r("d\told\tFULL\tOFFLINE\tNULL"),
        ]);
        assert_eq!(
            inv.server_version,
            "SQL Server 2025 17.0.5035.5 Enterprise Developer Edition"
        );
        assert_eq!(inv.databases.len(), 3);
        assert!(inv.databases[2].system);
        assert!(inv.notes.iter().any(|n| n.contains("legacy (SIMPLE)")));
        assert!(!inv.notes.iter().any(|n| n.contains("master")));
        assert!(inv.notes.iter().any(|n| n.contains("old is OFFLINE")));
    }

    #[test]
    fn named_output() {
        let out = "LogicalName\tPhysicalName\tType\n-----------\t---\t----\n\
                   app\t/var/opt/mssql/data/app.mdf\tD\napp_log\t/x/app_log.ldf\tL\n";
        let rows = parse_named(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["Type"], "L");
        let s = Server {
            data: "/d/".into(),
            log: "/l".into(),
            #[cfg(unix)]
            owner: (0, 0),
        };
        let m = moves(&rows, "app copy", &s).unwrap();
        assert_eq!(
            m,
            "MOVE N'app' TO N'/d/app_copy_app.mdf', MOVE N'app_log' TO N'/l/app_copy_app_log.ldf'"
        );
    }

    #[test]
    fn errors_come_from_standard_output() {
        let out = "Processed 8 pages.\n\
                   Msg 4214, Level 16, State 1, Server db, Line 1\n\
                   BACKUP LOG cannot be performed because there is no current database backup.\n\
                   Msg 3013, Level 16, State 1, Server db, Line 1\n\
                   BACKUP LOG is terminating abnormally.\n";
        assert_eq!(
            errors(out),
            "BACKUP LOG cannot be performed because there is no current database backup."
        );
        assert_eq!(
            errors("Msg 5701, Level 0, State 2\nChanged database context\n"),
            ""
        );
    }

    #[test]
    fn log_chains() {
        let p = |s: &str| PathBuf::from(s);
        let logs = vec![(300, 400, p("c")), (100, 200, p("a")), (200, 300, p("b"))];
        assert_eq!(chain(logs.clone(), 250).unwrap(), [p("b"), p("c")]);
        assert_eq!(chain(logs.clone(), 100).unwrap(), [p("a"), p("b"), p("c")]);
        assert!(
            chain(logs.clone(), 50).is_err(),
            "starts after the full backup"
        );
        let gap = vec![(100, 200, p("a")), (250, 300, p("c"))];
        assert!(chain(gap, 150).is_err());
    }
}
