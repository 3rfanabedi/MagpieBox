//! Destinations (ADR-005): every repository lives on one. Removable
//! destinations are the USB disks of the disk library (`disks`); online
//! destinations are storage connections ([`crate::storage`]) reachable
//! whenever a job runs: local or mounted paths, NFS/SMB, SFTP, rest-server,
//! S3/B2/Azure/GCS and rclone remotes.
//!
//! The backup engine only talks to this module, so it does not care which
//! class a destination is.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use mb_core::{
    auth::Permission,
    disk::{DiskEvent, DiskState},
};
use serde::{Deserialize, Serialize};

use crate::{
    backup::store,
    disks::{self, catalog},
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    storage::{self, Access, Mode, Session, Spec},
    util,
};

pub const LOCAL_PATH: &str = "local_path";

/// A destination resolved for a job. Call [`Located::close`] when done:
/// it unmounts hub-managed shares and removes credential files.
#[derive(Debug)]
pub struct Located {
    pub access: Access,
    pub online: bool,
    /// Online destinations: the connection's settings.
    pub spec: Option<Spec>,
    session: Option<Session>,
}

impl Located {
    /// A linked hub's destination: the other hub's refusal, once it refused.
    pub fn refused(&self) -> Option<tokio::sync::watch::Receiver<Option<String>>> {
        self.session.as_ref().and_then(Session::refused)
    }

    /// Wait until the other hub refuses (never, for other destinations).
    pub async fn refusal(&self) -> String {
        if let Some(mut rx) = self.refused()
            && let Ok(why) = rx.wait_for(Option::is_some).await
        {
            return why.clone().unwrap_or_default();
        }
        std::future::pending().await
    }

    /// The directory, for destinations restic reaches as files.
    pub fn dir(&self) -> Option<&Path> {
        match &self.access {
            Access::Dir(d) => Some(d),
            Access::Backend { .. } => None,
        }
    }

    /// Repository `rel` here, with `base`'s password. `base`'s speed
    /// limits apply only when the data crosses the network.
    pub fn repo(&self, base: &mb_restic::Repo, rel: &str) -> mb_restic::Repo {
        let (location, env, args) = self.access.join(rel);
        let r = base.with_backend(location, env, args);
        if self.over_network() {
            r
        } else {
            r.with_bandwidth(mb_restic::Bandwidth::default())
        }
    }

    /// Network or cloud storage, or a linked hub's; not a USB disk or a
    /// folder on the hub itself.
    pub fn over_network(&self) -> bool {
        self.online && self.spec.as_ref().is_some_and(Spec::over_network)
    }

    /// Where a new repository for `source_id` goes.
    pub fn repo_rel_path(&self, source_id: &str) -> String {
        self.spec.as_ref().map_or_else(
            || store::repo_rel_path(source_id),
            |s| s.repo_rel_path(source_id),
        )
    }

    /// Where a new repository for `source_id` goes when the job chose
    /// `folder` on this storage ("" or a kind without folders: as above).
    pub fn repo_rel_path_in(&self, source_id: &str, folder: &str) -> String {
        let base = self.repo_rel_path(source_id);
        match &self.spec {
            Some(s) if !folder.is_empty() && s.has_folders() => format!("{folder}/{base}"),
            _ => base,
        }
    }

    /// rest-server `--append-only`: never forget or prune here.
    pub fn append_only(&self) -> bool {
        self.spec.as_ref().is_some_and(Spec::append_only)
    }

    pub async fn close(mut self, state: &Arc<AppState>) {
        if let Some(mut s) = self.session.take() {
            s.close(state).await;
        }
    }
}

/// The connection settings of an online destination (Phase 4 rows have
/// none: they are local paths).
pub fn spec_of(d: &catalog::Disk) -> HubResult<Spec> {
    match &d.settings {
        Some(json) => serde_json::from_str(json)
            .map_err(|e| HubError::Internal(anyhow::anyhow!("settings of {}: {e}", d.id))),
        None => Ok(Spec::LocalPath {
            path: d.location.clone().unwrap_or_default(),
        }),
    }
}

/// Where the repositories of destination `id` are right now. `writable`:
/// the job will write (backup, prune).
pub async fn locate(state: &Arc<AppState>, id: &str, writable: bool) -> HubResult<Located> {
    let did = id.to_string();
    let d = state
        .db
        .call(move |c| catalog::get(c, &did)?.ok_or(HubError::NotFound))
        .await?;
    if !d.is_online() {
        return Ok(Located {
            access: Access::Dir(disks::mounted(state, id, writable).await?),
            online: false,
            spec: None,
            session: None,
        });
    }
    check_usable(&d)?;
    let spec = spec_of(&d)?;
    let session = Session::open(state, id, &spec, Mode::Destination { writable }, None)
        .await
        .map_err(|e| match e {
            HubError::Unreachable(m) => HubError::Unreachable(format!("{}: {m}", d.display())),
            e => e,
        })?;
    Ok(Located {
        access: session.access.clone(),
        online: true,
        spec: Some(spec),
        session: Some(session),
    })
}

/// Can a job be queued for destination `id`? Like [`locate`], but never
/// connects: a USB disk must be mounted; an online destination must be
/// usable and, for SFTP, have a confirmed host key. Reachability is checked
/// when the job runs.
pub async fn precheck(state: &Arc<AppState>, id: &str, writable: bool) -> HubResult<()> {
    let did = id.to_string();
    let d = state
        .db
        .call(move |c| catalog::get(c, &did)?.ok_or(HubError::NotFound))
        .await?;
    if !d.is_online() {
        disks::mounted(state, id, writable).await?;
        return Ok(());
    }
    check_usable(&d)?;
    if writable && !d.use_store {
        return Err(HubError::Conflict(format!(
            "{} is only backed up from, not used to store backups",
            d.display()
        )));
    }
    if matches!(spec_of(&d)?, Spec::Peer { .. }) && d.health != "ok" {
        return Err(HubError::Conflict(format!(
            "{} cannot be used now: {}",
            d.display(),
            d.health_detail
                .as_deref()
                .unwrap_or("the other hub has not confirmed it")
        )));
    }
    if let Spec::Sftp {
        host_key_confirmed: false,
        ..
    } = spec_of(&d)?
    {
        return Err(HubError::Conflict(format!(
            "{}: the SFTP server's host key has not been confirmed yet (see the destination's page)",
            d.display()
        )));
    }
    Ok(())
}

