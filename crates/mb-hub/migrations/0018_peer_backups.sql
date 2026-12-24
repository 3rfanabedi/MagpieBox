-- Backups between linked hubs (ADR-010). A plug request a peer asked for
-- stays open until that hub is done with the disk or its window ends.
ALTER TABLE plug_requests ADD COLUMN origin_peer_id TEXT REFERENCES peers(id);
-- Space each peer's repositories use on a destination here (its quota).
CREATE TABLE peer_usage (
    peer_id        TEXT NOT NULL REFERENCES peers(id),
    destination_id TEXT NOT NULL REFERENCES destinations(id),
    bytes          INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (peer_id, destination_id)
);
