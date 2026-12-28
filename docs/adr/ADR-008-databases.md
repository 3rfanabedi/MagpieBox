# ADR-008: Database backups

- Status: Accepted (owner: Phase 5b scope 2026-10-27; test setup, vendor
  engines and order 2026-10-30)
- Date: 2026-10-30
- Decided by: owner (scope, test host, order), implementation choices
  proposed by the developer

## Context

Phase 5b backs up every common database server and database file, with a
restore tested per engine (PROJECT_PLAN, Phase 5b). Fixed by earlier
decisions: restic stores everything (rule 8); secrets live in the hub's vault
and reach an agent only with a task (ADR-007); hub and agent stay light and
never leave child processes behind; dependencies outside the licence
allow-list need the owner's consent.

Facts that shape the design:

- Every engine has a vendor tool that writes a consistent backup to standard
  output or to a folder (`pg_dump`, `mariadb-dump`, `mongodump --archive`,
  `sqlcmd` + `BACKUP DATABASE`, `expdp`, …). Several are GPL or proprietary
  (`mysqldump`, `sqlcmd`, Oracle's tools), so MagpieBox cannot ship them
  in its release. **Since 1.2.4** the installer installs, on every hub,
  the clients that back up a server over the network, from the
  distribution, PostgreSQL's own repository and the vendors' pinned
  downloads (`packaging/hub-tools.txt`); the release still contains none
  of them. Engines whose server writes the backup on its own disk (SQL
  Server, Oracle, ClickHouse, Elasticsearch, Neo4j, Cassandra) keep using
  the tools on the server's machine, through the agent there.
- restic `--stdin-from-command` saves a command's output as one file and
  fails the snapshot when the command exits non-zero (restic ≥ 0.17).
- Point-in-time recovery needs the engine's change log (PostgreSQL WAL,
  MySQL binary logs, SQL Server log backups, MongoDB oplog) saved between
  full backups.

## Options considered

1. **Credentials and address inside each source.** Simple, but the same
   server's password would be stored once per source, and discovery (which
   databases exist) has nowhere to live. Rejected.
2. **Database connections, like hypervisor connections** (ADR-007 §1a):
   engine, address, user, options, the agent that reaches the server; the
   password in the vault. Sources pick databases on a connection. Chosen.
3. **Bundle the dump tools.** Licence problems, version mismatches with the
   server, a much larger agent. Rejected: MagpieBox uses the tools installed
   with the server, on the agent's machine or inside the server's container.

## Decision

### 1. Connections

A **database connection** names the engine, how to reach the server and who
runs the tools:

| Field | Meaning |
|---|---|
| `engine` | `postgresql`, `mysql` (MySQL, MariaDB, Percona), `sqlserver`, `oracle`, `mongodb`, `redis`, `sqlite`, `influxdb`, `elasticsearch`, `clickhouse`, `cassandra`, `etcd`, `couchdb`, `neo4j`, `firebird` |
| `address` | `host[:port]`, a Unix socket path, or a file path (SQLite, Firebird embedded) |
| `username` | the database login (empty: the OS user, e.g. PostgreSQL peer authentication) |
| `container` | optional: run the tools inside this container (`docker:<name>`, `podman:<name>`, `kubectl:<namespace>/<pod>`) |
| `options` | engine-specific (TLS mode, auth database, Oracle service name, …) |
| `agent_id` | the agent that runs the tools; none means the hub itself |

The password is in the vault. It reaches the tool through the engine's
password file or environment variable, written 0600 in the job's private
folder and removed after the job; never in a process's arguments
(`PGPASSFILE`, `--defaults-extra-file`, `SQLCMDPASSWORD`, `REDISCLI_AUTH`,
…).

A connection test runs the engine's client to log in and report the server
version and the tools' version, so a mismatch is caught when the connection
is saved, not at 3 a.m.

### 2. Discovery and selection

Like a guest source: the hub asks the agent for the connection's
**inventory** (databases with their sizes, the server version, the
change-log status). A database source holds a selection: all databases or
a list, minus excludes, system databases left out by default, a method
(logical or physical) and per-engine consistency options. At each run the
hub resolves the selection against a fresh inventory and sends one task per
database, so each database is its own snapshot (tags
`mb-db=<connection>/<database>`, `mb-db-engine=`, `mb-db-method=`). A
missing database is a warning; one failing database does not stop the
others.

### 3. Dumps are streamed

Each task runs the engine's tool under restic `--stdin-from-command`. The
dump goes straight into the repository, with no temporary copy; restic
deduplicates repeated dumps, so dumps are written uncompressed where the
tool allows it. The engine code lives in a new crate `mb-db` (pure command
building and output parsing, testable without servers) used by the agent
and the hub. Tools that write to a folder instead of standard output
(`BACKUP DATABASE … TO DISK`, `expdp`, `nodetool snapshot`) use the job's
private work folder, which is removed after the snapshot; the size check
before the run reports the space needed.

