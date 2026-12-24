//! SQLite: database files on the agent's machine. Each file is dumped as SQL
//! with `sqlite3 .dump` inside one read transaction (consistent while the
//! application writes); loaded back into a new file, or into the existing
//! one with `.restore` (SQLite's backup API, safe while it is open).

use std::path::{Path, PathBuf};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};

use crate::{Dump, Load, file_name, run, tool, wrap};

const PACKAGE: &str = "sqlite3";
const QUICK: std::time::Duration = std::time::Duration::from_secs(60);
/// Folders below the address that are searched for database files.
const DEPTH: usize = 4;
const MAX_FILES: usize = 1000;
const MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// Wait for an application's write lock instead of failing at once
/// (checkpoints lock briefly, even in WAL mode).
const BUSY: &str = ".timeout 60000";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if !conn.address.starts_with('/') {
        return Err(
            "SQLite: the address is a database file or a folder, as an absolute path".into(),
        );
    }
    check_path(&conn.address)?;
    if conn.container.is_some() {
        return Err(
            "SQLite files are read on the agent's machine: give the folder the container \
             keeps them in"
                .into(),
        );
    }
    if !conn.username.is_empty() || !conn.password.is_empty() {
        return Err("SQLite has no login: leave user and password empty".into());
    }
    match conn.options.keys().next() {
        Some(k) => Err(format!("SQLite has no option {k}")),
        None => Ok(()),
    }
}

/// No quotes (they end a dot-command's argument), no control characters.
fn check_path(p: &str) -> Result<(), String> {
    if p.is_empty() || p.len() > 1024 || p.chars().any(|c| c.is_control() || c == '\'' || c == '"')
    {
        return Err(format!("{p}: a path without quotes or control characters"));
    }
    Ok(())
}

/// The folder the databases' names are relative to, and the one file when
/// the address names a file.
fn base(conn: &DbConn) -> (PathBuf, Option<String>) {
    let a = Path::new(&conn.address);
    if a.is_file()
        && let (Some(dir), Some(name)) = (a.parent(), a.file_name())
    {
        return (dir.to_path_buf(), Some(name.to_string_lossy().into_owned()));
    }
    (a.to_path_buf(), None)
}

/// The file a database name (relative to the connection's folder, or
/// absolute for a restore) stands for; never outside it through `..`.
fn resolve(conn: &DbConn, name: &str) -> Result<PathBuf, String> {
    check_path(name)?;
    let p = Path::new(name);
    // Not `Path::components`: it drops `.` parts silently.
    if name
        .split('/')
        .enumerate()
        .any(|(i, part)| matches!(part, "." | "..") || (part.is_empty() && i > 0))
    {
        return Err(format!("{name}: a file name without empty, . or .. parts"));
    }
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        base(conn).0.join(p)
    })
}

fn is_sqlite(p: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 16];
    std::fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == MAGIC)
}

/// The database files below `dir` (symbolic links are not followed).
fn find(dir: &Path, rel: &str, depth: usize, out: &mut Vec<Database>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        if out.len() >= MAX_FILES {
            return;
        }
        let Ok(t) = e.file_type() else { continue };
        let fname = e.file_name().to_string_lossy().into_owned();
        let name = if rel.is_empty() {
            fname.clone()
        } else {
            format!("{rel}/{fname}")
        };
        if t.is_dir() && depth > 0 {
            find(&e.path(), &name, depth - 1, out);
        } else if t.is_file()
            && !["-wal", "-shm", "-journal"]
                .iter()
                .any(|s| fname.ends_with(s))
            && check_path(&name).is_ok()
            && is_sqlite(&e.path())
        {
            let wal =
                std::fs::metadata(format!("{}-wal", e.path().display())).map_or(0, |m| m.len());
            out.push(Database {
                name,
                bytes: e.metadata().ok().map(|m| m.len() + wal),
                system: false,
            });
        }
    }
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let sqlite3 = tool(conn, &["sqlite3"], PACKAGE)?;
    let version = run(
        Engine::Sqlite,
        &wrap(conn, vec![sqlite3, "--version".into()], Vec::new()),
        QUICK,
    )
    .await?;
    let version = version.split_whitespace().next().unwrap_or("").to_string();
    let mut inv = DbInventory {
        server_version: format!("SQLite {version}"),
        tools_version: format!("sqlite3 {version}"),
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    let (dir, one) = base(conn);
    match one {
        Some(name) => find_one(&dir, &name, &mut inv),
        None if dir.is_dir() => {
            find(&dir, "", DEPTH, &mut inv.databases);
            if inv.databases.len() >= MAX_FILES {
                inv.notes.push(format!(
                    "only the first {MAX_FILES} database files are listed"
                ));
            }
        }
        None => inv
            .problems
            .push(format!("{} is not a file or folder here", dir.display())),
    }
    if inv.databases.is_empty() && inv.problems.is_empty() {
        inv.notes.push(format!(
            "no SQLite database files in {} (searched {DEPTH} folders deep)",
            conn.address
        ));
    }
    Ok(inv)
}

