//! MySQL, MariaDB and Percona: `mariadb-dump` / `mysqldump` per database in
//! one transaction; loaded back with `mariadb` / `mysql`.

use std::{collections::BTreeMap, time::Duration};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Dump, Env, Load, address, file_name, run, tool, wrap};

const PACKAGE: &str = "mariadb-client or mysql-client";
const QUICK: Duration = Duration::from_secs(60);
const CLIENT: [&str; 2] = ["mariadb", "mysql"];
const DUMPER: [&str; 2] = ["mariadb-dump", "mysqldump"];
/// Never dumped: views of the server's state.
const VIRTUAL: [&str; 2] = ["information_schema", "performance_schema"];
const SYSTEM: [&str; 2] = ["mysql", "sys"];

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    match conn.options.keys().next() {
        Some(k) => Err(format!("MySQL has no option {k}")),
        None => Ok(()),
    }
}

fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty() || db.len() > 64 || db.starts_with('-') || db.contains(['\0', '/', '\\']) {
        return Err(format!(
            "{db}: a MySQL database name has 1-64 characters, no / or \\, not starting with -"
        ));
    }
    Ok(())
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let mut args = Vec::new();
    match address(&conn.address)? {
        Address::Default => {}
        Address::Socket(p) => args.push(format!("--socket={}", p.display())),
        Address::Tcp { host, port } => {
            args.push("--protocol=TCP".into());
            args.push(format!("--host={host}"));
            if let Some(p) = port {
                args.push(format!("--port={p}"));
            }
        }
    }
    if !conn.username.is_empty() {
        args.push(format!("--user={}", conn.username));
    }
    let mut env = Vec::new();
    if !conn.password.is_empty() {
        // Read by both clients; MySQL 8 calls it deprecated.
        env.push((
            "MYSQL_PWD".to_string(),
            Zeroizing::new(conn.password.clone()),
        ));
    }
    Ok((args, env))
}

fn command(conn: &DbConn, progs: &[&str], extra: Vec<String>) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![tool(conn, progs, PACKAGE)?];
    // Never the user's option files: they could point elsewhere.
    argv.push("--no-defaults".into());
    argv.append(&mut args);
    argv.extend(extra);
    Ok(wrap(conn, argv, env))
}

fn client(conn: &DbConn, extra: Vec<String>) -> Result<Cmd, String> {
    command(conn, &CLIENT, extra)
}

fn sql(conn: &DbConn, statement: &str) -> Result<Cmd, String> {
    client(
        conn,
        vec![
            "--batch".into(),
            "--skip-column-names".into(),
            "-e".into(),
            statement.to_string(),
        ],
    )
}

/// `` `name` `` with backticks doubled.
fn ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let tools = run(
        Engine::Mysql,
        &command(conn, &DUMPER, vec!["--version".into()])?,
        QUICK,
    )
    .await?;
    let out = run(
        Engine::Mysql,
        &sql(
            conn,
            "SELECT 'v', VERSION(), @@log_bin, @@binlog_format; \
             SELECT 'd', s.schema_name, \
             (SELECT SUM(data_length + index_length) FROM information_schema.tables t \
              WHERE t.table_schema = s.schema_name) \
             FROM information_schema.schemata s ORDER BY 2",
        )?,
        QUICK,
    )
    .await?;
    let mut inv = parse_inventory(&out);
    inv.tools_version = tools.trim().to_string();
    Ok(inv)
}

fn parse_inventory(out: &str) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f.as_slice() {
            ["v", version, log_bin, format] => {
                inv.server_version = if version.contains("MariaDB") {
                    format!("MariaDB {}", version.split('-').next().unwrap_or(version))
                } else {
                    format!("MySQL {version}")
                };
                if *log_bin != "1" {
                    inv.notes
                        .push("point in time needs the binary log (log_bin) on".into());
                } else {
                    inv.logs = true;
                    if *format != "ROW" {
                        inv.notes.push(format!(
                            "binlog_format is {format}: a point-in-time restore misses changes \
                             written without the database as the current one; ROW replays all"
                        ));
                    }
                }
            }
            ["d", name, bytes] if !VIRTUAL.contains(name) => inv.databases.push(Database {
                name: (*name).to_string(),
                bytes: bytes.parse().ok(),
                system: SYSTEM.contains(name),
            }),
            _ => {}
        }
    }
    inv
}

