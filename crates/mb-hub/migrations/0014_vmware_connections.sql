-- VMware ESXi hosts and vCenter (ADR-007 §1b). Kind 'vmware' is reached
-- either way: `url` ssh://host[:port] (an ESXi shell; `fingerprint` the
-- host key line, the vault holds the generated private key, as for
-- Hyper-V) or https://host (the vSphere API; `fingerprint` the
-- certificate's SHA-256, the vault holds the password, as for XCP-ng).
-- SQLite cannot change a CHECK constraint, so the table is rebuilt.
CREATE TABLE hypervisors_new (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    kind        TEXT NOT NULL CHECK (kind IN ('xcpng', 'hyperv', 'vmware')),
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
