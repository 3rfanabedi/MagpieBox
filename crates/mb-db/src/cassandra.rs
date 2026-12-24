//! Cassandra (and ScyllaDB's compatible tools): `nodetool snapshot` of a
//! keyspace (hard links in the data folder), linked with the keyspace's
//! schema (`cqlsh DESCRIBE KEYSPACE`) into a folder on the same file
//! system, saved by restic; the snapshot and the folder are removed.
//! Restored into a new keyspace: the schema with the keyspace renamed,
//! then `nodetool import` of each table's files. One node's snapshot holds
//! that node's part of the data: every node is backed up.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, TempFile, address, file_name,
    restore::{RestoreCtx, check_folder, pipe, tar, time_stamp},
    run, tool, wrap,
};

const PACKAGE: &str = "cassandra (nodetool and cqlsh)";
const QUICK: Duration = Duration::from_secs(120);
const LONG: Duration = Duration::from_secs(12 * 3600);
const DATA: &str = "/var/lib/cassandra/data";
/// On the data folder's file system, so snapshots are linked, not copied.
const FOLDER: &str = "/var/lib/cassandra/magpiebox";
const SYSTEM: [&str; 7] = [
    "system",
    "system_schema",
    "system_auth",
    "system_distributed",
    "system_traces",
    "system_virtual_schema",
    "system_views",
];
pub(crate) const SCHEMA: &str = "schema.cql";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("Cassandra in a container is not available yet".into());
    }
    if !conn.os_user.is_empty() {
        return Err("nodetool and cqlsh run as root here: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("Cassandra is reached by host and port".into());
    }
    if !conn.username.is_empty() && conn.password.is_empty() {
        return Err("a Cassandra role needs its password".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "data" | "folder" | "java_home"
                if v.starts_with('/') && !v.split('/').any(|s| s == "..") && !v.contains('\0') => {}
            _ => {
                return Err(format!(
                    "Cassandra has no option {k}={v} (data, folder, java_home: absolute paths)"
                ));
            }
        }
    }
    Ok(())
}

/// Unquoted keyspace names only (lowercase, digits, `_`).
fn check_name(ks: &str) -> Result<(), String> {
    let ok = !ks.is_empty()
        && ks.len() <= 48
        && ks.starts_with(|c: char| c.is_ascii_lowercase())
        && ks
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !ok {
        return Err(format!(
            "{ks}: a keyspace name of lowercase letters, digits and _ (up to 48)"
        ));
    }
    Ok(())
}

fn opt<'a>(conn: &'a DbConn, k: &str, default: &'a str) -> &'a str {
    conn.options.get(k).map_or(default, String::as_str)
}

/// `nodetool` (JMX on this machine), with Java from `java_home` when set.
fn nodetool(conn: &DbConn, args: &[&str]) -> Result<Cmd, String> {
    let mut argv = vec![tool(conn, &["nodetool"], PACKAGE)?];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let mut env = Vec::new();
    if let Some(j) = conn.options.get("java_home") {
        env.push(("JAVA_HOME".to_string(), Zeroizing::new(j.clone())));
    }
    Ok(wrap(conn, argv, env))
}

/// `cqlsh` running `cql`, the login in a private credentials file.
fn cqlsh(conn: &DbConn, cql: &str, keep: &mut Vec<TempFile>) -> Result<Cmd, String> {
    let mut argv = vec![tool(conn, &["cqlsh"], PACKAGE)?];
    if !conn.username.is_empty() {
        let f = TempFile::file(&Zeroizing::new(format!(
            "[PlainTextAuthProvider]\nusername = {}\npassword = {}\n",
            conn.username, conn.password
        )))?;
        argv.extend(["--credentials".into(), f.path().display().to_string()]);
        keep.push(f);
    }
    argv.extend(["--no-color".into(), "-e".into(), cql.to_string()]);
    if let Address::Tcp { host, port } = address(&conn.address)? {
        argv.push(host);
        argv.push(port.unwrap_or(9042).to_string());
    }
    // cqlsh writes its history and settings below HOME.
    let home = TempFile::dir()?;
    let env = vec![(
        "HOME".to_string(),
        Zeroizing::new(home.path().display().to_string()),
    )];
    keep.push(home);
    Ok(wrap(conn, argv, env))
}

async fn cql(conn: &DbConn, q: &str) -> Result<String, String> {
    let mut keep = Vec::new();
    run(Engine::Cassandra, &cqlsh(conn, q, &mut keep)?, QUICK).await
}

