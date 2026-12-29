//! A folder on a user's own USB disk (owner, 2026-12-29).
//!
//! Some people keep one external disk for their own files and want part of
//! it for backups. Instead of formatting it, MagpieBox can use one folder on
//! it: the disk keeps its filesystem (ext4, XFS, Btrfs, NTFS or exFAT), its
//! files and its label. The signed identity file goes into that folder, the
//! repositories below it (`<folder>/magpiebox/repos/`).
//!
//! Such a disk is mounted only while something uses it (a job, a restore,
//! a check of its repositories): read-only first, read-write only while a
//! job writes, and unmounted a while (`disks.user_disk_idle_secs`) after the last use, so it is safe to
//! unplug between jobs. MagpieBox never formats, erases, checks or repairs
//! its filesystem: that stays the owner's, with their own tools.

use std::{path::PathBuf, sync::Arc, time::Duration};

use mb_core::{
    auth::Permission,
    disk::{DiskEvent, DiskState},
    events::EventType,
};
use mb_disk::{BlockDevice, Filesystem, Partition};
use serde::{Deserialize, Serialize};

use super::{AttachStatus, Attached, catalog, identity_file, label, scan, signing_key};
use crate::{
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
};

/// How long a user's disk stays mounted after its last use (default 90 s).
fn idle(state: &AppState) -> Duration {
    Duration::from_secs(state.cfg.disks.user_disk_idle_secs)
}

/// How often a mounted user's disk is looked at to unmount it.
fn tick(state: &AppState) -> Duration {
    idle(state).clamp(Duration::from_secs(1), Duration::from_secs(30))
}

/// The folder a registered user's disk gives MagpieBox, and where it is.
#[derive(Debug, Clone, Serialize)]
pub struct FolderMount {
    /// The partition (`/dev/sdb1`).
    pub partition: String,
    pub filesystem: Filesystem,
    /// Below the partition's root, e.g. `Backups/MagpieBox`.
    pub path: String,
}

/// The partition of `dev` that holds the folder of a known folder disk.
pub(super) fn known_partition<'a, 'b>(
    dev: &'a BlockDevice,
    disks: &'b [catalog::Disk],
) -> Option<(&'a Partition, &'b catalog::Disk)> {
    dev.partitions.iter().find_map(|p| {
        let uuid = p.fs_uuid.as_deref()?;
        p.fs_type.as_deref().and_then(Filesystem::parse)?;
        let d = disks.iter().find(|d| {
            d.folder.is_some()
                && d.state.is_registered()
                && d.fs_uuid
                    .as_deref()
                    .is_some_and(|u| u.eq_ignore_ascii_case(uuid))
        })?;
        Some((p, d))
    })
}

/// What a mount failure means for people.
pub(super) fn friendly(fs: Filesystem, e: &mb_disk::DiskError) -> String {
    let m = e.to_string();
    let l = m.to_lowercase();
    if fs == Filesystem::Ntfs
        && (l.contains("dirty") || l.contains("hibernat") || l.contains("logfile"))
    {
        return "Windows did not close this disk cleanly (Fast Startup, hibernation or a plug-out \
                without \"Safely remove\"). Plug it into the Windows computer, run \"chkdsk /f\" on it \
                or shut Windows down fully (hold Shift while choosing Shut down), then plug it in here again."
            .into();
    }
    if l.contains("unknown filesystem type") || l.contains("no such device") {
        return format!(
            "this system cannot read {} disks (its kernel has no driver for them)",
            fs.title()
        );
    }
    format!("could not mount the disk: {m}")
}

/// Where a registered disk is mounted right now (its partition's root).
pub(crate) async fn mount_point(state: &AppState, disk_id: &str) -> Option<PathBuf> {
    state
        .disks
        .find_by_disk(disk_id)
        .await
        .and_then(|a| a.mount_dir)
}

