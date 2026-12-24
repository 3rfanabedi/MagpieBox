-- SMART counts an admin accepted for a disk (owner 2026-11-19): the disk
-- warns again only when a media error count grows past them. JSON
-- (mb_disk::smart::Accepted), NULL when nothing is accepted.
ALTER TABLE destinations ADD COLUMN smart_accepted TEXT;
