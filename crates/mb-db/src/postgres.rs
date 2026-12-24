//! PostgreSQL: `pg_dump -Fc` per database, `pg_dumpall --globals-only`,
//! `pg_basebackup` for the whole server; `pg_restore` back.

use std::time::Duration;

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Dump, Env, Load, address, file_name, literal, run, tool, wrap};

const PACKAGE: &str = "postgresql-client";
const QUICK: Duration = Duration::from_secs(60);
/// Field separator in `psql` output (never in a database name).
const SEP: char = '\u{1f}';

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    for (k, v) in &conn.options {
        match k.as_str() {
            "sslmode"
                if [
                    "disable",
                    "allow",
                    "prefer",
                    "require",
                    "verify-ca",
                    "verify-full",
                ]
                .contains(&v.as_str()) => {}
            "sslmode" => return Err(format!("sslmode {v}: disable … verify-full")),
            _ => return Err(format!("PostgreSQL has no option {k}")),
        }
    }
    Ok(())
}

/// `-h`, `-p`, `-U` and the environment every tool gets.
fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let mut args = Vec::new();
    match address(&conn.address)? {
        Address::Default => {}
        Address::Socket(p) => args.extend(["-h".into(), p.display().to_string()]),
        Address::Tcp { host, port } => {
            args.extend(["-h".into(), host]);
            if let Some(p) = port {
                args.extend(["-p".into(), p.to_string()]);
            }
        }
    }
    if !conn.username.is_empty() {
        args.extend(["-U".into(), conn.username.clone()]);
    }
    let mut env = vec![
        ("PGAPPNAME".to_string(), Zeroizing::new("magpiebox".into())),
        ("PGCONNECT_TIMEOUT".to_string(), Zeroizing::new("15".into())),
    ];
    if !conn.password.is_empty() {
        env.push(("PGPASSWORD".into(), Zeroizing::new(conn.password.clone())));
    }
    if let Some(m) = conn.options.get("sslmode") {
        env.push(("PGSSLMODE".into(), Zeroizing::new(m.clone())));
    }
    Ok((args, env))
}

/// `--dbname=dbname='…'`: a connection string, so a name starting with `-`
/// or holding `=` stays a name.
fn dbname(db: &str) -> String {
    format!(
        "--dbname=dbname='{}'",
        db.replace('\\', "\\\\").replace('\'', "\\'")
    )
}

/// `"name"` with quotes doubled.
fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty() || db.len() > 63 || db.contains('\0') {
        return Err("a PostgreSQL database name has 1-63 bytes".into());
    }
    Ok(())
}

fn command(conn: &DbConn, prog: &str, extra: Vec<String>) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![tool(conn, &[prog], PACKAGE)?, "--no-password".into()];
    argv.append(&mut args);
    argv.extend(extra);
    Ok(wrap(conn, argv, env))
}

/// `psql` running SQL against `db`, unaligned, tuples only.
fn psql(conn: &DbConn, db: &str, sql: &[&str]) -> Result<Cmd, String> {
    let mut extra: Vec<String> = ["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-F"]
        .map(String::from)
        .to_vec();
    extra.push(SEP.to_string());
    extra.push(dbname(db));
    for s in sql {
        extra.extend(["-c".into(), (*s).to_string()]);
    }
    command(conn, "psql", extra)
}

