-- Hyper-V hosts reached over SSH (ADR-007 §1a). For kind 'hyperv', `url`
-- is ssh://host[:port], `fingerprint` the host's public key line the user
-- confirmed, and the vault holds the private key MagpieBox generated
-- (hypervisor/<id>/password). SQLite cannot change a CHECK constraint, so
-- the table is rebuilt.
CREATE TABLE hypervisors_new (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    kind        TEXT NOT NULL CHECK (kind IN ('xcpng', 'hyperv')),
    url         TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    username    TEXT NOT NULL,
    agent_id    TEXT NOT NULL REFERENCES agents(id),
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
INSERT INTO hypervisors_new SELECT id, name, kind, url, fingerprint, username, agent_id, created_at, updated_at FROM hypervisors;
DROP TABLE hypervisors;
ALTER TABLE hypervisors_new RENAME TO hypervisors;
