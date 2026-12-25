//! The hub's own backup (ADR-011, Phase 9): the catalog, the vault and the
//! few files outside the database, kept in every place the hub knows:
//!
//! * every destination: a restic repository `magpiebox-hub/<site id>`,
//!   written at the end of backup jobs there (at most hourly; every time on
//!   USB disks, which are rarely here);
//! * every linked hub of the same organisation: an `.mbhub` file it keeps;
//! * locally: `.mbhub` files in `<data dir>/self-backup/`.
//!
//! One recovery code (on the Recovery Kit) opens them all, and unlocks the
//! restored vault. Rebuilding a hub: [`restore`] (`mb-hub restore`).

pub mod bundle;
pub mod restore;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use mb_core::{auth::Permission, events::EventType};
use mb_restic::{BackupSpec, Lock, Probe, Repo, Restic};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    crypto::Key,
    destinations::{self, Located},
    error::{HubError, HubResult},
    events::NewEvent,
    peers,
    service::Caller,
    state::AppState,
    storage::Spec,
    util,
    vault::{Tier, VaultState},
};

pub const FORMAT: &str = "magpiebox-hub-backup/1";
const CODE_SECRET: &str = "hub-backup/code";
/// Set when a Recovery Kit with the recovery code was printed.
pub const KIT_SETTING: &str = "recovery_kit_with_code_at";
const TAG: &str = "magpiebox-hub";
/// Snapshots kept in each destination's hub repository: when there are
/// twice as many, the older ones are forgotten and the repository pruned.
const KEEP: usize = 7;
const LOCAL_KEEP: usize = 7;
const RECEIVED_KEEP: usize = 3;
/// A linked hub's file may not be larger than this.
pub const MAX_RECEIVED: u64 = 4 << 30;
/// A staged copy is reused for this long (several destinations in a row).
const STAGE_FRESH: Duration = Duration::from_secs(10 * 60);
const DESTINATION_EVERY: Duration = Duration::from_secs(3600);

// ---------------------------------------------------------- recovery code

pub mod code {
    use zeroize::Zeroizing;

    /// 32 random bytes as 13 groups of 4 base32 characters.
    pub fn generate() -> Zeroizing<String> {
        let raw = crate::util::random_bytes::<32>();
        let s = data_encoding::BASE32_NOPAD.encode(&raw);
        let groups: Vec<&str> = s
            .as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or(""))
            .collect();
        Zeroizing::new(groups.join("-"))
    }

    /// What was typed, without spaces and dashes, in capitals; `None`
    /// when it is not a recovery code.
    pub fn normalize(typed: &str) -> Option<Zeroizing<String>> {
        let s: String = typed
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let raw = data_encoding::BASE32_NOPAD.decode(s.as_bytes()).ok()?;
        (raw.len() == 32).then(|| Zeroizing::new(s))
    }

    fn derive(label: &str, normalized: &str) -> crate::crypto::Key {
        let mut input = label.as_bytes().to_vec();
        input.push(0);
        input.extend_from_slice(normalized.as_bytes());
        let h = crate::util::sha256(&input);
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&h);
        k
    }

    /// The key of `.mbhub` files.
    pub fn file_key(normalized: &str) -> crate::crypto::Key {
        derive("magpiebox hub backup file v1", normalized)
    }

    /// The key that wraps the vault master key in a backup.
    pub fn slot_key(normalized: &str) -> crate::crypto::Key {
        derive("magpiebox hub backup recovery slot v1", normalized)
    }
}

/// The recovery code, normalized (created on first use; needs the vault
/// unlocked).
pub async fn recovery_code(state: &Arc<AppState>) -> HubResult<Zeroizing<String>> {
    let got = state
        .blocking(|s| s.vault.get_secret(Tier::Data, CODE_SECRET))
        .await?;
    if let Some(c) = got.and_then(|b| String::from_utf8(b.to_vec()).ok())
        && let Some(n) = code::normalize(&c)
    {
        return Ok(n);
    }
    let fresh = code::generate();
    let f = fresh.clone();
    state
        .blocking(move |s| s.vault.put_secret(Tier::Data, CODE_SECRET, f.as_bytes()))
        .await?;
    tracing::info!("created the hub's recovery code (print the Recovery Kit again)");
    code::normalize(&fresh).ok_or_else(|| HubError::Internal(anyhow::anyhow!("bad recovery code")))
}

