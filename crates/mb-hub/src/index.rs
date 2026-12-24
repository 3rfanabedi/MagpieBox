//! File-name index (Phase 8, owner 2026-11-03): names, sizes and dates of
//! the files in each copy, so a search also finds what is on a shelf disk.
//! Never contents.
//!
//! Built from the newest snapshot of a repository while the job that wrote
//! it can still reach it (after a backup; at a plug-in for copies made
//! before the index existed). restic's listing streams into a temporary
//! file, then into the catalog in batches, so neither a big snapshot nor
//! the database writer holds things up.
//!
//! Layout (migration 0022, after measuring 0021 at ~530 bytes per entry):
//! a path is its folder plus a name, each distinct name is stored once
//! (the trigram search runs over those), jobs and repositories are small
//! integers, times are Unix seconds. A version of a file is one row per
//! copy with the first and last indexed snapshot it was seen in; rows whose
//! snapshots were all forgotten are dropped.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    sync::Arc,
};

use mb_core::auth::Permission;
use mb_restic::{Repo, Restic, json::Node};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    util,
};

const BATCH: usize = 5000;
/// Results per search.
pub const LIMIT: usize = 200;
/// Names remembered while indexing (a cache; misses go to the database).
const WORD_CACHE: usize = 100_000;

fn unix(t: &str) -> i64 {
    util::parse_rfc3339(t).map_or(0, |t| t.unix_timestamp())
}

fn rfc(t: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(t).map_or_else(|_| String::new(), util::rfc3339)
}

/// The snapshot to index for `repo_id`, unless it is indexed already.
fn todo(c: &Connection, repo_id: &str) -> rusqlite::Result<Option<(String, String)>> {
    let newest: Option<(String, String)> = c
        .query_row(
            "SELECT id, time FROM snapshots WHERE repo_id = ?1 AND status = 'present'
             ORDER BY time DESC LIMIT 1",
            [repo_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, time)) = newest else {
        return Ok(None);
    };
    let done: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM file_index_runs WHERE repo_id = ?1 AND snapshot_id = ?2)",
        params![repo_id, id],
        |r| r.get(0),
    )?;
    Ok((!done).then_some((id, time)))
}

fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("/", path),
    }
}

fn kind_code(k: &str) -> i64 {
    match k {
        "file" => 0,
        "dir" => 1,
        _ => 2,
    }
}

fn kind_name(k: i64) -> &'static str {
    match k {
        0 => "file",
        1 => "dir",
        _ => "other",
    }
}

fn key_of(c: &Connection, table: &str, col: &str, value: &str) -> rusqlite::Result<i64> {
    c.execute(
        &format!("INSERT OR IGNORE INTO {table} ({col}) VALUES (?1)"),
        [value],
    )?;
    c.query_row(
        &format!("SELECT id FROM {table} WHERE {col} = ?1"),
        [value],
        |r| r.get(0),
    )
}

/// What indexing one snapshot remembers between batches.
#[derive(Default)]
pub(crate) struct Walk {
    job: i64,
    repo: i64,
    time: i64,
    /// Folder path → its name id (restic lists a folder before its contents).
    dirs: HashMap<String, i64>,
    words: HashMap<String, i64>,
}

impl Walk {
    pub(crate) fn start(
        c: &Connection,
        source_id: &str,
        repo_id: &str,
        time: &str,
    ) -> rusqlite::Result<Walk> {
        Ok(Walk {
            job: key_of(c, "file_jobs", "source_id", source_id)?,
            repo: key_of(c, "file_repos", "repo_id", repo_id)?,
            time: unix(time),
            dirs: HashMap::from([("/".to_string(), 0)]),
            words: HashMap::new(),
        })
    }
}

fn word(tx: &Connection, w: &mut Walk, name: &str) -> rusqlite::Result<i64> {
    if let Some(&id) = w.words.get(name) {
        return Ok(id);
    }
    let mut st = tx.prepare_cached(
        "INSERT INTO file_words (name) VALUES (?1)
         ON CONFLICT (name) DO UPDATE SET name = name RETURNING id",
    )?;
    let id: i64 = st.query_row([name], |r| r.get(0))?;
    if w.words.len() >= WORD_CACHE {
        w.words.clear();
    }
    w.words.insert(name.to_string(), id);
    Ok(id)
}