pub(crate) fn dump(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    options: &BTreeMap<String, String>,
) -> Result<Dump, String> {
    let DbItem::Database { name } = item else {
        return Err("MySQL backups are per database (users are in the mysql database)".into());
    };
    let dumper = tool(conn, &DUMPER, PACKAGE)?;
    if method != Method::Logical {
        return Err("physical MySQL backups are not available yet".into());
    }
    check_name(name)?;
    let mut extra: Vec<String> = [
        "--routines",
        "--events",
        "--triggers",
        "--hex-blob",
        "--skip-dump-date",
    ]
    .map(String::from)
    .to_vec();
    // InnoDB: one consistent transaction. MyISAM needs the tables locked
    // (writes wait while the dump runs).
    if options.get("lock_tables").is_some_and(|v| v == "true") {
        extra.push("--lock-tables".into());
    } else {
        extra.push("--single-transaction".into());
    }
    // Point in time: the binary log position, for the replay.
    if options.get("source_data").is_some_and(|v| v == "true") {
        extra.push(if dumper.ends_with("mariadb-dump") {
            "--master-data=2".into()
        } else {
            "--source-data=2".into()
        });
    }
    extra.push(name.clone());
    Ok(Dump {
        filename: file_name(name, "sql"),
        cmd: command(conn, &DUMPER, extra)?,
        keep: Vec::new(),
    })
}

const BINLOG: [&str; 2] = ["mariadb-binlog", "mysqlbinlog"];

/// Save the closed binary logs into `dir`: start a new log, then fetch
/// every older one still on the server (restic stores ones saved before
/// only once).
pub(crate) async fn logs(conn: &DbConn, dir: &std::path::Path) -> Result<usize, String> {
    let out = run(
        Engine::Mysql,
        &sql(conn, "FLUSH BINARY LOGS; SHOW BINARY LOGS")?,
        QUICK,
    )
    .await?;
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split('\t').next())
        .filter(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
        .map(String::from)
        .collect();
    // The last one is being written.
    names.pop();
    if names.is_empty() {
        return Ok(0);
    }
    let mut extra: Vec<String> = vec![
        "--read-from-remote-server".into(),
        "--raw".into(),
        format!("--result-file={}/", dir.display()),
    ];
    let n = names.len();
    extra.extend(names);
    run(
        Engine::Mysql,
        &command(conn, &BINLOG, extra)?,
        Duration::from_secs(1800),
    )
    .await?;
    Ok(n)
}

/// `--stop-datetime` from an RFC 3339 UTC time (the tool runs with
/// `TZ=UTC`).
pub(crate) fn stop_datetime(until: &str) -> Result<String, String> {
    crate::check_utc(until)
}