/// The code as printed (groups of four), for the Recovery Kit.
pub async fn printable_code(state: &Arc<AppState>) -> HubResult<String> {
    let n = recovery_code(state).await?;
    Ok(n.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-"))
}

// ---------------------------------------------------------- staging

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub site_id: String,
    pub site_name: String,
    pub version: String,
    pub schema_version: i64,
    pub created_at: String,
    /// Rows in the main catalog tables, to compare after a restore.
    pub counts: BTreeMap<String, i64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RecoverySlot {
    pub nonce: String,
    pub wrapped: String,
}

/// Tables counted in the manifest.
pub const COUNTED: &[&str] = &[
    "destinations",
    "sources",
    "repositories",
    "snapshots",
    "schedules",
    "users",
    "peers",
    "agents",
    "secrets",
    "file_names",
];

pub fn counts(c: &rusqlite::Connection) -> BTreeMap<String, i64> {
    COUNTED
        .iter()
        .filter_map(|t| {
            c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                .ok()
                .map(|n| ((*t).to_string(), n))
        })
        .collect()
}

/// The staged copy, made under [`Shared`]'s lock.
#[derive(Debug)]
pub struct Stage {
    pub dir: PathBuf,
    pub manifest: Manifest,
    made: Instant,
    /// The backup job this copy was made at the end of.
    finishing: Option<String>,
}

/// One staged copy at a time; reused while fresh.
#[derive(Debug, Default)]
pub struct Shared {
    stage: tokio::sync::Mutex<Option<Stage>>,
    /// Wakes the loop (local copy and linked hubs) after a backup job.
    pub kick: tokio::sync::Notify,
}

fn stage_dir(state: &AppState) -> PathBuf {
    state.cfg.storage.data_dir.join("tmp").join("hub-backup")
}

/// Copy a file or a folder's regular files and folders. Symbolic links
/// are skipped: a restore must not follow a link in a copy out of it.
fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        if let Some(p) = to.parent() {
            util::create_private_dir(p)?;
        }
        std::fs::copy(from, to).with_context(|| format!("copy {}", from.display()))?;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o600))?;
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    util::create_private_dir(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        copy_tree(&e.path(), &to.join(e.file_name()))?;
    }
    Ok(())
}

/// Files of the data directory that go into the backup (besides the
/// database). Not `keys/vault.key`: a restore makes a new one.
const DATA_FILES: &[&str] = &["keys/ops.key", "agents", "tls"];

fn build_stage(
    state: &AppState,
    dir: &Path,
    slot: RecoverySlot,
    finishing: Option<&str>,
) -> anyhow::Result<Manifest> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).with_context(|| format!("remove {}", dir.display()))?;
    }
    util::create_private_dir(dir)?;
    let data = &state.cfg.storage.data_dir;
    // A separate read-only connection: WAL lets the hub keep writing
    // while the copy is made, and the copy is consistent.
    let src = rusqlite::Connection::open_with_flags(
        data.join("hub.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    src.busy_timeout(Duration::from_secs(30))?;
    let db = dir.join("catalog.db");
    src.execute(
        "VACUUM INTO ?1",
        [db.to_str().context("path is not UTF-8")?],
    )
    .context("copy the catalog")?;
    drop(src);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600))?;
    }
    let copy = rusqlite::Connection::open(&db)?;
    // Sign-ins do not come along: after a restore everyone signs in again.
    copy.execute("DELETE FROM sessions", [])?;
    // The backup job making this copy has saved its snapshot and catalog by
    // now; without this it would come back as "interrupted" (Phase 9
    // acceptance run).
    if let Some(j) = finishing {
        copy.execute(
            "UPDATE jobs SET state = 'succeeded', finished_at = ?2
              WHERE id = ?1 AND state IN ('running', 'verifying')",
            rusqlite::params![j, util::now_str()],
        )?;
    }
    copy.execute_batch("VACUUM;")?;
    let manifest = Manifest {
        format: FORMAT.into(),
        site_id: state.site_id.clone(),
        site_name: state.cfg.site.name.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        schema_version: copy.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?,
        created_at: util::now_str(),
        counts: counts(&copy),
    };
    drop(copy);
    for f in DATA_FILES {
        copy_tree(&data.join(f), &dir.join("files").join(f))?;
    }
    if let Some(t) = &state.cfg.source_text {
        util::write_private_new(&dir.join("hub.toml"), t.as_bytes())?;
    }
    util::write_private_new(
        &dir.join("recovery.json"),
        &serde_json::to_vec_pretty(&slot)?,
    )?;
    util::write_private_new(
        &dir.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(manifest)
}