/// The id of folder `path`, made if restic did not list it first.
fn folder(tx: &Connection, w: &mut Walk, path: &str) -> rusqlite::Result<i64> {
    if let Some(&id) = w.dirs.get(path) {
        return Ok(id);
    }
    let (parent, name) = split(path);
    let pid = folder(tx, w, parent)?;
    let wid = word(tx, w, name)?;
    let id = name_row(tx, w.job, pid, wid, 1)?;
    w.dirs.insert(path.to_string(), id);
    Ok(id)
}

fn name_row(tx: &Connection, job: i64, parent: i64, word: i64, kind: i64) -> rusqlite::Result<i64> {
    let mut st = tx.prepare_cached(
        "INSERT INTO file_names (job, parent, word, kind) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (job, parent, word) DO UPDATE SET kind = excluded.kind
         RETURNING id",
    )?;
    st.query_row(params![job, parent, word, kind], |r| r.get(0))
}

pub(crate) fn store_batch(
    c: &mut Connection,
    w: &mut Walk,
    nodes: &[Node],
) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    for n in nodes {
        if n.path == "/" || n.path.is_empty() {
            continue;
        }
        let (parent, name) = split(&n.path);
        let pid = folder(&tx, w, parent)?;
        let wid = word(&tx, w, name)?;
        let kind = kind_code(&n.kind);
        let id = name_row(&tx, w.job, pid, wid, kind)?;
        if kind == 1 {
            w.dirs.insert(n.path.clone(), id);
        }
        let size = i64::try_from(n.size.unwrap_or(0)).unwrap_or(i64::MAX);
        let mtime = n.mtime.as_deref().map_or(0, unix);
        tx.prepare_cached(
            "INSERT INTO file_versions (name, repo, size, mtime, first_seen, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT (name, repo, size, mtime) DO UPDATE SET
               first_seen = MIN(first_seen, excluded.first_seen),
               last_seen = MAX(last_seen, excluded.last_seen)",
        )?
        .execute(params![id, w.repo, size, mtime, w.time])?;
    }
    tx.commit()
}

/// Drop what no present snapshot of `repo_id` can hold any more.
pub fn prune(c: &Connection, repo_id: &str) -> rusqlite::Result<usize> {
    let Some(repo): Option<i64> = c
        .query_row(
            "SELECT id FROM file_repos WHERE repo_id = ?1",
            [repo_id],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Ok(0);
    };
    let oldest: Option<String> = c.query_row(
        "SELECT MIN(time) FROM snapshots WHERE repo_id = ?1 AND status = 'present'",
        [repo_id],
        |r| r.get(0),
    )?;
    let n = match oldest {
        Some(t) => c.execute(
            "DELETE FROM file_versions WHERE repo = ?1 AND last_seen < ?2",
            params![repo, unix(&t)],
        )?,
        None => c.execute("DELETE FROM file_versions WHERE repo = ?1", [repo])?,
    };
    if n > 0 {
        orphans(c)?;
    }
    Ok(n)
}

/// Names no copy holds (and that hold no other names), and words nobody
/// uses any more.
fn orphans(c: &Connection) -> rusqlite::Result<()> {
    loop {
        let gone = c.execute(
            "DELETE FROM file_names WHERE NOT EXISTS
               (SELECT 1 FROM file_versions v WHERE v.name = file_names.id)
             AND NOT EXISTS (SELECT 1 FROM file_names k WHERE k.parent = file_names.id)",
            [],
        )?;
        if gone == 0 {
            break;
        }
    }
    c.execute(
        "DELETE FROM file_words WHERE NOT EXISTS
           (SELECT 1 FROM file_names n WHERE n.word = file_words.id)",
        [],
    )?;
    Ok(())
}