fn find_one(dir: &Path, name: &str, inv: &mut DbInventory) {
    let p = dir.join(name);
    if is_sqlite(&p) {
        inv.databases.push(Database {
            name: name.to_string(),
            bytes: std::fs::metadata(&p).ok().map(|m| m.len()),
            system: false,
        });
    } else {
        inv.problems
            .push(format!("{} is not an SQLite database", p.display()));
    }
}

/// One read transaction, so the pragmas `.dump` leaves out (the schema
/// version applications migrate by, the WAL mode) match the dump.
pub(crate) fn dump_argv(sqlite3: String, file: &Path) -> Vec<String> {
    vec![
        sqlite3,
        "-bail".into(),
        "-cmd".into(),
        BUSY.into(),
        "-readonly".into(),
        file.display().to_string(),
        "BEGIN".into(),
        "SELECT 'PRAGMA user_version=' || user_version || ';' FROM pragma_user_version".into(),
        "SELECT 'PRAGMA application_id=' || application_id || ';' FROM pragma_application_id"
            .into(),
        "SELECT 'PRAGMA journal_mode=wal;' FROM pragma_journal_mode WHERE journal_mode = 'wal'"
            .into(),
        ".dump".into(),
    ]
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    let DbItem::Database { name } = item else {
        return Err("SQLite backups are per database file".into());
    };
    if method != Method::Logical {
        return Err("SQLite files are saved as a dump".into());
    }
    let file = resolve(conn, name)?;
    Ok(Dump {
        filename: file_name(name, "sql"),
        cmd: wrap(
            conn,
            dump_argv(tool(conn, &["sqlite3"], PACKAGE)?, &file),
            Vec::new(),
        ),
        keep: Vec::new(),
    })
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    DbItem::Database {
        name: filename
            .strip_suffix(".sql")
            .unwrap_or(filename)
            .to_string(),
    }
}