/// Make (or reuse) the staged copy and run `f` on it.
async fn with_stage<T, F, Fut>(state: &Arc<AppState>, finishing: Option<&str>, f: F) -> HubResult<T>
where
    F: FnOnce(PathBuf, Manifest) -> Fut,
    Fut: std::future::Future<Output = HubResult<T>>,
{
    if state.vault.state()? != VaultState::Unlocked {
        return Err(HubError::VaultLocked);
    }
    let code = recovery_code(state).await?;
    let mut guard = state.hub_backup.stage.lock().await;
    let fresh = guard.as_ref().is_some_and(|s| {
        s.made.elapsed() < STAGE_FRESH && s.dir.exists() && s.finishing.as_deref() == finishing
    });
    if !fresh {
        let kek = code::slot_key(&code);
        let (nonce, wrapped) = state.blocking(move |s| s.vault.wrap_master(&kek)).await?;
        let slot = RecoverySlot {
            nonce: hex::encode(nonce),
            wrapped: hex::encode(wrapped),
        };
        let dir = stage_dir(state);
        let st = state.clone();
        let d = dir.clone();
        let fin = finishing.map(str::to_string);
        let manifest =
            tokio::task::spawn_blocking(move || build_stage(&st, &d, slot, fin.as_deref()))
                .await
                .map_err(|e| HubError::Internal(e.into()))?
                .map_err(HubError::Internal)?;
        *guard = Some(Stage {
            dir,
            manifest,
            made: Instant::now(),
            finishing: finishing.map(str::to_string),
        });
    }
    let s = guard
        .as_ref()
        .ok_or_else(|| HubError::Internal(anyhow::anyhow!("no staged copy")))?;
    let out = f(s.dir.clone(), s.manifest.clone()).await;
    if !fresh {
        // The staged copy doubles the catalog's disk use: remove it once it
        // is no longer reused.
        let st = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(STAGE_FRESH + Duration::from_secs(5)).await;
            let mut g = st.hub_backup.stage.lock().await;
            if g.as_ref().is_some_and(|s| s.made.elapsed() >= STAGE_FRESH)
                && let Some(s) = g.take()
            {
                let _ = std::fs::remove_dir_all(&s.dir);
            }
        });
    }
    out
}

/// Remove a staged copy left by an earlier run (start-up).
pub fn sweep(data_dir: &Path) {
    let _ = std::fs::remove_dir_all(data_dir.join("tmp").join("hub-backup"));
}

// ---------------------------------------------------------- records

