-- The folder a backup job keeps its backups in, per online storage it
-- writes to (owner 2026-12-29): a JSON object {destination id: folder}
-- with folders relative to the storage's own folder. Missing or "": the
-- top of that storage, as before.
ALTER TABLE sources ADD COLUMN dest_folders TEXT NOT NULL DEFAULT '{}';