/// Mount a user's disk if it is not (read-only), mark it used, and give
/// the folder MagpieBox uses on it.
pub(super) async fn open(
    state: &Arc<AppState>,
    a: &Attached,
    f: &FolderMount,
) -> HubResult<PathBuf> {
    let _g = state.disks.folder_lock.lock().await;
    let mut map = state.disks.attached.lock().await;
    let Some(entry) = map.get_mut(&a.device.name).filter(|e| e.key == a.key) else {
        return Err(HubError::Conflict("the disk is not plugged in".into()));
    };
    let dir = match &entry.mount_dir {
        Some(d) => d.clone(),
        None => {
            let disk_id = entry.status.disk_id().unwrap_or_default().to_string();
            let dir = state.disks.mount_root.join(&disk_id);
            // Not under the map's lock: mounting may take a while.
            drop(map);
            state
                .disks
                .backend
                .mount(&f.partition, &dir, f.filesystem, true)
                .await
                .map_err(|e| HubError::Conflict(friendly(f.filesystem, &e)))?;
            map = state.disks.attached.lock().await;
            match map.get_mut(&a.device.name).filter(|e| e.key == a.key) {
                Some(e) => {
                    e.mount_dir = Some(dir.clone());
                    tracing::info!(device = %a.device.devnode, "mounted a user's disk for MagpieBox");
                }
                None => {
                    drop(map);
                    let _ = state.disks.backend.unmount(&dir).await;
                    return Err(HubError::Conflict("the disk is not plugged in".into()));
                }
            }
            state.disks.folder_kick.notify_one();
            dir
        }
    };
    if let Some(e) = map.get_mut(&a.device.name) {
        e.used = std::time::Instant::now();
    }
    Ok(dir.join(&f.path))
}

/// Unmount the user's disks nobody used for a while. Returns whether one
/// is still mounted.
pub(crate) async fn unmount_idle(state: &Arc<AppState>) -> bool {
    let mut still = false;
    for a in state.disks.attached().await {
        let (Some(_), Some(dir), Some(id)) = (&a.folder, &a.mount_dir, a.status.disk_id()) else {
            continue;
        };
        let writing = state
            .disk_writers
            .lock()
            .await
            .get(id)
            .copied()
            .unwrap_or(0)
            > 0;
        if writing
            || a.used.elapsed() < idle(state)
            || super::ensure_not_busy(state, id).await.is_err()
        {
            still = true;
            continue;
        }
        let _g = state.disks.folder_lock.lock().await;
        // Used again while this pass looked at the others?
        let now = state
            .disks
            .attached
            .lock()
            .await
            .get(&a.device.name)
            .cloned();
        if now
            .as_ref()
            .is_none_or(|n| n.key != a.key || n.used != a.used || n.mount_dir.is_none())
        {
            still |= now.is_some_and(|n| n.mount_dir.is_some());
            continue;
        }
        // Not lazily: a program still reading the disk keeps it mounted.
        match state.disks.backend.unmount(dir).await {
            Ok(()) => {
                if let Some(e) = state.disks.attached.lock().await.get_mut(&a.device.name) {
                    e.mount_dir = None;
                }
                tracing::info!(device = %a.device.devnode, "unmounted a user's disk: safe to unplug");
            }
            Err(e) => {
                tracing::debug!(device = %a.device.devnode, error = %e, "user's disk still in use");
                still = true;
            }
        }
    }
    still
}

/// Unmounts user's disks after their last use; sleeps while none is mounted.
pub(crate) async fn idle_loop(state: Arc<AppState>) {
    loop {
        if unmount_idle(&state).await {
            tokio::time::sleep(tick(&state)).await;
        } else {
            state.disks.folder_kick.notified().await;
        }
    }
}

// ------------------------------------------------- choosing a folder

/// A partition of a disk with data, as the folder picker shows it.
#[derive(Debug, Serialize)]
pub struct PartitionView {
    pub fs_uuid: String,
    pub filesystem: Option<String>,
    /// "NTFS (Windows)".
    pub title: String,
    pub label: Option<String>,
    pub size_bytes: u64,
    /// Why MagpieBox cannot use a folder on it, if it cannot.
    pub unusable: Option<String>,
}