/// Enabled and not quarantined or retired (checked without connecting).
pub fn check_usable(d: &catalog::Disk) -> HubResult<()> {
    if !d.enabled {
        return Err(HubError::Conflict(format!("{} is disabled", d.display())));
    }
    if matches!(d.state, DiskState::Quarantine | DiskState::Retired) {
        return Err(HubError::Conflict(format!(
            "{} is {}",
            d.display(),
            d.state.as_str()
        )));
    }
    Ok(())
}

/// Files next to the repositories (the catalog file). Backends without a
/// directory have none: the hub database and restic are the record there.
pub async fn read_file(state: &AppState, at: &Located, name: &str) -> Option<Vec<u8>> {
    let dir = at.dir()?;
    if at.online {
        tokio::fs::read(dir.join(name)).await.ok()
    } else {
        state
            .disks
            .backend
            .read_file(dir, name)
            .await
            .ok()
            .flatten()
    }
}

pub async fn write_file(state: &AppState, at: &Located, name: &str, data: &[u8]) -> HubResult<()> {
    let Some(dir) = at.dir() else { return Ok(()) };
    if at.online {
        let tmp = dir.join(format!(".{name}.tmp"));
        tokio::fs::write(&tmp, data)
            .await
            .map_err(|e| HubError::Disk(e.to_string()))?;
        tokio::fs::rename(&tmp, dir.join(name))
            .await
            .map_err(|e| HubError::Disk(e.to_string()))
    } else {
        Ok(state.disks.backend.write_file(dir, name, data).await?)
    }
}

/// (free, total) bytes, where the storage can tell.
pub async fn space(state: &AppState, at: &Located) -> Option<(u64, u64)> {
    let dir = at.dir()?;
    if at.online {
        mb_disk::fs_space(dir).await.ok()
    } else {
        state.disks.backend.space(dir).await.ok()
    }
}

/// Make a removable disk writable (online destinations always are).
/// Start writing removable disk `id`. Writers share one write window
/// (this hub's job and linked hubs' backups at the same time, ADR-010):
/// the first marks the disk as written and remounts it read-write, the
/// last one ([`end_disk_write`]) undoes both. The lifecycle moves first,
/// so a disk in the wrong state is never made writable.
pub async fn begin_disk_write(state: &AppState, id: &str, at: &Located) -> HubResult<()> {
    let mut writers = state.disk_writers.lock().await;
    let i = id.to_string();
    let joined = writers.get(id).copied().unwrap_or(0) > 0
        && state
            .db
            .call(move |c| Ok(catalog::get(c, &i)?.is_some_and(|d| d.state == DiskState::Writing)))
            .await?;
    if joined {
        *writers.entry(id.to_string()).or_default() += 1;
        return Ok(());
    }
    // Nobody writes it (or a count left from before it was unplugged).
    let i = id.to_string();
    state
        .write(move |tx| catalog::apply(tx.conn, &i, DiskEvent::StartWrite).map(drop))
        .await?;
    if let Err(e) = set_writable(state, id, at, true).await {
        write_done(state, id).await;
        writers.remove(id);
        return Err(e);
    }
    writers.insert(id.to_string(), 1);
    Ok(())
}

/// One writer of `id` is done; the last one remounts it read-only (best
/// effort: the disk may have been unplugged) and ends the write.
pub async fn end_disk_write(state: &AppState, id: &str, at: &Located) -> HubResult<()> {
    let mut writers = state.disk_writers.lock().await;
    let left = writers.get(id).copied().unwrap_or(1).saturating_sub(1);
    if left > 0 {
        writers.insert(id.to_string(), left);
        return Ok(());
    }
    writers.remove(id);
    let r = set_writable(state, id, at, false).await;
    write_done(state, id).await;
    r
}

async fn write_done(state: &AppState, id: &str) {
    let id = id.to_string();
    let _ = state
        .write(move |tx| {
            if catalog::get(tx.conn, &id)?.is_some_and(|d| d.state == DiskState::Writing) {
                catalog::apply(tx.conn, &id, DiskEvent::WriteDone)?;
            }
            Ok(())
        })
        .await;
}

/// Remount a USB disk read-write or back read-only. The mount point, not
/// `at`: on a user's disk the repositories are in a folder below it.
pub async fn set_writable(
    state: &AppState,
    id: &str,
    at: &Located,
    writable: bool,
) -> HubResult<()> {
    if at.online {
        return Ok(());
    }
    match crate::disks::folder::mount_point(state, id).await {
        Some(dir) => Ok(state.disks.backend.remount(&dir, !writable).await?),
        None => Err(HubError::Conflict("the disk is not mounted".into())),
    }
}