/// Everything indexed for one backup job (it is being deleted).
pub fn forget_job(c: &Connection, source_id: &str) -> rusqlite::Result<()> {
    let Some(job): Option<i64> = c
        .query_row(
            "SELECT id FROM file_jobs WHERE source_id = ?1",
            [source_id],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    c.execute(
        "DELETE FROM file_versions WHERE name IN (SELECT id FROM file_names WHERE job = ?1)",
        [job],
    )?;
    c.execute("DELETE FROM file_names WHERE job = ?1", [job])?;
    c.execute("DELETE FROM file_jobs WHERE id = ?1", [job])?;
    orphans(c)
}

/// Index the newest snapshot of a repository if it is not indexed yet.
/// Returns how many entries were indexed (`None`: nothing to do).
pub async fn index_newest(
    state: &Arc<AppState>,
    restic: &Restic,
    repo_id: &str,
    source_id: &str,
    restic_repo: &Repo,
    cancel: Option<watch::Receiver<bool>>,
) -> HubResult<Option<u64>> {
    let rid = repo_id.to_string();
    let Some((snap, time)) = state.db.call(move |c| Ok(todo(c, &rid)?)).await? else {
        // Nothing new; retention may still have forgotten snapshots.
        let rid = repo_id.to_string();
        state.db.call(move |c| Ok(prune(c, &rid)?)).await?;
        return Ok(None);
    };
    let dir = state.cfg.storage.data_dir.join("index-tmp");
    std::fs::create_dir_all(&dir).map_err(|e| HubError::Internal(e.into()))?;
    let file = dir.join(format!("{repo_id}-{}.jsonl", &snap[..12.min(snap.len())]));
    let listed = restic
        .ls_all_to(restic_repo, &snap, &file, cancel)
        .await
        .map_err(|e| HubError::Conflict(format!("could not list the snapshot: {e}")));
    let r = match listed {
        Ok(_) => load(state, &file, repo_id, source_id, &snap, &time).await,
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&file);
    r.map(Some)
}

async fn load(
    state: &Arc<AppState>,
    file: &std::path::Path,
    repo_id: &str,
    source_id: &str,
    snap: &str,
    time: &str,
) -> HubResult<u64> {
    let f = std::fs::File::open(file).map_err(|e| HubError::Internal(e.into()))?;
    let mut lines = BufReader::new(f).lines();
    let (sid, rid, t) = (source_id.to_string(), repo_id.to_string(), time.to_string());
    let mut walk = state
        .db
        .call(move |c| Ok(Walk::start(c, &sid, &rid, &t)?))
        .await?;
    let mut total = 0u64;
    loop {
        let mut batch = Vec::with_capacity(BATCH);
        for l in lines.by_ref() {
            let l = l.map_err(|e| HubError::Internal(e.into()))?;
            if let Ok(n) = serde_json::from_str::<Node>(&l) {
                batch.push(n);
            }
            if batch.len() == BATCH {
                break;
            }
        }
        if batch.is_empty() {
            break;
        }
        total += batch.len() as u64;
        walk = state
            .db
            .call(move |c| {
                let mut w = walk;
                store_batch(c, &mut w, &batch)?;
                Ok(w)
            })
            .await?;
        // Let the API and jobs use the database between batches.
        tokio::task::yield_now().await;
    }
    let (rid, s) = (repo_id.to_string(), snap.to_string());
    state
        .db
        .call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO file_index_runs (repo_id, snapshot_id, indexed_at, entries)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    rid,
                    s,
                    util::now_str(),
                    i64::try_from(total).unwrap_or(i64::MAX)
                ],
            )?;
            prune(c, &rid)?;
            Ok(())
        })
        .await?;
    Ok(total)
}

