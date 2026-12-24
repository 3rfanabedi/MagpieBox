//! Neo4j: `neo4j-admin database dump` of each database. Neo4j Community
//! only dumps a stopped database, and stopping one means stopping the
//! server, so a source must allow that (`stop_server`): the service is
//! stopped, the dump written into a private folder (the downtime is the
//! dump, not the upload), the service started again in every case, and
//! the file saved. `cypher-shell` lists the databases; `neo4j-admin` runs
//! as the server's OS user so the files keep their owner.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, Env, address, file_name,
    restore::{RestoreCtx, check_folder, dump_to_file, time_stamp},
    run, tool, wrap,
};

const PACKAGE: &str = "neo4j (neo4j-admin) and cypher-shell";
const QUICK: Duration = Duration::from_secs(120);
const DUMP: Duration = Duration::from_secs(12 * 3600);
const FOLDER: &str = "/var/tmp/magpiebox-db-stage";
const DATA: &str = "/var/lib/neo4j/data";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("Neo4j in a container is not available yet".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("Neo4j is reached by host and port (bolt)".into());
    }
    if conn.username.is_empty() || conn.password.is_empty() {
        return Err("Neo4j needs a login (user and password)".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "service"
                if !v.is_empty()
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "@._-".contains(c)) => {}
            "data" if v.starts_with('/') && !v.split('/').any(|s| s == "..") => {}
            _ => return Err(format!("Neo4j has no option {k}={v} (service, data)")),
        }
    }
    Ok(())
}

fn check_name(db: &str) -> Result<(), String> {
    let ok = !db.is_empty()
        && db.len() <= 63
        && db.starts_with(|c: char| c.is_ascii_alphabetic())
        && db
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c));
    if !ok {
        return Err(format!(
            "{db}: a Neo4j database name has letters, digits, . and -, starting with a letter"
        ));
    }
    Ok(())
}

/// The OS user `neo4j-admin` runs as (the files' owner).
fn admin_conn(conn: &DbConn) -> DbConn {
    DbConn {
        os_user: if conn.os_user.is_empty() {
            "neo4j".into()
        } else {
            conn.os_user.clone()
        },
        ..conn.clone()
    }
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let mut args = Vec::new();
    if let Address::Tcp { host, port } = address(&conn.address)? {
        args.extend([
            "-a".into(),
            format!("neo4j://{host}:{}", port.unwrap_or(7687)),
        ]);
    }
    let env = vec![
        (
            "NEO4J_USERNAME".to_string(),
            Zeroizing::new(conn.username.clone()),
        ),
        (
            "NEO4J_PASSWORD".to_string(),
            Zeroizing::new(conn.password.clone()),
        ),
    ];
    Ok((args, env))
}

fn cypher(conn: &DbConn, query: &str) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let local = DbConn {
        os_user: String::new(),
        ..conn.clone()
    };
    let mut argv = vec![tool(&local, &["cypher-shell"], PACKAGE)?];
    argv.append(&mut args);
    argv.extend(["--format".into(), "plain".into(), query.to_string()]);
    Ok(wrap(&local, argv, env))
}

/// `"a", "b"` plain output rows, without the header.
fn plain_rows(out: &str) -> Vec<Vec<String>> {
    out.lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            l.split(", ")
                .map(|f| f.trim().trim_matches('"').to_string())
                .collect()
        })
        .collect()
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let comp = run(
        Engine::Neo4j,
        &cypher(
            conn,
            "CALL dbms.components() YIELD name, versions, edition \
             WHERE name = 'Neo4j Kernel' RETURN versions[0], edition",
        )?,
        QUICK,
    )
    .await?;
    let (version, edition) = plain_rows(&comp)
        .into_iter()
        .next()
        .and_then(|r| Some((r.first()?.clone(), r.get(1)?.clone())))
        .unwrap_or_default();
    let dbs = run(
        Engine::Neo4j,
        &cypher(
            conn,
            "SHOW DATABASES YIELD name, currentStatus RETURN name, currentStatus",
        )?,
        QUICK,
    )
    .await?;
    let mut inv = DbInventory {
        server_version: format!("Neo4j {version} ({edition})"),
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for r in plain_rows(&dbs) {
        let Some(name) = r.first() else { continue };
        inv.databases.push(Database {
            name: name.clone(),
            bytes: None,
            system: name == "system",
        });
    }
    inv.notes.push(
        "Neo4j Community dumps only a stopped database: a source must allow MagpieBox to \
         stop the server for the dump (it starts it again right after)"
            .into(),
    );
    let local = DbConn {
        container: None,
        ..conn.clone()
    };
    inv.tools_version = tool(&local, &["neo4j-admin"], PACKAGE)?;
    let data = conn.options.get("data").map_or(DATA, String::as_str);
    if !Path::new(data).is_dir() {
        return Err(format!(
            "the server's data folder {data} is not on this machine: neo4j-admin works on \
             its files, so back Neo4j up with an agent on its machine (option data for \
             another folder)"
        ));
    }
    Ok(inv)
}

