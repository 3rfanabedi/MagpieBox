//! Firebird: `gbak -b` of each database to standard output, restored with
//! `gbak -c` from standard input into a new database. A Firebird server has
//! no list of its databases: the connection names them (paths or aliases),
//! and on the server's own machine the aliases in `databases.conf` are
//! added.

use std::{path::Path, time::Duration};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Dump, Env, Load, address, file_name, run_sql, tool, wrap};

const PACKAGE: &str = "firebird4.0-utils (or firebird3.0-utils)";
const QUICK: Duration = Duration::from_secs(60);
const ISQL: [&str; 2] = ["isql-fb", "isql"];
/// Where packages keep the aliases.
const ALIASES: [&str; 5] = [
    "/etc/firebird/5.0/databases.conf",
    "/etc/firebird/4.0/databases.conf",
    "/etc/firebird/3.0/databases.conf",
    "/opt/firebird/databases.conf",
    "/etc/firebird/databases.conf",
];

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("Firebird is reached by host and port".into());
    }
    if conn.username.is_empty() {
        return Err("Firebird needs a login (e.g. SYSDBA or a user with a backup role)".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "databases" => {
                for d in v.lines().map(str::trim).filter(|d| !d.is_empty()) {
                    check_name(d)?;
                }
            }
            _ => return Err(format!("Firebird has no option {k} (databases)")),
        }
    }
    Ok(())
}

/// A database path or alias.
fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty()
        || db.len() > 1024
        || db.starts_with('-')
        || db.chars().any(|c| c.is_control() || c == '\'' || c == '"')
        || db.split('/').any(|s| s == "..")
    {
        return Err(format!(
            "{db}: a database path or alias, without quotes or .. and not starting with -"
        ));
    }
    Ok(())
}

/// `host/port:database` as the tools take it.
fn target(conn: &DbConn, db: &str) -> Result<String, String> {
    check_name(db)?;
    Ok(match address(&conn.address)? {
        Address::Default => format!("localhost:{db}"),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            match port {
                Some(p) => format!("{h}/{p}:{db}"),
                None => format!("{h}:{db}"),
            }
        }
        Address::Socket(_) => return Err("Firebird is reached by host and port".into()),
    })
}

fn login(conn: &DbConn) -> Env {
    vec![
        (
            "ISC_USER".to_string(),
            Zeroizing::new(conn.username.clone()),
        ),
        (
            "ISC_PASSWORD".to_string(),
            Zeroizing::new(conn.password.clone()),
        ),
    ]
}

fn command(conn: &DbConn, progs: &[&str], args: Vec<String>) -> Result<Cmd, String> {
    let mut argv = vec![tool(conn, progs, PACKAGE)?];
    argv.extend(args);
    Ok(wrap(conn, argv, login(conn)))
}

