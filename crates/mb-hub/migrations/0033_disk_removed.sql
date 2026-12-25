-- A lost or retired USB disk that never held backups, taken out of the
-- inventory by an admin (owner 2026-12-25). The row stays for the history
-- of its events and audit entries; lists leave it out.
ALTER TABLE destinations ADD COLUMN removed_at TEXT;
