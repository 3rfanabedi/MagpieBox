//! ClickHouse: `BACKUP DATABASE … TO File(…)` into a folder below the
//! server's allowed backups path (it writes on its own disk, so the tools
//! run on its machine), saved by restic and removed; restored with
//! `RESTORE DATABASE … AS <new>` (only into a name not taken: ClickHouse
//! would merge into an existing database), optionally only some tables,
//! or in place of a database by renaming (Atomic databases).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, Env, address, file_name,
    restore::{RestoreCtx, check_folder, pipe, tar, time_stamp},
    run, tool, wrap,
};

const PACKAGE: &str = "clickhouse-client";
const QUICK: Duration = Duration::from_secs(60);
const LONG: Duration = Duration::from_secs(24 * 3600);
/// Inside the default `backups.allowed_path` (`backups` below the data
/// path); the connection's `folder` names another allowed path.
const FOLDER: &str = "/var/lib/clickhouse/backups/magpiebox";
/// Never backed up: views of the server's state.
const VIRTUAL: [&str; 3] = ["system", "INFORMATION_SCHEMA", "information_schema"];

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err(
            "ClickHouse in a container is not available yet: its backup files stay inside it"
                .into(),
        );
    }
    if !conn.os_user.is_empty() {
        return Err("clickhouse-client logs in over the network: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("ClickHouse is reached by host and port".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            "folder" => {
                if !v.starts_with('/')
                    || v.split('/').any(|s| s == "..")
                    || !v
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
                {
                    return Err(format!(
                        "folder {v}: an absolute path of letters, digits and / . _ -"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "ClickHouse has no option {k}={v} (tls=true, folder=/path)"
                ));
            }
        }
    }
    Ok(())
}

fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty() || db.len() > 206 || db.chars().any(|c| c.is_control() || c == '/') {
        return Err(format!("{db}: a ClickHouse database name, without /"));
    }
    Ok(())
}

/// `` `name` `` with backticks and backslashes escaped.
fn ident(s: &str) -> String {
    format!("`{}`", s.replace('\\', "\\\\").replace('`', "\\`"))
}

/// `'…'` with quotes and backslashes escaped.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let mut args = Vec::new();
    match address(&conn.address)? {
        Address::Default => {}
        Address::Tcp { host, port } => {
            args.extend(["--host".into(), host]);
            if let Some(p) = port {
                args.extend(["--port".into(), p.to_string()]);
            }
        }
        Address::Socket(_) => return Err("ClickHouse is reached by host and port".into()),
    }
    if conn.options.get("tls").is_some_and(|v| v == "true") {
        args.push("--secure".into());
    }
    let mut env = Vec::new();
    if !conn.username.is_empty() {
        env.push((
            "CLICKHOUSE_USER".to_string(),
            Zeroizing::new(conn.username.clone()),
        ));
    }
    if !conn.password.is_empty() {
        env.push((
            "CLICKHOUSE_PASSWORD".to_string(),
            Zeroizing::new(conn.password.clone()),
        ));
    }
    Ok((args, env))
}

fn query(conn: &DbConn, sql: &str) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![tool(conn, &["clickhouse-client", "clickhouse"], PACKAGE)?];
    if argv[0].ends_with("/clickhouse") {
        argv.push("client".into());
    }
    argv.append(&mut args);
    argv.extend([
        "--multiquery".into(),
        "--format".into(),
        "TSV".into(),
        "--query".into(),
        sql.to_string(),
    ]);
    Ok(wrap(conn, argv, env))
}

async fn rows(conn: &DbConn, sql: &str, limit: Duration) -> Result<Vec<Vec<String>>, String> {
    let out = run(Engine::Clickhouse, &query(conn, sql)?, limit).await?;
    Ok(out
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\t').map(String::from).collect())
        .collect())
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let out = rows(
        conn,
        "SELECT 'v', version(), (SELECT path FROM system.disks WHERE name = 'default');\
         SELECT 'd', d.name, d.engine, toString(sum(p.bytes_on_disk)) FROM system.databases d \
         LEFT JOIN (SELECT database, bytes_on_disk FROM system.parts WHERE active) p \
         ON p.database = d.name GROUP BY d.name, d.engine ORDER BY d.name",
        QUICK,
    )
    .await?;
    let inv = parse_inventory(&out);
    if let Some(path) = out
        .iter()
        .find(|r| r.first().is_some_and(|v| v == "v"))
        .and_then(|r| r.get(2))
        && !Path::new(path).is_dir()
    {
        return Err(format!(
            "the server's data folder {path} is not on this machine: ClickHouse writes its \
             backups on its own disk, so back it up with an agent on its machine"
        ));
    }
    Ok(inv)
}

