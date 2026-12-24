//! Upgrades (ADR-013): what the installer asks the hub before it stops it.
//!
//! * `mb-hub upgrade-check` reads the database read-only and reports the
//!   work an upgrade would cut off (running jobs, the hub's own backup among
//!   them, a disk being formatted or written) and whether this build can open the database at all.
//! * While the installer waits for that work to end it writes the hold
//!   file; the hub then starts no new job and refuses to format a disk. The
//!   file lives in the hub's runtime folder, which systemd removes when the
//!   hub stops, and a hold older than [`HOLD_MAX_AGE`] is ignored (an
//!   installer that was killed).

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

/// Where the installer puts the hold (`MB_UPGRADE_HOLD` overrides it, for
/// tests).
pub const HOLD_PATH: &str = "/run/magpiebox/upgrade.hold";

/// Longer than any wait the installer does.
pub const HOLD_MAX_AGE: Duration = Duration::from_secs(3 * 3600);

pub fn hold_path() -> PathBuf {
    std::env::var_os("MB_UPGRADE_HOLD")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(HOLD_PATH))
}

/// An upgrade is waiting for the hub to become idle.
pub fn held() -> bool {
    held_at(&hold_path(), SystemTime::now())
}

fn held_at(path: &Path, now: SystemTime) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    match meta.modified() {
        Ok(t) => now.duration_since(t).map_or(true, |age| age < HOLD_MAX_AGE),
        Err(_) => true,
    }
}

/// The message for an operation refused during the hold.
pub const HELD_MESSAGE: &str =
    "an upgrade of MagpieBox is waiting for running work to finish; try again after it";

#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// The database's schema version (0: no database yet).
    pub schema: i64,
    /// The newest schema this build knows.
    pub supported: i64,
    /// Work that stopping the hub would cut off.
    pub running: Vec<String>,
    /// Jobs waiting to start; they start after the restart.
    pub queued: usize,
}

impl Report {
    pub fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// The database was made by a newer MagpieBox than this build.
    pub fn too_new(&self) -> bool {
        self.schema > self.supported
    }
}

/// Read-only: never migrates, never writes. Tables or columns an older
/// schema does not have count as "nothing there".
pub fn check(db_path: &Path) -> Result<Report> {
    let mut r = Report {
        supported: crate::db::latest_version(),
        ..Report::default()
    };
    if !db_path.exists() {
        return Ok(r);
    }
    let c = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {} read-only", db_path.display()))?;
    c.busy_timeout(Duration::from_secs(5))?;
    r.schema = c
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let list = |sql: &str| -> Vec<(String, String)> {
        let Ok(mut st) = c.prepare(sql) else {
            return Vec::new();
        };
        st.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|rows| rows.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    };
    for (kind, state) in list(
        "SELECT kind, state FROM jobs WHERE state IN ('running', 'verifying') ORDER BY created_at",
    ) {
        r.running.push(format!("a {kind} job is {state}"));
    }
    for (name, state) in list(
        "SELECT COALESCE(NULLIF(name, ''), id), state FROM destinations
          WHERE state IN ('formatting', 'writing', 'verifying', 'eject_pending')",
    ) {
        let what = match state.as_str() {
            "formatting" => "is being formatted",
            "writing" => "is being written",
            "verifying" => "is being verified",
            _ => "is being ejected",
        };
        r.running.push(format!("disk {name} {what}"));
    }
    r.queued = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE state IN ('ready', 'planned')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_expires() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("upgrade.hold");
        let now = SystemTime::now();
        assert!(!held_at(&p, now));
        std::fs::write(&p, "").unwrap();
        assert!(held_at(&p, now));
        assert!(!held_at(&p, now + HOLD_MAX_AGE + Duration::from_secs(1)));
    }

    #[test]
    fn check_reads_without_changing_and_tolerates_old_schemas() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        // No database yet.
        let r = check(&path).unwrap();
        assert_eq!((r.schema, r.busy()), (0, false));
        // A database with only part of the tables (an old schema).
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT, applied_at TEXT);
                 INSERT INTO schema_migrations VALUES (3, 'x', 'now');
                 CREATE TABLE jobs (id TEXT, kind TEXT, state TEXT, created_at TEXT);
                 INSERT INTO jobs VALUES ('a', 'backup', 'running', '1'), ('b', 'restore', 'ready', '2');",
            )
            .unwrap();
        }
        let r = check(&path).unwrap();
        assert_eq!(r.schema, 3);
        assert_eq!(r.running, vec!["a backup job is running".to_string()]);
        assert_eq!(r.queued, 1);
        assert!(!r.too_new());
        // A database from a newer build.
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO schema_migrations VALUES (99999, 'y', 'now')",
                [],
            )
            .unwrap();
        assert!(check(&path).unwrap().too_new());
    }

    #[test]
    fn check_on_the_real_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        drop(crate::db::Db::open(&path).unwrap());
        let r = check(&path).unwrap();
        assert_eq!(r.schema, r.supported);
        assert!(!r.busy() && r.queued == 0);
    }
}