async fn record(
    state: &Arc<AppState>,
    kind: &'static str,
    id: &str,
    result: &Result<(Option<u64>, Option<String>), String>,
) {
    let (id, result) = (id.to_string(), result.clone());
    let _ = state
        .db
        .call(move |c| {
            let (ok, detail, bytes, snap) = match &result {
                Ok((b, s)) => (1, None, b.map(|b| b as i64), s.clone()),
                Err(e) => (0, Some(e.clone()), None, None),
            };
            c.execute(
                "INSERT INTO hub_backups (place_kind, place_id, at, ok, detail, bytes, snapshot_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (place_kind, place_id) DO UPDATE SET at = excluded.at, ok = excluded.ok,
                   detail = excluded.detail, bytes = excluded.bytes, snapshot_id = excluded.snapshot_id",
                params![kind, id, util::now_str(), ok, detail, bytes, snap],
            )?;
            Ok(())
        })
        .await;
}

async fn last_ok(
    state: &Arc<AppState>,
    kind: &'static str,
    id: &str,
) -> Option<time::OffsetDateTime> {
    let id = id.to_string();
    state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT at FROM hub_backups WHERE place_kind = ?1 AND place_id = ?2 AND ok = 1",
                params![kind, id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .await
        .ok()
        .flatten()
        .and_then(|t| util::parse_rfc3339(&t))
}

async fn failed_event(state: &Arc<AppState>, place: &str, why: &str) {
    let ev = NewEvent::new(
        EventType::HubBackupFailed,
        "The hub's own backup failed",
        format!("The copy of the hub's catalog and vault could not be saved to {place}: {why}"),
    );
    let _ = state
        .write(move |tx| {
            tx.emit(ev)?;
            Ok(())
        })
        .await;
}

// ---------------------------------------------------------- destinations

/// The folder of hub repositories at a destination (one per site).
pub const HUB_DIR: &str = "magpiebox-hub";

/// The hub repository's folder at a destination.
pub fn repo_rel(spec: Option<&Spec>, site_id: &str) -> String {
    match spec {
        Some(Spec::Rest { .. }) => format!("{HUB_DIR}-{site_id}"),
        _ => format!("{HUB_DIR}/{site_id}"),
    }
}

/// Save the hub backup to destination `id` (open as `at`, writable).
/// `always`: also when the last one is less than an hour old (USB disks).
/// Never fails the job: a problem is logged, recorded and announced.
pub async fn to_destination(
    state: &Arc<AppState>,
    restic: &Restic,
    id: &str,
    name: &str,
    at: &Located,
    always: bool,
    job_id: &str,
) -> Option<String> {
    if matches!(at.spec, Some(Spec::Peer { .. })) {
        return None; // the linked hub keeps the file instead
    }
    if !always
        && let Some(t) = last_ok(state, "destination", id).await
        && (util::now() - t) < time::Duration::try_from(DESTINATION_EVERY).unwrap_or_default()
    {
        return None;
    }
    let append_only = at.append_only();
    let r = with_stage(state, Some(job_id), |dir, manifest| async move {
        let code = recovery_code(state).await?;
        let base = Repo::new(PathBuf::new(), Zeroizing::new(code.to_string()));
        let repo = at.repo(&base, &repo_rel(at.spec.as_ref(), &manifest.site_id));
        // restic's own words (already free of secrets) reach the job log:
        // "internal error" would hide why (a full disk, a link on it, …).
        let fail = |e: mb_restic::ResticError| HubError::Conflict(e.to_string());
        if restic.probe(&repo).await.map_err(fail)? == Probe::Empty {
            restic.init(&repo).await.map_err(fail)?;
        }
        let spec = BackupSpec {
            paths: vec![dir.clone()],
            tags: vec![TAG.into()],
            host: manifest.site_id.clone(),
            ..Default::default()
        };
        let out = restic
            .backup(&repo, &spec, &mut |_| {}, None)
            .await
            .map_err(fail)?;
        if !append_only {
            let mut snaps = restic.snapshots(&repo, Lock::Normal).await.map_err(fail)?;
            if snaps.len() >= KEEP * 2 {
                snaps.sort_by(|a, b| a.time.cmp(&b.time));
                let old: Vec<String> = snaps[..snaps.len() - KEEP]
                    .iter()
                    .map(|s| s.id.clone())
                    .collect();
                restic.forget(&repo, &old).await.map_err(fail)?;
                restic.prune(&repo, None).await.map_err(fail)?;
            }
        }
        Ok((
            Some(out.summary.total_bytes_processed),
            Some(out.snapshot_id),
        ))
    })
    .await
    .map_err(|e| e.to_string());
    record(state, "destination", id, &r).await;
    match r {
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(destination = %id, error = %e, "hub backup not saved");
            failed_event(state, name, &e).await;
            Some(e)
        }
    }
}

