-- Phase 9 (ADR-011): the hub's own backup. Each copy made of it, by
-- place: a destination (a restic repository there), a linked hub (an
-- encrypted file it keeps) or this hub's local folder. Only the newest
-- row per place is kept.
CREATE TABLE hub_backups (
    place_kind   TEXT NOT NULL CHECK (place_kind IN ('destination', 'peer', 'local')),
    place_id     TEXT NOT NULL,
    at           TEXT NOT NULL,
    ok           INTEGER NOT NULL,
    detail       TEXT,
    bytes        INTEGER,
    snapshot_id  TEXT,
    PRIMARY KEY (place_kind, place_id)
) WITHOUT ROWID;

-- Copies of linked hubs' own backups kept here (files under
-- <data dir>/peer-hub-backups/<site id>/), newest 3 per site.
CREATE TABLE received_hub_backups (
    file         TEXT PRIMARY KEY,
    peer_id      TEXT NOT NULL,
    site_id      TEXT NOT NULL,
    site_name    TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    received_at  TEXT NOT NULL,
    bytes        INTEGER NOT NULL
);
