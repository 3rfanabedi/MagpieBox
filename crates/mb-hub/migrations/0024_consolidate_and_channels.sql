-- mb:foreign-keys-off
-- MagpieBox hub schema, version 24 (Phase 8). Two CHECK constraints grow,
-- so both tables are rebuilt (foreign keys are off for this migration, so
-- dropping the old channels table does not cascade to routes; the runner
-- checks foreign keys before it commits).
--
-- jobs.kind gains 'consolidate': copy every backup on a disk that is being
-- retired to another destination, verify the copy, then retire the disk.
CREATE TABLE jobs_new (
    id              TEXT PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('backup', 'maintenance', 'restore', 'move', 'drill', 'consolidate')),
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
    -- A backup that went to a fallback, or a disk being consolidated: the
    -- destination it moves to.
    move_to         TEXT REFERENCES destinations(id),
    include         TEXT
);
INSERT INTO jobs_new SELECT id, kind, state, source_id, destination_id, repo_id, snapshot_id, target,
       requested_by, created_at, started_at, finished_at, restic_version, result,
       error, schedule_id, due_at, window_end, plug_request_id, eject_after,
       plan_reason, move_to, include
  FROM jobs;
DROP TABLE jobs;
ALTER TABLE jobs_new RENAME TO jobs;
CREATE INDEX jobs_created ON jobs(created_at);
CREATE INDEX jobs_disk ON jobs(destination_id, state);
CREATE INDEX jobs_schedule ON jobs(schedule_id, state);

-- Notification channels gain ntfy, Telegram, Gotify and WhatsApp (owner,
-- 2026-11-03).
CREATE TABLE notification_channels_new (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    kind        TEXT NOT NULL CHECK (kind IN ('email', 'webhook', 'ntfy', 'telegram', 'gotify', 'whatsapp')),
    config      TEXT NOT NULL,
    secret_name TEXT,
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT NOT NULL
);
INSERT INTO notification_channels_new SELECT id, name, kind, config, secret_name, enabled, created_at
  FROM notification_channels;
DROP TABLE notification_channels;
ALTER TABLE notification_channels_new RENAME TO notification_channels;
