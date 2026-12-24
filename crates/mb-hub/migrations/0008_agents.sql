-- MagpieBox hub schema, version 8 (Phase 5: agents, ADR-007).

-- An enrolled agent: one machine with its own client certificate, signed by
-- the agent CA in <data_dir>/agents/. Revoked agents keep their row (audit,
-- history); their certificate is refused.
CREATE TABLE agents (
    id               TEXT PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    cert_fingerprint TEXT NOT NULL UNIQUE,   -- SHA-256 of the DER certificate
    cert_not_after   TEXT NOT NULL,
    host             TEXT NOT NULL DEFAULT '{}', -- last HostInfo (JSON)
    enrolled_at      TEXT NOT NULL,
    enrolled_by      TEXT NOT NULL,
    last_seen_at     TEXT,
    last_ip          TEXT,
    offline          INTEGER NOT NULL DEFAULT 0, -- agent.offline was emitted
    revoked_at       TEXT
);

-- One-time enrolment tokens; only the SHA-256 of the token is stored.
CREATE TABLE agent_tokens (
    id          TEXT PRIMARY KEY,
    token_hash  BLOB NOT NULL UNIQUE,
    name        TEXT NOT NULL,              -- name the new agent gets
    created_at  TEXT NOT NULL,
    created_by  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    used_at     TEXT,
    agent_id    TEXT REFERENCES agents(id)
);

-- A source can run on an agent instead of the hub. `producer` says what the
-- agent gives restic (JSON, mb_proto::agent::Producer; NULL = `paths`), and
-- `hooks` the commands before and after (JSON, mb_proto::agent::Hooks).
ALTER TABLE sources ADD COLUMN agent_id TEXT REFERENCES agents(id);
ALTER TABLE sources ADD COLUMN producer TEXT;
ALTER TABLE sources ADD COLUMN hooks TEXT;
