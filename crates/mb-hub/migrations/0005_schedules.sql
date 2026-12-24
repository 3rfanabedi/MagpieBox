-- MagpieBox hub schema, version 5 (Phase 4: planner and scheduler).

-- When a source is backed up, and where to (decision 2026-10-25: cron in
-- the site time zone, a window, eject-after and reminders per schedule).
CREATE TABLE schedules (
    id                    TEXT PRIMARY KEY,
    name                  TEXT NOT NULL UNIQUE,
    source_id             TEXT NOT NULL REFERENCES sources(id),
    cron                  TEXT NOT NULL,
    -- How long after the due time the backup may still run.
    window_hours          INTEGER NOT NULL CHECK (window_hours BETWEEN 1 AND 8784),
    -- JSON: {"any":"removable"} or {"destinations":["<id>", ...]}
    targets               TEXT NOT NULL,
    eject_after           INTEGER NOT NULL DEFAULT 0,
    -- e.g. "4h, 24h, every 24h" (mb_planner::reminders)
    reminders             TEXT NOT NULL,
    -- Raise disk.request_escalated this many hours after the request.
    escalate_after_hours  INTEGER,
    enabled               INTEGER NOT NULL DEFAULT 1,
    -- Due time of the newest occurrence already turned into a job.
    last_due_at           TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);

-- "Please plug in MBX-03": one open request per destination at a time.
CREATE TABLE plug_requests (
    id               TEXT PRIMARY KEY,
    destination_id   TEXT NOT NULL REFERENCES destinations(id),
    state            TEXT NOT NULL CHECK (state IN ('open', 'satisfied', 'missed', 'cancelled')),
    reason           TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    window_end       TEXT NOT NULL,
    reminders_sent   INTEGER NOT NULL DEFAULT 0,
    next_reminder_at TEXT,
    escalated_at     TEXT,
    closed_at        TEXT
);
CREATE UNIQUE INDEX plug_requests_one_open ON plug_requests(destination_id) WHERE state = 'open';

ALTER TABLE jobs ADD COLUMN schedule_id TEXT REFERENCES schedules(id);
ALTER TABLE jobs ADD COLUMN due_at TEXT;
ALTER TABLE jobs ADD COLUMN window_end TEXT;
ALTER TABLE jobs ADD COLUMN plug_request_id TEXT REFERENCES plug_requests(id);
ALTER TABLE jobs ADD COLUMN eject_after INTEGER NOT NULL DEFAULT 0;
-- Why the planner chose (or could not choose) a destination.
ALTER TABLE jobs ADD COLUMN plan_reason TEXT;
CREATE INDEX jobs_schedule ON jobs(schedule_id, state);
