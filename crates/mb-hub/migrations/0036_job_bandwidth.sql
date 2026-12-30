-- A backup job's speed limits over the network (owner 2026-12-30): a JSON
-- object {"upload_kib": n, "download_kib": n} in KiB/s, 0 or missing for
-- no limit. Applied to network and cloud storage, linked hubs and agents.
ALTER TABLE sources ADD COLUMN bandwidth TEXT NOT NULL DEFAULT '{}';
