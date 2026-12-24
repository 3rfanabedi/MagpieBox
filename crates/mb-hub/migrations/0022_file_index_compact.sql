-- The file-name index of 0021 took about 530 bytes per file (measured on
-- a /usr snapshot of 77 000 entries, 2026-11-03): the job and repository
-- ids, the full path and text times in every row and again in indexes.
-- Compact layout: small integer keys, each path as its folder plus a name,
-- each distinct name once (with the trigram search over those only), times
-- as Unix seconds. The index is rebuilt at the next backup or plug-in.
DROP TRIGGER file_names_ai;
DROP TRIGGER file_names_ad;
DROP TABLE file_names_fts;
DROP TABLE file_versions;
DROP TABLE file_names;
DELETE FROM file_index_runs;

CREATE TABLE file_jobs (
    id          INTEGER PRIMARY KEY,
    source_id   TEXT NOT NULL UNIQUE REFERENCES sources(id)
);
CREATE TABLE file_repos (
    id          INTEGER PRIMARY KEY,
    repo_id     TEXT NOT NULL UNIQUE REFERENCES repositories(id)
);
-- Each distinct file or folder name once.
CREATE TABLE file_words (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE
);
CREATE VIRTUAL TABLE file_words_fts USING fts5(
    name, content = 'file_words', content_rowid = 'id', tokenize = 'trigram'
);
CREATE TRIGGER file_words_ai AFTER INSERT ON file_words BEGIN
    INSERT INTO file_words_fts(rowid, name) VALUES (new.id, new.name);
END;
CREATE TRIGGER file_words_ad AFTER DELETE ON file_words BEGIN
    INSERT INTO file_words_fts(file_words_fts, rowid, name) VALUES ('delete', old.id, old.name);
END;
-- A path: its folder (0: the root) and its name. kind: 0 file, 1 folder,
-- 2 other (symlink, device, ...).
CREATE TABLE file_names (
    id          INTEGER PRIMARY KEY,
    job         INTEGER NOT NULL REFERENCES file_jobs(id),
    parent      INTEGER NOT NULL,
    word        INTEGER NOT NULL REFERENCES file_words(id),
    kind        INTEGER NOT NULL,
    UNIQUE (job, parent, word)
);
CREATE INDEX file_names_word ON file_names(word);
CREATE TABLE file_versions (
    name        INTEGER NOT NULL REFERENCES file_names(id),
    repo        INTEGER NOT NULL REFERENCES file_repos(id),
    size        INTEGER NOT NULL,
    mtime       INTEGER NOT NULL,              -- Unix seconds, 0 when unknown
    first_seen  INTEGER NOT NULL,              -- snapshot times, Unix seconds
    last_seen   INTEGER NOT NULL,
    PRIMARY KEY (name, repo, size, mtime)
) WITHOUT ROWID;