/// Record whether an online destination answered: health `warning` with
/// the reason while it does not, back to `ok` when it does. Emits
/// `destination.unreachable` on the first failure.
pub async fn record_reachability(state: &Arc<AppState>, id: &str, problem: Option<&str>) {
    let (id, problem) = (id.to_string(), problem.map(str::to_string));
    let r = state
        .write(move |tx| {
            let Some(d) = catalog::get(tx.conn, &id)? else { return Ok(()) };
            if !d.is_online() {
                return Ok(());
            }
            match &problem {
                None if d.health != "ok" => {
                    tx.conn.execute(
                        "UPDATE destinations SET health = 'ok', health_detail = NULL, last_seen_at = ?2 WHERE id = ?1",
                        rusqlite::params![id, util::now_str()],
                    )?;
                    tx.emit(
                        crate::events::NewEvent::new(
                            mb_core::events::EventType::DestinationReachable,
                            format!("{} is reachable again", d.display()),
                            "Backups to it can run again.".to_string(),
                        )
                        .with_payload(serde_json::json!({ "destination_id": id })),
                    )?;
                }
                None => {
                    tx.conn.execute(
                        "UPDATE destinations SET last_seen_at = ?2 WHERE id = ?1",
                        rusqlite::params![id, util::now_str()],
                    )?;
                }
                Some(why) => {
                    let first = d.health == "ok";
                    tx.conn.execute(
                        "UPDATE destinations SET health = 'warning', health_detail = ?2 WHERE id = ?1",
                        rusqlite::params![id, format!("unreachable: {why}")],
                    )?;
                    if first {
                        tx.emit(
                            crate::events::NewEvent::new(
                                mb_core::events::EventType::DestinationUnreachable,
                                format!("{} is unreachable", d.display()),
                                format!("{why}. Backups to it fail until it answers again."),
                            )
                            .with_payload(serde_json::json!({ "destination_id": id })),
                        )?;
                    }
                }
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "could not record reachability");
    }
}

pub async fn refresh_space(state: &Arc<AppState>, id: &str, at: &Located) {
    if let Some((free, total)) = space(state, at).await {
        let id = id.to_string();
        let _ = state
            .db
            .call(move |c| {
                let (f, t, now) = (
                    i64::try_from(free).unwrap_or(i64::MAX),
                    i64::try_from(total).unwrap_or(i64::MAX),
                    util::now_str(),
                );
                c.execute(
                    "UPDATE destinations SET free_bytes_last = ?2, total_bytes_last = ?3, last_seen_at = ?4
                     WHERE id = ?1",
                    rusqlite::params![id, f, t, now],
                )?;
                // History for the capacity forecast: one sample an hour.
                catalog::space_sample(c, &id, free, total)?;
                Ok(())
            })
            .await;
    }
}

// ----------------------------------------------------------------- admin

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLocalPath {
    pub name: String,
    /// Absolute directory; it must exist.
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DestinationView {
    #[serde(flatten)]
    pub destination: catalog::Disk,
    /// Plugged in and ready (removable) / enabled and, for local paths,
    /// the directory exists (online; reachability is checked per job).
    pub available: bool,
    /// A disk tool running on it (it is not available meanwhile).
    pub checking: Option<&'static str>,
    pub repositories: usize,
    /// Online: the connection's settings (never secrets).
    pub settings: Option<Spec>,
}

pub async fn list(state: &Arc<AppState>) -> HubResult<Vec<DestinationView>> {
    let attached = state.disks.attached().await;
    let checking = disks::checks::checking(state).await;
    let rows = state
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT d.id, COUNT(r.id) FROM destinations d LEFT JOIN repositories r
                 ON r.destination_id = d.id
                 WHERE d.removed_at IS NULL
                   AND ((d.class = 'online' AND d.state != 'retired') OR (d.class = 'removable' AND d.registered_at IS NOT NULL))
                 GROUP BY d.id",
            )?;
            let counts: Vec<(String, i64)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(Result::ok)
                .collect();
            let mut out = Vec::new();
            for (id, n) in counts {
                if let Some(d) = catalog::get(c, &id)? {
                    out.push((d, n as usize));
                }
            }
            Ok(out)
        })
        .await?;
    let mut views: Vec<DestinationView> = rows
        .into_iter()
        .map(|(d, n)| {
            let settings = d.is_online().then(|| spec_of(&d).ok()).flatten();
            DestinationView {
                available: match &settings {
                    Some(Spec::LocalPath { path }) => d.enabled && Path::new(path).is_dir(),
                    // A linked hub's: as its last sync said (health ok).
                    Some(Spec::Peer { .. }) => d.enabled && d.health == "ok",
                    Some(_) => d.enabled && check_usable(&d).is_ok(),
                    None => {
                        !checking.contains_key(&d.id)
                            && attached.iter().any(|a| {
                                a.status.disk_id() == Some(d.id.as_str())
                                    && matches!(a.status, disks::AttachStatus::Ready { .. })
                            })
                    }
                },
                checking: checking.get(&d.id).copied(),
                repositories: n,
                settings,
                destination: d,
            }
        })
        .collect();
    views.sort_by(|a, b| {
        (a.destination.class.as_str(), a.destination.display())
            .cmp(&(b.destination.class.as_str(), b.destination.display()))
    });
    Ok(views)
}

/// Add a directory as an online destination.
pub async fn create_local_path(
    state: &Arc<AppState>,
    caller: &Caller,
    input: NewLocalPath,
) -> HubResult<catalog::Disk> {
    let spec = Spec::LocalPath { path: input.path };
    Ok(create(
        state,
        caller,
        NewConnection {
            name: input.name,
            spec,
            secret: None,
            uses: None,
        },
    )
    .await?
    .destination)
}

/// `POST /api/v1/destinations`: a storage connection of any kind.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewConnection {
    pub name: String,
    pub spec: Spec,
    /// Password, key, token or rclone config section (see [`Spec`]).
    /// Never logged, never returned.
    #[serde(default)]
    pub secret: Option<String>,
    /// What the location is used for; unset: everything its kind can do.
    #[serde(default)]
    pub uses: Option<Uses>,
}

/// What a storage location is used for (owner 2026-11-08): backups read
/// from it, backups stored on it, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Uses {
    /// Back up from it (backup jobs read it).
    pub from: bool,
    /// Store backups on it.
    pub store: bool,
}

impl Uses {
    fn checked(u: Option<Uses>, spec: &Spec) -> HubResult<Uses> {
        // Storage is added to store backups; it becomes a source when it
        // is picked under Sources (owner 2026-11-09).
        let u = u.unwrap_or(Uses {
            from: false,
            store: true,
        });
        if !u.from && !u.store {
            return Err(HubError::BadRequest(
                "use it to back up from, to store backups on, or both".into(),
            ));
        }
        if u.from && !spec.can_be_source() {
            return Err(HubError::BadRequest(
                "this kind of storage only stores backups (restic's own protocol); it cannot be backed up from".into(),
            ));
        }
        Ok(u)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Created {
    /// Flattened: the response is the destination plus the SFTP fields.
    #[serde(flatten)]
    pub destination: catalog::Disk,
    /// SFTP: put this in the server's `~/.ssh/authorized_keys`.
    pub public_key: Option<String>,
    /// SFTP: compare with the server, then confirm it.
    pub host_key_fingerprint: Option<String>,
}

fn check_name(name: &str) -> HubResult<String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(HubError::BadRequest(
            "name must be 1-64 printable characters".into(),
        ));
    }
    Ok(name)
}