fn major(version: &str) -> Option<u32> {
    // "pg_dump (PostgreSQL) 17.11 (Debian …)", "17.11", "9.6.24"
    let v = version
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = v.split('.');
    let first: u32 = parts.next()?.parse().ok()?;
    if first < 10 {
        let second: u32 = parts.next()?.parse().ok()?;
        return Some(first * 100 + second);
    }
    Some(first * 100)
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    // `--version` takes no other options.
    let version = wrap(
        conn,
        vec![tool(conn, &["pg_dump"], PACKAGE)?, "--version".into()],
        Vec::new(),
    );
    let tools = run(Engine::Postgresql, &version, QUICK).await?;
    let q = psql(
        conn,
        "postgres",
        &[
            "SELECT 'v', current_setting('server_version'), \
             (SELECT rolreplication OR rolsuper FROM pg_roles WHERE rolname = current_user)",
            "SELECT 'd', datname, \
             CASE WHEN has_database_privilege(datname, 'CONNECT') THEN pg_database_size(datname) END, \
             datistemplate OR datname = 'postgres' \
             FROM pg_database WHERE datallowconn ORDER BY datname",
            "SELECT 's', slot_name, pg_wal_lsn_diff(pg_current_wal_lsn(), restart_lsn)::bigint \
             FROM pg_replication_slots WHERE slot_name LIKE 'magpiebox%'",
        ],
    )?;
    let out = run(Engine::Postgresql, &q, QUICK).await?;
    let mut inv = parse_inventory(&out);
    inv.tools_version = tools.trim().to_string();
    if let (Some(t), Some(s)) = (major(&inv.tools_version), major(&inv.server_version))
        && t < s
    {
        inv.problems.push(format!(
            "pg_dump here ({}) is older than the server ({}): install the client for PostgreSQL {}",
            inv.tools_version,
            inv.server_version,
            s / 100
        ));
    }
    Ok(inv)
}

fn parse_inventory(out: &str) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for line in out.lines() {
        let f: Vec<&str> = line.split(SEP).collect();
        match f.as_slice() {
            ["v", version, replication] => {
                inv.server_version = format!("PostgreSQL {version}");
                if *replication == "t" {
                    inv.methods.push(Method::Physical);
                    inv.logs = true;
                } else {
                    inv.notes.push(
                        "physical backups and point in time need a login with REPLICATION".into(),
                    );
                }
            }
            ["d", name, bytes, system] => inv.databases.push(Database {
                name: (*name).to_string(),
                bytes: bytes.parse().ok(),
                system: *system == "t",
            }),
            ["s", slot, behind] => {
                let behind: u64 = behind.parse().unwrap_or(0);
                if behind > 1 << 30 {
                    inv.notes.push(format!(
                        "replication slot {slot} keeps {} GiB of WAL on the server: \
                         its point-in-time backups are not running",
                        behind >> 30
                    ));
                }
            }
            _ => {}
        }
    }
    inv
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    match (item, method) {
        (DbItem::Database { name }, Method::Logical) => {
            check_name(name)?;
            Ok(Dump {
                filename: file_name(name, "pgdump"),
                cmd: command(
                    conn,
                    "pg_dump",
                    vec!["-Fc".into(), "-Z0".into(), dbname(name)],
                )?,
                keep: Vec::new(),
            })
        }
        (DbItem::Globals, _) => Ok(Dump {
            filename: "globals.sql".into(),
            cmd: command(
                conn,
                "pg_dumpall",
                vec!["--globals-only".into(), dbname("postgres")],
            )?,
            keep: Vec::new(),
        }),
        (DbItem::Server, Method::Physical) => Ok(Dump {
            filename: "base.tar".into(),
            cmd: command(
                conn,
                "pg_basebackup",
                ["-D", "-", "-Ft", "-X", "fetch", "-c", "fast"]
                    .map(String::from)
                    .to_vec(),
            )?,
            keep: Vec::new(),
        }),
        (DbItem::Database { .. }, Method::Physical) => {
            Err("a physical backup is of the whole server".into())
        }
        (DbItem::Server, Method::Logical) => Err("a logical backup is per database".into()),
        (DbItem::Logs, _) => Err("the change log is saved as files, not a dump".into()),
    }
}

/// A slot name MagpieBox made (`magpiebox_…`).
fn check_slot(slot: &str) -> Result<(), String> {
    if !slot.starts_with("magpiebox_")
        || slot.len() > 63
        || !slot
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!("{slot}: not a MagpieBox replication slot"));
    }
    Ok(())
}

