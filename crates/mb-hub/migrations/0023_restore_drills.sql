-- mb:foreign-keys-off
-- MagpieBox hub schema, version 23 (Phase 8: restore drills). Off by
-- default, turned on per backup job (owner, 2026-11-03).
--
-- A drill reads a sample of the files of a copy back (restic dump),
-- checks each against the snapshot's size and, where the file on the
-- source is unchanged, against the source's SHA-256.
ALTER TABLE sources ADD COLUMN drill TEXT;              -- JSON settings, NULL: off

-- jobs.kind gains 'drill' (a CHECK constraint only changes by rebuilding
-- the table; the runner turns foreign keys off and checks them).
CREATE TABLE jobs_new (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('backup', 'maintenance', 'restore', 'move', 'drill')),
    state           TEXT NOT NULL,
    source_id       TEXT REFERENCES sources(id),
    destination_id  TEXT REFERENCES destinations(id),
    repo_id         TEXT REFERENCES repositories(id),
    snapshot_id     TEXT,
    target          TEXT,                     -- restore target directory
    requested_by    TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    started_at      TEXT,
    finished_at     TEXT,
    restic_version  TEXT,
    result          TEXT,                     -- JSON summary
    error           TEXT,
    schedule_id     TEXT REFERENCES schedules(id),
    due_at          TEXT,
    window_end      TEXT,
    plug_request_id TEXT REFERENCES plug_requests(id),
    eject_after     INTEGER NOT NULL DEFAULT 0,
    plan_reason     TEXT,
    -- A backup that went to a fallback: the destination it moves to.
    move_to         TEXT REFERENCES destinations(id),
    include         TEXT
);
INSERT INTO jobs_new (id, kind, state, source_id, destination_id, repo_id, snapshot_id, target,
                      requested_by, created_at, started_at, finished_at, restic_version, result,
                      error, schedule_id, due_at, window_end, plug_request_id, eject_after,
                      plan_reason, move_to, include)
SELECT id, kind, state, source_id, destination_id, repo_id, snapshot_id, target,
       requested_by, created_at, started_at, finished_at, restic_version, result,
       error, schedule_id, due_at, window_end, plug_request_id, eject_after,
       plan_reason, move_to, include
  FROM jobs;
DROP TABLE jobs;
ALTER TABLE jobs_new RENAME TO jobs;
CREATE INDEX jobs_created ON jobs(created_at);
CREATE INDEX jobs_disk ON jobs(destination_id, state);
CREATE INDEX jobs_schedule ON jobs(schedule_id, state);

-- One row per drill of one copy.
CREATE TABLE restore_drills (
    id          TEXT PRIMARY KEY,
    job_id      TEXT NOT NULL REFERENCES jobs(id),
    source_id   TEXT NOT NULL REFERENCES sources(id),
    repo_id     TEXT NOT NULL REFERENCES repositories(id),
    snapshot_id TEXT NOT NULL,
    at          TEXT NOT NULL,
    files       INTEGER NOT NULL,              -- read back
    bytes       INTEGER NOT NULL,
    compared    INTEGER NOT NULL,              -- also compared with the source
    ok          INTEGER NOT NULL,
    detail      TEXT NOT NULL
);
CREATE INDEX restore_drills_repo ON restore_drills(repo_id, at);