fn views(dev: &BlockDevice) -> Vec<PartitionView> {
    dev.partitions
        .iter()
        .filter_map(|p| {
            let fs_uuid = p.fs_uuid.clone()?;
            let fs = p.fs_type.as_deref().and_then(Filesystem::parse);
            let unusable = match (fs, p.fs_type.as_deref()) {
                (Some(_), _) => None,
                (None, Some(t)) => Some(format!(
                    "{t} is not supported: MagpieBox uses folders on ext4, XFS, Btrfs, NTFS and exFAT"
                )),
                (None, None) => Some("no filesystem".into()),
            };
            Some(PartitionView {
                fs_uuid,
                filesystem: p.fs_type.clone(),
                title: fs.map(Filesystem::title).map(str::to_string)
                    .or_else(|| p.fs_type.clone())
                    .unwrap_or_else(|| "unknown".into()),
                label: p.fs_label.clone(),
                size_bytes: p.size_bytes,
                unusable,
            })
        })
        .collect()
}

/// A plugged-in disk with data that is not MagpieBox's.
async fn foreign(state: &Arc<AppState>, disk_id: &str) -> HubResult<Attached> {
    let a = state
        .disks
        .find_by_disk(disk_id)
        .await
        .ok_or_else(|| HubError::Conflict("the disk is not plugged in".into()))?;
    match &a.status {
        AttachStatus::Foreign { .. } => Ok(a),
        s => Err(HubError::Conflict(format!(
            "a folder can only be chosen on a disk with data that MagpieBox does not use yet (status {})",
            s.name()
        ))),
    }
}

pub async fn partitions(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
) -> HubResult<Vec<PartitionView>> {
    caller.require(Permission::ManageDisks)?;
    // What the system reports; nothing is mounted. Any plugged-in disk (a
    // page that was open while it got its folder asks once more).
    let a = state
        .disks
        .find_by_disk(disk_id)
        .await
        .ok_or_else(|| HubError::Conflict("the disk is not plugged in".into()))?;
    Ok(views(&a.device))
}

#[derive(Debug, Deserialize)]
pub struct ListReq {
    pub fs_uuid: String,
    /// Below the partition's root; empty for the root.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct FolderList {
    pub path: String,
    /// False: no such folder yet (it is made when chosen).
    pub exists: bool,
    pub folders: Vec<String>,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

fn the_partition<'a>(a: &'a Attached, fs_uuid: &str) -> HubResult<(&'a Partition, Filesystem)> {
    let p = a
        .device
        .partitions
        .iter()
        .find(|p| {
            p.fs_uuid
                .as_deref()
                .is_some_and(|u| u.eq_ignore_ascii_case(fs_uuid))
        })
        .ok_or_else(|| HubError::BadRequest("no such partition on this disk".into()))?;
    let fs = p
        .fs_type
        .as_deref()
        .and_then(Filesystem::parse)
        .ok_or_else(|| {
            HubError::BadRequest(
                "MagpieBox uses folders on ext4, XFS, Btrfs, NTFS and exFAT only".into(),
            )
        })?;
    Ok((p, fs))
}

fn probe_dir(state: &AppState, a: &Attached) -> PathBuf {
    state
        .disks
        .mount_root
        .join(format!("probe-{}", a.key.replace('#', "-")))
}

/// The folders on a partition of a disk with data: mounted read-only for
/// the moment it takes to list them.
pub async fn list(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    req: ListReq,
) -> HubResult<FolderList> {
    caller.require(Permission::ManageDisks)?;
    let path = req.path.trim().trim_matches('/').to_string();
    if !path.is_empty() {
        mb_disk::real::check_rel(&path).map_err(|e| HubError::BadRequest(e.to_string()))?;
    }
    let _guard = state.disks.op.lock().await;
    let a = foreign(state, disk_id).await?;
    let (p, fs) = the_partition(&a, &req.fs_uuid)?;
    let backend = &state.disks.backend;
    let dir = probe_dir(state, &a);
    backend
        .mount(&p.devnode, &dir, fs, true)
        .await
        .map_err(|e| HubError::Conflict(friendly(fs, &e)))?;
    let r = async {
        let folders = backend.list_dirs(&dir.join(&path)).await;
        let space = backend.space(&dir).await;
        (folders, space)
    }
    .await;
    let _ = backend.unmount(&dir).await;
    let (folders, exists) = match r.0 {
        Ok(f) => (f, true),
        // A new folder: made when it is chosen.
        Err(e) if e.to_string().contains("os error 2") => (Vec::new(), false),
        Err(e) => return Err(HubError::BadRequest(format!("cannot open {path:?}: {e}"))),
    };
    let (free, total) = r.1.unwrap_or((0, 0));
    Ok(FolderList {
        path,
        exists,
        folders,
        free_bytes: free,
        total_bytes: total,
    })
}

