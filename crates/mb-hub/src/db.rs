//! SQLite catalog (WAL) with embedded, forward-only migrations.
//!
//! One connection behind a mutex, used from `spawn_blocking`. A home/small-site
//! hub does not need a pool, and a single writer avoids `SQLITE_BUSY`.

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{error::HubResult, util};

/// (version, name, SQL). Append only; never edit a released migration.
/// The newest schema version this build knows.
pub fn latest_version() -> i64 {
    MIGRATIONS.last().map_or(0, |m| m.0)
}

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (1, "init", include_str!("../migrations/0001_init.sql")),
    (2, "disks", include_str!("../migrations/0002_disks.sql")),
    (3, "backups", include_str!("../migrations/0003_backups.sql")),
    (
        4,
        "destinations",
        include_str!("../migrations/0004_destinations.sql"),
    ),
    (
        5,
        "schedules",
        include_str!("../migrations/0005_schedules.sql"),
    ),
    (
        6,
        "schedule_removed",
        include_str!("../migrations/0006_schedule_removed.sql"),
    ),
    (
        7,
        "connections",
        include_str!("../migrations/0007_connections.sql"),
    ),
    (8, "agents", include_str!("../migrations/0008_agents.sql")),
    (
        9,
        "agent_renewal",
        include_str!("../migrations/0009_agent_renewal.sql"),
    ),
    (
        10,
        "agent_link",
        include_str!("../migrations/0010_agent_link.sql"),
    ),
    (
        11,
        "fallback",
        include_str!("../migrations/0011_fallback.sql"),
    ),
    (
        12,
        "hypervisors",
        include_str!("../migrations/0012_hypervisors.sql"),
    ),
    (
        13,
        "hyperv_connections",
        include_str!("../migrations/0013_hyperv_connections.sql"),
    ),
    (
        14,
        "vmware_connections",
        include_str!("../migrations/0014_vmware_connections.sql"),
    ),
    (
        15,
        "databases",
        include_str!("../migrations/0015_databases.sql"),
    ),
    (
        16,
        "restore_include",
        include_str!("../migrations/0016_restore_include.sql"),
    ),
    (17, "peers", include_str!("../migrations/0017_peers.sql")),
    (
        18,
        "peer_backups",
        include_str!("../migrations/0018_peer_backups.sql"),
    ),
    (
        19,
        "peer_approvals",
        include_str!("../migrations/0019_peer_approvals.sql"),
    ),
    (
        20,
        "copy_rules",
        include_str!("../migrations/0020_copy_rules.sql"),
    ),
    (
        21,
        "file_index",
        include_str!("../migrations/0021_file_index.sql"),
    ),
    (
        22,
        "file_index_compact",
        include_str!("../migrations/0022_file_index_compact.sql"),
    ),
    (
        23,
        "restore_drills",
        include_str!("../migrations/0023_restore_drills.sql"),
    ),
    (
        24,
        "consolidate_and_channels",
        include_str!("../migrations/0024_consolidate_and_channels.sql"),
    ),
    (
        25,
        "space_history",
        include_str!("../migrations/0025_space_history.sql"),
    ),
    (
        26,
        "hub_backups",
        include_str!("../migrations/0026_hub_backups.sql"),
    ),
    (
        27,
        "removed_destinations",
        include_str!("../migrations/0027_removed_destinations.sql"),
    ),
    (
        28,
        "backup_type",
        include_str!("../migrations/0028_backup_type.sql"),
    ),
    (
        29,
        "location_uses",
        include_str!("../migrations/0029_location_uses.sql"),
    ),
    (
        30,
        "smart_accepted",
        include_str!("../migrations/0030_smart_accepted.sql"),
    ),
    (
        31,
        "monitoring_channels",
        include_str!("../migrations/0031_monitoring_channels.sql"),
    ),
    (
        32,
        "job_dismissed",
        include_str!("../migrations/0032_job_dismissed.sql"),
    ),
    (
        33,
        "disk_removed",
        include_str!("../migrations/0033_disk_removed.sql"),
    ),
    (
        34,
        "disk_folder",
        include_str!("../migrations/0034_disk_folder.sql"),
    ),
    (
        35,
        "job_folders",
        include_str!("../migrations/0035_job_folders.sql"),
    ),
    (
        36,
        "job_bandwidth",
        include_str!("../migrations/0036_job_bandwidth.sql"),
    ),
];

/// First line of a migration that rebuilds a table other tables refer to
/// (SQLite's documented procedure: foreign keys off, rebuild, check).
const FOREIGN_KEYS_OFF: &str = "-- mb:foreign-keys-off";