/// The binary log file and position a dump records (`--master-data=2` or
/// `--source-data=2`).
pub(crate) fn position(head: &str) -> Option<(String, u64)> {
    head.lines().find_map(|l| {
        let file_at = l
            .find("MASTER_LOG_FILE='")
            .map(|i| i + 17)
            .or_else(|| l.find("SOURCE_LOG_FILE='").map(|i| i + 17))?;
        let file: String = l[file_at..].chars().take_while(|c| *c != '\'').collect();
        let pos_at = l
            .find("MASTER_LOG_POS=")
            .or_else(|| l.find("SOURCE_LOG_POS="))?
            + 15;
        let pos: String = l[pos_at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        Some((file, pos.parse().ok()?))
    })
}

/// The binary log from `pos` up to `stop`, only what changed `orig`,
/// renamed to `new`, as SQL on standard output.
pub(crate) fn replay(
    conn: &DbConn,
    orig: &str,
    new: &str,
    pos: u64,
    stop: &str,
    files: Vec<String>,
) -> Result<Cmd, String> {
    check_name(orig)?;
    check_name(new)?;
    let local = DbConn {
        container: None,
        ..conn.clone()
    };
    let mut argv = vec![
        tool(&local, &BINLOG, PACKAGE)?,
        "--no-defaults".into(),
        format!("--start-position={pos}"),
        format!("--stop-datetime={stop}"),
        format!("--database={orig}"),
        format!("--rewrite-db={orig}->{new}"),
    ];
    argv.extend(files);
    Ok(wrap(
        &local,
        argv,
        vec![("TZ".into(), Zeroizing::new("UTC".into()))],
    ))
}

/// The client reading SQL into database `name`.
pub(crate) fn client_into(conn: &DbConn, name: &str) -> Result<Cmd, String> {
    client(conn, vec![format!("--database={name}")])
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    DbItem::Database {
        name: filename
            .strip_suffix(".sql")
            .unwrap_or(filename)
            .to_string(),
    }
}

pub(crate) fn load(
    conn: &DbConn,
    item: &DbItem,
    target: &DbTarget,
    _stamp: &str,
) -> Result<Load, String> {
    let DbItem::Database { .. } = item else {
        return Err("not a MySQL database dump".into());
    };
    match target {
        DbTarget::Database {
            name,
            replace,
            tables,
            ..
        } => {
            check_name(name)?;
            if *replace {
                return Err(
                    "MySQL cannot rename a database: restore under a new name, then switch \
                     the application over"
                        .into(),
                );
            }
            if !tables.is_empty() {
                return Err("MySQL dumps are restored whole".into());
            }
            Ok(Load {
                before: vec![sql(conn, &format!("CREATE DATABASE {}", ident(name)))?],
                load: client(conn, vec![format!("--database={name}")])?,
                undo: vec![sql(
                    conn,
                    &format!("DROP DATABASE IF EXISTS {}", ident(name)),
                )?],
                message: format!("restored as database {name}"),
                ..Load::default()
            })
        }
        DbTarget::Globals => Err("MySQL users are restored with the mysql database".into()),
        DbTarget::Folder { .. } => Err("a folder is not loaded".into()),
    }
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("access denied; you need") || low.contains("command denied") {
            "the login lacks a privilege"
        } else if low.contains("access denied for user") {
            "the server refused the login (user or password)"
        } else if low.contains("unknown database") {
            "the database does not exist"
        } else if low.contains("database exists") {
            "it already exists"
        } else if low.contains("can't connect")
            || low.contains("unknown mysql server host")
            || low.contains("unknown server host")
            || low.contains("connection refused")
            || low.contains("lost connection")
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
    fn positions() {
        let head = "-- Alternately, following is the position\n\
                    -- CHANGE MASTER TO MASTER_LOG_FILE='mysql-bin.000002', MASTER_LOG_POS=385;\n";
        assert_eq!(position(head), Some(("mysql-bin.000002".into(), 385)));
        let mysql =
            "-- CHANGE REPLICATION SOURCE TO SOURCE_LOG_FILE='binlog.000007', SOURCE_LOG_POS=157;";
        assert_eq!(position(mysql), Some(("binlog.000007".into(), 157)));
        assert_eq!(position("-- nothing"), None);
        assert_eq!(
            stop_datetime("2026-10-30T17:05:00Z").unwrap(),
            "2026-10-30 17:05:00"
        );
    }

    #[test]
    fn inventory_output() {
        let out = "v\t11.8.3-MariaDB-0+deb13u1 from Debian\t0\tMIXED\n\
                   d\tapp\t32768\n\
                   d\tempty\tNULL\n\
                   d\tinformation_schema\t0\n\
                   d\tmysql\t1000\n";
        let inv = parse_inventory(out);
        assert_eq!(inv.server_version, "MariaDB 11.8.3");
        assert_eq!(inv.databases.len(), 3, "information_schema is never listed");
        assert_eq!(inv.databases[1].bytes, None);
        assert!(inv.databases[2].system);
        assert_eq!(inv.notes.len(), 1);
    }

    #[test]
    fn names() {
        assert_eq!(ident("a`b"), "`a``b`");
        assert!(
            check_name("-x").is_err() && check_name("a/b").is_err() && check_name("app").is_ok()
        );
        assert_eq!(item_of("app.sql"), DbItem::Database { name: "app".into() });
    }
}
