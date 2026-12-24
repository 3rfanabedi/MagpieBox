-- MagpieBox hub schema, version 7 (Phase 4b: storage connections).
--
-- A storage connection is a destination row of class 'online' whose kind is
-- one of the kinds in src/storage.rs. Its non-secret settings are JSON here;
-- passwords, keys and tokens are vault secrets (storage/<id>/secret).
ALTER TABLE destinations ADD COLUMN settings TEXT;
-- Online destinations: health 'ok' | 'warning' (last reachability problem
-- in health_detail) works as for disks.

-- A source can read from a storage connection (decision 2026-10-25): the
-- hub mounts it read-only while the backup runs; `paths` are then relative
-- to the connection's root. (`kind` stays 'fs_paths': its CHECK constraint
-- cannot change without rebuilding the table; storage_id tells them apart.)
ALTER TABLE sources ADD COLUMN storage_id TEXT REFERENCES destinations(id);

-- Each scheduled run to an online destination reads the next 1/12 of the
-- data back (decision 2026-10-25); off for paid storage.
ALTER TABLE schedules ADD COLUMN check_data INTEGER NOT NULL DEFAULT 1;
