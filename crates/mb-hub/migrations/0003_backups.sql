-- MagpieBox hub schema, version 3 (Phase 3: local backup engine).

-- Retention policies (decision 2026-10-25: no default; every source names
-- one). keep_* follow restic forget; guard_* always win over keep rules.
CREATE TABLE policies (
    id                  TEXT PRIMARY KEY,
    name                TEXT NOT NULL UNIQUE,
    keep_last           INTEGER NOT NULL DEFAULT 0,
    keep_hourly         INTEGER NOT NULL DEFAULT 0,
    keep_daily          INTEGER NOT NULL DEFAULT 0,
    keep_weekly         INTEGER NOT NULL DEFAULT 0,
    keep_monthly        INTEGER NOT NULL DEFAULT 0,
    keep_yearly         INTEGER NOT NULL DEFAULT 0,
    guard_keep_newest   INTEGER NOT NULL DEFAULT 3 CHECK (guard_keep_newest >= 1),
    guard_min_age_days  INTEGER NOT NULL DEFAULT 7 CHECK (guard_min_age_days >= 0),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

-- What to back up. Phase 3: folders on the hub itself (kind fs_paths).
-- The repository password lives in the vault: source/<id>/repo-password.
CREATE TABLE sources (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL UNIQUE,
    kind            TEXT NOT NULL CHECK (kind IN ('fs_paths')),
    paths           TEXT NOT NULL,          -- JSON array of absolute paths
    excludes        TEXT NOT NULL DEFAULT '[]',
    one_file_system INTEGER NOT NULL DEFAULT 1,
    policy_id       TEXT NOT NULL REFERENCES policies(id),
    enabled         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

-- One restic repository per source and disk:
-- <disk mount>/magpiebox/repos/<source id>/
CREATE TABLE repositories (
    id                  TEXT PRIMARY KEY,
    source_id           TEXT NOT NULL REFERENCES sources(id),
    disk_id             TEXT NOT NULL REFERENCES disks(id),
    rel_path            TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    last_backup_at      TEXT,
    last_verify_subset  INTEGER,
    last_verify_at      TEXT,
    last_verify_ok      INTEGER,
    UNIQUE (source_id, disk_id)
);

-- Snapshots as restic reports them (ingested after every run and at plug-in;
-- "catalog matches restic snapshots"). status: present → expired (marked by
-- retention, disk may be offline) → forgotten (removed from the repository).
CREATE TABLE snapshots (
    repo_id         TEXT NOT NULL REFERENCES repositories(id),
    id              TEXT NOT NULL,
    short_id        TEXT NOT NULL,
    source_id       TEXT NOT NULL REFERENCES sources(id),
    disk_id         TEXT NOT NULL REFERENCES disks(id),
    time            TEXT NOT NULL,
    hostname        TEXT NOT NULL,
    paths           TEXT NOT NULL,
    tags            TEXT NOT NULL DEFAULT '[]',
    program_version TEXT,
    files_new       INTEGER,
    files_changed   INTEGER,
    data_added      INTEGER,
    data_added_packed INTEGER,
    total_files     INTEGER,
    total_bytes     INTEGER,
    job_id          TEXT,
    partial         INTEGER NOT NULL DEFAULT 0,
    status          TEXT NOT NULL DEFAULT 'present'
                    CHECK (status IN ('present', 'expired', 'forgotten')),
    expired_at      TEXT,
    forgotten_at    TEXT,
    first_seen_at   TEXT NOT NULL,
    PRIMARY KEY (repo_id, id)
);
CREATE INDEX snapshots_source ON snapshots(source_id, time);
CREATE INDEX snapshots_disk ON snapshots(disk_id, status);

-- Every data verification (rotating --read-data-subset n/m), append-only.
CREATE TABLE verifications (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id   TEXT NOT NULL REFERENCES repositories(id),
    subset_n  INTEGER NOT NULL,
    subset_m  INTEGER NOT NULL,
    ok        INTEGER NOT NULL,
    detail    TEXT,
    job_id    TEXT,
    at        TEXT NOT NULL
);
CREATE INDEX verifications_repo ON verifications(repo_id, id);
CREATE TRIGGER verifications_no_update BEFORE UPDATE ON verifications
BEGIN SELECT RAISE(ABORT, 'verifications is append-only'); END;
CREATE TRIGGER verifications_no_delete BEFORE DELETE ON verifications
BEGIN SELECT RAISE(ABORT, 'verifications is append-only'); END;

CREATE TABLE jobs (
    id             TEXT PRIMARY KEY,
    kind           TEXT NOT NULL CHECK (kind IN ('backup', 'maintenance', 'restore')),
    state          TEXT NOT NULL,
    source_id      TEXT REFERENCES sources(id),
    disk_id        TEXT REFERENCES disks(id),
    repo_id        TEXT REFERENCES repositories(id),
    snapshot_id    TEXT,
    target         TEXT,                     -- restore target directory
    requested_by   TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    started_at     TEXT,
    finished_at    TEXT,
    restic_version TEXT,
    result         TEXT,                     -- JSON summary
    error          TEXT
);
CREATE INDEX jobs_created ON jobs(created_at);
CREATE INDEX jobs_disk ON jobs(disk_id, state);

-- Human-readable run log, append-only.
CREATE TABLE job_log (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id  TEXT NOT NULL REFERENCES jobs(id),
    at      TEXT NOT NULL,
    level   TEXT NOT NULL,
    message TEXT NOT NULL
);
CREATE INDEX job_log_job ON job_log(job_id, id);
CREATE TRIGGER job_log_no_update BEFORE UPDATE ON job_log
BEGIN SELECT RAISE(ABORT, 'job_log is append-only'); END;
CREATE TRIGGER job_log_no_delete BEFORE DELETE ON job_log
BEGIN SELECT RAISE(ABORT, 'job_log is append-only'); END;
