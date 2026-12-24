//! Database servers and files (ADR-008): how one is reached, what is on it
//! (inventory), which databases a source backs up and how, and how a
//! backup is restored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A database engine. MySQL, MariaDB and Percona share one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Postgresql,
    Mysql,
    Sqlserver,
    Oracle,
    Mongodb,
    Redis,
    Sqlite,
    Influxdb,
    Elasticsearch,
    Clickhouse,
    Cassandra,
    Etcd,
    Couchdb,
    Neo4j,
    Firebird,
}

impl Engine {
    pub const ALL: [Engine; 15] = [
        Engine::Postgresql,
        Engine::Mysql,
        Engine::Sqlserver,
        Engine::Oracle,
        Engine::Mongodb,
        Engine::Redis,
        Engine::Sqlite,
        Engine::Influxdb,
        Engine::Elasticsearch,
        Engine::Clickhouse,
        Engine::Cassandra,
        Engine::Etcd,
        Engine::Couchdb,
        Engine::Neo4j,
        Engine::Firebird,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Postgresql => "postgresql",
            Engine::Mysql => "mysql",
            Engine::Sqlserver => "sqlserver",
            Engine::Oracle => "oracle",
            Engine::Mongodb => "mongodb",
            Engine::Redis => "redis",
            Engine::Sqlite => "sqlite",
            Engine::Influxdb => "influxdb",
            Engine::Elasticsearch => "elasticsearch",
            Engine::Clickhouse => "clickhouse",
            Engine::Cassandra => "cassandra",
            Engine::Etcd => "etcd",
            Engine::Couchdb => "couchdb",
            Engine::Neo4j => "neo4j",
            Engine::Firebird => "firebird",
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgresql => "PostgreSQL",
            Engine::Mysql => "MySQL / MariaDB",
            Engine::Sqlserver => "Microsoft SQL Server",
            Engine::Oracle => "Oracle Database",
            Engine::Mongodb => "MongoDB",
            Engine::Redis => "Redis / Valkey",
            Engine::Sqlite => "SQLite",
            Engine::Influxdb => "InfluxDB",
            Engine::Elasticsearch => "Elasticsearch / OpenSearch",
            Engine::Clickhouse => "ClickHouse",
            Engine::Cassandra => "Cassandra / ScyllaDB",
            Engine::Etcd => "etcd",
            Engine::Couchdb => "CouchDB",
            Engine::Neo4j => "Neo4j",
            Engine::Firebird => "Firebird",
        }
    }

    /// MagpieBox can back it up (the others are planned, ADR-008).
    pub fn supported(self) -> bool {
        !self.methods().is_empty()
    }

    /// How it can be backed up: a dump per database (logical) and/or the
    /// whole server (physical; Redis's only way, its RDB file).
    pub fn methods(self) -> &'static [Method] {
        match self {
            Engine::Postgresql => &[Method::Logical, Method::Physical],
            Engine::Mysql
            | Engine::Sqlite
            | Engine::Sqlserver
            | Engine::Firebird
            | Engine::Couchdb
            | Engine::Clickhouse
            | Engine::Neo4j
            | Engine::Cassandra => &[Method::Logical],
            Engine::Mongodb | Engine::Influxdb | Engine::Elasticsearch | Engine::Oracle => {
                &[Method::Logical, Method::Physical]
            }
            Engine::Redis | Engine::Etcd => &[Method::Physical],
        }
    }
}

/// Where the engine's tools run: on the agent's machine, or inside a
/// container there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "runtime", rename_all = "snake_case")]
pub enum Container {
    Docker { name: String },
    Podman { name: String },
    Kubectl { namespace: String, pod: String },
}

/// A database server (or file) as the tools reach it. The hub sends the
/// password with each task and never stores it on the agent. `Debug`
/// hides it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbConn {
    pub engine: Engine,
    /// `host[:port]`, a Unix socket folder (`/var/run/postgresql`), or a
    /// file (SQLite). Empty: the engine's local default.
    #[serde(default)]
    pub address: String,
    /// The database login; empty: the engine's default (PostgreSQL: the
    /// OS user's name).
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// Run the tools as this OS user (e.g. `postgres` for peer login).
    #[serde(default)]
    pub os_user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<Container>,
    /// Engine-specific, e.g. `sslmode`, `auth_database`.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl DbConn {
    /// The engine's local default server, no login.
    pub fn new(engine: Engine) -> DbConn {
        DbConn {
            engine,
            address: String::new(),
            username: String::new(),
            password: String::new(),
            os_user: String::new(),
            container: None,
            options: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for DbConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConn")
            .field("engine", &self.engine)
            .field("address", &self.address)
            .field("username", &self.username)
            .field("container", &self.container)
            .finish_non_exhaustive()
    }
}

/// One database on the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Database {
    pub name: String,
    #[serde(default)]
    pub bytes: Option<u64>,
    /// The engine's own (`postgres`, `mysql`, `sys`, …): left out unless
    /// a source asks for them.
    #[serde(default)]
    pub system: bool,
}

