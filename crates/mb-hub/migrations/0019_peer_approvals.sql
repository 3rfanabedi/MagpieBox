-- Destructive actions a linked hub asked for (ADR-010): they wait here
-- until an admin of this hub approves (with the typed confirmation) or
-- refuses them.
CREATE TABLE peer_approvals (
    id           TEXT PRIMARY KEY,
    peer_id      TEXT NOT NULL REFERENCES peers(id),
    action       TEXT NOT NULL,          -- JSON, as sent
    summary      TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    state        TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'refused', 'failed')),
    decided_by   TEXT,
    decided_at   TEXT,
    result       TEXT
);

-- Audit entries may now name a linked hub's user as the actor ('peer').
-- SQLite cannot change a CHECK in place: rebuild the append-only table with
-- every entry and its ids, then restore its triggers (DROP TABLE fires no
-- DELETE trigger).
CREATE TABLE audit_log_new (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at         TEXT NOT NULL,
    actor      TEXT NOT NULL,
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('user', 'token', 'system', 'anonymous', 'peer')),
    action     TEXT NOT NULL,
    target     TEXT,
    source     TEXT,
    details    TEXT NOT NULL DEFAULT '{}'
);
INSERT INTO audit_log_new (id, at, actor, actor_kind, action, target, source, details)
    SELECT id, at, actor, actor_kind, action, target, source, details FROM audit_log;
DROP TABLE audit_log;
ALTER TABLE audit_log_new RENAME TO audit_log;
CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