// ---------------------------------------------------------- files

fn local_dir(state: &AppState) -> PathBuf {
    state.cfg.storage.data_dir.join("self-backup")
}

fn received_dir(state: &AppState) -> PathBuf {
    state.cfg.storage.data_dir.join("peer-hub-backups")
}

fn file_name(m: &Manifest) -> String {
    let t: String = m
        .created_at
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    format!("{}-{t}.mbhub", m.site_id)
}

fn header_of(m: &Manifest) -> Vec<u8> {
    serde_json::to_vec(m).unwrap_or_default()
}

/// Keep the newest `keep` `.mbhub` files in `dir`.
fn trim(dir: &Path, keep: usize) -> Vec<PathBuf> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "mbhub"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let n = files.len().saturating_sub(keep);
    let gone: Vec<PathBuf> = files.drain(..n).map(|f| f.1).collect();
    for f in &gone {
        let _ = std::fs::remove_file(f);
    }
    gone
}

/// Write the local `.mbhub` file; returns its path.
async fn to_local(state: &Arc<AppState>) -> HubResult<PathBuf> {
    let code = recovery_code(state).await?;
    let out = with_stage(state, None, |dir, manifest| async move {
        let target_dir = local_dir(state);
        let key: Key = code::file_key(&code);
        tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
            util::create_private_dir(&target_dir)?;
            let path = target_dir.join(file_name(&manifest));
            let part = path.with_extension("part");
            let _ = std::fs::remove_file(&part);
            let f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode_private()
                .open(&part)?;
            let f = bundle::write(&dir, &header_of(&manifest), key, std::io::BufWriter::new(f))?;
            f.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            std::fs::rename(&part, &path)?;
            trim(&target_dir, LOCAL_KEEP);
            Ok(path)
        })
        .await
        .map_err(|e| HubError::Internal(e.into()))?
        .map_err(HubError::Internal)
    })
    .await?;
    let bytes = std::fs::metadata(&out).map(|m| m.len()).ok();
    record(state, "local", "local", &Ok((bytes, None))).await;
    Ok(out)
}

trait PrivateOpen {
    fn mode_private(&mut self) -> &mut Self;
}

impl PrivateOpen for std::fs::OpenOptions {
    fn mode_private(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.mode(0o600)
    }
}

/// Send the newest local file to every active organisation link.
async fn to_peers(state: &Arc<AppState>, file: &Path) {
    let all = state
        .db
        .call(|c| Ok(peers::list(c)?))
        .await
        .unwrap_or_default();
    for p in all
        .into_iter()
        .filter(|p| p.state == "active" && p.kind == "organisation")
    {
        let r = send_to_peer(state, &p, file).await;
        let rec = r.clone().map(|b| (Some(b), None));
        record(state, "peer", &p.id, &rec).await;
        if let Err(e) = r {
            tracing::warn!(peer = %p.name, error = %e, "hub backup not sent");
            failed_event(state, &p.name, &e).await;
        }
    }
}

