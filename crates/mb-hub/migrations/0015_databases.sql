-- Database servers and files (ADR-008). The password, if any, is in the
-- vault (`database/<id>/password`); `agent_id` NULL: the hub runs the
-- tools itself.
CREATE TABLE db_connections (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL UNIQUE,
    engine       TEXT NOT NULL,
    address      TEXT NOT NULL,
    username     TEXT NOT NULL,
    os_user      TEXT NOT NULL,
    container    TEXT,
    options      TEXT NOT NULL DEFAULT '{}',
    has_password INTEGER NOT NULL DEFAULT 0,
    agent_id     TEXT REFERENCES agents(id),
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