fn dir_size(p: &Path) -> u64 {
    let mut n = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            if path
                .file_name()
                .is_some_and(|f| f == "snapshots" || f == "backups")
            {
                continue;
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(path),
                Ok(m) => n += m.len(),
                Err(_) => {}
            }
        }
    }
    n
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let version = run(Engine::Cassandra, &nodetool(conn, &["version"])?, QUICK).await?;
    let status = run(Engine::Cassandra, &nodetool(conn, &["status"])?, QUICK).await?;
    let ks = cql(conn, "SELECT keyspace_name FROM system_schema.keyspaces").await?;
    let data = opt(conn, "data", DATA);
    if !Path::new(data).is_dir() {
        return Err(format!(
            "the data folder {data} is not on this machine: snapshots are files of each node, \
             so back Cassandra up with an agent on every node (option data for another folder)"
        ));
    }
    let mut inv = DbInventory {
        server_version: format!(
            "Cassandra {}",
            version
                .lines()
                .find_map(|l| l.strip_prefix("ReleaseVersion:"))
                .unwrap_or("")
                .trim()
        ),
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for name in ks.lines().map(str::trim).filter(|l| {
        !l.is_empty()
            && !l.starts_with("keyspace_name")
            && !l.starts_with('-')
            && !l.starts_with('(')
    }) {
        inv.databases.push(Database {
            name: name.to_string(),
            bytes: Some(dir_size(&Path::new(data).join(name))).filter(|b| *b > 0),
            system: SYSTEM.contains(&name),
        });
    }
    inv.databases.sort_by(|a, b| a.name.cmp(&b.name));
    let nodes = status
        .lines()
        .filter(|l| {
            l.starts_with("UN ")
                || l.starts_with("DN ")
                || l.starts_with("UJ ")
                || l.starts_with("UL ")
        })
        .count();
    if nodes > 1 {
        inv.notes.push(format!(
            "{nodes} nodes: a snapshot holds this node's part of the data; back up every node"
        ));
    }
    inv.notes
        .push("materialized views and secondary index files are rebuilt, not restored".into());
    Ok(inv)
}

/// Link `from`'s files into `to` (the same file system), or copy them.
fn link_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from)
        .map_err(|e| format!("{}: {e}", from.display()))?
        .flatten()
    {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if src.is_dir() {
            link_tree(&src, &dst)?;
        } else if std::fs::hard_link(&src, &dst).is_err() {
            std::fs::copy(&src, &dst).map_err(|x| format!("{}: {x}", src.display()))?;
        }
    }
    Ok(())
}

pub(crate) fn stage_dir(conn: &DbConn, key: &str) -> PathBuf {
    Path::new(opt(conn, "folder", FOLDER)).join(key)
}

fn private(dir: &Path) -> Result<(), String> {
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|x| e(dir, x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The server reads restored files: it may pass through the parent.
        let parent = dir.parent().unwrap_or(dir);
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o711))
            .map_err(|x| e(parent, x))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|x| e(dir, x))?;
    }
    Ok(())
}

pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<PathBuf, String> {
    let DbItem::Database { name } = item else {
        return Err("Cassandra backups are per keyspace".into());
    };
    if method != Method::Logical {
        return Err("Cassandra backups are per keyspace".into());
    }
    check_name(name)?;
    let out = dir.join(file_name(name, "cassandra"));
    private(&out)?;
    let schema = cql(conn, &format!("DESCRIBE KEYSPACE {name}")).await?;
    std::fs::write(out.join(SCHEMA), schema).map_err(|e| format!("{SCHEMA}: {e}"))?;
    let tag = format!(
        "magpiebox-{}",
        dir.file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    run(
        Engine::Cassandra,
        &nodetool(conn, &["snapshot", "-t", &tag, name])?,
        LONG,
    )
    .await?;
    let linked = (|| {
        let ks = Path::new(opt(conn, "data", DATA)).join(name);
        for t in std::fs::read_dir(&ks)
            .map_err(|e| format!("{}: {e}", ks.display()))?
            .flatten()
        {
            let snap = t.path().join("snapshots").join(&tag);
            if !snap.is_dir() {
                continue;
            }
            // `orders-<id>` → `orders`.
            let table = t
                .file_name()
                .to_string_lossy()
                .rsplit_once('-')
                .map_or_else(
                    || t.file_name().to_string_lossy().into_owned(),
                    |(n, _)| n.to_string(),
                );
            link_tree(&snap, &out.join(table))?;
        }
        Ok::<(), String>(())
    })();
    let cleared = run(
        Engine::Cassandra,
        &nodetool(conn, &["clearsnapshot", "-t", &tag, "--", name])?,
        QUICK,
    )
    .await;
    linked?;
    cleared?;
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    DbItem::Database {
        name: name.strip_suffix(".cassandra").unwrap_or(name).to_string(),
    }
}

/// The schema with keyspace `from` renamed to `to` (unquoted names).
pub(crate) fn rename_schema(schema: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(schema.len());
    let b = schema.as_bytes();
    let mut i = 0;
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < b.len() {
        let rest = &schema[i..];
        let before_ok = i == 0 || !word(b[i - 1]);
        if before_ok && rest.starts_with(from) {
            let after = b.get(i + from.len()).copied();
            if after == Some(b'.') || after.is_some_and(|c| !word(c)) {
                out.push_str(to);
                i += from.len();
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
    pipe(ctx, Engine::Cassandra, dump, "restic dump", &untar).await
}

#[cfg(unix)]
fn give_all(root: &Path, like: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(like).map_err(|e| e.to_string())?;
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

pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    let DbItem::Database { name: orig } = item else {
        return Err("not a Cassandra keyspace backup".into());
    };
    if let DbTarget::Folder { path } = &r.target {
        let dir = check_folder(path)?;
        (ctx.say)(format!("writing the snapshot's files to {}", dir.display()));
        fetch(ctx, conn, &r.file, &dir).await?;
        return Ok(format!(
            "the keyspace's {SCHEMA} and one folder per table are in {}: create the schema, \
             then nodetool import <keyspace> <table> <folder> for each table",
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
        return Err("a keyspace is restored into a new keyspace or a folder".into());
    };
    if *replace {
        return Err(
            "a keyspace is restored under a new name: then point the application at it".into(),
        );
    }
    check_name(name)?;
    check_name(orig)?;
    let stamp = time_stamp();
    let dir = stage_dir(conn, &format!("restore_{stamp}"));
    private(&dir)?;
    // Restored files are given to the data folder's owner (Unix).
    #[cfg_attr(not(unix), allow(unused_variables))]
    let data = PathBuf::from(opt(conn, "data", DATA));
    let mut created = false;
    let out = async {
        (ctx.say)(format!("fetching the snapshot of {orig}"));
        fetch(ctx, conn, &r.file, &dir).await?;
        let schema = std::fs::read_to_string(dir.join(SCHEMA))
            .map_err(|e| format!("the backup has no {SCHEMA}: {e}"))?;
        // CREATE KEYSPACE fails when the name is taken: nothing is
        // overwritten.
        (ctx.say)(format!("creating keyspace {name}"));
        let mut keep = Vec::new();
        let new_schema = rename_schema(&schema, orig, name);
        // cqlsh -e fails on whitespace after the last statement.
        let first = new_schema
            .split_inclusive(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        run(Engine::Cassandra, &cqlsh(conn, &first, &mut keep)?, QUICK).await?;
        created = true;
        let rest: String = new_schema.split_inclusive(';').skip(1).collect();
        if !rest.trim().is_empty() {
            run(
                Engine::Cassandra,
                &cqlsh(conn, rest.trim(), &mut keep)?,
                QUICK,
            )
            .await?;
        }
        #[cfg(unix)]
        give_all(&dir, &data)?;
        let mut done = Vec::new();
        for t in std::fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .flatten()
        {
            let table = t.file_name().to_string_lossy().into_owned();
            if !t.path().is_dir() || (!tables.is_empty() && !tables.contains(&table)) {
                continue;
            }
            (ctx.say)(format!("importing {table}"));
            let path = t.path().display().to_string();
            run(
                Engine::Cassandra,
                &nodetool(conn, &["import", name, &table, &path])?,
                LONG,
            )
            .await
            .map_err(|e| format!("{table}: {e}"))?;
            done.push(table);
        }
        Ok::<Vec<String>, String>(done)
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    match out {
        Ok(done) => Ok(format!(
            "restored as keyspace {name} ({} table(s): {})",
            done.len(),
            done.join(", ")
        )),
        Err(e) => {
            if created {
                let _ = cql(conn, &format!("DROP KEYSPACE IF EXISTS {name}")).await;
                // The drop's own snapshot (auto_snapshot) of what we made.
                let _ = run(
                    Engine::Cassandra,
                    &nodetool(conn, &["clearsnapshot", "--all", "--", name])?,
                    QUICK,
                )
                .await;
            }
            Err(e)
        }
    }
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("bad credentials") || low.contains("authenticationfailed") {
            "the server refused the login (role or password)"
        } else if low.contains("unauthorized") {
            "the role lacks a permission (restores need CREATE on all keyspaces)"
        } else if low.contains("already exists") {
            "it already exists"
        } else if low.contains("failed to connect to '127.0.0.1:7199'") || low.contains("jmx") {
            "nodetool could not reach the node's JMX port (7199) on this machine"
        } else if low.contains("unable to connect to any servers")
            || low.contains("connection refused")
        {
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
    fn schemas_are_renamed() {
        let s = "CREATE KEYSPACE shop WITH replication = {'class': 'SimpleStrategy'};\n\
                 CREATE TYPE shop.addr (street text);\n\
                 CREATE TABLE shop.orders (id int PRIMARY KEY, shopkeeper text, home frozen<addr>);\n\
                 CREATE INDEX orders_qty ON shop.orders (qty);\n";
        let r = rename_schema(s, "shop", "shop_r");
        assert!(r.starts_with("CREATE KEYSPACE shop_r WITH"));
        assert!(r.contains("CREATE TABLE shop_r.orders (id int PRIMARY KEY, shopkeeper text"));
        assert!(r.contains("ON shop_r.orders"));
        assert!(!r.contains(" shop.") && r.contains("shopkeeper"));
        assert!(check_name("shop_r").is_ok() && check_name("Shop").is_err());
        assert_eq!(
            item_of("shop.cassandra"),
            DbItem::Database {
                name: "shop".into()
            }
        );
    }
}