/// `Task::DbInventory` answer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DbInventory {
    /// `PostgreSQL 17.11`, `MariaDB 11.8.3`, …
    pub server_version: String,
    /// The dump tool's version line, to catch a tool older than the server.
    #[serde(default)]
    pub tools_version: String,
    pub databases: Vec<Database>,
    /// What can be done: `logical`, `physical`.
    #[serde(default)]
    pub methods: Vec<Method>,
    /// The change log can be saved for point-in-time restores (PostgreSQL:
    /// a login with REPLICATION; MySQL: the binary log on).
    #[serde(default)]
    pub logs: bool,
    /// Why something cannot be listed or done (login refused, tool
    /// missing, …). A connection with a problem is not saved.
    #[serde(default)]
    pub problems: Vec<String>,
    /// Anything the user should know (e.g. point in time not possible).
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// A portable dump per database (`pg_dump`, `mariadb-dump`, …).
    #[default]
    Logical,
    /// The whole server's files, hot (`pg_basebackup`, `mariabackup`).
    Physical,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Logical => "logical",
            Method::Physical => "physical",
        }
    }
}

/// Which databases of one connection a source backs up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbSelection {
    /// The database connection (hub side).
    pub connection_id: String,
    /// Every database, also ones added later…
    #[serde(default)]
    pub all: bool,
    /// …or these,
    #[serde(default)]
    pub include: Vec<String>,
    /// …minus these.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// With `all`: also the engine's own databases.
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub method: Method,
    /// Engine-specific consistency options, e.g. MySQL `lock_tables`.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    /// Save the change log at every run, for point-in-time restores; the
    /// full backup then runs only every `full_every_hours`.
    #[serde(default)]
    pub point_in_time: bool,
    #[serde(default)]
    pub full_every_hours: Option<u32>,
}

impl DbSelection {
    /// Hours between full backups of a point-in-time source.
    pub fn full_every(&self) -> u32 {
        self.full_every_hours.unwrap_or(24).clamp(1, 24 * 31)
    }

    pub fn picks(&self, d: &Database) -> bool {
        let wanted = if self.all {
            self.system || !d.system
        } else {
            self.include.contains(&d.name)
        };
        wanted && !self.exclude.contains(&d.name)
    }
}

/// What one backup task saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum DbItem {
    /// One database's dump.
    Database { name: String },
    /// Server-wide definitions a database dump leaves out (PostgreSQL
    /// roles and tablespaces).
    Globals,
    /// The whole server, physically.
    Server,
    /// The change log since the last run (PostgreSQL WAL, MySQL binary
    /// logs), saved as files.
    Logs,
}

impl DbItem {
    /// The name in snapshot tags: the database, `@globals` or `@server`.
    pub fn key(&self) -> &str {
        match self {
            DbItem::Database { name } => name,
            DbItem::Globals => "@globals",
            DbItem::Server => "@server",
            DbItem::Logs => "@logs",
        }
    }
}

/// Snapshot tags of a database backup.
pub const TAG_DB: &str = "mb-db=";
pub const TAG_DB_ENGINE: &str = "mb-db-engine=";
pub const TAG_DB_METHOD: &str = "mb-db-method=";

/// Restore a database backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum DbTarget {
    /// Into a database on the connection's server; it must not exist
    /// unless `replace` (typed confirmation on the hub).
    Database {
        name: String,
        #[serde(default)]
        replace: bool,
        /// Only these tables (where the engine can).
        #[serde(default)]
        tables: Vec<String>,
        /// PostgreSQL: leave out ownership (roles missing on another
        /// server).
        #[serde(default)]
        no_owner: bool,
    },
    /// Run the server-wide definitions (globals) on the server.
    Globals,
    /// The dump as a file in a new or empty folder on the agent's machine.
    Folder { path: String },
}

/// One run's saved change log: its snapshot and the folder in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSnapshot {
    pub snapshot_id: String,
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbRestore {
    /// Filled in by the hub when the job runs, never kept in its row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conn: Option<DbConn>,
    pub target: DbTarget,
    /// The dump's path in the snapshot (filled in by the hub).
    #[serde(default)]
    pub file: String,
    /// Point in time: replay the change log up to this moment (RFC 3339,
    /// UTC) from these log snapshots, oldest first. PostgreSQL: the target
    /// is a folder (a data directory that recovers when started); MySQL:
    /// a new database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<LogSnapshot>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(name: &str, system: bool) -> Database {
        Database {
            name: name.into(),
            bytes: None,
            system,
        }
    }

    #[test]
    fn selection() {
        let mut s = DbSelection {
            connection_id: "c".into(),
            all: true,
            include: vec![],
            exclude: vec!["junk".into()],
            system: false,
            method: Method::Logical,
            options: BTreeMap::new(),
            point_in_time: false,
            full_every_hours: None,
        };
        assert!(s.picks(&d("app", false)));
        assert!(!s.picks(&d("junk", false)));
        assert!(!s.picks(&d("postgres", true)));
        s.system = true;
        assert!(s.picks(&d("postgres", true)));
        s.all = false;
        s.include = vec!["postgres".into()];
        assert!(s.picks(&d("postgres", true)) && !s.picks(&d("app", false)));
    }

    #[test]
    fn engines_round_trip_and_hide_passwords() {
        for e in Engine::ALL {
            assert_eq!(Engine::parse(e.as_str()), Some(e));
        }
        let c = DbConn {
            engine: Engine::Postgresql,
            address: "db1".into(),
            username: "u".into(),
            password: "hunter2".into(),
            os_user: String::new(),
            container: None,
            options: BTreeMap::new(),
        };
        assert!(!format!("{c:?}").contains("hunter2"));
    }
}
