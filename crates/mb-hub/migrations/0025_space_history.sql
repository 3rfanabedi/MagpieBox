-- Phase 8 capacity forecast v2: the used space of each destination over
-- time (at most one sample an hour, when its space is read anyway: after
-- a job, at a plug-in), so growth comes from history, not only from the
-- schedules' estimates. Samples older than a year are dropped.
CREATE TABLE destination_space (
    destination_id  TEXT NOT NULL REFERENCES destinations(id),
    at              TEXT NOT NULL,
    free_bytes      INTEGER NOT NULL,
    total_bytes     INTEGER NOT NULL,
    PRIMARY KEY (destination_id, at)
) WITHOUT ROWID;