/// What to do when a folder is read-only for the hub: an installed hub's
/// service may write only below a few folders (see `mb-hub.service`).
pub(crate) fn write_hint(e: &std::io::Error) -> &'static str {
    if e.kind() == std::io::ErrorKind::ReadOnlyFilesystem {
        ". The hub's service may write below /srv, /mnt and /media; for a folder elsewhere run \
         `systemctl edit mb-hub`, add `[Service]` and `ReadWritePaths=<the folder>`, and restart mb-hub"
    } else {
        ""
    }
}

fn check_local_dir(state: &AppState, path: &str) -> HubResult<()> {
    let path = Path::new(path);
    if path == Path::new("/") {
        return Err(HubError::BadRequest(
            "use a dedicated directory, not /".into(),
        ));
    }
    for (forbidden, what) in [
        (&state.disks.mount_root, "the USB disk mount root"),
        (&state.cfg.storage.data_dir, "the hub's data directory"),
        (
            &state.cfg.connections.run_dir,
            "the hub's connection mounts",
        ),
    ] {
        if path.starts_with(forbidden) || forbidden.starts_with(path) {
            return Err(HubError::BadRequest(format!(
                "the destination must not overlap {what} ({})",
                forbidden.display()
            )));
        }
    }
    if !path.is_dir() {
        return Err(HubError::BadRequest(format!(
            "{} does not exist or is not a directory; create it (or mount the share) first",
            path.display()
        )));
    }
    Ok(())
}

/// Add a storage connection. SFTP gets a new SSH key (unless one is
/// pasted) and its server's host key is read, to be confirmed by an admin
/// before any job uses it. The secret is stored in the vault first, so a
/// locked vault creates nothing.
pub async fn create(
    state: &Arc<AppState>,
    caller: &Caller,
    input: NewConnection,
) -> HubResult<Created> {
    caller.require(Permission::ManageDisks)?;
    let name = check_name(&input.name)?;
    let mut spec = input.spec.validated()?;
    let uses = Uses::checked(input.uses, &spec)?;
    let mut secret = spec.check_secret(input.secret.as_deref().unwrap_or_default())?;
    let (mut public_key, mut fingerprint) = (None, None);
    match &mut spec {
        Spec::LocalPath { path } => {
            check_local_dir(state, path)?;
            // Prove the hub can write there before anything depends on it.
            let probe = Path::new(path.as_str()).join(".magpiebox-write-test");
            std::fs::write(&probe, b"ok")
                .and_then(|()| std::fs::remove_file(&probe))
                .map_err(|e| {
                    HubError::BadRequest(format!("cannot write to {path}: {e}{}", write_hint(&e)))
                })?;
        }
        Spec::Sftp {
            host,
            port,
            host_key,
            host_key_confirmed,
            host_key_fingerprint,
            public_key: pk,
            ..
        } => {
            if secret.is_empty() {
                let (private, public) =
                    storage::generate_ssh_key(state, &format!("magpiebox@{}", state.site_name()))
                        .await?;
                secret = private.to_string();
                *pk = public;
            }
            let (key, fp) = storage::scan_host_key(state, host, *port).await?;
            *host_key = key;
            *host_key_fingerprint = fp.clone();
            *host_key_confirmed = false;
            fingerprint = Some(fp);
            public_key = Some(pk.clone()).filter(|k| !k.is_empty());
        }
        _ => {}
    }
    let id = util::new_id();
    if !secret.is_empty() {
        storage::store_secret(state, &id, &secret).await?;
    }
    let kind = spec.kind();
    let loc = spec.location(&id);
    let settings = serde_json::to_string(&spec).map_err(|e| HubError::Internal(e.into()))?;
    let (actor, ip, site) = (
        caller.actor.clone(),
        caller.ip.clone(),
        state.site_id.clone(),
    );
    let (id2, loc2) = (id.clone(), loc.clone());
    let res = state
        .write(move |tx| {
            let (id, loc) = (id2, loc2);
            let now = util::now_str();
            let res = tx.conn.execute(
                "INSERT INTO destinations (id, name, size_bytes, state, health, site_id, first_seen_at,
                                           registered_at, class, kind, location, enabled, settings,
                                           use_from, use_store)
                 VALUES (?1, ?2, 0, ?3, 'unknown', ?4, ?5, ?5, 'online', ?6, ?7, 1, ?8, ?9, ?10)",
                rusqlite::params![id, name, DiskState::Mounted.as_str(), site, now, kind, loc, settings, uses.from, uses.store],
            );
            if let Err(rusqlite::Error::SqliteFailure(e, _)) = &res
                && e.code == rusqlite::ErrorCode::ConstraintViolation
            {
                return Err(HubError::Conflict("a destination with this name or location already exists".into()));
            }
            res?;
            catalog::record(tx.conn, &id, "created", serde_json::json!({ "kind": kind, "location": loc }))?;
            tx.audit(&actor, "destination.created", Some(&name), Some(&ip), serde_json::json!({ "id": id, "kind": kind, "location": loc }))?;
            catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)
        })
        .await;
    match res {
        Ok(destination) => Ok(Created {
            destination,
            public_key,
            host_key_fingerprint: fingerprint,
        }),
        Err(e) => {
            let name = storage::secret_name(&id);
            let _ = state
                .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
                .await;
            Err(e)
        }
    }
}

async fn online(state: &Arc<AppState>, id: &str) -> HubResult<(catalog::Disk, Spec)> {
    let did = id.to_string();
    let d = state
        .db
        .call(move |c| catalog::get(c, &did)?.ok_or(HubError::NotFound))
        .await?;
    if !d.is_online() {
        return Err(HubError::BadRequest(
            "USB disks are managed on the Disks page".into(),
        ));
    }
    let spec = spec_of(&d)?;
    Ok((d, spec))
}

async fn save_spec(state: &Arc<AppState>, id: &str, spec: &Spec) -> HubResult<()> {
    let (id, json) = (
        id.to_string(),
        serde_json::to_string(spec).map_err(|e| HubError::Internal(e.into()))?,
    );
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE destinations SET settings = ?2 WHERE id = ?1",
                rusqlite::params![id, json],
            )?;
            Ok(())
        })
        .await
}

#[derive(Debug, Clone, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
}

