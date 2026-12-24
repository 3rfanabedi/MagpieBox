-- MagpieBox hub schema, version 4 (Phase 4, ADR-005: destinations).
--
-- USB disks become one class of destination. RENAME keeps every row and
-- rewrites the foreign keys of other tables (SQLite >= 3.26).

ALTER TABLE disks RENAME TO destinations;
-- removable (USB disk, plug requests) | online (always reachable)
ALTER TABLE destinations ADD COLUMN class TEXT NOT NULL DEFAULT 'removable'
    CHECK (class IN ('removable', 'online'));
-- usb_disk | local_path (Phase 4); more kinds in Phase 4b
ALTER TABLE destinations ADD COLUMN kind TEXT NOT NULL DEFAULT 'usb_disk';
-- Online destinations: where the repositories live (a directory for
-- local_path). Credentials never go here; they are vault secrets.
ALTER TABLE destinations ADD COLUMN location TEXT;
ALTER TABLE destinations ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;
CREATE UNIQUE INDEX destinations_online_location ON destinations(kind, location)
    WHERE location IS NOT NULL;

ALTER TABLE repositories RENAME COLUMN disk_id TO destination_id;
ALTER TABLE snapshots RENAME COLUMN disk_id TO destination_id;
ALTER TABLE jobs RENAME COLUMN disk_id TO destination_id;