/// Into a new file next to the target, then linked into place (refused
/// when the target exists) or, replacing, copied into the target with
/// `.restore` after a copy of the old content (`VACUUM INTO`: one read
/// transaction, where `.backup` starts over at every write by the
/// application and may never finish).
pub(crate) fn load(
    conn: &DbConn,
    item: &DbItem,
    target: &DbTarget,
    stamp: &str,
) -> Result<Load, String> {
    let DbItem::Database { .. } = item else {
        return Err("not an SQLite dump".into());
    };
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = target
    else {
        return Err(match target {
            DbTarget::Globals => "SQLite has no users".into(),
            _ => "a folder is not loaded".into(),
        });
    };
    if !tables.is_empty() {
        return Err("SQLite dumps are restored whole".into());
    }
    let file = resolve(conn, name)?;
    let shown = file.display().to_string();
    let temp = format!("{shown}.restoring-{stamp}");
    let sqlite3 = tool(conn, &["sqlite3"], PACKAGE)?;
    let local = |argv: Vec<String>| wrap(conn, argv, Vec::new());
    let rm = local(vec![
        tool(conn, &["rm"], "coreutils")?,
        "-f".into(),
        temp.clone(),
    ]);
    let load = local(vec![
        sqlite3.clone(),
        "-bail".into(),
        "-cmd".into(),
        BUSY.into(),
        temp.clone(),
    ]);
    if *replace {
        let old = format!("{shown}.before-{stamp}");
        return Ok(Load {
            load,
            after: vec![
                local(vec![
                    sqlite3.clone(),
                    "-bail".into(),
                    "-cmd".into(),
                    BUSY.into(),
                    shown.clone(),
                    format!("VACUUM INTO '{old}'"),
                ]),
                local(vec![
                    sqlite3,
                    "-bail".into(),
                    "-cmd".into(),
                    BUSY.into(),
                    shown.clone(),
                    format!(".restore '{temp}'"),
                ]),
                rm.clone(),
            ],
            // A failed `.restore` leaves the target as it was: the copy of
            // the old content is not needed (nor whole, if it failed).
            undo: vec![local(vec![
                tool(conn, &["rm"], "coreutils")?,
                "-f".into(),
                temp.clone(),
                old.clone(),
                format!("{old}-journal"),
            ])],
            message: format!("replaced {shown}; its old content is kept as {old}"),
            slow: true,
            ..Load::default()
        });
    }
    Ok(Load {
        load,
        // `ln` fails when the target exists: never overwritten.
        after: vec![
            local(vec![
                tool(conn, &["ln"], "coreutils")?,
                "-T".into(),
                temp.clone(),
                shown.clone(),
            ]),
            rm.clone(),
        ],
        undo: vec![rm],
        message: format!(
            "restored as {shown}, readable only by {}: give it to the application's user \
             if it runs as another one",
            if conn.os_user.is_empty() {
                "the agent's user"
            } else {
                &conn.os_user
            }
        ),
        slow: true,
        ..Load::default()
    })
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("database is locked") || low.contains("database is busy") {
            "the application holds a lock on the file; try again when it is idle"
        } else if low.contains("file is not a database") || low.contains("malformed") {
            "the file is not a healthy SQLite database"
        } else if low.contains("unable to open database") || low.contains("permission denied") {
            "the file cannot be opened (missing, or not readable by the OS user)"
        } else if low.contains("file exists") {
            "a file with that name already exists"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(address: &str) -> DbConn {
        DbConn {
            address: address.into(),
            ..DbConn::new(Engine::Sqlite)
        }
    }

    #[test]
    fn names_stay_in_the_folder() {
        let c = conn("/srv/app");
        assert_eq!(
            resolve(&c, "data/app.db").unwrap(),
            Path::new("/srv/app/data/app.db")
        );
        assert_eq!(
            resolve(&c, "/var/new.db").unwrap(),
            Path::new("/var/new.db")
        );
        assert!(resolve(&c, "../etc/x").is_err());
        assert!(resolve(&c, "a/./b").is_err());
        assert!(resolve(&c, "it's.db").is_err());
        assert!(check(&conn("srv/app")).is_err());
        assert!(check(&conn("/srv/app")).is_ok());
        assert!(
            check(&DbConn {
                password: "x".into(),
                ..conn("/srv")
            })
            .is_err()
        );
    }

    #[test]
    fn finds_database_files() {
        let d = std::env::temp_dir().join(format!("mb-sqlite-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let mut db = MAGIC.to_vec();
        db.resize(4096, 0);
        std::fs::write(d.join("sub/a.db"), &db).unwrap();
        std::fs::write(d.join("sub/a.db-wal"), &db).unwrap();
        std::fs::write(d.join("notes.txt"), b"hello, not a database").unwrap();
        let mut found = Vec::new();
        find(&d, "", DEPTH, &mut found);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "sub/a.db");
        assert_eq!(found[0].bytes, Some(8192), "the WAL counts");
    }

    #[test]
    fn a_new_file_is_never_overwritten() {
        let c = conn("/srv/app");
        let item = DbItem::Database {
            name: "app.db".into(),
        };
        let t = DbTarget::Database {
            name: "copy.db".into(),
            replace: false,
            tables: Vec::new(),
            no_owner: false,
        };
        let l = load(&c, &item, &t, "20261030120000").unwrap();
        let ln = &l.after[0].argv;
        assert!(ln.iter().any(|a| a.ends_with("/ln")) && !ln.contains(&"-f".to_string()));
        assert!(
            l.load
                .argv
                .contains(&"/srv/app/copy.db.restoring-20261030120000".to_string())
        );
        let d = dump(&c, &item, Method::Logical).unwrap();
        assert_eq!(d.filename, "app.db.sql");
        assert!(d.cmd.argv.contains(&"-readonly".to_string()));
    }
}