| Engine | Logical | Physical | Consistency |
|---|---|---|---|
| PostgreSQL | `pg_dump -Fc -Z0` per database; `pg_dumpall --globals-only` once per run (roles, tablespaces) | `pg_basebackup -D - -Ft -X fetch -c fast` | single snapshot per database (MVCC) |
| MySQL / MariaDB | `mariadb-dump` / `mysqldump --single-transaction --routines --events --triggers` per database, binary log position recorded | `mariabackup --stream=xbstream` / `xtrabackup` | InnoDB single transaction; option: lock tables for MyISAM |
| SQL Server (Linux) | — (per database, `Method::Logical` in the API) | `BACKUP DATABASE … TO DISK = '<folder>/<db>.bak' WITH COPY_ONLY, CHECKSUM` through `sqlcmd`, saved as a file and removed | the backup itself (consistent at its end) |
| MongoDB | `mongodump --archive --db=<name>` per database | `mongodump --archive --oplog`: the whole server (replica set), restored to a folder | per database: collection by collection (point in time replays the oplog from the dump's start); whole server: `--oplog` |
| etcd | — | `etcdctl snapshot save` (it writes a file: staged like SQL Server, in a 0700 folder) | the member's backend at one revision |
| Firebird | `gbak -b -g <host>:<db> stdout` per database | — (`nbackup` not used) | gbak reads one snapshot transaction |
| CouchDB | `curl …/<db>/_all_docs?include_docs=true&attachments=true` per database | — | one read of the database's snapshot |
| InfluxDB 2 | `influx backup --bucket <b> --compression none` per bucket (a folder, staged) | `influx backup` of the whole server with its metadata, restored to a folder | the server's own backup (TSM snapshot per shard) |
| ClickHouse | `BACKUP DATABASE … TO File('<allowed path>/<source>/<db>.clickhouse')` per database (the server writes it: staged) | — | the server's own backup (parts at one moment) |
| Elasticsearch / OpenSearch | a snapshot of each index into an `fs` repository below `path.repo` (staged) | a snapshot of the whole cluster with its global state, restored to a folder | the snapshot API's own point in time |
| Neo4j (Community) | `neo4j-admin database dump --to-path` per database, with the server stopped (opt-in `stop_server`), staged | — (Enterprise online backup not available yet) | the stopped database's files |
| Cassandra / ScyllaDB | `nodetool snapshot` of a keyspace, hard-linked with `DESCRIBE KEYSPACE` into a folder on the data file system (staged), snapshot cleared | — | the node's flushed SSTables at one moment; commit logs not used |
| Oracle | Data Pump `expdp schemas=<s> flashback_time=systimestamp` into the folder of a directory object, then moved into the source's folder (staged) | `expdp full=y`, restored to a folder | `flashback_time`: every table at one moment |
| SQLite | `sqlite3 -readonly <file> BEGIN <pragmas> .dump` per file: one read transaction, with the `user_version`, `application_id` and WAL mode `.dump` leaves out | — | read transaction; `.timeout 60000` waits out the application's brief locks |
| Redis / Valkey | — | `redis-cli`/`valkey-cli --rdb -`: the server forks and streams an RDB snapshot, as to a replica | the fork's point-in-time copy |
| others | as in PROJECT_PLAN Phase 5b | | |

An SQLite connection's address is a file or a folder on the agent's
machine; a folder is searched four levels deep (no symbolic links, at most
1000 files) for files that start with the SQLite header, and each file is
a database named by its path below the folder. A Redis server is saved
whole (method physical, item `@server`, file `dump.rdb`); the ACL user
needs `+sync +psync +replconf +info +ping`. The password reaches
`redis-cli` and `valkey-cli` (8.1 reads only this one) as `REDISCLI_AUTH`.
`redis-cli` goes on as the `default` user when its login fails and still
exits 0 for commands such as `INFO`, so MagpieBox treats `AUTH failed` on
its standard error as a failure. The streamed RDB keeps the 40-byte
end-of-transfer marker after its checksum; `redis-check-rdb` and the
server ignore it.

**SQL Server** cannot stream: it refuses a named pipe as a backup file
(error 3041, tried with 2025 on Linux). The server writes each database's
backup into `/var/tmp/magpiebox-db-stage/<source>/` (connection option
`folder`; parent 0711, folder 0700 owned by the server's OS user, read
from its data folder's owner), restic saves that file and the folder is
removed. So the machine needs free space for the largest database, and
the tools must run on the server's machine: the inventory refuses a
connection whose data folder (`InstanceDefaultDataPath`) is not on the
agent's machine. Without point in time the backup is `COPY_ONLY`, so
another tool's differential base and log chain are untouched. The login
is a SQL login (password as `SQLCMDPASSWORD`); `db_backupoperator` in
each database is enough for backups, `dbcreator` for restores. `sqlcmd`
trusts the server's own certificate (`-C`) unless `tls=verify`, since it
runs on the same machine. `sqlcmd` prints the server's errors on standard
output; MagpieBox reads them from there. Windows and containers are not
available yet.

**MongoDB:** `mongosh` lists the server (version, replica set, oplog
ends, databases; `local` and `config` are never listed, `admin` is the
engine's own) and `mongodump`/`mongorestore` move the data. The database
tools take a password only as an argument, at a prompt or in a
`--config` file, so MagpieBox writes a 0600 file in the temporary folder
(created new, never through an existing name) for the length of the
command; `mongosh` reads it from its environment. `mongosh` sends usage
telemetry by default and ignores `DO_NOT_TRACK`: MagpieBox gives it a
fresh private home folder with `enableTelemetry: false`, removed with
its logs after each command. The URI is `directConnection=true` with
`readPreference=primaryPreferred`, so a secondary can be backed up. The
`backup` role is enough for backups, `restore` for restores. A mongos
router is refused (shards are not available yet), and so are containers.

**etcd:** the whole keyspace (item `@server`, `snapshot.db`) from one
member, through `etcdctl` with the user and password as `ETCDCTL_USER`
and `ETCDCTL_PASSWORD` and optional `cacert`/`cert`/`key` files (TLS,
e.g. a kubeadm control plane's `/etc/kubernetes/pki/etcd/`). With
authentication on, a snapshot needs the root role; a reader is refused
with that explanation. Restored to a folder, checked with `etcdutl
snapshot status`, with the `etcdutl snapshot restore` step to run.

**Firebird:** a server has no list of its databases, so the connection
names them (paths on the server or aliases, option `databases`); on the
server's own machine the aliases in `databases.conf` are added (not
`security.db`), and each is probed through `isql-fb` (`MON$DATABASE`:
engine version and size). The login is `ISC_USER`/`ISC_PASSWORD`. The
least privilege for backups is a default role with the system privileges
`USE_GBAK_UTILITY`, `SELECT_ANY_OBJECT_IN_DATABASE` and
`ACCESS_ANY_OBJECT_IN_DATABASE` (without the last, sequences are
refused); restores need `GRANT CREATE DATABASE` (in the security
database). A restore is `gbak -c stdin` into a new path or alias: gbak
refuses an existing one, and replacing is refused (`-rep` would
overwrite the live database).

**CouchDB:** no dump tool exists, so `curl` reads each database's
`_all_docs` with the documents and attachments inline (the rows come one
per line); the login is a private `curl -K` file, CouchDB's reason (the
body, printed with `--fail-with-body` on standard output) is part of the
error. Only a server admin may list databases (`_all_dbs`) or create
one: a member login names its databases in the connection and can back
them up; restores need an admin. A restore creates the new database
(CouchDB answers 412 when it exists, so nothing is overwritten) and
streams the rows into `_bulk_docs` with `new_edits: false` in batches of
500 documents or 8 MiB, keeping revisions; on failure the new database is
deleted. The winning revision of each document is kept, conflicting
revisions and `_security` are not (the restore says to set the members
again). CouchDB cannot rename a database, so there is no replace.

**InfluxDB 2:** `influx` with `INFLUX_HOST`, `INFLUX_TOKEN` (the
connection's password) and `INFLUX_ORG` (option `org`, or the server's
only organization), and `INFLUX_CONFIGS_PATH` pointing into an empty
private folder so a saved CLI config never redirects it. Backups read the
metadata, which only the operator token may: an all-access token passes
`auth list` but fails the backup, so the inventory runs a backup of a
bucket that does not exist (InfluxDB downloads the metadata first, then
stops) and refuses a token that fails at the metadata. Each bucket
(`<bucket>.influx`) or the whole server (`_server.influx`; a user's
bucket cannot start with `_`) is written uncompressed into a private
folder, saved and removed. A bucket is restored with `influx restore
--bucket <orig> --new-bucket <new>` (InfluxDB refuses a taken name); the
whole server goes to a folder (`--full` would replace everything).
`influx write` reads standard input when it is not a terminal; MagpieBox
gives every tool an empty one.

**ClickHouse:** `clickhouse-client` (`CLICKHOUSE_USER`,
`CLICKHOUSE_PASSWORD`, `--secure` with `tls=true`). The server writes a
backup only inside its `backups.allowed_path` (default `backups` below
its data path), so the source's folder is
`/var/lib/clickhouse/backups/magpiebox/<source>` (option `folder` for
another allowed path); the folders MagpieBox makes are given to the owner
of the server's data path. Least privilege: `SHOW, SELECT, BACKUP` and
`FILE` on `*.*`; restores also `CREATE`, `INSERT`, `DROP`. `RESTORE
DATABASE … AS <new>` merges into an existing database without a word,
so MagpieBox refuses a taken name itself; some tables go into a new
database (`RESTORE TABLE … AS …`); replacing restores under
`<name>_mb<time>` and swaps with `RENAME DATABASE` (Atomic and Replicated
databases), keeping the old one as `<name>_before_<time>`. A folder
restore unpacks the backup's files. `clickhouse-client` also waits on a
standard input that is not a terminal.

**Elasticsearch / OpenSearch:** the HTTP API through `curl` (login in a
private `-K` file; HTTPS by default, verified with `cacert`, the
package's own CA on the node's machine, or `tls=trust`). The snapshot
folder (`/var/lib/magpiebox-es`, option `folder`) must be listed in
`path.repo` on every node: the inventory reads each node's `path.repo`
and refuses otherwise with the line to add, and the folder must be on
this machine (several nodes need it on a shared file system). Each run
registers a repository per index at `<folder>/<source>/<index>.es`
(uncompressed: Lucene's segments deduplicate), snapshots it with
`wait_for_completion`, unregisters it (the files stay), saves the folder
and removes it. Least privilege: the cluster privilege `manage` (it
registers repositories) and `monitor`, `read`, `view_index_metadata` on
the indices. A restore puts the files back, registers them read-only and
restores the index under a new name (`rename_pattern` `^\Q<index>\E$`,
without aliases or global state). The cluster refuses an open index of
that name but overwrites a closed one, so MagpieBox refuses any existing
index itself. The whole cluster goes to a folder (its global state would
replace the cluster's settings).

**Neo4j:** Community dumps only a stopped database ("The database is in
use"), and stopping its one database means stopping the server. So a
source must allow it (`stop_server`); without it the backup fails with
that explanation. With it, MagpieBox stops the service (`systemctl
stop`, option `service`), dumps each database into a private folder as
the server's OS user (option `os_user`, default `neo4j`, so the files
keep their owner), starts the service again in every case, and only then
saves the file: the downtime is the dump, not the upload. `cypher-shell`
lists the databases (`NEO4J_USERNAME`, `NEO4J_PASSWORD`). Community has
one database, so a restore goes to a folder, or replaces it after the
typed name: the server is stopped, the current database is dumped aside
(loaded back if the load fails, and kept), the backup is loaded with
`--overwrite-destination`, and the server is started. Enterprise's
online backup and new-database restores are not available yet.

**Cassandra:** per keyspace, `cqlsh DESCRIBE KEYSPACE` (login in a
private `--credentials` file with a `[PlainTextAuthProvider]` section;
`HOME` a private folder) and `nodetool snapshot -t magpiebox-<source>`,
whose hard links are linked again into
`/var/lib/cassandra/magpiebox/<source>/<keyspace>.cassandra/<table>/`
(the data folder's file system, so nothing is copied; option `folder`),
then `nodetool clearsnapshot` and the folder is saved and removed.
`nodetool` uses JMX on this machine; option `java_home` when the default
Java is one Cassandra does not run on (Cassandra 5 needs 11 or 17). A
snapshot holds the node's part of the data, so every node is backed up
(the inventory counts the nodes). A restore creates the keyspace under a
new name from the schema (the keyspace renamed as a whole word; `CREATE
KEYSPACE` refuses a taken name), then `nodetool import`s each table's
files (optionally only some tables); secondary indexes are rebuilt.
`cqlsh -e` fails on whitespace after the last statement, so statements
are trimmed. On failure the new keyspace is dropped and the drop's own
`auto_snapshot` cleared `(unverified)`.

**Oracle:** Data Pump writes on the server into the folder of a
directory object (`MAGPIEBOX` at `/var/lib/magpiebox-oracle`, made once
by a DBA; options `directory`, `folder`, and `service` for the
pluggable database), so the tools run on the server's machine, or in its
container with that folder mounted at the same path (tested). The login
goes into a 0600 parameter file in that folder, owned by the server's OS
user and removed after the run; `sqlplus -S /nolog` gets `CONNECT` on
its standard input. The inventory checks that the directory object
exists, is granted, points at the folder and that the folder is on this
machine. A schema export is written as `<source>-<schema>.dmp` (Data
Pump file names have no folders) and moved into the source's own folder
for restic. Least privilege: `DATAPUMP_EXP_FULL_DATABASE`,
`DATAPUMP_IMP_FULL_DATABASE`, `SELECT_CATALOG_ROLE`, `READ, WRITE` on the
directory and a quota for Data Pump's job table (without it: ORA-01950).
A restore imports into a new schema (`remap_schema`; a taken name is
refused, on failure the new user is dropped). `impdp` exits with
"completed with errors" when views or code compile with warnings: they
keep naming the original schema (Data Pump does not rewrite object
bodies). MagpieBox accepts that case only for ORA-39082 and lists the
objects. The whole database goes to a folder. Oracle Database Free is
only packaged for Oracle Linux and RHEL, so the owner chose its official
container image for the test.

The agent sends heartbeats while a server writes a staged backup or a
change log (a long export would otherwise look like a lost agent).

### 4. Point in time

A database source with **point in time** saves the change log at every
run (one snapshot, tag `…/@logs`) and its full backup only every
`full_every_hours` (default 24); it is scheduled often (e.g. every 15
minutes). The log is saved first in each run, so the PostgreSQL slot is
always older than the base backup it must follow. Retention never thins
the change log: a log snapshot is kept while it is newer than the oldest
full backup kept on that destination (`mb_planner::retention::follow`).

- **PostgreSQL:** a physical replication slot `magpiebox_<source>` (one
  per source: two sources sharing a slot would take each other's WAL);
  each run calls `pg_switch_wal()`, then `pg_receivewal --slot …
  --endpos <its result>` and saves the segments. `pg_switch_wal()` returns
  the end of the switch record inside the file it ends, so that file
  arrives as `.partial`; it holds all of that file's records and is saved
  under its own name. When the tools run as another OS user the files are
  gathered in `/var/tmp/magpiebox-db-logs/<slot>` (parent 0711, folder
  0700 owned by that user). No long-running
  process and no `archive_command` change on the server; works from any
  machine that reaches the server. The slot keeps WAL on the server until
  MagpieBox fetches it: MagpieBox recommends `max_slot_wal_keep_size` and
  warns when the slot falls behind.
- **MySQL / MariaDB:** dumps record their binary log position
  (`--master-data=2` with `mariadb-dump`, `--source-data=2` with MySQL's
  `mysqldump` `(unverified)`); each run calls `FLUSH BINARY LOGS`, then
  `mariadb-binlog`/`mysqlbinlog --read-from-remote-server --raw` for every
  closed log still on the server (restic stores repeats once). Needs
  `log_bin` on and a user with `REPLICATION SLAVE` and `REPLICATION
  CLIENT`. With `binlog_format` MIXED or STATEMENT, changes written
  without the database as the current one are not replayed; the
  inventory says so and recommends ROW.
- **SQL Server:** each run calls `BACKUP LOG … WITH CHECKSUM` for every
  picked user database into the source's folder (the server writes it)
  and saves the files. A database needs the FULL recovery model (the run
  fails with the `ALTER DATABASE` to run otherwise); the system databases
  get full backups only. With point in time the full backup is not
  `COPY_ONLY`: it starts the log chain, and a database without a full
  backup yet is skipped by the log step until this run's full backup.
  MagpieBox then owns the log chain, so other log backups of those
  databases must stop (the source says so).
- **MongoDB:** needs a replica set (a single server can run as a
  one-member set). Each run saves the oplog entries after the previous
  run's last one (`mongodump --db=local --collection=oplog.rs --query
  {ts: {$gt: …, $lte: …}}`) as `oplog-<ts>.bson` with a `.json` naming
  its range; where the run ended is kept next to the change log folder
  (`<slot>.oplog-state`). The first run (or one whose state was lost)
  saves an empty, `fresh` range that nothing earlier can follow. When the
  oplog no longer holds the previous run's end (it rolled over) the run
  fails and says so. The full backup stays per database (`mongodump
  --oplog` is only for the whole server); its run's log step comes first,
  so the next range starts before the dump did.

A point-in-time restore picks the newest full backup before the target time
and the logs after it:

- **PostgreSQL:** the base backup is written to a new data directory with
  the WAL segments, `recovery.signal`, `restore_command` and
  `recovery_target_time`; the WAL is first checked for gaps from the base
  backup's start (16 MiB segments). MagpieBox can start it on a spare port as a
  throwaway instance to check it, so the admin can dump what they need
  from it or swap it in. MagpieBox never replaces a running server's data
  directory.
- **MySQL:** the logical dump is loaded into a new database, then
  `mysqlbinlog --start-position … --stop-datetime … --database=<original>
  --rewrite-db=<original>-><new>` (TZ=UTC) is piped into it: only the
  original database's changes, renamed, so the original is never
  touched.
- **SQL Server:** `RESTORE DATABASE <new> … WITH MOVE …, NORECOVERY`,
  then the log backups of the original database (found by `RESTORE
  HEADERONLY`, ordered by LSN and checked for gaps from the full backup's
  last LSN) `WITH NORECOVERY, STOPAT` the moment in the server's local
  time, then `RESTORE DATABASE <new> WITH RECOVERY`. The original is never
  touched.

- **MongoDB:** the dump is restored into a new database (`mongorestore
  --nsFrom/--nsTo`), then the saved ranges after it, checked for gaps and
  for a fresh start, are cut before the moment and rewritten by MagpieBox:
  only the original database's entries (also its part of a transaction
  and renames inside it), renamed to the new database and without
  collection UUIDs, replayed with `mongorestore --oplogReplay` from a
  folder holding only that `oplog.bson`. `mongorestore` alone cannot do
  this: `--oplogReplay` refuses `--nsInclude`, `--oplogFile` refuses
  `--archive`, and it would replay every database under its own name onto
  the live ones. MongoDB lets only a role with `anyAction` on
  `anyResource` (e.g. root) run the `applyOps` the replay needs, so the
  connection needs such a login for point-in-time restores; with the
  `restore` role the replay is refused with that explanation and the new
  database is removed.

### 5. Restore

From the snapshot to:

- **The same or another server:** a new database name is the default. A
  restore over an existing database needs typed confirmation and an audit
  entry (rule 7).
- **A file on the agent's machine.**
- **One table, where the engine allows it** (`pg_restore -t`).

Per engine: **SQLite** loads into `<file>.restoring-<time>` next to the
target, then `ln` puts it in place (refused when the file exists, so
nothing is overwritten) or, replacing (typed confirmation), `VACUUM INTO`
keeps the old content as `<file>.before-<time>` and `.restore` copies the
restored data into the existing file through SQLite's backup API, so the
running application keeps its handle and sees the restored data (`.backup`
was tried for the old copy and never finished under a steady writer: it
starts over at every write). **SQL Server** writes the `.bak` into a
folder of the server's, reads its files with `RESTORE FILELISTONLY` and
runs `RESTORE DATABASE <new> … WITH CHECKSUM, MOVE` each file to the
server's data and log folders under the new name; replacing (typed
confirmation) restores under `<name>_mb<time>`, then sets the old one
`SINGLE_USER WITH ROLLBACK IMMEDIATE`, renames it `<name>_before_<time>`
and gives the restored one its name (its files keep the `_mb<time>`
names). **MongoDB** restores a database under a new name (it cannot
rename one, so no replace), optionally only some collections; `admin`
(users and roles) and the whole-server archive go to a folder. The undo
drops the new database, or, since the `restore` role may not, each of its
collections. **Redis** is restored to a folder as
`dump.rdb`, with the steps to put it in place; MagpieBox does not stop a
running server.

The dump is piped from `restic dump` into the restore tool (`pg_restore`,
`mariadb`, `mongorestore`, …), so nothing is written twice.

**Restore tests:** a schedule option restores the latest snapshot into a
throwaway database (`magpiebox_check_<time>`) on a chosen connection, runs
the engine's check (row counts, `pg_restore --list`, `CHECK TABLE`) and
drops it. This ties into the Phase 8 drills.

### 6. Errors explained

Each engine maps its tools' messages to causes: login refused, tool older
than the server, database gone, disk full, permission missing (with the
grant to run). A missing tool reports the package that provides it on the
agent's OS.

## Evidence

On a test container (Debian 13, engines installed natively
one after another), 2026-10-30:

- **PostgreSQL 17.11**, through the agent (peer login as `postgres`) and
  from the hub (TCP, password): logical backup of `shop` (200,000 rows)
  and roles; restore as a new database (same row count and checksum,
  owner kept; with `no_owner` the restoring login owns it); replace with
  the typed name (old one kept as `shop_restored_before_<time>`);
  physical backup, restored to a folder and started on another port (same
  data). Wrong password and closed port are explained. The password
  appears in neither the hub log nor the agent journal.
- **PostgreSQL point in time:** rows inserted before and after a moment T;
  the restore to T recovers ("recovery stopping before commit … " of the
  later row) with the earlier row and without the later one.
- **MariaDB 11.8.6** (root over the socket): backup of `crm` (InnoDB and
  MyISAM tables, a view, a procedure); restore as a new database (same
  `CHECKSUM TABLE` values, view pointing at the new database); restoring
  onto an existing name is refused.
- **MariaDB point in time** (binlog_format ROW): the restore to T has the
  row written before T and not the one after; the original is unchanged.

- **SQLite 3.46.1**, through the agent, a folder with two applications
  (one nested two levels, WAL mode, a view, a trigger, an index, blobs)
  and a text file (not listed). Backed up while a writer inserted 100 rows
  per transaction without pause: the restored copy passes
  `integrity_check` and holds a whole number of batches (1,600,000 rows),
  with `user_version`, `application_id` and WAL mode kept. Restoring onto
  an existing name is refused; replacing the live file during the writes
  worked (the application went on writing into the restored data, the old
  content kept and intact).
- **Redis 8.0.2**, ACL user with a password over TCP: 50,005 keys in three
  databases (strings, hash with UTF-8, list, sorted set, stream, a TTL);
  the restored `dump.rdb` loaded into a spare server on another port gives
  the same keyspace and values. A wrong password is refused when the
  connection is saved. The password appears in neither the hub log nor
  the agent journal.
- **Valkey 8.1.1** with `valkey-cli` only (Redis removed), same
  connection: backup and restore as for Redis.

- **In containers** (Podman 5.4.2 on the test LXC, tools run with
  `podman exec -i`, passwords passed as `-e NAME`): PostgreSQL 17.11
  (`postgres:17`, peer login with `-u postgres`), MariaDB 11.8.9
  (`mariadb:11`, root with a password) and Valkey 8.1.11
  (`valkey/valkey:8`, `requirepass`). Each backed up and restored into the
  same container as a new database (same row count and md5, same
  `CHECKSUM TABLE`); the Valkey `dump.rdb` restored to a folder on the
  host loads into a fresh container with all keys. The password appears
  in neither log. The `valkey/valkey` image answers to `redis-cli`; an
  image without that name is `(unverified)`. Docker uses the same
  `exec -i -e` form `(unverified)`.

On the same LXC, 2026-10-31:

- **SQL Server 2025** (17.0.5035.5, Developer, Microsoft's Ubuntu 24.04
  packages on Debian 13), login with only `dbcreator` and
  `db_backupoperator`, through the agent: `shop` (200,000 rows, a view, a
  procedure, a writer adding a row per second), `legacy` (SIMPLE) and
  `odd name's`. Restored as `shop_restored` during the writes: the same
  rows and `CHECKSUM_AGG` as the live table up to its last row, `DBCC
  CHECKDB` clean. `odd name's` restored as `odd name's copy]`. Restoring
  onto an existing name is refused, replace without the typed name is
  refused, replace with it swaps the names (old copy kept, both
  `MULTI_USER`). The `.bak` restored to a folder. The temporary folder is
  empty after each job. A wrong password is refused when the connection
  is saved; the password appears in neither the hub log nor the agent
  journal.
- **SQL Server point in time:** a source with `shop` and `odd name's`, run
  three times (full and logs, then logs twice); the restore to a moment T
  between the second and third run replays two log backups: `shop_pitr`
  has every row written up to T and none after (same count and checksum
  as the live rows up to T). A new database's first log step is skipped
  until its full backup; a SIMPLE database fails with the `ALTER
  DATABASE` to run.

- **MongoDB 7.0.45** (one-member replica set, auth, `backup`+`restore`
  login; MongoDB 8.0 refuses to start on this Proxmox kernel 7.0.2,
  SERVER-121912, and Debian 13's apt refuses the 7.0 repository's SHA-1
  bound key, so the packages were verified by hand through the signed
  `Release`). `shop` (100,001 documents, a unique index, a view), `crm`
  and `admin`: restored as `shop_restored` and as `shop_orders` (one
  collection), every document identical to the live one, index and view
  kept; a taken name and `admin` into a database are refused; the
  whole-server archive written to a folder passes a `mongorestore
  --dryRun --oplogReplay`. A wrong password and a closed port are
  explained; the password is in no log and no temporary file is left.
- **MongoDB point in time:** with a writer adding a document a second,
  three runs, and before the moment T a transaction over `shop` and `crm`,
  a new collection and an update; after T an insert, a delete and the new
  collection dropped. The restore to T into `shop_pitr` replayed 73
  entries: all 91 writer documents before T and none after, the
  transaction's `shop` part, the new collection, the update, the deleted
  document still there; `crm` and `shop` unchanged.

- **etcd 3.5.16** (Debian, auth on, a writer adding keys): the snapshot
  restored to a folder, `etcdutl snapshot restore` into a new data
  directory and a spare etcd started on other ports holds the same 376
  keys and values as the live server at the snapshot's revision. A
  reader user and a wrong password are explained; no password in the
  logs.

- **Firebird 4.0.5** (Debian): `shop` (100,000 rows, a view, an index, a
  procedure, text blobs) found through its alias, backed up by a
  least-privilege user while a writer added rows; restored as
  `/srv/fb/shop_restored.fdb` with the same rows and hash as the live
  table up to its last row, view and indexes kept. Restoring onto the live
  file and replacing are refused; a stopped server is explained; no
  password in the logs.

- **CouchDB 3.5.3** (Apache's Debian packages, standalone): `shop` with
  50,000 documents, a design document with a view, an attachment and a
  conflict, a writer adding documents. Backed up as a member and as an
  admin; the admin's restore into `shop_restored` holds 50,297
  documents, each identical to the live one (revisions, attachment,
  design document; the view answers; the conflict's winning revision).
  A member's restore, a restore onto an existing name and a member
  without named databases are explained; no password in the logs and no
  temporary file left.

- **InfluxDB 2.9.1** (InfluxData's packages): `metrics` (100,001
  points) and `sensors` (a writer adding a point every 0.5 s). Restored
  as `metrics_x` (same count and sum) and `sensors_x` (826 points, the
  same as the live bucket up to its last value). A taken bucket name, a
  whole-server backup into a bucket and an all-access token are
  explained; the whole-server backup restored to a folder holds the shard
  files and metadata; no token in the logs.

- **ClickHouse 26.8.36.3** (ClickHouse's LTS packages): `shop`
  (1,000,000 rows in a MergeTree, a SummingMergeTree, a view, a writer
  adding a row every 0.5 s), `logs` and `default`, by a least-privilege
  user. `shop_restored` has the same rows and hash as the live table up
  to its last row and all three tables; one table restored alone; a taken
  name refused; replacing `logs` brought back the backup's state and kept
  the old one. The temporary folders are removed; no password in the
  logs.

- **Elasticsearch 9.5.5** (Elastic's packages, security on, 1 GB heap):
  `shop-orders` (50,000 documents, a keyword mapping, an alias) and
  `logs-app` (a writer adding a document every 0.5 s), by a
  least-privilege user. Restored as `shop-orders-r` (all 50,000 documents
  identical, mapping kept, alias left out) and `logs-app-r` (359
  documents, each identical to the live one). A taken name, open or
  closed, is refused; the whole cluster's snapshot is restored to a
  folder and refused into an index; no repository registration, staged
  folder or password is left. OpenSearch shares the API `(unverified)`.

- **Neo4j 2026.10.1 Community** (Neo4j's packages, 512 MB heap): a graph
  of 20,000 nodes, 19,999 relationships and an index. A backup without
  `stop_server` is refused with the reason; with it the server was down
  14 s and running again afterwards. After 500 more nodes, replacing
  `neo4j` from the backup brought back 20,000 nodes, 19,999 relationships
  and the index (17 s down), the previous database kept as a dump. The
  dump restored to a folder; a new database name is refused on Community;
  no password in the logs.

- **Cassandra 5.0.9** (Apache's packages, Temurin 17, 1 GB heap,
  password authentication): `shop` with three tables (a set column, a
  user-defined type, a secondary index) and a writer adding a row every
  0.5 s, by a role with `SELECT, CREATE, ALTER, DROP` on all keyspaces.
  Restored as `shop_r`: 30,065 orders, 30,000 `by_item` and 100
  customers, every row identical to the live one, the index answering;
  one table restored alone into `shop_t`; a taken name refused; no
  snapshot, staged folder or password left.

- **Oracle AI Database 26ai Free** (23.26.3, Oracle's container image in
  Podman, the tools run with `podman exec -u oracle`): `SHOP` (100,000
  rows, an index, a view, a sequence, a procedure, a writer adding a row
  every 0.5 s through the procedure), by a least-privilege user. Restored
  as `SHOP_R` with the same 100,018 rows and hash as the live table up to
  the backup's last row; the view and procedure reported as compiled with
  warnings. A taken schema and the full export into a schema are refused;
  the full export (FULL=Y) restored to a folder. No password in the hub
  log, the agent journal, the container's log or the folder.

Found and fixed on the way: `pg_dump --version` refuses login options;
deleting the switched WAL file as `.partial` lost the newest changes;
retention thinned the change log; the slot shared by sources; the agent's
private folder is closed to the `postgres` user; SQLite dumps failed with
"database is locked" under a busy writer (no busy timeout); the SQLite
replace never finished under a busy writer (`.backup`); `redis-cli`
accepted a wrong password by falling back to the default user; SQL
Server's errors arrived as "failed without a message" (`sqlcmd` prints
them on standard output); the MongoDB undo could not drop the new
database with the `restore` role; an InfluxDB all-access token was
accepted though its backups fail; restoring onto a taken Elasticsearch
index reached the cluster (a `HEAD` check that never answered);
`cqlsh -e` refused the schema's trailing newline; a whole-database
Oracle export looked like a lost agent (no heartbeat while staging).

## Consequences

- Every engine of the plan is now tested on that LXC (OpenSearch,
  ScyllaDB, MongoDB 8 on newer kernels, Neo4j and SQL Server editions
  other than the tested ones are `(unverified)`).
- Running dumps on the hub (no agent) needs the tools on the hub's machine.
- PostgreSQL point in time needs a replication login and a slot on the
  server. The slot keeps WAL until fetched: the inventory warns when a
  MagpieBox slot holds more than 1 GiB. Removing the slot when a source
  stops using point in time is not automatic yet (open point): drop it
  with `SELECT pg_drop_replication_slot('magpiebox_…')`.
- Tools that cannot stream need free space on the machine that runs them
  (SQL Server: the largest database's backup, in its folder).
- MongoDB point-in-time restores need a login with `anyAction` on
  `anyResource` (MongoDB's rule for `applyOps`); MongoDB 8 on kernels
  6.19 to 7.0.13 and sharded clusters are `(unverified)`/not available.
- SQL Server on Windows, in containers, and `sqlcmd` from the Go `sqlcmd`
  package are `(unverified)`/not available yet.
- A file restored under a new SQLite name is readable only by the user
  the tools ran as; the restore says so (the application may need it
  `chown`ed). The whole dump is loaded before a taken name is refused.
- SQLite files inside a container are backed up through the folder the
  container keeps them in, on the agent's machine.