/// Save the WAL since the last run into `dir` through the connection's
/// replication slot (made the first time): switch to a new WAL file, then
/// fetch up to the switch with `pg_receivewal`. The slot keeps the WAL on
/// the server until it is fetched.
pub(crate) async fn logs(
    conn: &DbConn,
    options: &std::collections::BTreeMap<String, String>,
    dir: &std::path::Path,
) -> Result<usize, String> {
    let slot = options.get("slot").map(String::as_str).unwrap_or("");
    check_slot(slot)?;
    let make = format!(
        "SELECT pg_create_physical_replication_slot({s}, true) \
         WHERE NOT EXISTS (SELECT 1 FROM pg_replication_slots WHERE slot_name = {s})",
        s = literal(slot)
    );
    run(
        Engine::Postgresql,
        &psql(conn, "postgres", &[&make])?,
        QUICK,
    )
    .await?;
    let end = run(
        Engine::Postgresql,
        &psql(conn, "postgres", &["SELECT pg_switch_wal()"])?,
        QUICK,
    )
    .await?;
    let end = end.trim();
    if end.is_empty() || !end.chars().all(|c| c.is_ascii_hexdigit() || c == '/') {
        return Err(format!("unexpected WAL position {end:?}"));
    }
    let receive = command(
        conn,
        "pg_receivewal",
        vec![
            "-D".into(),
            dir.display().to_string(),
            "--slot".into(),
            slot.to_string(),
            "--endpos".into(),
            end.to_string(),
            "--no-loop".into(),
        ],
    )?;
    run(Engine::Postgresql, &receive, Duration::from_secs(1800)).await?;
    // `pg_switch_wal()` returns the end of the switch record, inside the
    // file it ends, so that file arrives as `.partial`: it holds the whole
    // file's records (the rest after a switch is unused) and is saved
    // under its own name.
    let mut n = 0;
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        match name.strip_suffix(".partial") {
            Some(full) if !dir.join(full).exists() => {
                std::fs::rename(e.path(), dir.join(full)).map_err(|e| e.to_string())?;
                n += 1;
            }
            Some(_) => {
                let _ = std::fs::remove_file(e.path());
            }
            None => n += 1,
        }
    }
    Ok(n)
}

/// A WAL segment file name (timeline, log, segment), e.g.
/// `00000001000000000000000B`.
fn segment(name: &str) -> Option<(u32, u32, u32)> {
    if name.len() != 24 || !name.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let h = |r: std::ops::Range<usize>| u32::from_str_radix(&name[r], 16).ok();
    Some((h(0..8)?, h(8..16)?, h(16..24)?))
}

/// Are the WAL segments from the base backup's start (its
/// `backup_label`) to the newest one there without a gap? Checked for the
/// default 16 MiB segments (256 per log); other sizes are not checked.
pub(crate) fn wal_continuous(backup_label: &str, files: &[String]) -> Result<(), String> {
    let Some(start) = backup_label.lines().find_map(|l| {
        let f = l.strip_prefix("START WAL LOCATION:")?;
        let name = f.split("(file ").nth(1)?.trim_end_matches(')').trim();
        segment(name)
    }) else {
        return Err("the base backup has no backup_label".into());
    };
    let mut segs: Vec<(u32, u32, u32)> = files.iter().filter_map(|f| segment(f)).collect();
    segs.sort_unstable();
    segs.dedup();
    if segs.iter().any(|s| s.2 > 0xff) {
        return Ok(());
    }
    let mut want = start;
    for s in segs.iter().filter(|s| **s >= start && s.0 == start.0) {
        if *s != want {
            return Err(format!(
                "WAL segment {:08X}{:08X}{:08X} is missing",
                want.0, want.1, want.2
            ));
        }
        want = if want.2 == 0xff {
            (want.0, want.1 + 1, 0)
        } else {
            (want.0, want.1, want.2 + 1)
        };
    }
    if want == start {
        return Err("the base backup's first WAL segment is missing".into());
    }
    Ok(())
}

/// `recovery_target_time` from an RFC 3339 UTC time.
pub(crate) fn recovery_time(until: &str) -> Result<String, String> {
    let t = crate::check_utc(until)?;
    Ok(format!("{t}+00"))
}