#[derive(Debug, Deserialize)]
pub struct UseReq {
    pub fs_uuid: String,
    /// Made if it does not exist.
    pub folder: String,
}

/// Register a disk with data for one folder on it. Nothing on the disk is
/// changed but that folder (made if needed) and the two MagpieBox files in
/// it.
pub async fn use_folder(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    req: UseReq,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    if crate::upgrade::held() {
        return Err(HubError::Conflict(crate::upgrade::HELD_MESSAGE.into()));
    }
    let folder = req.folder.trim().trim_matches('/').to_string();
    mb_disk::real::check_rel(&folder).map_err(|e| HubError::BadRequest(e.to_string()))?;
    let _guard = state.disks.op.lock().await;
    let a = foreign(state, disk_id).await?;
    let (p, fs) = the_partition(&a, &req.fs_uuid)?;
    let (part, fs_uuid, fs_label) = (
        p.devnode.clone(),
        p.fs_uuid.clone().unwrap_or_default(),
        p.fs_label.clone(),
    );
    let id = disk_id.to_string();
    let disk = state
        .db
        .call(move |c| Ok(catalog::get(c, &id)?))
        .await?
        .ok_or(HubError::NotFound)?;
    if disk.state != DiskState::UnknownForeign {
        return Err(HubError::Conflict(format!(
            "state {} cannot be given a folder",
            disk.state.as_str()
        )));
    }
    if let Some(what) = super::checks::running_on(state, disk_id).await {
        return Err(HubError::Conflict(format!(
            "a {what} is running on this disk: wait for it to finish"
        )));
    }
    // Still the same device.
    let fresh = scan(state)
        .await
        .into_iter()
        .find(|d| d.name == a.device.name)
        .ok_or_else(|| HubError::Conflict("the disk is no longer attached".into()))?;
    if fresh.attachment_key() != a.key
        || fresh.serial != a.device.serial
        || fresh.size_bytes != a.device.size_bytes
    {
        return Err(HubError::Conflict(
            "the device changed since it was identified; re-plug it and try again".into(),
        ));
    }
    // Another registered disk with this filesystem (a clone of it)?
    let u = fs_uuid.clone();
    let id = disk_id.to_string();
    let twin = state
        .db
        .call(move |c| {
            Ok(catalog::list(c)?.into_iter().find(|d| {
                d.id != id
                    && d.state.is_registered()
                    && d.fs_uuid
                        .as_deref()
                        .is_some_and(|f| f.eq_ignore_ascii_case(&u))
            }))
        })
        .await?;
    if let Some(t) = twin {
        return Err(HubError::Conflict(format!(
            "{} already uses this filesystem (a copy of that disk?): MagpieBox cannot tell them apart",
            t.display()
        )));
    }
    let st = state.clone();
    let key = tokio::task::spawn_blocking(move || signing_key(&st))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))??;
    let (seq, name) = {
        let id = disk_id.to_string();
        state
            .db
            .call(move |c| {
                let d = catalog::get(c, &id)?.ok_or(HubError::NotFound)?;
                Ok(match (d.seq_number, d.name) {
                    (Some(s), Some(n)) => (s, n),
                    _ => catalog::allocate_name(c)?,
                })
            })
            .await?
    };

    let backend = state.disks.backend.clone();
    let dir = state.disks.mount_root.join(disk_id);
    backend
        .mount(&part, &dir, fs, false)
        .await
        .map_err(|e| HubError::Conflict(friendly(fs, &e)))?;
    let written: Result<(u64, u64), String> = async {
        backend.make_dirs(&dir, &folder).await.map_err(|e| e.to_string())?;
        let at = dir.join(&folder);
        if backend.read_file(&at, mb_disk::IDENTITY_FILE).await.map_err(|e| e.to_string())?.is_some() {
            return Err(format!(
                "{folder} already holds a MagpieBox disk ({}): pick another folder",
                mb_disk::IDENTITY_FILE
            ));
        }
        let payload = identity_file::Payload {
            disk_id: disk_id.to_string(),
            seq_number: seq,
            name: name.clone(),
            site_id: state.site_id.clone(),
            fs_uuid: fs_uuid.clone(),
            serial: fresh.serial.clone(),
            wwn: fresh.wwn.clone(),
            model: fresh.model.clone(),
            size_bytes: fresh.size_bytes,
            created_at: util::now_str(),
        };
        let bytes = identity_file::encode(&payload, &key).map_err(|e| e.to_string())?;
        backend.write_file(&at, mb_disk::IDENTITY_FILE, &bytes).await.map_err(|e| e.to_string())?;
        let export = serde_json::json!({
            "format": "magpiebox-catalog/1",
            "exported_at": util::now_str(),
            "site": { "id": state.site_id, "name": state.site_name() },
            "disk": payload,
            "folder": folder,
            "repositories": [],
            "restore": "Repositories in this folder are plain restic repositories under magpiebox/repos/. \
                        The Recovery Kit holds their passwords.",
        });
        backend
            .write_file(&at, mb_disk::CATALOG_FILE, &serde_json::to_vec_pretty(&export).unwrap_or_default())
            .await
            .map_err(|e| e.to_string())?;
        backend.space(&at).await.map_err(|e| e.to_string())
    }
    .await;
    let unmounted = backend.unmount(&dir).await;
    let (free, total) = written.map_err(HubError::Conflict)?;
    if let Err(e) = unmounted {
        tracing::warn!(error = %e, "could not unmount the user's disk after registering it");
    }

    let (id, actor, ip, n, f, fsys, u, lab) = (
        disk_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
        name.clone(),
        folder.clone(),
        fs,
        fs_uuid.clone(),
        fs_label.clone(),
    );
    let dev = fresh.clone();
    state
        .write(move |tx| {
            catalog::set_folder_registration(tx.conn, &id, seq, &n, fsys.as_str(), &u, lab.as_deref(), &f)?;
            catalog::apply(tx.conn, &id, DiskEvent::UseFolder)?;
            catalog::mark_registered(tx.conn, &id)?;
            catalog::touch_plugged(tx.conn, &id, Some(free), Some(total))?;
            let details = serde_json::json!({
                "name": n, "serial": dev.serial, "size_bytes": dev.size_bytes, "devnode": dev.devnode,
                "filesystem": fsys.as_str(), "folder": f,
            });
            catalog::record(tx.conn, &id, "folder_registered", details.clone())?;
            tx.audit(&actor, "disk.folder_registered", Some(&n), Some(&ip), details)?;
            tx.emit(
                NewEvent::new(
                    EventType::DiskRegistered,
                    format!("{n} registered"),
                    format!(
                        "{n} keeps its files: MagpieBox uses only the folder {f} ({} free). It is mounted only \
                         while a job uses it, so it is safe to unplug between jobs.",
                        label::human_size(free)
                    ),
                )
                .with_payload(serde_json::json!({ "disk_id": id })),
            )?;
            Ok(())
        })
        .await?;
    let mut entry = a.clone();
    entry.device = fresh;
    entry.status = AttachStatus::Ready {
        disk_id: disk_id.to_string(),
    };
    entry.mount_dir = None;
    entry.folder = Some(FolderMount {
        partition: part,
        filesystem: fs,
        path: folder,
    });
    state.disks.set(entry).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_picker_names_what_it_cannot_use() {
        let mut d = mb_disk::fake::user_usb_disk("sdx", "S1", 4_000_000_000, "ntfs", "AB12CD34");
        let mut p2 = d.partitions[0].clone();
        p2.fs_type = Some("vfat".into());
        p2.fs_uuid = Some("1234-ABCD".into());
        d.partitions.push(p2);
        let v = views(&d);
        assert_eq!(v[0].title, "NTFS (Windows)");
        assert!(v[0].unusable.is_none());
        assert!(
            v[1].unusable
                .as_deref()
                .unwrap()
                .contains("vfat is not supported")
        );
    }
}