/// Connect, check the credentials and (for directories) that the hub can
/// write, then disconnect. Bounded by `connections.probe_seconds` per step.
pub async fn test(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<TestResult> {
    caller.require(Permission::ManageDisks)?;
    let (d, _) = online(state, id).await?;
    let at = match locate(state, id, true).await {
        Ok(at) => at,
        Err(HubError::Unreachable(why)) => {
            record_reachability(state, id, Some(&why)).await;
            return Ok(TestResult {
                ok: false,
                message: why,
            });
        }
        Err(e) => return Err(e),
    };
    let r = probe_access(state, &at.access, &d.display()).await;
    at.close(state).await;
    match r {
        Ok(m) => {
            record_reachability(state, id, None).await;
            Ok(TestResult {
                ok: true,
                message: m,
            })
        }
        Err(m) => {
            record_reachability(state, id, Some(&m)).await;
            Ok(TestResult {
                ok: false,
                message: m,
            })
        }
    }
}

/// Connection details being added, not saved yet (the Add storage wizard).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub spec: Spec,
    /// As typed; never logged, stored or returned.
    #[serde(default)]
    pub secret: Option<String>,
    /// Folder picker: the folder whose sub-folders to list.
    #[serde(default)]
    pub path: Option<String>,
    /// `source`: it will be read (backed up), so reading is enough;
    /// otherwise it holds backups and the hub must be able to write there.
    #[serde(default)]
    pub purpose: Option<String>,
    /// Editing a saved connection: with no secret typed, its stored one
    /// is used (the kind must stay the same).
    #[serde(default)]
    pub id: Option<String>,
}

/// The secret a trial uses: as typed, or the saved connection's.
async fn trial_secret(
    state: &Arc<AppState>,
    spec: &Spec,
    typed: Option<&str>,
    id: Option<&str>,
) -> HubResult<String> {
    let typed = typed.unwrap_or_default();
    if typed.trim().is_empty()
        && let Some(id) = id
    {
        let (_, saved) = online(state, id).await?;
        if saved.kind() != spec.kind() {
            return Err(HubError::BadRequest(
                "the kind of storage cannot change; add new storage instead".into(),
            ));
        }
        if let Some(s) = storage::load_secret(state, id).await? {
            return Ok(s.to_string());
        }
    }
    spec.check_secret(typed)
}

#[derive(Debug, Clone, Serialize)]
pub struct TrialResult {
    pub ok: bool,
    pub message: String,
    /// Cloud drives: the folders at the top (the picker's first level).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<String>>,
    /// SFTP: the server's host key fingerprint, to compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
}

impl TrialResult {
    fn failed(message: String) -> TrialResult {
        TrialResult {
            ok: false,
            message,
            folders: None,
            host_key_fingerprint: None,
        }
    }
}

/// Try connection details before they are saved: connect, check the
/// credentials and that the hub may write there, then disconnect. Nothing
/// is stored. Mistakes in the details come back as `ok: false` with what
/// to change, so the wizard can show them beside the form.
pub async fn test_new(state: &Arc<AppState>, caller: &Caller, t: Trial) -> HubResult<TrialResult> {
    caller.require(Permission::ManageDisks)?;
    let r = try_new(state, t).await;
    match r {
        Ok(r) => Ok(r),
        Err(HubError::BadRequest(m) | HubError::Unreachable(m) | HubError::Conflict(m)) => {
            Ok(TrialResult::failed(m))
        }
        Err(e) => Err(e),
    }
}

