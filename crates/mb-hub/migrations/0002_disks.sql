-- MagpieBox hub schema, version 2 (Phase 2: disk library).

-- One row per physical disk ever seen as eligible. Rows are never deleted:
-- retired disks keep their id, number and history.
CREATE TABLE disks (
    id                    TEXT PRIMARY KEY,
    -- Allocated at format approval; never reused (settings: disk_seq_next).
    seq_number            INTEGER UNIQUE,
    name                  TEXT UNIQUE,
    serial                TEXT,
    wwn                   TEXT,
    model                 TEXT,
    size_bytes            INTEGER NOT NULL,
    filesystem            TEXT,
    fs_uuid               TEXT,
    fs_label              TEXT,
    state                 TEXT NOT NULL,
    health                TEXT NOT NULL DEFAULT 'unknown',
    health_detail         TEXT,
    site_id               TEXT NOT NULL,
    usb_vendor_id         TEXT,
    usb_product_id        TEXT,
    usb_driver            TEXT,
    smart_device_type     TEXT,
    unreliable_serial     INTEGER NOT NULL DEFAULT 0,
    foreign_reason        TEXT,
    first_seen_at         TEXT NOT NULL,
    registered_at         TEXT,
    last_seen_at          TEXT,
    last_plugged_at       TEXT,
    free_bytes_last       INTEGER,
    total_bytes_last      INTEGER,
    reclaimable_bytes_est INTEGER,
    notes                 TEXT,
    retired_at            TEXT
);
CREATE INDEX disks_wwn ON disks(wwn);
CREATE INDEX disks_serial ON disks(serial);

CREATE TABLE disk_events (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    disk_id TEXT NOT NULL REFERENCES disks(id),
    at      TEXT NOT NULL,
    kind    TEXT NOT NULL,
    json    TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX disk_events_disk ON disk_events(disk_id, id);
CREATE TRIGGER disk_events_no_update BEFORE UPDATE ON disk_events
BEGIN SELECT RAISE(ABORT, 'disk_events is append-only'); END;
CREATE TRIGGER disk_events_no_delete BEFORE DELETE ON disk_events
BEGIN SELECT RAISE(ABORT, 'disk_events is append-only'); END;

-- Admin allow-list (decision 2026-10-25). `rule` is the JSON of an AllowRule.
CREATE TABLE allow_rules (
    id         TEXT PRIMARY KEY,
    rule       TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    created_by TEXT NOT NULL
);