fn parse_inventory(rows: &[Vec<String>]) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for r in rows {
        let f: Vec<&str> = r.iter().map(String::as_str).collect();
        match f.as_slice() {
            ["v", version, ..] => inv.server_version = format!("ClickHouse {version}"),
            ["d", name, engine, bytes] if !VIRTUAL.contains(name) => {
                if *engine != "Atomic" && *engine != "Replicated" {
                    inv.notes.push(format!(
                        "{name} uses the {engine} engine: it can be restored under a new name \
                         but not replaced"
                    ));
                }
                inv.databases.push(Database {
                    name: (*name).to_string(),
                    bytes: bytes.parse().ok().filter(|b| *b > 0),
                    system: false,
                });
            }
            _ => {}
        }
    }
    inv.notes.push(
        "the login needs SHOW, SELECT, BACKUP and FILE (restores also CREATE, INSERT and DROP)"
            .into(),
    );
    inv
}

/// The server's data folder (its owner is the server's OS user).
async fn data_path(conn: &DbConn) -> Result<PathBuf, String> {
    let r = rows(
        conn,
        "SELECT path FROM system.disks WHERE name = 'default'",
        QUICK,
    )
    .await?;
    let p = PathBuf::from(
        r.first()
            .and_then(|r| r.first())
            .ok_or("the server named no data folder")?,
    );
    if !p.is_dir() {
        return Err(format!(
            "the server's data folder {} is not on this machine: back ClickHouse up with an \
             agent on its machine",
            p.display()
        ));
    }
    Ok(p)
}

/// `dir`, new and empty, with every folder made for it owned by the
/// server's OS user (the owner of `data`), so the server can write there.
fn prepare(dir: &Path, data: &Path) -> Result<(), String> {
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = std::fs::remove_dir_all(dir);
    let mut made = Vec::new();
    let mut p = dir.to_path_buf();
    while !p.exists() {
        made.push(p.clone());
        if !p.pop() {
            break;
        }
    }
    std::fs::create_dir_all(dir).map_err(|x| e(dir, x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = std::fs::metadata(data).map_err(|x| e(data, x))?;
        for p in &made {
            std::os::unix::fs::chown(p, Some(m.uid()), Some(m.gid())).map_err(|x| e(p, x))?;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o750))
                .map_err(|x| e(p, x))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (data, made);
    Ok(())
}

/// The folder of one source's backups.
pub(crate) fn stage_dir(conn: &DbConn, key: &str) -> PathBuf {
    Path::new(conn.options.get("folder").map_or(FOLDER, String::as_str)).join(key)
}

pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<PathBuf, String> {
    let DbItem::Database { name } = item else {
        return Err("ClickHouse backups are per database".into());
    };
    if method != Method::Logical {
        return Err("ClickHouse backups are per database".into());
    }
    check_name(name)?;
    let data = data_path(conn).await?;
    prepare(dir, &data)?;
    let out = dir.join(file_name(name, "clickhouse"));
    run(
        Engine::Clickhouse,
        &query(
            conn,
            &format!(
                "BACKUP DATABASE {} TO File({})",
                ident(name),
                lit(&out.display().to_string())
            ),
        )?,
        LONG,
    )
    .await?;
    if !out.is_dir() {
        return Err(format!(
            "the server wrote no backup in {}: is it on another machine?",
            dir.display()
        ));
    }
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    DbItem::Database {
        name: name.strip_suffix(".clickhouse").unwrap_or(name).to_string(),
    }
}

async fn fetch(ctx: &RestoreCtx<'_>, conn: &DbConn, file: &str, into: &Path) -> Result<(), String> {
    let depth = Path::new(file).components().count().saturating_sub(1);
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
    let dump = (ctx.dump)(ctx.snapshot_id, file)?;
    pipe(ctx, Engine::Clickhouse, dump, "restic dump", &untar).await
}

/// Everything below `root` owned like `data`.
#[cfg(unix)]
fn give_all(root: &Path, data: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(data).map_err(|e| e.to_string())?;
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        std::os::unix::fs::lchown(&p, Some(m.uid()), Some(m.gid()))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        if p.is_dir() && !p.is_symlink() {
            for e in std::fs::read_dir(&p).map_err(|e| e.to_string())?.flatten() {
                stack.push(e.path());
            }
        }
    }
    Ok(())
}

async fn exists(conn: &DbConn, name: &str) -> Result<bool, String> {
    let r = rows(
        conn,
        &format!(
            "SELECT count() FROM system.databases WHERE name = {}",
            lit(name)
        ),
        QUICK,
    )
    .await?;
    Ok(r.first().and_then(|r| r.first()).is_some_and(|v| v != "0"))
}

async fn exec(conn: &DbConn, sql: &str, limit: Duration) -> Result<(), String> {
    run(Engine::Clickhouse, &query(conn, sql)?, limit)
        .await
        .map(drop)
}

/// The database name with a suffix, for a restore beside it.
fn derived(name: &str, suffix: &str) -> String {
    let head: String = name.chars().take(200).collect();
    format!("{head}_{suffix}")
}

pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    let DbItem::Database { name: orig } = item else {
        return Err("not a ClickHouse database backup".into());
    };
    if let DbTarget::Folder { path } = &r.target {
        let dir = check_folder(path)?;
        (ctx.say)(format!("writing the backup's files to {}", dir.display()));
        fetch(ctx, conn, &r.file, &dir).await?;
        return Ok(format!(
            "the backup's files are in {}: with that folder in backups.allowed_path, RESTORE \
             DATABASE {} FROM File('{}')",
            dir.display(),
            ident(orig),
            dir.display()
        ));
    }
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = &r.target
    else {
        return Err("a ClickHouse backup is restored into a database or a folder".into());
    };
    check_name(name)?;
    let present = exists(conn, name).await?;
    if present && !*replace {
        return Err(format!(
            "database {name} exists: restore under a new name, or replace it (ClickHouse \
             would merge the backup into it)"
        ));
    }
    if present && !tables.is_empty() {
        return Err("only some tables go into a new database".into());
    }
    let stamp = time_stamp();
    let fresh = if present {
        derived(name, &format!("mb{stamp}"))
    } else {
        name.clone()
    };
    if exists(conn, &fresh).await? {
        return Err(format!("database {fresh} exists"));
    }
    let data = data_path(conn).await?;
    let dir = stage_dir(conn, &format!("restore_{stamp}"));
    prepare(&dir, &data)?;
    let out = async {
        (ctx.say)(format!("fetching the backup of {orig}"));
        fetch(ctx, conn, &r.file, &dir).await?;
        #[cfg(unix)]
        give_all(&dir, &data)?;
        let from = format!("File({})", lit(&dir.display().to_string()));
        (ctx.say)(format!("restoring {fresh}"));
        if tables.is_empty() {
            exec(
                conn,
                &format!(
                    "RESTORE DATABASE {} AS {} FROM {from}",
                    ident(orig),
                    ident(&fresh)
                ),
                LONG,
            )
            .await
        } else {
            let list: Vec<String> = tables
                .iter()
                .map(|t| {
                    format!(
                        "TABLE {}.{} AS {}.{}",
                        ident(orig),
                        ident(t),
                        ident(&fresh),
                        ident(t)
                    )
                })
                .collect();
            exec(conn, &format!("CREATE DATABASE {}", ident(&fresh)), QUICK).await?;
            exec(
                conn,
                &format!("RESTORE {} FROM {from}", list.join(", ")),
                LONG,
            )
            .await
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = out {
        let _ = exec(
            conn,
            &format!("DROP DATABASE IF EXISTS {}", ident(&fresh)),
            QUICK,
        )
        .await;
        return Err(e);
    }
    if !present {
        return Ok(if tables.is_empty() {
            format!("restored as database {name}")
        } else {
            format!("tables {} restored into {name}", tables.join(", "))
        });
    }
    let old = derived(name, &format!("before_{stamp}"));
    exec(
        conn,
        &format!("RENAME DATABASE {} TO {}", ident(name), ident(&old)),
        QUICK,
    )
    .await
    .map_err(|e| format!("{e}; the backup is restored as {fresh}, {name} is unchanged"))?;
    exec(
        conn,
        &format!("RENAME DATABASE {} TO {}", ident(&fresh), ident(name)),
        QUICK,
    )
    .await
    .map_err(|e| format!("{e}; {name} is now {old}, the backup is restored as {fresh}"))?;
    Ok(format!(
        "restored as database {name}; the previous one is kept as {old} (drop it when you no \
         longer need it)"
    ))
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("authentication failed") || low.contains("password is incorrect") {
            "the server refused the login (user or password)"
        } else if low.contains("not enough privileges") {
            "the login lacks a privilege (backups: SHOW, SELECT, BACKUP, FILE; restores also \
             CREATE, INSERT, DROP)"
        } else if low.contains("is not allowed for backups") || low.contains("allowed_path") {
            "the backup folder is not in the server's backups.allowed_path: set the \
             connection's folder to one that is"
        } else if low.contains("connection refused") || low.contains("network_error") {
            "the server could not be reached"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_inventory() {
        assert_eq!(ident("a`b"), "`a\\`b`");
        assert_eq!(lit("o'k"), "'o\\'k'");
        assert_eq!(
            item_of("shop.clickhouse"),
            DbItem::Database {
                name: "shop".into()
            }
        );
        let r = |s: &str| s.split('\t').map(String::from).collect::<Vec<_>>();
        let inv = parse_inventory(&[
            r("v\t26.8.36.3\t/var/lib/clickhouse/"),
            r("d\tINFORMATION_SCHEMA\tMemory\t0"),
            r("d\tdefault\tAtomic\t0"),
            r("d\tlegacy\tOrdinary\t100"),
            r("d\tshop\tAtomic\t8400000"),
            r("d\tsystem\tAtomic\t5"),
        ]);
        assert_eq!(inv.server_version, "ClickHouse 26.8.36.3");
        assert_eq!(inv.databases.len(), 3);
        assert_eq!(inv.databases[0].bytes, None);
        assert!(inv.notes[0].contains("legacy uses the Ordinary engine"));
        let c = DbConn {
            password: "pw".into(),
            ..DbConn::new(Engine::Clickhouse)
        };
        let (args, env) = login(&c).unwrap();
        assert!(args.is_empty() && env[0].0 == "CLICKHOUSE_PASSWORD");
        assert!(
            check(&DbConn {
                options: [("folder".into(), "rel".into())].into(),
                ..c
            })
            .is_err()
        );
    }
}