async fn try_new(state: &Arc<AppState>, t: Trial) -> HubResult<TrialResult> {
    let source = match t.purpose.as_deref() {
        None | Some("destination") => false,
        Some("source") => true,
        Some(_) => {
            return Err(HubError::BadRequest(
                "purpose: source or destination".into(),
            ));
        }
    };
    let mut spec = t.spec.validated()?;
    if source && !spec.can_be_source() {
        return Err(HubError::BadRequest(
            "a rest-server holds restic repositories; it cannot be backed up as a source".into(),
        ));
    }
    let secret = trial_secret(state, &spec, t.secret.as_deref(), t.id.as_deref()).await?;
    let secret = (!secret.is_empty()).then_some(secret.as_str());
    let mut fingerprint = None;
    match &mut spec {
        Spec::LocalPath { path } => {
            check_local_dir(state, path)?;
            let probe = Path::new(path.as_str()).join(".magpiebox-write-test");
            std::fs::write(&probe, b"ok")
                .and_then(|()| std::fs::remove_file(&probe))
                .map_err(|e| {
                    HubError::BadRequest(format!("cannot write to {path}: {e}{}", write_hint(&e)))
                })?;
            return Ok(TrialResult {
                ok: true,
                message: format!("{path} exists and the hub can write there"),
                folders: None,
                host_key_fingerprint: None,
            });
        }
        Spec::Sftp {
            host,
            port,
            host_key,
            host_key_confirmed,
            host_key_fingerprint,
            ..
        } => {
            let (key, fp) = storage::scan_host_key(state, host, *port).await?;
            fingerprint = Some(fp.clone());
            if secret.is_none() {
                return Ok(TrialResult {
                    ok: true,
                    message: format!(
                        "{host} answered. MagpieBox creates an SSH key when you add this connection: put its public key on the server, then use Test connection on the storage page."
                    ),
                    folders: None,
                    host_key_fingerprint: fingerprint,
                });
            }
            // Only for this test: the admin confirms the key after adding.
            *host_key = key;
            *host_key_fingerprint = fp;
            *host_key_confirmed = true;
        }
        _ => {}
    }
    if source && !matches!(spec, Spec::Nfs { .. } | Spec::Smb { .. }) {
        let folders = match storage::list_own_folder(state, &spec, secret).await {
            Err(HubError::NotFound) => {
                return Ok(TrialResult::failed(
                    "Signed in, but the folder to back up does not exist. Check the folder field."
                        .into(),
                ));
            }
            r => r?,
        };
        let n = folders.len();
        return Ok(TrialResult {
            ok: true,
            message: format!(
                "Connected and signed in; MagpieBox can read it. {n} folder{} inside.",
                if n == 1 { "" } else { "s" }
            ),
            folders: Some(folders),
            host_key_fingerprint: fingerprint,
        });
    }
    if source {
        let mut session = Session::open_trial(state, &spec, Mode::Source, secret).await?;
        let r = match &session.access {
            Access::Dir(d) => std::fs::read_dir(d)
                .map(|it| it.flatten().count())
                .map_err(|e| format!("mounted, but cannot read the share: {e}")),
            Access::Backend { .. } => Err("not a share".to_string()),
        };
        session.close(state).await;
        return Ok(match r {
            Ok(n) => TrialResult {
                ok: true,
                message: format!(
                    "Mounted read-only; MagpieBox can read it ({n} entries at the top)."
                ),
                folders: None,
                host_key_fingerprint: None,
            },
            Err(m) => TrialResult::failed(m),
        });
    }
    if storage::is_rclone(&spec) {
        let folders = storage::list_folders(state, &spec, secret, "").await?;
        let n = folders.len();
        return Ok(TrialResult {
            ok: true,
            message: format!(
                "Connected and signed in. {n} folder{} at the top.",
                if n == 1 { "" } else { "s" }
            ),
            folders: Some(folders),
            host_key_fingerprint: None,
        });
    }
    let session =
        Session::open_trial(state, &spec, Mode::Destination { writable: true }, secret).await?;
    let r = probe_access(state, &session.access, "the storage").await;
    let mut session = session;
    session.close(state).await;
    match r {
        Ok(m) => Ok(TrialResult {
            ok: true,
            message: m,
            folders: None,
            host_key_fingerprint: fingerprint,
        }),
        Err(m) => Ok(TrialResult {
            host_key_fingerprint: fingerprint,
            ..TrialResult::failed(m)
        }),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Folders {
    pub path: String,
    /// False: the folder is not there yet (the first backup makes it).
    pub exists: bool,
    pub folders: Vec<String>,
}

/// A backup job's folder picker: sub-folders of `path` inside saved
/// storage (below the folder that storage uses).
pub async fn browse_saved(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    path: &str,
) -> HubResult<Folders> {
    caller.require(Permission::ManageSources)?;
    let (_, spec) = online(state, id).await?;
    if !spec.has_folders() {
        return Err(HubError::BadRequest(format!(
            "{} keeps its own folders: there is nothing to choose",
            spec.kind()
        )));
    }
    let path = crate::backup::store::check_job_folder(path)?;
    let (top, base) = storage::rooted(&spec);
    let secret = storage::load_secret(state, id).await?;
    let full = [base.as_str(), path.as_str()]
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    match storage::list_folders(state, &top, secret.as_ref().map(|s| s.as_str()), &full).await {
        Ok(folders) => Ok(Folders {
            path,
            exists: true,
            folders,
        }),
        Err(HubError::NotFound) => Ok(Folders {
            path,
            exists: false,
            folders: Vec::new(),
        }),
        Err(e) => Err(e),
    }
}

/// The folder picker: sub-folders of `path` on a cloud drive being added.
pub async fn browse_new(state: &Arc<AppState>, caller: &Caller, t: Trial) -> HubResult<Folders> {
    caller.require(Permission::ManageDisks)?;
    // A folder on the hub is browsed from the top, whatever is typed.
    let spec = match t.spec {
        Spec::LocalPath { .. } => Spec::LocalPath { path: "/".into() },
        s => s,
    }
    .validated()?;
    let secret = trial_secret(state, &spec, t.secret.as_deref(), t.id.as_deref()).await?;
    let secret = (!secret.is_empty()).then_some(secret.as_str());
    let path = t
        .path
        .unwrap_or_default()
        .trim()
        .trim_matches('/')
        .to_string();
    match storage::list_folders(state, &spec, secret, &path).await {
        Ok(folders) => Ok(Folders {
            path,
            exists: true,
            folders,
        }),
        Err(HubError::NotFound) => Ok(Folders {
            path,
            exists: false,
            folders: Vec::new(),
        }),
        Err(e) => Err(e),
    }
}

/// Can the hub write at `access`? A directory gets a probe file; a backend
/// is asked by restic for a repository that does not exist.
async fn probe_access(state: &AppState, access: &Access, what: &str) -> Result<String, String> {
    match access {
        Access::Dir(dir) => {
            let probe = dir.join(".magpiebox-write-test");
            match std::fs::write(&probe, b"ok").and_then(|()| std::fs::remove_file(&probe)) {
                Ok(()) => Ok(format!("{what} is reachable and writable")),
                Err(e) => Err(format!(
                    "cannot write to {}: {e}{}",
                    dir.display(),
                    write_hint(&e)
                )),
            }
        }
        Access::Backend { .. } => {
            let restic = state.backups.restic().map_err(|e| e.to_string())?;
            // Any password: probing a missing repository never uses it.
            let base =
                mb_restic::Repo::new(PathBuf::new(), zeroize::Zeroizing::new("probe".into()));
            let (location, env, args) = access.join("magpiebox-probe");
            match restic.probe(&base.with_backend(location, env, args)).await {
                Ok(_) => Ok(format!("{what} is reachable and accepted the credentials")),
                Err(mb_restic::ResticError::Unreachable(w)) => Err(w),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

/// SFTP: trust the scanned host key after the admin compared its
/// fingerprint with the server (`ssh-keygen -lf /etc/ssh/ssh_host_*.pub`).
pub async fn confirm_host_key(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    fingerprint: &str,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (d, mut spec) = online(state, id).await?;
    let Spec::Sftp {
        host_key,
        host_key_confirmed,
        ..
    } = &mut spec
    else {
        return Err(HubError::BadRequest(
            "only SFTP connections have a host key".into(),
        ));
    };
    let actual = storage::fingerprint(state, host_key).await?;
    if actual != fingerprint.trim() {
        return Err(HubError::BadRequest(format!(
            "that is not the stored host key's fingerprint ({actual}); if the server's key really changed, read it again first"
        )));
    }
    *host_key_confirmed = true;
    save_spec(state, id, &spec).await?;
    let (actor, ip, name) = (caller.actor.clone(), caller.ip.clone(), d.display());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "destination.host_key_confirmed",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "fingerprint": actual }),
            )?;
            Ok(())
        })
        .await
}

/// SFTP: read the server's host key again (it changed); jobs wait until an
/// admin confirms the new fingerprint.
pub async fn rescan_host_key(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
) -> HubResult<String> {
    caller.require(Permission::ManageDisks)?;
    let (d, mut spec) = online(state, id).await?;
    let Spec::Sftp {
        host,
        port,
        host_key,
        host_key_confirmed,
        host_key_fingerprint,
        ..
    } = &mut spec
    else {
        return Err(HubError::BadRequest(
            "only SFTP connections have a host key".into(),
        ));
    };
    let (key, fp) = storage::scan_host_key(state, host, *port).await?;
    *host_key = key;
    *host_key_fingerprint = fp.clone();
    *host_key_confirmed = false;
    save_spec(state, id, &spec).await?;
    let (actor, ip, name, f) = (
        caller.actor.clone(),
        caller.ip.clone(),
        d.display(),
        fp.clone(),
    );
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "destination.host_key_rescanned",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "fingerprint": f }),
            )?;
            Ok(())
        })
        .await?;
    Ok(fp)
}