/// The settings appended to `postgresql.auto.conf` for a point-in-time
/// recovery from `wal`.
pub(crate) fn recovery_settings(wal: &std::path::Path, when: &str) -> String {
    let w = wal.display().to_string().replace('\'', "''");
    format!(
        "\n# MagpieBox point-in-time restore\n\
         restore_command = 'cp \"{w}/%f\" \"%p\"'\n\
         recovery_target_time = '{when}'\n\
         recovery_target_action = 'promote'\n"
    )
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    match filename {
        "globals.sql" => DbItem::Globals,
        "base.tar" => DbItem::Server,
        f => DbItem::Database {
            name: f.strip_suffix(".pgdump").unwrap_or(f).to_string(),
        },
    }
}

/// A name for a database made by a restore: `<name>_<suffix>`, within
/// PostgreSQL's 63 bytes.
fn derived(name: &str, suffix: &str) -> String {
    let room = 63 - suffix.len() - 1;
    let mut cut = name.len().min(room);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}_{suffix}", &name[..cut])
}

pub(crate) fn load(
    conn: &DbConn,
    item: &DbItem,
    target: &DbTarget,
    stamp: &str,
) -> Result<Load, String> {
    match (item, target) {
        (DbItem::Globals, DbTarget::Globals) => Ok(Load {
            load: command(
                conn,
                "psql",
                ["-X", "-q", "-v", "ON_ERROR_STOP=0", "-f", "-"]
                    .map(String::from)
                    .into_iter()
                    .chain([dbname("postgres")])
                    .collect(),
            )?,
            message: "roles and tablespaces applied; ones that already existed keep their \
                      settings except what the backup changes (passwords, attributes)"
                .into(),
            ..Load::default()
        }),
        (
            DbItem::Database { .. },
            DbTarget::Database {
                name,
                replace,
                tables,
                no_owner,
            },
        ) => {
            check_name(name)?;
            let restore = |into: &str| -> Result<Cmd, String> {
                let mut extra: Vec<String> = vec!["--exit-on-error".into()];
                if tables.is_empty() {
                    extra.push("--single-transaction".into());
                } else if *replace {
                    extra.extend(["--clean".into(), "--if-exists".into()]);
                }
                if *no_owner {
                    extra.extend(["--no-owner".into(), "--no-acl".into()]);
                }
                for t in tables {
                    extra.extend(["-t".into(), t.clone()]);
                }
                extra.push(dbname(into));
                command(conn, "pg_restore", extra)
            };
            let sql = |s: &str| psql(conn, "postgres", &[s]);
            if !tables.is_empty() {
                return Ok(Load {
                    load: restore(name)?,
                    message: format!("tables {} restored into {name}", tables.join(", ")),
                    ..Load::default()
                });
            }
            if !*replace {
                return Ok(Load {
                    before: vec![sql(&format!("CREATE DATABASE {}", ident(name)))?],
                    load: restore(name)?,
                    undo: vec![sql(&format!("DROP DATABASE IF EXISTS {}", ident(name)))?],
                    message: format!("restored as database {name}"),
                    ..Load::default()
                });
            }
            // Replace: load into a new database, then swap names. The old
            // one is kept for the admin to drop.
            let fresh = derived(name, &format!("mb{stamp}"));
            let old = derived(name, &format!("before_{stamp}"));
            let swap = format!(
                "DO $$BEGIN \
                 IF EXISTS (SELECT 1 FROM pg_database WHERE datname = {n}) THEN \
                 PERFORM pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = {n} AND pid <> pg_backend_pid(); \
                 EXECUTE 'ALTER DATABASE ' || quote_ident({n}) || ' RENAME TO ' || quote_ident({o}); \
                 END IF; \
                 EXECUTE 'ALTER DATABASE ' || quote_ident({f}) || ' RENAME TO ' || quote_ident({n}); \
                 END$$",
                n = literal(name),
                o = literal(&old),
                f = literal(&fresh),
            );
            Ok(Load {
                before: vec![sql(&format!("CREATE DATABASE {}", ident(&fresh)))?],
                load: restore(&fresh)?,
                after: vec![sql(&swap)?],
                undo: vec![sql(&format!("DROP DATABASE IF EXISTS {}", ident(&fresh)))?],
                message: format!(
                    "restored as database {name}; the previous one is kept as {old} \
                     (drop it when you no longer need it)"
                ),
                ..Load::default()
            })
        }
        (DbItem::Server, DbTarget::Database { .. } | DbTarget::Globals) => {
            Err("a physical backup is restored to a folder".into())
        }
        (DbItem::Globals, DbTarget::Database { .. }) => {
            Err("roles and tablespaces are applied to the server, not to a database".into())
        }
        (DbItem::Database { .. }, DbTarget::Globals) => {
            Err("a database dump is restored into a database".into())
        }
        (DbItem::Logs, _) => Err("a change log is restored with a point in time".into()),
        (_, DbTarget::Folder { .. }) => Err("a folder is not loaded".into()),
    }
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(if low.contains("peer authentication failed") {
        "the server only lets its own OS user in this way: set the OS user (e.g. postgres)"
    } else if low.contains("password authentication failed")
        || low.contains("authentication failed")
        || low.contains("no password supplied")
    {
        "the server refused the login (user or password)"
    } else if low.contains("no pg_hba.conf entry") && low.contains("replication") {
        "physical backups need a replication line for this login in pg_hba.conf"
    } else if low.contains("no pg_hba.conf entry") {
        "the server does not accept this login from this machine (pg_hba.conf)"
    } else if low.contains("server version mismatch") {
        "the PostgreSQL client here is older than the server"
    } else if low.contains("must be superuser or replication role")
        || low.contains("permission denied to start wal sender")
        || low.contains("must have replication")
    {
        "physical backups need a login with REPLICATION"
    } else if low.contains("permission denied for function pg_switch_wal") {
        "point in time needs: GRANT EXECUTE ON FUNCTION pg_switch_wal() TO the login"
    } else if low.contains("permission denied") {
        "the login lacks a permission"
    } else if low.contains("does not exist") && low.contains("database") {
        "the database does not exist"
    } else if low.contains("already exists") {
        "it already exists"
    } else if low.contains("could not connect")
        || low.contains("connection refused")
        || low.contains("could not translate host name")
        || low.contains("timeout expired")
        || low.contains("no such file or directory") && low.contains("socket")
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
            engine: Engine::Postgresql,
            address: "db1:5433".into(),
            username: "backup".into(),
            password: "pw".into(),
            os_user: String::new(),
            container: None,
            options: [("sslmode".to_string(), "require".to_string())].into(),
        }
    }

    #[test]
    fn names_stay_names() {
        assert_eq!(dbname("app"), "--dbname=dbname='app'");
        assert_eq!(dbname("-x='y"), "--dbname=dbname='-x=\\'y'");
        assert_eq!(ident("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(derived(&"a".repeat(70), "mb1").len(), 63);
    }

    #[test]
    fn versions() {
        assert_eq!(
            major("pg_dump (PostgreSQL) 17.11 (Debian 17.11-0+deb13u1)"),
            Some(1700)
        );
        assert_eq!(major("PostgreSQL 9.6.24"), Some(906));
        assert_eq!(major("PostgreSQL 16beta1"), None);
    }

    #[test]
    fn inventory_output() {
        let s = SEP;
        let out = format!(
            "v{s}17.11 (Debian 17.11-0+deb13u1){s}f\nd{s}app{s}7820847{s}f\nd{s}postgres{s}7611183{s}t\nd{s}secret{s}{s}f\nd{s}template1{s}7611183{s}t\n"
        );
        let inv = parse_inventory(&out);
        assert_eq!(
            inv.server_version,
            "PostgreSQL 17.11 (Debian 17.11-0+deb13u1)"
        );
        assert_eq!(inv.methods, vec![Method::Logical]);
        assert_eq!(inv.databases.len(), 4);
        assert_eq!(inv.databases[0].bytes, Some(7_820_847));
        assert!(inv.databases[1].system && !inv.databases[0].system);
        assert_eq!(inv.databases[2].bytes, None, "no CONNECT right");
    }

    #[test]
    fn dumps_carry_the_login_but_not_the_password() {
        // The tools must be installed where the tests run (CI installs
        // postgresql-client).
        let d = dump(
            &conn(),
            &DbItem::Database { name: "app".into() },
            Method::Logical,
        )
        .unwrap();
        assert_eq!(d.filename, "app.pgdump");
        let a = d.cmd.argv.join(" ");
        assert!(a.contains("-h db1 -p 5433 -U backup"), "{a}");
        assert!(a.contains("-Fc -Z0 --dbname=dbname='app'"), "{a}");
        assert!(!a.contains("pw"));
        assert!(
            d.cmd
                .env
                .iter()
                .any(|(k, v)| k == "PGPASSWORD" && v.as_str() == "pw")
        );
        assert!(
            d.cmd
                .env
                .iter()
                .any(|(k, v)| k == "PGSSLMODE" && v.as_str() == "require")
        );
        assert!(dump(&conn(), &DbItem::Server, Method::Logical).is_err());
    }

    #[test]
    fn a_replace_keeps_the_old_database() {
        let l = load(
            &conn(),
            &DbItem::Database { name: "app".into() },
            &DbTarget::Database {
                name: "app".into(),
                replace: true,
                tables: vec![],
                no_owner: false,
            },
            "20261030",
        )
        .unwrap();
        assert!(
            l.before[0]
                .argv
                .iter()
                .any(|a| a == "CREATE DATABASE \"app_mb20261030\"")
        );
        let swap = l.after[0].argv.join(" ");
        assert!(swap.contains("'app_before_20261030'"), "{swap}");
        assert!(!swap.contains("DROP"), "the old database is never dropped");
        assert!(
            l.undo[0]
                .argv
                .iter()
                .any(|a| a.contains("DROP DATABASE IF EXISTS \"app_mb20261030\""))
        );
        assert!(l.message.contains("app_before_20261030"));
    }

    #[test]
    fn wal_gaps_are_found() {
        let label = "START WAL LOCATION: 0/A000028 (file 00000001000000000000000A)\nCHECKPOINT LOCATION: 0/A000080\n";
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(
            wal_continuous(
                label,
                &f(&["00000001000000000000000A", "00000001000000000000000B"])
            )
            .is_ok()
        );
        let e = wal_continuous(
            label,
            &f(&["00000001000000000000000A", "00000001000000000000000C"]),
        )
        .unwrap_err();
        assert!(e.contains("00000001000000000000000B"), "{e}");
        // Older files and the next log are fine.
        assert!(
            wal_continuous(
                label,
                &f(&["000000010000000000000009", "00000001000000000000000A"])
            )
            .is_ok()
        );
        let l2 = "START WAL LOCATION: 0/FF000028 (file 0000000100000000000000FF)\n";
        assert!(
            wal_continuous(
                l2,
                &f(&["0000000100000000000000FF", "000000010000000100000000"])
            )
            .is_ok()
        );
        assert!(wal_continuous(label, &f(&["00000001000000000000000B"])).is_err());
        assert!(wal_continuous("", &f(&[])).is_err());
    }

    #[test]
    fn recovery_settings() {
        assert_eq!(
            recovery_time("2026-10-30T17:05:00Z").unwrap(),
            "2026-10-30 17:05:00+00"
        );
        assert!(recovery_time("2026-10-30 17:05").is_err());
        let s = super::recovery_settings(std::path::Path::new("/r/magpiebox_wal"), "T");
        assert!(
            s.contains("restore_command = 'cp \"/r/magpiebox_wal/%f\" \"%p\"'"),
            "{s}"
        );
        assert!(check_slot("magpiebox_01a18db8da33").is_ok());
        assert!(check_slot("other").is_err() && check_slot("magpiebox_x'y").is_err());
    }

    #[test]
    fn file_names_map_back_to_items() {
        assert_eq!(
            item_of("app.pgdump"),
            DbItem::Database { name: "app".into() }
        );
        assert_eq!(item_of("globals.sql"), DbItem::Globals);
        assert_eq!(item_of("base.tar"), DbItem::Server);
    }
}
