-- Phase 8: copy-count rules (mb_planner::copies). A job has no rule until
-- an admin sets one (owner, 2026-11-03).
ALTER TABLE sources ADD COLUMN copy_rule TEXT;          -- JSON CopyRule, NULL: none
-- Kept away from this site (a USB disk stored elsewhere, a NAS in another
-- building). Linked hubs' destinations and cloud storage are offsite anyway.
ALTER TABLE destinations ADD COLUMN offsite INTEGER NOT NULL DEFAULT 0;
-- The last result per job, so a change raises one event.
CREATE TABLE copy_status (
    source_id   TEXT PRIMARY KEY REFERENCES sources(id),
    status      TEXT NOT NULL CHECK (status IN ('met', 'not_met')),
    detail      TEXT NOT NULL DEFAULT '',
    since       TEXT NOT NULL
);