/// Replace the password, key, token or rclone config.
pub async fn set_secret(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    secret: &str,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (d, spec) = online(state, id).await?;
    let secret = spec.check_secret(secret)?;
    if secret.is_empty() {
        let name = storage::secret_name(id);
        state
            .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
            .await?;
    } else {
        storage::store_secret(state, id, &secret).await?;
    }
    let (actor, ip, name) = (caller.actor.clone(), caller.ip.clone(), d.display());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "destination.secret_changed",
                Some(&name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

pub async fn set_enabled(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    enabled: bool,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if !d.is_online() {
                return Err(HubError::BadRequest(
                    "USB disks are retired or marked lost instead".into(),
                ));
            }
            tx.conn.execute(
                "UPDATE destinations SET enabled = ?2 WHERE id = ?1",
                rusqlite::params![id, enabled],
            )?;
            tx.audit(
                &actor,
                if enabled {
                    "destination.enabled"
                } else {
                    "destination.disabled"
                },
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "id": id }),
            )?;
            Ok(())
        })
        .await
}

/// The answer to "use this storage as a source": what changed and, when
/// the storage also holds backups, a reminder (owner 2026-11-09: a note,
/// not a refusal).
#[derive(Debug, Clone, Serialize)]
pub struct SourceUse {
    pub from: bool,
    /// Set when it also stores backups: of which jobs, and that
    /// MagpieBox's own folders on it are left out of backups made from it.
    pub reminder: Option<String>,
    /// Backup jobs and schedules that store backups on it.
    pub stores_for: Vec<String>,
}

/// `POST /api/v1/destinations/{id}/use-as-source` (`on`) and
/// `…/stop-as-source`: storage that backup jobs may read from, or no
/// longer. Stopping is refused while a backup job reads from it.
pub async fn set_source(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    on: bool,
) -> HubResult<SourceUse> {
    caller.require(Permission::ManageDisks)?;
    let (_, spec) = online(state, id).await?;
    if on && !spec.can_be_source() {
        return Err(HubError::BadRequest(
            "this kind of storage only stores backups (restic's own protocol); it cannot be backed up from".into(),
        ));
    }
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if !on {
                let readers = readers_of(tx.conn, &id)?;
                if !readers.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "backup jobs back up from it: {}; change or remove them first",
                        readers.join(", ")
                    )));
                }
            }
            let mut stores_for: Vec<String> = store::repos_on_destination(tx.conn, &id)?
                .iter()
                .filter_map(|r| {
                    tx.conn
                        .query_row("SELECT name FROM sources WHERE id = ?1", [&r.source_id], |x| {
                            x.get::<_, String>(0)
                        })
                        .ok()
                })
                .collect();
            stores_for.extend(writers_of(tx.conn, &id)?);
            stores_for.sort();
            stores_for.dedup();
            // Using it to store stays as it was (a store-only location
            // that becomes a source keeps storing).
            tx.conn.execute(
                "UPDATE destinations SET use_from = ?2 WHERE id = ?1",
                rusqlite::params![id, on],
            )?;
            tx.audit(
                &actor,
                if on {
                    "destination.source_on"
                } else {
                    "destination.source_off"
                },
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "id": id, "stores_for": stores_for }),
            )?;
            let reminder = (on && !stores_for.is_empty()).then(|| {
                format!(
                    "{} also stores backups ({}). Backups made from it leave MagpieBox's own folders on it out, so they are not backed up twice; the rest of its files are.",
                    d.display(),
                    stores_for.join(", ")
                )
            });
            Ok(SourceUse {
                from: on,
                reminder,
                stores_for,
            })
        })
        .await
}

/// `PUT /api/v1/destinations/{id}`: a storage connection's new name and
/// details. With no secret, the stored one is kept.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub name: String,
    pub spec: Spec,
    #[serde(default)]
    pub secret: Option<String>,
    /// Unset: unchanged.
    #[serde(default)]
    pub uses: Option<Uses>,
}

