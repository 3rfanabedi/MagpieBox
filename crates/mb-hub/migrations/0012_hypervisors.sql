-- Hypervisors reached over the network (ADR-007 §1a), e.g. an XCP-ng
-- pool's XAPI. The password is in the vault (hypervisor/<id>/password);
-- `fingerprint` is the SHA-256 of the certificate the user confirmed.
CREATE TABLE hypervisors (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    kind        TEXT NOT NULL CHECK (kind IN ('xcpng')),
    url         TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    username    TEXT NOT NULL,
    -- The agent that talks to it (any agent that can reach it).
    agent_id    TEXT NOT NULL REFERENCES agents(id),
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
