-- Phase 8: file-name index (owner, 2026-11-03), so search also covers
-- copies that are not reachable now (shelf disks). Names, sizes and dates
-- only, never contents. One row per path per job, and one per version per
-- copy with the range of indexed snapshots it was seen in, so a file that
-- does not change costs one row however many snapshots hold it.
CREATE TABLE file_names (
    id          INTEGER PRIMARY KEY,
    source_id   TEXT NOT NULL REFERENCES sources(id),
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,                 -- file, dir, symlink, ...
    UNIQUE (source_id, path)
);
CREATE TABLE file_versions (
    name_id     INTEGER NOT NULL REFERENCES file_names(id),
    repo_id     TEXT NOT NULL REFERENCES repositories(id),
    size        INTEGER NOT NULL,              -- 0 for folders
    mtime       TEXT NOT NULL,                 -- '' when restic has none
    first_seen  TEXT NOT NULL,                 -- times of indexed snapshots
    last_seen   TEXT NOT NULL,
    PRIMARY KEY (name_id, repo_id, size, mtime)
) WITHOUT ROWID;
CREATE INDEX file_versions_repo ON file_versions(repo_id, last_seen);
-- Substring search on names (trigram: "invoice" finds "2026-invoice.pdf").
CREATE VIRTUAL TABLE file_names_fts USING fts5(
    name, content = 'file_names', content_rowid = 'id', tokenize = 'trigram'
);
CREATE TRIGGER file_names_ai AFTER INSERT ON file_names BEGIN
    INSERT INTO file_names_fts(rowid, name) VALUES (new.id, new.name);
END;
CREATE TRIGGER file_names_ad AFTER DELETE ON file_names BEGIN
    INSERT INTO file_names_fts(file_names_fts, rowid, name) VALUES ('delete', old.id, old.name);
END;
-- Which snapshots were indexed.
CREATE TABLE file_index_runs (
    repo_id     TEXT NOT NULL REFERENCES repositories(id),
    snapshot_id TEXT NOT NULL,
    indexed_at  TEXT NOT NULL,
    entries     INTEGER NOT NULL,
    PRIMARY KEY (repo_id, snapshot_id)
);