#[derive(Debug, Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        // 0600 whatever the umask (a hub started by hand as root has 0002);
        // SQLite gives the -wal and -shm files the database file's mode.
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("chmod {}", path.display()))?;
        }
        // SQLite's temporary files (large sorts, dropping big tables) next
        // to the database: under the service unit (ProtectSystem=strict)
        // /tmp and /var/tmp are read-only for the hub, and SQLite would
        // fail with "disk I/O error" (6410, no temporary directory).
        if let Some(dir) = path.parent() {
            let tmp = dir.join("tmp");
            std::fs::create_dir_all(&tmp).with_context(|| format!("create {}", tmp.display()))?;
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))?;
            }
            let t = tmp.display().to_string();
            anyhow::ensure!(
                !t.contains('\''),
                "the data directory path may not contain a quote"
            );
            // Process-wide in SQLite; the same for every connection here.
            conn.execute_batch(&format!("PRAGMA temp_store_directory = '{t}'"))?;
        }
        Self::configure(conn)
    }

    pub fn open_in_memory() -> Result<Db> {
        Self::configure(Connection::open_in_memory()?)
    }

    fn configure(mut conn: Connection) -> Result<Db> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&mut conn)?;
        Ok(Db {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Run `f` with the connection on a blocking thread.
    pub async fn call<T, F>(&self, f: F) -> HubResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> HubResult<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| anyhow::anyhow!("database mutex poisoned"))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| anyhow::anyhow!("database task failed: {e}"))?
    }

    /// Synchronous access for start-up code that runs before the runtime
    /// serves requests.
    pub fn with_sync<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("database mutex poisoned"))?;
        f(&mut guard)
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY,
             name       TEXT NOT NULL,
             applied_at TEXT NOT NULL
         );",
    )?;
    let current: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )?;
    let latest = MIGRATIONS.last().map(|m| m.0).unwrap_or(0);
    if current > latest {
        bail!(
            "database schema version {current} is newer than this MagpieBox build supports \
             ({latest}); refusing to start. Install the newer version or restore a backup."
        );
    }
    for (version, name, sql) in MIGRATIONS.iter().filter(|m| m.0 > current) {
        // The pragma is a no-op inside a transaction, so it goes first.
        let rebuild = sql.starts_with(FOREIGN_KEYS_OFF);
        if rebuild {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
        }
        let applied = (|| -> Result<()> {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("apply migration {version} ({name})"))?;
            if rebuild {
                let broken: i64 =
                    tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                        r.get(0)
                    })?;
                if broken > 0 {
                    bail!("migration {version} ({name}) would break {broken} foreign key(s)");
                }
            }
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![version, name, util::now_str()],
            )?;
            tx.commit()?;
            Ok(())
        })();
        if rebuild {
            conn.pragma_update(None, "foreign_keys", "ON")?;
        }
        applied?;
        tracing::info!(version, name, "applied database migration");
    }
    Ok(())
}