/// Change a storage connection: its name, address, account and folder,
/// and (optionally) its secret. The kind stays; a linked hub's storage is
/// changed on that hub. SFTP keeps its key and confirmed host key unless
/// the key or the server changes (then the new host key is confirmed
/// again).
pub async fn update(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    e: Edit,
) -> HubResult<catalog::Disk> {
    caller.require(Permission::ManageDisks)?;
    let (d, old) = online(state, id).await?;
    if matches!(old, Spec::Peer { .. }) {
        return Err(HubError::BadRequest(
            "storage of a linked hub is changed on that hub".into(),
        ));
    }
    let name = check_name(&e.name)?;
    let mut spec = e.spec.validated()?;
    if spec.kind() != old.kind() {
        return Err(HubError::BadRequest(
            "the kind of storage cannot change; add new storage instead".into(),
        ));
    }
    let uses = Uses::checked(
        Some(e.uses.unwrap_or(Uses {
            from: d.use_from && spec.can_be_source(),
            store: d.use_store,
        })),
        &spec,
    )?;
    let typed = e.secret.as_deref().unwrap_or_default();
    let new_secret = if typed.trim().is_empty() {
        None
    } else {
        Some(spec.check_secret(typed)?)
    };
    if let (
        Spec::Sftp {
            host,
            port,
            host_key,
            host_key_confirmed,
            host_key_fingerprint,
            public_key,
            ..
        },
        Spec::Sftp {
            host: old_host,
            port: old_port,
            host_key: old_key,
            host_key_confirmed: old_confirmed,
            host_key_fingerprint: old_fp,
            public_key: old_pk,
            ..
        },
    ) = (&mut spec, &old)
    {
        // A pasted key replaces the generated one (its public half is the
        // admin's to know).
        *public_key = if new_secret.is_some() {
            String::new()
        } else {
            old_pk.clone()
        };
        if host == old_host && port == old_port {
            *host_key = old_key.clone();
            *host_key_fingerprint = old_fp.clone();
            *host_key_confirmed = *old_confirmed;
        } else {
            let (key, fp) = storage::scan_host_key(state, host, *port).await?;
            *host_key = key;
            *host_key_fingerprint = fp;
            *host_key_confirmed = false;
        }
    }
    if let Spec::LocalPath { path } = &spec {
        check_local_dir(state, path)?;
    }
    let loc = spec.location(id);
    let settings = serde_json::to_string(&spec).map_err(|e| HubError::Internal(e.into()))?;
    let previous = match &new_secret {
        Some(s) => {
            let previous = storage::load_secret(state, id).await?;
            storage::store_secret(state, id, s).await?;
            Some(previous)
        }
        None => None,
    };
    let (actor, ip, id2) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    let (old_name, old_loc, changed_secret) =
        (d.display(), d.location.clone(), new_secret.is_some());
    let res = state
        .write(move |tx| {
            let id = id2;
            if !uses.from {
                let readers = readers_of(tx.conn, &id)?;
                if !readers.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "backup jobs back up from it: {}; change them first",
                        readers.join(", ")
                    )));
                }
            }
            if !uses.store {
                if !store::repos_on_destination(tx.conn, &id)?.is_empty() {
                    return Err(HubError::Conflict(
                        "it holds backups, so it stays used to store them".into(),
                    ));
                }
                let writers = writers_of(tx.conn, &id)?;
                if !writers.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "schedules store backups on it: {}; change them first",
                        writers.join(", ")
                    )));
                }
            }
            let res = tx.conn.execute(
                "UPDATE destinations SET name = ?2, location = ?3, settings = ?4,
                        health = 'unknown', health_detail = NULL, use_from = ?5, use_store = ?6
                 WHERE id = ?1",
                rusqlite::params![id, name, loc, settings, uses.from, uses.store],
            );
            if let Err(rusqlite::Error::SqliteFailure(e, _)) = &res
                && e.code == rusqlite::ErrorCode::ConstraintViolation
            {
                return Err(HubError::Conflict(
                    "a destination with this name or location already exists".into(),
                ));
            }
            res?;
            catalog::record(
                tx.conn,
                &id,
                "changed",
                serde_json::json!({ "location": loc }),
            )?;
            tx.audit(
                &actor,
                "destination.updated",
                Some(&name),
                Some(&ip),
                serde_json::json!({
                    "id": id, "was": old_name, "location": loc, "location_was": old_loc,
                    "secret_changed": changed_secret,
                }),
            )?;
            catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)
        })
        .await;
    if res.is_err()
        && let Some(previous) = previous
    {
        // Put the old secret back: nothing changed.
        let _ = match previous {
            Some(s) => storage::store_secret(state, id, &s).await,
            None => {
                let name = storage::secret_name(id);
                state
                    .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
                    .await
            }
        };
    }
    res
}

/// Backup jobs and schedules that use a destination (to read from it or
/// to write to it), by name.
pub(crate) fn users_of(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut v = readers_of(c, id)?;
    v.extend(writers_of(c, id)?);
    v.sort();
    v.dedup();
    Ok(v)
}

/// Backup jobs that back up from a location.
fn readers_of(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare("SELECT name FROM sources WHERE storage_id = ?1 ORDER BY name")?;
    let rows = st.query_map([id], |r| r.get(0))?;
    rows.collect()
}

/// Schedules that store backups on a location (or fall back to it).
fn writers_of(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT name FROM schedules WHERE removed_at IS NULL AND (fallback_id = ?1
           OR EXISTS (SELECT 1 FROM json_each(targets, '$.destinations') WHERE value = ?1))
         ORDER BY name",
    )?;
    let rows = st.query_map([id], |r| r.get(0))?;
    rows.collect()
}

/// Only destinations without repositories can be removed; others are
/// disabled (their snapshots stay accounted for). Nothing may still use
/// one: backup jobs that read from it, schedules that write to it.
pub async fn delete(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if !d.is_online() {
                return Err(HubError::BadRequest(
                    "USB disks are retired, not deleted".into(),
                ));
            }
            if !store::repos_on_destination(tx.conn, &id)?.is_empty() {
                return Err(HubError::Conflict(format!(
                    "{} holds backups; disable it instead",
                    d.display()
                )));
            }
            let used = users_of(tx.conn, &id)?;
            if !used.is_empty() {
                return Err(HubError::Conflict(format!(
                    "still used by {}; change or remove those first",
                    used.join(", ")
                )));
            }
            tx.conn.execute(
                "DELETE FROM jobs WHERE destination_id = ?1 AND state IN ('failed', 'cancelled')",
                [&id],
            )?;
            tx.conn.execute(
                // Kept for the history of its jobs; its name and location
                // are freed so the same storage can be added again.
                "UPDATE destinations SET state = ?2, retired_at = ?3, enabled = 0,
                        name = name || ' (removed ' || id || ')',
                        location = location || ' (removed ' || id || ')'
                 WHERE id = ?1",
                rusqlite::params![id, DiskState::Retired.as_str(), util::now_str()],
            )?;
            tx.conn.execute(
                "DELETE FROM secrets WHERE name = ?1",
                [storage::secret_name(&id)],
            )?;
            tx.audit(
                &actor,
                "destination.deleted",
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "id": id }),
            )?;
            Ok(())
        })
        .await
}

/// After an admin releases a quarantined online destination it is
/// immediately available again (removable disks go back to the shelf).
pub fn after_release(c: &rusqlite::Connection, id: &str) -> HubResult<()> {
    if catalog::get(c, id)?.is_some_and(|d| d.is_online() && d.state == DiskState::OnShelf) {
        catalog::apply(c, id, DiskEvent::AttachedVerified)?;
    }
    Ok(())
}