async fn send_to_peer(state: &Arc<AppState>, p: &peers::Peer, file: &Path) -> Result<u64, String> {
    let token = peers::outgoing_token(state, &p.id)
        .await
        .ok()
        .flatten()
        .ok_or("the secret for this link is missing")?;
    let len = tokio::fs::metadata(file)
        .await
        .map_err(|e| e.to_string())?
        .len();
    // Large files take long: a generous limit (about 1 MB/s at least).
    let timeout = Duration::from_secs(120 + len / 1_000_000);
    let (client, _) = peers::pin::client(p.pin.as_deref(), timeout).map_err(|e| e.to_string())?;
    let f = tokio::fs::File::open(file)
        .await
        .map_err(|e| e.to_string())?;
    let stream = futures_util::stream::unfold(f, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(buf), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let r = client
        .put(format!("{}/api/v1/peer/hub-backup", p.url))
        .header("authorization", format!("Peer {}", token.as_str()))
        .header("content-type", "application/octet-stream")
        .header("content-length", len)
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .map_err(|e| format!("could not reach {}: {}", p.name, e.without_url()))?;
    if r.status().is_success() {
        return Ok(len);
    }
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect());
    Err(format!("{} answered {status}: {msg}", p.name))
}

/// A linked hub sends its own backup (`PUT /api/v1/peer/hub-backup`).
pub async fn receive(
    state: &Arc<AppState>,
    p: &peers::Peer,
    length: Option<u64>,
    body: axum::body::Body,
) -> HubResult<()> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    if p.kind != "organisation" {
        return Err(HubError::Forbidden);
    }
    if !peers::valid_site_id(&p.site_id) {
        return Err(HubError::BadRequest("malformed site id".into()));
    }
    if length.is_some_and(|l| l > MAX_RECEIVED) {
        return Err(HubError::BadRequest("the hub backup is too large".into()));
    }
    let dir = received_dir(state).join(&p.site_id);
    util::create_private_dir(&dir).map_err(HubError::Internal)?;
    // Never more than half the free space, whether the length is declared
    // or the upload is streamed (DOS-04).
    let budget = match mb_disk::fs_space(&dir).await {
        Ok((free, _)) => MAX_RECEIVED.min(free / 2),
        Err(_) => MAX_RECEIVED,
    };
    if length.is_some_and(|l| l > budget) {
        return Err(HubError::Conflict(
            "not enough free space on this hub to keep it".into(),
        ));
    }
    let part = dir.join(format!(".{}.part", util::new_id()));
    let mut f = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .await
        .map_err(|e| HubError::Internal(e.into()))?;
    let mut stream = body.into_data_stream();
    let mut n: u64 = 0;
    let res: HubResult<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|e| HubError::BadRequest(format!("upload interrupted: {e}")))?;
            n += chunk.len() as u64;
            if n > MAX_RECEIVED {
                return Err(HubError::BadRequest("the hub backup is too large".into()));
            }
            if n > budget {
                return Err(HubError::Conflict(
                    "not enough free space on this hub to keep it".into(),
                ));
            }
            f.write_all(&chunk)
                .await
                .map_err(|e| HubError::Internal(e.into()))?;
        }
        f.sync_all()
            .await
            .map_err(|e| HubError::Internal(e.into()))?;
        Ok(())
    }
    .await;
    drop(f);
    let checked = res.and_then(|()| {
        let mut file = std::fs::File::open(&part).map_err(|e| HubError::Internal(e.into()))?;
        let h = bundle::read_header(&mut file).map_err(|e| HubError::BadRequest(e.to_string()))?;
        let m: Manifest = serde_json::from_slice(&h)
            .map_err(|_| HubError::BadRequest("not a hub backup".into()))?;
        if m.format != FORMAT || m.site_id != p.site_id {
            return Err(HubError::BadRequest(
                "this is not the backup of the hub that sent it".into(),
            ));
        }
        Ok(m)
    });
    let m = match checked {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    let name = file_name(&m);
    std::fs::rename(&part, dir.join(&name)).map_err(|e| HubError::Internal(e.into()))?;
    let gone: Vec<String> = trim(&dir, RECEIVED_KEEP)
        .iter()
        .filter_map(|g| g.file_name().map(|f| f.to_string_lossy().into_owned()))
        .collect();
    let (pid, at) = (p.id.clone(), util::now_str());
    state
        .db
        .call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO received_hub_backups
                   (file, peer_id, site_id, site_name, created_at, received_at, bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    name,
                    pid,
                    m.site_id,
                    m.site_name,
                    m.created_at,
                    at,
                    n as i64
                ],
            )?;
            for g in &gone {
                c.execute("DELETE FROM received_hub_backups WHERE file = ?1", [g])?;
            }
            Ok(())
        })
        .await?;
    Ok(())
}

