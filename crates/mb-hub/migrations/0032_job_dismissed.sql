-- A failed, partial or missed backup an operator looked at and set aside
-- (owner 2026-12-25): it no longer needs attention. The run itself, its
-- log and its error stay as they were.
ALTER TABLE jobs ADD COLUMN dismissed_at TEXT;
ALTER TABLE jobs ADD COLUMN dismissed_by TEXT;
ALTER TABLE jobs ADD COLUMN dismiss_note TEXT;
