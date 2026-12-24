-- Links to other hubs (ADR-010, Phase 7). The secret this hub uses to call
-- a peer is in the vault (`peer/<id>/token`); the peer's secret for
-- calling us is stored only as a SHA-256 hash.
CREATE TABLE peers (
    id                TEXT PRIMARY KEY,
    site_id           TEXT NOT NULL,
    name              TEXT NOT NULL,
    url               TEXT NOT NULL,
    -- sha256//<base64> of the peer's TLS public key; NULL over plain HTTP.
    pin               TEXT,
    kind              TEXT NOT NULL CHECK (kind IN ('organisation', 'partner')),
    -- What the peer may do here (organisation links).
    level             TEXT NOT NULL DEFAULT 'read' CHECK (level IN ('read', 'operate', 'admin')),
    allow_destructive INTEGER NOT NULL DEFAULT 0,
    -- outgoing: we asked, waiting for the code / the other side;
    -- incoming: it asked, waiting for our admin; active; removed.
    state             TEXT NOT NULL CHECK (state IN ('outgoing', 'confirmed', 'incoming', 'approved', 'active', 'removed')),
    code              TEXT,
    our_nonce         TEXT,
    their_nonce       TEXT,
    token_hash        BLOB,
    clock_skew_ms     INTEGER,
    created_at        TEXT NOT NULL,
    created_by        TEXT NOT NULL,
    paired_at         TEXT,
    expires_at        TEXT,
    last_seen_at      TEXT,
    last_error        TEXT,
    last_event_seq    INTEGER NOT NULL DEFAULT 0,
    inventory         TEXT,
    inventory_at      TEXT
);
CREATE UNIQUE INDEX peers_site ON peers(site_id) WHERE state <> 'removed';
CREATE INDEX peers_token ON peers(token_hash);

-- Which destinations a peer may use: on a partner link the ones shared
-- with it ('share'), on an organisation link all but these ('exclude').
CREATE TABLE peer_shares (
    peer_id        TEXT NOT NULL REFERENCES peers(id),
    destination_id TEXT NOT NULL REFERENCES destinations(id),
    mode           TEXT NOT NULL CHECK (mode IN ('share', 'exclude')),
    quota_bytes    INTEGER,
    -- "HH:MM-HH:MM" in the hub's time zone; NULL: any time.
    hours          TEXT,
    PRIMARY KEY (peer_id, destination_id)
);