fn service(conn: &DbConn) -> &str {
    conn.options.get("service").map_or("neo4j", String::as_str)
}

async fn systemctl(conn: &DbConn, verb: &str) -> Result<(), String> {
    let local = DbConn {
        os_user: String::new(),
        container: None,
        ..conn.clone()
    };
    let argv = vec![
        tool(&local, &["systemctl"], "systemd")?,
        verb.into(),
        service(conn).to_string(),
    ];
    run(Engine::Neo4j, &wrap(&local, argv, Vec::new()), QUICK)
        .await
        .map(drop)
}

/// A new private folder the server's OS user may write (owner of the data
/// folder).
fn prepare(conn: &DbConn, dir: &Path) -> Result<(), String> {
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let parent = dir.parent().ok_or("no parent folder")?;
    std::fs::create_dir_all(parent).map_err(|x| e(parent, x))?;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir(dir).map_err(|x| e(dir, x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let data = Path::new(conn.options.get("data").map_or(DATA, String::as_str));
        let m = std::fs::metadata(data).map_err(|x| e(data, x))?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o711))
            .map_err(|x| e(parent, x))?;
        std::os::unix::fs::chown(dir, Some(m.uid()), Some(m.gid())).map_err(|x| e(dir, x))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|x| e(dir, x))?;
    }
    #[cfg(not(unix))]
    let _ = conn;
    Ok(())
}

pub(crate) fn stage_dir(key: &str) -> PathBuf {
    Path::new(FOLDER).join(key)
}

/// Stop the server, dump `name` into `dir`, start the server again (also
/// when the dump failed). The file to save.
pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    options: &BTreeMap<String, String>,
    dir: &Path,
) -> Result<PathBuf, String> {
    let DbItem::Database { name } = item else {
        return Err("Neo4j backups are per database".into());
    };
    check_name(name)?;
    if options.get("stop_server").is_none_or(|v| v != "true") {
        return Err(
            "Neo4j Community dumps only a stopped database: allow MagpieBox to stop the \
             server for the dump in this source (it is down for the length of the dump)"
                .into(),
        );
    }
    prepare(conn, dir)?;
    let admin = admin_conn(conn);
    let argv = vec![
        tool(&admin, &["neo4j-admin"], PACKAGE)?,
        "database".into(),
        "dump".into(),
        name.clone(),
        format!("--to-path={}", dir.display()),
        "--overwrite-destination=true".into(),
    ];
    let dump = wrap(&admin, argv, Vec::new());
    systemctl(conn, "stop").await?;
    let r = run(Engine::Neo4j, &dump, DUMP).await;
    let started = systemctl(conn, "start").await;
    r?;
    started.map_err(|e| format!("the dump worked, but the server did not start again: {e}"))?;
    let file = dir.join(format!("{name}.dump"));
    if !file.is_file() {
        return Err(format!("neo4j-admin wrote no {}", file.display()));
    }
    // Saved under the database's name, as the other engines' dumps.
    let out = dir.join(file_name(name, "neo4j.dump"));
    std::fs::rename(&file, &out).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    DbItem::Database {
        name: name.strip_suffix(".neo4j.dump").unwrap_or(name).to_string(),
    }
}

/// `neo4j-admin database load` of the dump in `dir` into `db`.
fn load_cmd(conn: &DbConn, dir: &Path, db: &str) -> Result<Cmd, String> {
    let admin = admin_conn(conn);
    let argv = vec![
        tool(&admin, &["neo4j-admin"], PACKAGE)?,
        "database".into(),
        "load".into(),
        db.to_string(),
        format!("--from-path={}", dir.display()),
        "--overwrite-destination=true".into(),
    ];
    Ok(wrap(&admin, argv, Vec::new()))
}

