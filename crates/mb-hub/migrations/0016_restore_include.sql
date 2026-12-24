-- Phase 6: a restore of some files or folders of a snapshot (JSON array of
-- absolute paths inside it); NULL restores the whole snapshot.
ALTER TABLE jobs ADD COLUMN include TEXT;