pub fn get_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The service unit makes /tmp and /var/tmp read-only for the hub
    /// (ProtectSystem=strict), so SQLite's temporary files go into the data
    /// directory (Phase 8: migration 22 failed with "disk I/O error" 6410
    /// on the second hub).
    #[test]
    fn temporary_files_go_into_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("hub.db")).unwrap();
        let t: String = db
            .with_sync(|c| Ok(c.query_row("PRAGMA temp_store_directory", [], |r| r.get(0))?))
            .unwrap();
        // Process-wide in SQLite: tests running alongside open their own
        // databases, so only the shape is certain here.
        assert!(t.ends_with("/tmp"), "{t}");
        assert!(dir.path().join("tmp").is_dir());
    }

    #[test]
    fn migrations_apply_once_and_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        Db::open(&path).unwrap();
        let db = Db::open(&path).unwrap();
        let n: i64 = db
            .with_sync(|c| {
                Ok(c.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))?)
            })
            .unwrap();
        assert_eq!(n, MIGRATIONS.len() as i64);
    }

    /// Migration 11 rebuilds `jobs`, which `job_log` refers to: rows and
    /// links survive, the append-only triggers still hold, foreign keys are
    /// on again afterwards.
    #[test]
    fn rebuilding_jobs_keeps_rows_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        {
            let mut c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);").unwrap();
            for (v, name, sql) in MIGRATIONS.iter().filter(|m| m.0 <= 10) {
                let tx = c.transaction().unwrap();
                tx.execute_batch(sql).unwrap();
                tx.execute(
                    "INSERT INTO schema_migrations VALUES (?1, ?2, 't')",
                    params![v, name],
                )
                .unwrap();
                tx.commit().unwrap();
            }
            c.execute_batch(
                "INSERT INTO jobs (id, kind, state, requested_by, created_at) VALUES ('j1', 'restore', 'succeeded', 'me', 't');
                 INSERT INTO job_log (job_id, at, level, message) VALUES ('j1', 't', 'info', 'hello');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.with_sync(|c| {
            let msg: String = c.query_row(
                "SELECT l.message FROM job_log l JOIN jobs j ON j.id = l.job_id WHERE j.kind = 'restore'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(msg, "hello");
            c.execute("INSERT INTO jobs (id, kind, state, requested_by, created_at) VALUES ('j2', 'move', 'ready', 'me', 't')", [])?;
            assert!(c.execute("INSERT INTO job_log (job_id, at, level, message) VALUES ('nope', 't', 'info', 'x')", []).is_err());
            assert!(c.execute("DELETE FROM job_log", []).is_err());
            let fk: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            assert_eq!(fk, 1);
            Ok(())
        })
        .unwrap();
    }

    /// Migration 24 rebuilds jobs and notification_channels: routes (ON
    /// DELETE CASCADE to channels) and job logs survive, the new kinds are
    /// accepted.
    #[test]
    fn migration_24_keeps_routes_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        {
            let mut c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);").unwrap();
            for (v, name, sql) in MIGRATIONS.iter().filter(|m| m.0 <= 23) {
                let tx = c.transaction().unwrap();
                tx.execute_batch(sql).unwrap();
                tx.execute(
                    "INSERT INTO schema_migrations VALUES (?1, ?2, 't')",
                    params![v, name],
                )
                .unwrap();
                tx.commit().unwrap();
            }
            c.execute_batch(
                "INSERT INTO notification_channels (id, name, kind, config, created_at) VALUES ('c1', 'mail', 'email', '{}', 't');
                 INSERT INTO routes (id, event_pattern, min_severity, channel_id, created_at) VALUES ('r1', 'job.*', 'warning', 'c1', 't');
                 INSERT INTO jobs (id, kind, state, requested_by, created_at) VALUES ('j1', 'drill', 'succeeded', 'me', 't');
                 INSERT INTO job_log (job_id, at, level, message) VALUES ('j1', 't', 'info', 'hello');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.with_sync(|c| {
            let route: String = c.query_row(
                "SELECT r.event_pattern FROM routes r JOIN notification_channels n ON n.id = r.channel_id",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(route, "job.*", "the route survived the rebuild");
            let msg: String = c.query_row(
                "SELECT l.message FROM job_log l JOIN jobs j ON j.id = l.job_id",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(msg, "hello");
            for k in ["ntfy", "telegram", "gotify", "whatsapp"] {
                c.execute(
                    "INSERT INTO notification_channels (id, name, kind, config, created_at) VALUES (?1, ?1, ?1, '{}', 't')",
                    [k],
                )?;
            }
            c.execute("INSERT INTO jobs (id, kind, state, requested_by, created_at) VALUES ('j2', 'consolidate', 'queued', 'me', 't')", [])?;
            // The cascade still works with foreign keys back on.
            c.execute("DELETE FROM notification_channels WHERE id = 'c1'", [])?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM routes", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        Db::open(&path).unwrap();
        {
            let c = Connection::open(&path).unwrap();
            c.execute(
                "INSERT INTO schema_migrations VALUES (999, 'future', '2030-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }
        let err = Db::open(&path).unwrap_err().to_string();
        assert!(err.contains("newer"), "{err}");
    }

    #[test]
    fn audit_log_is_append_only() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            c.execute(
                "INSERT INTO audit_log (at, actor, actor_kind, action) VALUES ('t', 'a', 'system', 'x')",
                [],
            )?;
            assert!(c.execute("UPDATE audit_log SET action = 'y'", []).is_err());
            assert!(c.execute("DELETE FROM audit_log", []).is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn settings_upsert() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            assert_eq!(get_setting(c, "k")?, None);
            set_setting(c, "k", "1")?;
            set_setting(c, "k", "2")?;
            assert_eq!(get_setting(c, "k")?.as_deref(), Some("2"));
            Ok(())
        })
        .unwrap();
    }

    /// F-003: the catalog and its WAL are 0600 even if the file existed
    /// with a wider mode (a hub once started by hand with umask 0002).
    #[test]
    fn the_catalog_is_private_whatever_the_umask() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        let db = Db::open(&path).unwrap();
        db.with_sync(|c| {
            set_setting(c, "k", "1")?;
            Ok(())
        })
        .unwrap();
        for f in ["hub.db", "hub.db-wal", "hub.db-shm"] {
            let m = std::fs::metadata(dir.path().join(f))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600, "{f}");
        }
    }
}