/// The databases the connection names, then the local aliases.
fn names(conn: &DbConn) -> Vec<String> {
    let mut out: Vec<String> = conn
        .options
        .get("databases")
        .map(|d| {
            d.lines()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let local = matches!(address(&conn.address), Ok(Address::Default))
        || matches!(address(&conn.address), Ok(Address::Tcp { ref host, .. }) if host == "localhost" || host == "127.0.0.1");
    if local && conn.container.is_none() {
        for f in ALIASES {
            if let Ok(s) = std::fs::read_to_string(f) {
                out.extend(aliases(&s));
                break;
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

/// The aliases of a `databases.conf`, without the security database.
fn aliases(conf: &str) -> Vec<String> {
    let mut depth = 0;
    let mut out = Vec::new();
    for l in conf.lines() {
        let l = l.split('#').next().unwrap_or("").trim();
        if l.starts_with('{') {
            depth += 1;
        }
        if l.ends_with('}') {
            depth -= 1;
            continue;
        }
        if depth > 0 {
            continue;
        }
        if let Some((name, _)) = l.split_once('=') {
            let name = name.trim();
            if !name.is_empty()
                && !name.eq_ignore_ascii_case("security.db")
                && check_name(name).is_ok()
            {
                out.push(name.to_string());
            }
        }
    }
    out
}

const PROBE: &str = "SET HEADING OFF;\nSELECT 'mb|' || rdb$get_context('SYSTEM', 'ENGINE_VERSION') || '|' || \
     (mon$pages * mon$page_size) FROM mon$database;\n";

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let mut inv = DbInventory {
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    let names = names(conn);
    if names.is_empty() {
        return Err(
            "name the databases (paths or aliases on the server): a Firebird server has no \
             list of its databases"
                .into(),
        );
    }
    let mut first_err = None;
    for n in names {
        let cmd = command(conn, &ISQL, vec!["-q".into(), target(conn, &n)?])?;
        match run_sql(Engine::Firebird, &cmd, PROBE, QUICK).await {
            Ok(out) => {
                let (version, bytes) = parse_probe(&out);
                if inv.server_version.is_empty() && !version.is_empty() {
                    inv.server_version = format!("Firebird {version}");
                }
                inv.databases.push(Database {
                    name: n,
                    bytes,
                    system: false,
                });
            }
            Err(e) => {
                inv.notes.push(format!("{n}: {e}"));
                first_err.get_or_insert(e);
            }
        }
    }
    if inv.databases.is_empty() {
        return Err(first_err.unwrap_or_else(|| "no database answered".into()));
    }
    inv.tools_version = tool(conn, &["gbak"], PACKAGE)?;
    Ok(inv)
}

fn parse_probe(out: &str) -> (String, Option<u64>) {
    out.lines()
        .find_map(|l| {
            let mut f = l.trim().strip_prefix("mb|")?.split('|');
            Some((
                f.next()?.trim().to_string(),
                f.next().and_then(|b| b.trim().parse().ok()),
            ))
        })
        .unwrap_or_default()
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    let DbItem::Database { name } = item else {
        return Err("Firebird backups are per database".into());
    };
    if method != Method::Logical {
        return Err("Firebird backups are gbak backups".into());
    }
    // -g: no garbage collection while reading (less load, same data).
    let args = vec![
        "-b".into(),
        "-g".into(),
        target(conn, name)?,
        "stdout".into(),
    ];
    Ok(Dump {
        filename: file_name(name.trim_start_matches('/'), "fbk"),
        cmd: command(conn, &["gbak"], args)?,
        keep: Vec::new(),
    })
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    DbItem::Database {
        name: filename
            .strip_suffix(".fbk")
            .unwrap_or(filename)
            .to_string(),
    }
}

pub(crate) fn load(
    conn: &DbConn,
    _item: &DbItem,
    target_db: &DbTarget,
    _stamp: &str,
) -> Result<Load, String> {
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = target_db
    else {
        return Err("a Firebird backup is restored into a new database or a folder".into());
    };
    if *replace {
        return Err(
            "a Firebird backup is restored into a new database (gbak would overwrite the \
             live one): restore under a new path, then switch the application over"
                .into(),
        );
    }
    if !tables.is_empty() {
        return Err("Firebird backups are restored whole".into());
    }
    let local = Path::new(name);
    if !(local.is_absolute() || !name.contains('/')) {
        return Err(format!(
            "{name}: an absolute path on the server, or an alias"
        ));
    }
    // gbak -c refuses an existing database, so nothing is overwritten.
    Ok(Load {
        load: command(
            conn,
            &["gbak"],
            vec!["-c".into(), "stdin".into(), target(conn, name)?],
        )?,
        message: format!(
            "restored as database {name} (owned by the restoring login; the server's OS user \
             owns the file)"
        ),
        ..Load::default()
    })
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(if low.contains("user name and password are not defined") {
        "the server refused the login (user or password)"
    } else if low.contains("no permission") {
        "the login lacks a privilege (backups: a default role with USE_GBAK_UTILITY, \
             SELECT_ANY_OBJECT_IN_DATABASE and ACCESS_ANY_OBJECT_IN_DATABASE; restores: \
             GRANT CREATE DATABASE)"
    } else if low.contains("failed to create database") || low.contains("file exists") {
        "the new database could not be created (it exists, or the login may not create one)"
    } else if low.contains("i/o error") || low.contains("no such file") {
        "the database file was not found or cannot be read by the server"
    } else if low.contains("unable to complete network request")
        || low.contains("connection refused")
    {
        "the server could not be reached"
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_names() {
        let c = DbConn {
            username: "MBBACKUP".into(),
            password: "pw".into(),
            ..DbConn::new(Engine::Firebird)
        };
        assert_eq!(
            target(&c, "/srv/fb/shop.fdb").unwrap(),
            "localhost:/srv/fb/shop.fdb"
        );
        let r = DbConn {
            address: "db1:3051".into(),
            ..c.clone()
        };
        assert_eq!(target(&r, "shop").unwrap(), "db1/3051:shop");
        assert!(target(&c, "/a/../b").is_err() && target(&c, "x'y").is_err());
        // Needs gbak on this machine.
        if let Ok(d) = dump(
            &c,
            &DbItem::Database {
                name: "/srv/fb/shop.fdb".into(),
            },
            Method::Logical,
        ) {
            assert_eq!(d.filename, "srv_fb_shop.fdb.fbk");
            assert!(!d.cmd.argv.iter().any(|a| a == "pw"));
            assert!(d.cmd.env.iter().any(|(k, _)| k == "ISC_PASSWORD"));
        }
        assert!(
            check(&DbConn {
                username: String::new(),
                ..c
            })
            .is_err()
        );
    }

    #[test]
    fn aliases_and_probe() {
        let conf = "# comment\nemployee = $(dir_sampleDb)/employee.fdb\n\
                    security.db = $(dir_secDb)/security4.fdb\n{\n  RemoteAccess = false\n}\n\
                    shop = /srv/fb/shop.fdb # main\n";
        assert_eq!(aliases(conf), ["employee", "shop"]);
        assert_eq!(
            parse_probe("\nmb|4.0.5|19939328\n"),
            ("4.0.5".to_string(), Some(19_939_328))
        );
    }
}
