-- mb:foreign-keys-off
-- MagpieBox hub schema, version 11 (Phase 5: fallback storage, ADR-007 §4).
--
-- A schedule may name an always-online storage connection as its fallback:
-- when none of its destinations is there at the due time, the backup goes
-- to the fallback (if it fits) and is moved to the destination it was
-- meant for when that one is connected again.
ALTER TABLE schedules ADD COLUMN fallback_id TEXT REFERENCES destinations(id);

-- A snapshot on a fallback waits to be moved here; NULL once moved (the
-- fallback copy is then forgotten) or for ordinary snapshots.
ALTER TABLE snapshots ADD COLUMN move_to TEXT REFERENCES destinations(id);
CREATE INDEX snapshots_move_to ON snapshots(move_to) WHERE move_to IS NOT NULL;

-- jobs.kind gains 'move' (copy waiting snapshots from a fallback to their
-- destination). A CHECK constraint can only change by rebuilding the table
-- (the runner turns foreign keys off for this migration and checks them
-- before it commits).
CREATE TABLE jobs_new (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('backup', 'maintenance', 'restore', 'move')),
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
    move_to         TEXT REFERENCES destinations(id)
);
INSERT INTO jobs_new (id, kind, state, source_id, destination_id, repo_id, snapshot_id, target,
                      requested_by, created_at, started_at, finished_at, restic_version, result,
                      error, schedule_id, due_at, window_end, plug_request_id, eject_after, plan_reason)
SELECT id, kind, state, source_id, destination_id, repo_id, snapshot_id, target,
       requested_by, created_at, started_at, finished_at, restic_version, result,
       error, schedule_id, due_at, window_end, plug_request_id, eject_after, plan_reason
  FROM jobs;
DROP TABLE jobs;
ALTER TABLE jobs_new RENAME TO jobs;
CREATE INDEX jobs_created ON jobs(created_at);
CREATE INDEX jobs_disk ON jobs(destination_id, state);
CREATE INDEX jobs_schedule ON jobs(schedule_id, state);