// ---------------------------------------------------------- the loop

/// Local copy, then the linked hubs. Returns the local file.
pub async fn run_once(state: &Arc<AppState>) -> HubResult<PathBuf> {
    let file = match to_local(state).await {
        Ok(f) => f,
        Err(e) => {
            let msg = e.to_string();
            record(state, "local", "local", &Err(msg.clone())).await;
            if !matches!(e, HubError::VaultLocked) {
                failed_event(state, "this hub's own folder", &msg).await;
            }
            return Err(e);
        }
    };
    to_peers(state, &file).await;
    Ok(file)
}

/// Daily, and after backup jobs (at most hourly).
pub async fn run(state: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(120)).await;
    let mut last: Option<Instant> = None;
    loop {
        if last.is_none_or(|l| l.elapsed() >= Duration::from_secs(3600))
            && run_once(&state).await.is_ok()
        {
            last = Some(Instant::now());
        }
        let wait = match last {
            Some(l) => Duration::from_secs(24 * 3600).saturating_sub(l.elapsed()),
            None => Duration::from_secs(600), // vault locked: try again later
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = state.hub_backup.kick.notified() => {
                // Several jobs in a row: one copy after them.
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}

// ---------------------------------------------------------- API

#[derive(Debug, Serialize)]
pub struct Place {
    /// `destination`, `peer` or `local`.
    pub kind: String,
    pub id: String,
    pub name: String,
    pub at: String,
    pub ok: bool,
    pub detail: Option<String>,
    pub bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct LocalFile {
    pub file: String,
    pub bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Received {
    pub file: String,
    pub site_id: String,
    pub site_name: String,
    pub link: Option<String>,
    pub created_at: String,
    pub received_at: String,
    pub bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Status {
    /// A Recovery Kit with the recovery code has been printed.
    pub kit_has_code: bool,
    pub kit_printed_at: Option<String>,
    pub places: Vec<Place>,
    pub local_files: Vec<LocalFile>,
    /// Linked hubs' own backups kept here.
    pub received: Vec<Received>,
}

pub async fn status(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Read)?;
    let dir = local_dir(state);
    let mut local_files: Vec<LocalFile> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "mbhub"))
        .filter_map(|e| {
            Some(LocalFile {
                file: e.file_name().to_str()?.to_string(),
                bytes: e.metadata().ok()?.len(),
            })
        })
        .collect();
    local_files.sort_by(|a, b| b.file.cmp(&a.file));
    state
        .db
        .call(move |c| {
            let kit = crate::db::get_setting(c, KIT_SETTING)?;
            let mut st = c.prepare(
                "SELECT h.place_kind, h.place_id, COALESCE(d.name, p.name, 'This hub'), h.at, h.ok, h.detail, h.bytes
                   FROM hub_backups h
                   LEFT JOIN destinations d ON h.place_kind = 'destination' AND d.id = h.place_id
                   LEFT JOIN peers p ON h.place_kind = 'peer' AND p.id = h.place_id
                  ORDER BY h.place_kind, 3",
            )?;
            let places = st
                .query_map([], |r| {
                    Ok(Place {
                        kind: r.get(0)?,
                        id: r.get(1)?,
                        name: r.get(2)?,
                        at: r.get(3)?,
                        ok: r.get::<_, i64>(4)? != 0,
                        detail: r.get(5)?,
                        bytes: r.get::<_, Option<i64>>(6)?.map(|b| b as u64),
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut st = c.prepare(
                "SELECT r.file, r.site_id, r.site_name, p.name, r.created_at, r.received_at, r.bytes
                   FROM received_hub_backups r LEFT JOIN peers p ON p.id = r.peer_id
                  ORDER BY r.site_name, r.created_at DESC",
            )?;
            let received = st
                .query_map([], |r| {
                    Ok(Received {
                        file: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                        link: r.get(3)?,
                        created_at: r.get(4)?,
                        received_at: r.get(5)?,
                        bytes: r.get::<_, i64>(6)? as u64,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Status {
                kit_has_code: kit.is_some(),
                kit_printed_at: kit,
                places,
                local_files,
                received,
            })
        })
        .await
}

/// "Back up the hub now": the local copy and the linked hubs.
pub async fn run_now(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::ManageVault)?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "hub_backup.run",
                None,
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await?;
    // A fresh copy, not one staged for a destination a few minutes ago.
    if let Some(s) = state.hub_backup.stage.lock().await.take() {
        let _ = std::fs::remove_dir_all(&s.dir);
    }
    run_once(state).await?;
    status(state, caller).await
}

fn plain_name(f: &str) -> HubResult<&str> {
    let ok = f.ends_with(".mbhub")
        && !f.starts_with('.')
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if ok { Ok(f) } else { Err(HubError::NotFound) }
}

/// A local file or a linked hub's file, for download (admins; audited).
/// The file is encrypted: it is useless without the recovery code.
pub async fn download(
    state: &Arc<AppState>,
    caller: &Caller,
    which: &str,
    file: &str,
) -> HubResult<(PathBuf, u64)> {
    caller.require(Permission::ManageVault)?;
    let file = plain_name(file)?.to_string();
    let path = match which {
        "local" => local_dir(state).join(&file),
        "received" => {
            let f = file.clone();
            let site: String = state
                .db
                .call(move |c| {
                    Ok(c.query_row(
                        "SELECT site_id FROM received_hub_backups WHERE file = ?1",
                        [f],
                        |r| r.get(0),
                    )
                    .optional()?)
                })
                .await?
                .ok_or(HubError::NotFound)?;
            received_dir(state).join(site).join(&file)
        }
        _ => return Err(HubError::NotFound),
    };
    let len = tokio::fs::metadata(&path)
        .await
        .map_err(|_| HubError::NotFound)?
        .len();
    let (actor, ip, w) = (caller.actor.clone(), caller.ip.clone(), which.to_string());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "hub_backup.downloaded",
                Some(&file),
                Some(&ip),
                serde_json::json!({ "from": w }),
            )?;
            Ok(())
        })
        .await?;
    Ok((path, len))
}

/// Where the hub's own backups are, for the Recovery Kit.
pub async fn kit_places(state: &Arc<AppState>) -> Vec<String> {
    let site = state.site_id.clone();
    state
        .db
        .call(move |c| {
            let mut out = Vec::new();
            // USB disks, then online storage.
            let mut all = crate::disks::catalog::list(c)?;
            all.extend(crate::disks::catalog::list_online(c)?);
            for d in all {
                if d.state == mb_core::disk::DiskState::Retired
                    || d.registered_at.is_none() && !d.is_online()
                {
                    continue;
                }
                let spec = if d.is_online() {
                    destinations::spec_of(&d).ok()
                } else {
                    None
                };
                if matches!(spec, Some(Spec::Peer { .. })) {
                    continue;
                }
                let rel = repo_rel(spec.as_ref(), &site);
                let place = match &spec {
                    Some(s) => format!("{}: {} / {rel}", d.display(), s.location(&d.id)),
                    None => format!(
                        "{} (USB disk, serial {}): /{rel}",
                        d.display(),
                        d.serial.as_deref().unwrap_or("unknown")
                    ),
                };
                out.push(place);
            }
            for p in peers::list(c)? {
                if p.state == "active" && p.kind == "organisation" {
                    out.push(format!(
                        "Linked hub {} ({}): Hub backup › Kept for linked hubs",
                        p.name, p.url
                    ));
                }
            }
            Ok(out)
        })
        .await
        .unwrap_or_default()
}