/// Replace a database with the backup: the server is stopped, the current
/// database dumped aside (loaded back when the load fails) and kept.
pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    let DbItem::Database { name: orig } = item else {
        return Err("not a Neo4j dump".into());
    };
    if let DbTarget::Folder { path } = &r.target {
        let dir = check_folder(path)?;
        let out = dir.join(format!("{orig}.dump"));
        dump_to_file(ctx, &r.file, &out).await?;
        return Ok(format!(
            "{orig}.dump is in {}: with the server stopped, neo4j-admin database load \
             --from-path={} {orig} --overwrite-destination=true",
            dir.display(),
            dir.display()
        ));
    }
    let DbTarget::Database { name, replace, .. } = &r.target else {
        return Err("a Neo4j dump is restored in place of a database or to a folder".into());
    };
    check_name(name)?;
    if !*replace {
        return Err(
            "Neo4j Community has one database: restore to a folder, or replace it (typed \
             confirmation; the current one is kept as a dump)"
                .into(),
        );
    }
    let stamp = time_stamp();
    let dir = stage_dir(&format!("restore_{stamp}"));
    prepare(conn, &dir)?;
    let incoming = dir.join("in");
    let before = dir.join("before");
    for d in [&incoming, &before] {
        std::fs::create_dir(d).map_err(|e| format!("{}: {e}", d.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::metadata(&dir).map_err(|e| e.to_string())?;
            std::os::unix::fs::chown(d, Some(m.uid()), Some(m.gid())).map_err(|e| e.to_string())?;
        }
    }
    (ctx.say)("writing the dump for neo4j-admin".into());
    let file = incoming.join(format!("{name}.dump"));
    dump_to_file(ctx, &r.file, &file).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&dir).map_err(|e| e.to_string())?;
        std::os::unix::fs::chown(&file, Some(m.uid()), Some(m.gid())).map_err(|e| e.to_string())?;
    }
    let admin = admin_conn(conn);
    let keep = wrap(
        &admin,
        vec![
            tool(&admin, &["neo4j-admin"], PACKAGE)?,
            "database".into(),
            "dump".into(),
            name.clone(),
            format!("--to-path={}", before.display()),
        ],
        Vec::new(),
    );
    (ctx.say)(format!("stopping {} to replace {name}", service(conn)));
    systemctl(conn, "stop").await?;
    let out = async {
        run(Engine::Neo4j, &keep, DUMP)
            .await
            .map_err(|e| format!("could not keep the current {name}: {e}"))?;
        if let Err(e) = run(Engine::Neo4j, &load_cmd(conn, &incoming, name)?, DUMP).await {
            let back = run(Engine::Neo4j, &load_cmd(conn, &before, name)?, DUMP).await;
            return Err(match back {
                Ok(_) => format!("{e}; the previous {name} is back"),
                Err(b) => format!("{e}; putting the previous {name} back failed too: {b}"),
            });
        }
        Ok(())
    }
    .await;
    let started = systemctl(conn, "start").await;
    // The previous database stays as a dump beside the folder.
    let kept = Path::new(FOLDER).join(format!("{name}.before-{stamp}.dump"));
    let _ = std::fs::rename(before.join(format!("{name}.dump")), &kept);
    let _ = std::fs::remove_dir_all(&dir);
    out?;
    started.map_err(|e| format!("{name} is replaced, but the server did not start: {e}"))?;
    Ok(format!(
        "{name} replaced and the server started; the previous one is kept as {} \
         (delete it when you no longer need it)",
        kept.display()
    ))
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("authentication")
            && (low.contains("failure") || low.contains("unauthorized"))
        {
            "the server refused the login (user or password)"
        } else if low.contains("database is in use") {
            "the database is running: Neo4j Community dumps only a stopped one"
        } else if low.contains("unable to connect") || low.contains("connection refused") {
            "the server could not be reached"
        } else if low.contains("permission denied") || low.contains("access denied") {
            "neo4j-admin could not use the files (it runs as the server's OS user)"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_rows_and_logins() {
        assert!(check_name("neo4j").is_ok() && check_name("my-db.2").is_ok());
        assert!(check_name("1db").is_err() && check_name("a b").is_err());
        assert_eq!(
            item_of("neo4j.neo4j.dump"),
            DbItem::Database {
                name: "neo4j".into()
            }
        );
        let rows =
            plain_rows("name, currentStatus\n\"neo4j\", \"online\"\n\"system\", \"online\"\n");
        assert_eq!(rows[1], ["system", "online"]);
        let c = DbConn {
            address: "graph.lan".into(),
            username: "neo4j".into(),
            password: "pw".into(),
            ..DbConn::new(Engine::Neo4j)
        };
        let (args, env) = login(&c).unwrap();
        assert_eq!(args, ["-a", "neo4j://graph.lan:7687"]);
        assert_eq!(env[1].0, "NEO4J_PASSWORD");
        assert_eq!(admin_conn(&c).os_user, "neo4j");
        assert!(check(&c).is_ok());
    }
}