// ------------------------------------------------------------- search

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Where {
    pub repo_id: String,
    pub destination_id: String,
    pub destination: String,
    /// Can be read now (plugged in or online).
    pub available: bool,
    /// The newest snapshot that holds this version and is still there.
    pub snapshot_id: Option<String>,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub size: u64,
    pub mtime: Option<String>,
    pub first_seen: String,
    pub last_seen: String,
    pub copies: Vec<Where>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit {
    pub job_id: String,
    pub job: String,
    pub path: String,
    pub kind: String,
    /// Newest first.
    pub versions: Vec<Version>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteHits {
    pub site: String,
    pub hits: Vec<Hit>,
    /// More matched than shown.
    pub more: bool,
    /// The site could not be asked (linked hubs).
    pub error: Option<String>,
}

/// `q` as a LIKE pattern on names: `*` and `?` as wildcards, otherwise a
/// substring.
fn pattern(q: &str) -> String {
    let mut p = String::new();
    for ch in q.chars() {
        match ch {
            '%' | '_' | '\\' => {
                p.push('\\');
                p.push(ch);
            }
            '*' => p.push('%'),
            '?' => p.push('_'),
            c => p.push(c),
        }
    }
    if q.contains(['*', '?']) {
        p
    } else {
        format!("%{p}%")
    }
}

/// The full path of name `id`.
pub(crate) fn path_of(
    c: &Connection,
    id: i64,
    cache: &mut HashMap<i64, String>,
) -> rusqlite::Result<String> {
    if id == 0 {
        return Ok(String::new());
    }
    if let Some(p) = cache.get(&id) {
        return Ok(p.clone());
    }
    let (parent, name): (i64, String) = c.query_row(
        "SELECT n.parent, w.name FROM file_names n JOIN file_words w ON w.id = n.word WHERE n.id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let p = format!("{}/{name}", path_of(c, parent, cache)?);
    cache.insert(id, p.clone());
    Ok(p)
}

/// Search this hub's index (`job`: one job only).
pub fn search(c: &Connection, q: &str, job: Option<&str>) -> HubResult<(Vec<Hit>, bool)> {
    let q = q.trim();
    if q.chars().filter(|c| !matches!(c, '*' | '?')).count() < 3 {
        return Err(HubError::BadRequest(
            "type at least 3 letters of the name".into(),
        ));
    }
    let mut st = c.prepare(
        "SELECT n.id, j.source_id, s.name, n.kind
         FROM file_names n JOIN file_jobs j ON j.id = n.job JOIN sources s ON s.id = j.source_id
         WHERE n.word IN (SELECT rowid FROM file_words_fts WHERE name LIKE ?1 ESCAPE '\\')
           AND (?2 IS NULL OR j.source_id = ?2)
         LIMIT ?3",
    )?;
    let names: Vec<(i64, String, String, i64)> = st
        .query_map(params![pattern(q), job, LIMIT as i64 + 1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let more = names.len() > LIMIT;
    let mut vst = c.prepare_cached(
        "SELECT v.size, v.mtime, v.first_seen, v.last_seen, fr.repo_id, r.destination_id, d.name,
                (SELECT s.id FROM snapshots s WHERE s.repo_id = fr.repo_id AND s.status = 'present'
                   AND unixepoch(s.time) BETWEEN v.first_seen AND v.last_seen
                 ORDER BY s.time DESC LIMIT 1)
         FROM file_versions v JOIN file_repos fr ON fr.id = v.repo
           JOIN repositories r ON r.id = fr.repo_id JOIN destinations d ON d.id = r.destination_id
         WHERE v.name = ?1 ORDER BY v.last_seen DESC",
    )?;
    let mut paths = HashMap::new();
    let mut hits = Vec::new();
    for (id, source_id, job, kind) in names.into_iter().take(LIMIT) {
        let mut versions: Vec<Version> = Vec::new();
        let mut index: HashMap<(i64, i64), usize> = HashMap::new();
        let rows = vst.query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                (
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ),
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        for row in rows {
            let (size, mtime, first, last, (repo_id, destination_id, destination), snap) = row?;
            let w = Where {
                repo_id,
                destination_id,
                destination,
                available: false,
                snapshot_id: snap,
                last_seen: rfc(last),
            };
            match index.get(&(size, mtime)) {
                Some(&i) => {
                    let v = &mut versions[i];
                    v.first_seen = v.first_seen.clone().min(rfc(first));
                    v.last_seen = v.last_seen.clone().max(rfc(last));
                    v.copies.push(w);
                }
                None => {
                    index.insert((size, mtime), versions.len());
                    versions.push(Version {
                        size: u64::try_from(size).unwrap_or(0),
                        mtime: (mtime != 0).then(|| rfc(mtime)),
                        first_seen: rfc(first),
                        last_seen: rfc(last),
                        copies: vec![w],
                    });
                }
            }
        }
        versions.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        hits.push(Hit {
            job_id: source_id,
            job,
            path: path_of(c, id, &mut paths)?,
            kind: kind_name(kind).into(),
            versions,
        });
    }
    hits.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((hits, more))
}

/// Search this hub and the linked same-organisation hubs (partners do not
/// share their catalog).
pub async fn search_all(
    state: &Arc<AppState>,
    caller: &Caller,
    q: &str,
    job: Option<String>,
) -> HubResult<Vec<SiteHits>> {
    caller.require(Permission::Read)?;
    let here = search_local(state, q, job.clone()).await?;
    let mut out = vec![here];
    if job.is_none() {
        out.extend(crate::peers::search_linked(state, q).await);
    }
    Ok(out)
}

/// Search this hub, then mark which copies can be read now.
pub async fn search_local(
    state: &Arc<AppState>,
    q: &str,
    job: Option<String>,
) -> HubResult<SiteHits> {
    let q = q.to_string();
    let (mut hits, more) = state
        .db
        .call(move |c| search(c, &q, job.as_deref()))
        .await?;
    let dests = state
        .db
        .call(|c| {
            let mut d = crate::disks::catalog::list(c)?;
            d.extend(crate::disks::catalog::list_online(c)?);
            Ok(d)
        })
        .await
        .unwrap_or_default();
    for h in &mut hits {
        for v in &mut h.versions {
            for w in &mut v.copies {
                w.available = match dests.iter().find(|d| d.id == w.destination_id) {
                    Some(d) if d.is_online() => d.enabled && d.health != "warning",
                    Some(_) => state.disks.find_by_disk(&w.destination_id).await.is_some(),
                    None => false,
                };
            }
        }
    }
    Ok(SiteHits {
        site: state.cfg.site.name.clone(),
        hits,
        more,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_and_paths() {
        assert_eq!(pattern("invoice"), "%invoice%");
        assert_eq!(pattern("*.pdf"), "%.pdf");
        assert_eq!(pattern("re?ort"), "re_ort");
        assert_eq!(pattern("50%_x"), "%50\\%\\_x%");
        assert_eq!(split("/a/b/c.txt"), ("/a/b", "c.txt"));
        assert_eq!(split("/usr"), ("/", "usr"));
    }

    fn node(p: &str, kind: &str, size: u64, m: &str) -> Node {
        Node {
            name: split(p).1.into(),
            kind: kind.into(),
            path: p.into(),
            size: Some(size),
            mtime: Some(m.into()),
        }
    }

    fn setup(c: &Connection) -> rusqlite::Result<()> {
        c.execute_batch(
            "INSERT INTO policies (id, name, created_at, updated_at) VALUES ('p', 'p', 't', 't');
             INSERT INTO sources (id, name, kind, paths, excludes, one_file_system, policy_id, enabled, created_at, updated_at)
               VALUES ('s1', 'books', 'fs_paths', '[]', '[]', 1, 'p', 1, 't', 't');
             INSERT INTO destinations (id, name, size_bytes, state, health, site_id, first_seen_at, class, kind, enabled)
               VALUES ('d1', 'MBX-01', 0, 'on_shelf', 'ok', 'site', 't', 'removable', 'usb_disk', 1);
             INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at) VALUES ('r1', 's1', 'd1', 'x', 't');
             INSERT INTO snapshots (repo_id, id, short_id, source_id, destination_id, time, hostname, paths, first_seen_at)
               VALUES ('r1', 'aaaa', 'aaaa', 's1', 'd1', '2026-11-01T00:00:00.123Z', 'h', '[]', 't'),
                      ('r1', 'bbbb', 'bbbb', 's1', 'd1', '2026-11-02T00:00:00.456Z', 'h', '[]', 't');",
        )
    }

    #[test]
    fn index_search_and_prune() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            setup(c)?;
            let m1 = "2026-10-01T10:00:00.5Z";
            let m2 = "2026-11-01T12:00:00Z";
            // Snapshot aaaa: two files; bbbb: the report changed.
            let mut w = Walk::start(c, "s1", "r1", "2026-11-01T00:00:00.123Z")?;
            store_batch(
                c,
                &mut w,
                &[
                    node("/books", "dir", 0, m1),
                    node("/books/2026-invoice.pdf", "file", 10, m1),
                    node("/books/report.txt", "file", 5, m1),
                ],
            )?;
            let mut w = Walk::start(c, "s1", "r1", "2026-11-02T00:00:00.456Z")?;
            store_batch(
                c,
                &mut w,
                &[
                    node("/books", "dir", 0, m1),
                    node("/books/2026-invoice.pdf", "file", 10, m1),
                    node("/books/report.txt", "file", 7, m2),
                ],
            )?;
            let (hits, more) = search(c, "INVOICE", None).unwrap();
            assert!(!more);
            assert_eq!(hits.len(), 1, "trigram search is case-insensitive");
            assert_eq!(hits[0].path, "/books/2026-invoice.pdf");
            assert_eq!(hits[0].kind, "file");
            assert_eq!(hits[0].versions.len(), 1, "unchanged file: one version");
            assert_eq!(hits[0].versions[0].first_seen, "2026-11-01T00:00:00Z");
            assert_eq!(
                hits[0].versions[0].copies[0].snapshot_id.as_deref(),
                Some("bbbb")
            );
            let (hits, _) = search(c, "report", None).unwrap();
            assert_eq!(hits[0].versions.len(), 2, "two versions of the report");
            assert_eq!(hits[0].versions[0].size, 7, "newest first");
            assert_eq!(
                hits[0].versions[0].mtime.as_deref(),
                Some("2026-11-01T12:00:00Z")
            );
            assert_eq!(
                hits[0].versions[1].copies[0].snapshot_id.as_deref(),
                Some("aaaa")
            );
            assert_eq!(search(c, "*.pdf", None).unwrap().0.len(), 1);
            assert_eq!(search(c, "books", None).unwrap().0[0].kind, "dir");
            assert!(search(c, "ab", None).is_err(), "too short");
            // aaaa forgotten: the old report version goes, the names stay.
            c.execute(
                "UPDATE snapshots SET status = 'forgotten' WHERE id = 'aaaa'",
                [],
            )?;
            assert_eq!(prune(c, "r1")?, 1);
            assert_eq!(search(c, "report", None).unwrap().0[0].versions.len(), 1);
            // Everything forgotten: nothing left, names and words gone.
            c.execute("UPDATE snapshots SET status = 'forgotten'", [])?;
            prune(c, "r1")?;
            assert!(search(c, "invoice", None).unwrap().0.is_empty());
            for t in ["file_names", "file_words", "file_words_fts"] {
                let n: i64 = c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?;
                assert_eq!(n, 0, "{t} emptied");
            }
            Ok(())
        })
        .unwrap();
    }

    /// The reason for the compact layout: bytes per indexed entry. 50 000
    /// paths shaped like a system folder (many shared names and folders).
    #[test]
    fn about_a_hundred_bytes_per_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let db = crate::db::Db::open(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap().len();
        let n = 50_000u64;
        db.with_sync(|c| {
            setup(c)?;
            let mut w = Walk::start(c, "s1", "r1", "2026-11-02T00:00:00Z")?;
            let mut nodes = Vec::new();
            for d in 0..2_000 {
                nodes.push(node(
                    &format!("/usr/share/pkg-{d}"),
                    "dir",
                    0,
                    "2026-10-01T00:00:00Z",
                ));
                for f in 0..24 {
                    let name = if f < 8 {
                        format!("README-{f}.md")
                    } else {
                        format!("module-{d}-{f}.so")
                    };
                    nodes.push(node(
                        &format!("/usr/share/pkg-{d}/{name}"),
                        "file",
                        1000 + f,
                        "2026-10-01T00:00:00Z",
                    ));
                }
            }
            for chunk in nodes.chunks(5000) {
                store_batch(c, &mut w, chunk)?;
            }
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
            Ok(())
        })
        .unwrap();
        let after = std::fs::metadata(&path).unwrap().len();
        let per = (after - before) / n;
        eprintln!("file-name index: {per} bytes per entry");
        assert!(per < 160, "{per} bytes per entry");
    }
}
