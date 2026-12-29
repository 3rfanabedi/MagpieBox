//! Disk library (plan Phase 2): detection, eligibility, identity, approval
//! and formatting, health, mounting and safe eject.
//!
//! Safety rules (plan B.9) enforced here:
//! * nothing is touched unless an admin allow-rule makes it eligible, and
//!   system/virtual/in-use devices never are;
//! * only partitions named `magpiebox` are ever mounted, read-only, to
//!   read the identity file; foreign data is mounted only when an admin
//!   lists its folders or gives MagpieBox one of them, and then only the
//!   partition of a registered folder disk, to read the identity in that
//!   folder ([`folder`]);
//! * formatting requires an admin, an unlocked vault (to sign the identity),
//!   the disk to still be the same device (re-scanned just before), typed
//!   serial and size, and for foreign disks a typed `ERASE`;
//! * every state change goes through the `mb_core::disk` state machine and
//!   is written to `disk_events` and the audit log.

pub mod catalog;
pub mod checks;
pub mod folder;
pub mod identity_file;
pub mod label;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use ed25519_dalek::{SigningKey, VerifyingKey};
use mb_core::{
    auth::Permission,
    disk::{DiskEvent, DiskState},
    eligibility::{self, AllowRule, Eligibility},
    events::EventType,
    identity::{self, IdentityFile, Known, Observed, Verdict},
};
use mb_disk::{Backend, BlockDevice, Filesystem, FormatOptions, smart};
use serde::Serialize;
use tokio::sync::{Mutex, Notify};

use crate::{
    audit::Actor,
    db,
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
    vault::Tier,
};

const SIGNING_KEY_SECRET: &str = "disk/signing-key";
const SIGNING_PUBKEY_SETTING: &str = "disk_signing_pubkey";
const RESCAN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AttachStatus {
    /// System, virtual or in-use device: never touched.
    Ignored {
        reason: String,
    },
    /// USB disk not covered by an allow rule.
    NotAllowed,
    New {
        disk_id: String,
    },
    Foreign {
        disk_id: String,
        reason: String,
    },
    Formatting {
        disk_id: String,
    },
    /// Registered disk, identity verified, mounted read-only.
    Ready {
        disk_id: String,
    },
    HardwareChanged {
        disk_id: String,
        detail: String,
    },
    Quarantined {
        disk_id: Option<String>,
        reason: String,
    },
    /// Unmounted and powered down; waiting to be unplugged.
    Ejected {
        disk_id: Option<String>,
    },
    Error {
        message: String,
    },
}

impl AttachStatus {
    pub fn disk_id(&self) -> Option<&str> {
        match self {
            AttachStatus::New { disk_id }
            | AttachStatus::Foreign { disk_id, .. }
            | AttachStatus::Formatting { disk_id }
            | AttachStatus::Ready { disk_id }
            | AttachStatus::HardwareChanged { disk_id, .. } => Some(disk_id),
            AttachStatus::Quarantined { disk_id, .. } | AttachStatus::Ejected { disk_id } => {
                disk_id.as_deref()
            }
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            AttachStatus::Ignored { .. } => "ignored",
            AttachStatus::NotAllowed => "not_allowed",
            AttachStatus::New { .. } => "new",
            AttachStatus::Foreign { .. } => "foreign",
            AttachStatus::Formatting { .. } => "formatting",
            AttachStatus::Ready { .. } => "ready",
            AttachStatus::HardwareChanged { .. } => "hardware_changed",
            AttachStatus::Quarantined { .. } => "quarantined",
            AttachStatus::Ejected { .. } => "ejected",
            AttachStatus::Error { .. } => "error",
        }
    }
}

/// A device that is plugged in right now.
#[derive(Debug, Clone, Serialize)]
pub struct Attached {
    pub key: String,
    pub device: BlockDevice,
    #[serde(flatten)]
    pub status: AttachStatus,
    /// Serialised as `mounted`: whether it is mounted right now.
    #[serde(rename = "mounted", serialize_with = "is_some")]
    pub mount_dir: Option<PathBuf>,
    /// A user's own disk: the folder MagpieBox uses on it. Mounted only
    /// while used ([`folder`]).
    pub folder: Option<folder::FolderMount>,
    /// Last used (a user's disk is unmounted a while after).
    #[serde(skip)]
    pub used: std::time::Instant,
    pub health: Option<String>,
    pub smart: Option<smart::SmartReport>,
    pub since: String,
    /// The device's probe fingerprint when it was last looked at.
    #[serde(skip)]
    pub probe: String,
    #[serde(skip)]
    pub checked: std::time::Instant,
}

fn is_some<S: serde::Serializer>(v: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bool(v.is_some())
}

#[derive(Debug)]
pub struct DiskManager {
    pub backend: Backend,
    pub mount_root: PathBuf,
    attached: Mutex<BTreeMap<String, Attached>>,
    /// Serialises reconcile passes and disk operations.
    pub(crate) op: Mutex<()>,
    pub kick: Notify,
    /// Disk tools running now, by disk id.
    pub(crate) checks: Mutex<std::collections::HashMap<String, checks::Running>>,
    /// Serialises mounting and unmounting users' disks.
    pub(crate) folder_lock: Mutex<()>,
    /// A user's disk was mounted: the idle unmounter wakes.
    pub(crate) folder_kick: Notify,
}

impl DiskManager {
    /// The disk helper, when the hub has no mount rights of its own.
    pub fn helper(&self) -> Option<&mb_disk::helper::Client> {
        match &self.backend {
            Backend::Helper(h) => Some(&h.client),
            _ => None,
        }
    }

    pub fn new(backend: Backend, mount_root: PathBuf) -> DiskManager {
        DiskManager {
            backend,
            mount_root,
            attached: Mutex::new(BTreeMap::new()),
            op: Mutex::new(()),
            kick: Notify::new(),
            checks: Mutex::default(),
            folder_lock: Mutex::new(()),
            folder_kick: Notify::new(),
        }
    }

    pub async fn attached(&self) -> Vec<Attached> {
        self.attached.lock().await.values().cloned().collect()
    }

    pub(crate) async fn find_by_disk(&self, disk_id: &str) -> Option<Attached> {
        self.attached
            .lock()
            .await
            .values()
            .find(|a| a.status.disk_id() == Some(disk_id))
            .cloned()
    }

    async fn set(&self, a: Attached) {
        self.attached.lock().await.insert(a.device.name.clone(), a);
    }

    /// Forget a device so the next pass identifies and mounts it again.
    pub(crate) async fn forget_attached(&self, name: &str) {
        self.attached.lock().await.remove(name);
    }
}

// ---------------------------------------------------------------- keys

fn trusted_keys(state: &AppState) -> Vec<VerifyingKey> {
    state
        .db
        .with_sync(|c| Ok(db::get_setting(c, SIGNING_PUBKEY_SETTING)?))
        .ok()
        .flatten()
        .and_then(|h| hex::decode(h).ok())
        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .and_then(|b| VerifyingKey::from_bytes(&b).ok())
        .into_iter()
        .collect()
}

/// The hub's disk-signing key (data tier: needs the vault unlocked).
fn signing_key(state: &AppState) -> HubResult<SigningKey> {
    if let Some(seed) = state.vault.get_secret(Tier::Data, SIGNING_KEY_SECRET)? {
        let seed: [u8; 32] = seed
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("stored disk-signing key is corrupt"))?;
        return Ok(SigningKey::from_bytes(&seed));
    }
    let seed = util::random_bytes::<32>();
    state
        .vault
        .put_secret(Tier::Data, SIGNING_KEY_SECRET, &seed)?;
    let key = SigningKey::from_bytes(&seed);
    let public = hex::encode(key.verifying_key().as_bytes());
    state
        .db
        .with_sync(|c| Ok(db::set_setting(c, SIGNING_PUBKEY_SETTING, &public)?))?;
    tracing::info!(key_id = %identity_file::key_id(&key.verifying_key()), "created disk-signing key");
    Ok(key)
}

// ---------------------------------------------------------------- loop

/// Clean up mounts left by a previous run, then watch for devices forever.
pub async fn run(state: Arc<AppState>) {
    tokio::spawn(folder::idle_loop(state.clone()));
    let mut changes = state.disks.backend.watch();
    let mut first = true;
    loop {
        if let Err(e) = reconcile(&state).await {
            tracing::error!(error = ?e, "disk reconcile failed");
        }
        if std::mem::take(&mut first) {
            crate::backup::resume_ready(&state).await;
        }
        tokio::select! {
            _ = changes.changed() => {}
            _ = state.disks.kick.notified() => {}
            _ = tokio::time::sleep(RESCAN) => {}
        }
    }
}

async fn scan(state: &Arc<AppState>) -> Vec<BlockDevice> {
    let backend = state.disks.backend.clone();
    tokio::task::spawn_blocking(move || backend.scan())
        .await
        .unwrap_or_default()
}

/// How often a device the hub could not read is tried again on its own.
const RETRY_ERROR: Duration = Duration::from_secs(5 * 60);

/// Whether a device that stays plugged in is looked at again. Never one
/// that is mounted, being formatted or held for a reason of its own; only
/// one MagpieBox does not use yet, and only when something changed, the
/// last read failed a while ago, or an admin asked (`force`).
fn look_again(a: &Attached, dev: &BlockDevice, rules: &[AllowRule], force: bool) -> bool {
    let changed = a.probe != dev.probe_fingerprint();
    match &a.status {
        AttachStatus::NotAllowed => {
            force || changed || eligibility::check(rules, &dev.facts()) == Eligibility::Eligible
        }
        AttachStatus::Error { .. } => force || changed || a.checked.elapsed() >= RETRY_ERROR,
        // A retired disk stays ignored: only a change of the device itself.
        AttachStatus::Ignored { .. } => changed || (force && !a.status_is_retired()),
        // Blank or foreign disks: their record (and its event) exists.
        AttachStatus::New { .. } | AttachStatus::Foreign { .. } => changed,
        _ => false,
    }
}

impl Attached {
    fn status_is_retired(&self) -> bool {
        matches!(&self.status, AttachStatus::Ignored { reason } if reason.ends_with(" is retired"))
    }
}

/// Compare what is plugged in with what we know; handle arrivals/removals.
pub async fn reconcile(state: &Arc<AppState>) -> HubResult<()> {
    reconcile_with(state, false).await
}

/// An admin's "check for new disks": have the system probe the USB disks
/// again, then look at every device MagpieBox does not use yet. Returns
/// why the probe could not run, if it could not (the pass still runs).
pub async fn rescan(state: &Arc<AppState>) -> HubResult<Option<String>> {
    let probe = match state.disks.backend.reprobe().await {
        Ok(()) => None,
        Err(e) => {
            tracing::warn!(error = %e, "could not re-probe USB disks");
            Some(e.to_string())
        }
    };
    reconcile_with(state, true).await?;
    Ok(probe)
}

async fn reconcile_with(state: &Arc<AppState>, force: bool) -> HubResult<()> {
    let _guard = state.disks.op.lock().await;
    let devices = scan(state).await;
    let current = state.disks.attached.lock().await.clone();

    for (name, a) in &current {
        let still = devices
            .iter()
            .any(|d| &d.name == name && d.attachment_key() == a.key);
        if !still {
            detach(state, a).await;
            state.disks.attached.lock().await.remove(name);
        }
    }
    let rules = state.db.call(|c| Ok(catalog::rules(c)?)).await?;
    let rules: Vec<AllowRule> = rules.into_iter().map(|r| r.rule).collect();
    for dev in devices {
        let existing = state.disks.attached.lock().await.get(&dev.name).cloned();
        let recheck = existing
            .as_ref()
            .is_some_and(|a| look_again(a, &dev, &rules, force));
        if let (true, Some(a)) = (recheck, &existing) {
            tracing::info!(device = %dev.devnode, was = a.status.name(), "looking at the disk again");
        }
        if existing.is_none() || recheck {
            let a = attach(state, dev, &rules).await;
            let ready = match &a.status {
                AttachStatus::Ready { disk_id } => Some(disk_id.clone()),
                _ => None,
            };
            let followed = a
                .status
                .disk_id()
                .map(|id| (id.to_string(), a.device.devnode.clone()));
            state.disks.set(a).await;
            // A check the helper still runs (the hub was restarted).
            if let Some((id, devnode)) = followed {
                checks::adopt(state, &id, &devnode).await;
            }
            if let Some(id) = ready {
                // Verify and prune at every plug-in (plan B.7.3, B.7.4).
                crate::backup::on_disk_ready(state, &id).await;
            }
        }
    }
    Ok(())
}

fn new_attached(dev: BlockDevice, status: AttachStatus) -> Attached {
    let dev_probe = dev.probe_fingerprint();
    Attached {
        key: dev.attachment_key(),
        device: dev,
        status,
        mount_dir: None,
        folder: None,
        used: std::time::Instant::now(),
        health: None,
        smart: None,
        since: util::now_str(),
        probe: dev_probe,
        checked: std::time::Instant::now(),
    }
}

async fn emit(
    state: &Arc<AppState>,
    ev: NewEvent,
    disk: Option<(String, &'static str, serde_json::Value)>,
) {
    let res = state
        .write(move |tx| {
            if let Some((id, kind, json)) = &disk {
                catalog::record(tx.conn, id, kind, json.clone())?;
            }
            tx.emit(ev)?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record disk event");
    }
}

fn describe(dev: &BlockDevice) -> String {
    format!(
        "{} ({}, serial {})",
        dev.model.as_deref().unwrap_or("disk"),
        label::human_size(dev.size_bytes),
        dev.serial.as_deref().unwrap_or("unknown")
    )
}

async fn attach(state: &Arc<AppState>, dev: BlockDevice, rules: &[AllowRule]) -> Attached {
    match eligibility::check(rules, &dev.facts()) {
        Eligibility::Never { reason } => {
            return new_attached(
                dev,
                AttachStatus::Ignored {
                    reason: reason.into(),
                },
            );
        }
        Eligibility::NotAllowed => {
            let body = format!(
                "{} was plugged in on USB port {} but no allow rule covers it. An admin can allow \
                 this port, this enclosure model or any USB disk on the Disks page.",
                describe(&dev),
                dev.usb_port.as_deref().unwrap_or("?")
            );
            emit(
                state,
                NewEvent::new(EventType::DiskNotEligible, "Disk not allowed yet", body).with_payload(
                    serde_json::json!({ "devnode": dev.devnode, "usb_port": dev.usb_port,
                                        "usb_vendor_id": dev.usb_vendor_id, "usb_product_id": dev.usb_product_id }),
                ),
                None,
            )
            .await;
            return new_attached(dev, AttachStatus::NotAllowed);
        }
        Eligibility::Eligible => {}
    }
    match identify(state, &dev).await {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(device = %dev.devnode, error = %e, "disk identification failed");
            new_attached(
                dev,
                AttachStatus::Error {
                    message: e.to_string(),
                },
            )
        }
    }
}

async fn read_smart(
    state: &Arc<AppState>,
    dev: &BlockDevice,
    preferred: Option<String>,
) -> Option<smart::SmartReport> {
    match state
        .disks
        .backend
        .smart(&dev.devnode, preferred.as_deref())
        .await
    {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::warn!(device = %dev.devnode, error = %e, "SMART not available");
            None
        }
    }
}

async fn identify(state: &Arc<AppState>, dev: &BlockDevice) -> HubResult<Attached> {
    let backend = &state.disks.backend;
    let disks = state.db.call(|c| Ok(catalog::list(c)?)).await?;
    let known: Vec<Known> = disks
        .iter()
        .filter(|d| d.state.is_registered())
        .filter_map(|d| {
            Some(Known {
                disk_id: d.id.clone(),
                hardware: identity::Hardware {
                    serial: d.serial.clone(),
                    wwn: d.wwn.clone(),
                    model: d.model.clone(),
                    size_bytes: d.size_bytes,
                },
                fs_uuid: d.fs_uuid.clone()?,
                unreliable_serial: d.unreliable_serial,
            })
        })
        .collect();

    // Only our own partition is ever mounted, read-only, to read the
    // identity; on a user's disk, only the partition with the folder a
    // registered disk uses (its identity is in that folder).
    let mut probe_dir = None;
    let mut probe_space = None;
    let mut identity = IdentityFile::Absent;
    let mut decoded_id = None;
    let user_part = match dev.magpiebox_partition() {
        Some(_) => None,
        None => folder::known_partition(dev, &disks)
            .map(|(p, d)| (p.clone(), d.folder.clone().unwrap_or_default())),
    };
    let probe_part = dev
        .magpiebox_partition()
        .map(|p| (p.clone(), None))
        .or_else(|| user_part.clone().map(|(p, f)| (p, Some(f))));
    if let Some((p, sub)) = &probe_part {
        let fs = p
            .fs_type
            .as_deref()
            .and_then(Filesystem::parse)
            .unwrap_or(Filesystem::Ext4);
        let dir = state
            .disks
            .mount_root
            .join(format!("probe-{}", dev.attachment_key().replace('#', "-")));
        match backend.mount(&p.devnode, &dir, fs, true).await {
            Ok(()) => {
                probe_dir = Some(dir.clone());
                let at = match sub {
                    Some(f) => dir.join(f),
                    None => dir.clone(),
                };
                if sub.is_some() {
                    probe_space = backend.space(&at).await.ok();
                }
                let bytes = backend.read_file(&at, mb_disk::IDENTITY_FILE).await?;
                let st = state.clone();
                let keys = tokio::task::spawn_blocking(move || trusted_keys(&st))
                    .await
                    .unwrap_or_default();
                identity = match bytes {
                    None => IdentityFile::Invalid,
                    Some(b) => match identity_file::decode(&b, &keys) {
                        identity_file::Decoded::Valid(payload) => {
                            decoded_id = Some(payload.disk_id.clone());
                            IdentityFile::Valid {
                                disk_id: payload.disk_id,
                                fs_uuid: payload.fs_uuid,
                            }
                        }
                        identity_file::Decoded::UnknownSigner { disk_id } => {
                            IdentityFile::UnknownSigner {
                                disk_id: disk_id.unwrap_or_else(|| "?".into()),
                            }
                        }
                        identity_file::Decoded::Invalid(_) => IdentityFile::Invalid,
                    },
                };
            }
            Err(e) if sub.is_some() => {
                // A user's disk Windows left unclean, say: not a forgery.
                let reason = folder::friendly(fs, &e);
                tracing::warn!(device = %dev.devnode, error = %e, "could not mount a user's disk");
                return Ok(new_attached(
                    dev.clone(),
                    AttachStatus::Error { message: reason },
                ));
            }
            Err(e) => {
                tracing::warn!(device = %dev.devnode, error = %e, "could not mount MagpieBox partition");
                identity = IdentityFile::Invalid;
            }
        }
    }
    let clone_attached = match &decoded_id {
        Some(id) => state.disks.find_by_disk(id).await.is_some(),
        None => false,
    };
    let observed = Observed {
        hardware: dev.hardware(),
        fs_uuid: probe_part.as_ref().and_then(|(p, _)| p.fs_uuid.clone()),
        identity,
        has_signatures: dev.has_signatures(),
    };
    let mut verdict = identity::decide(&observed, &known, clone_attached);
    if let (Verdict::Quarantine { reason, .. }, Some((_, f))) = (&mut verdict, &user_part)
        && observed.identity == IdentityFile::Invalid
    {
        *reason = format!(
            "the MagpieBox folder {f} on this disk is gone or its identity file is missing or damaged"
        );
    }
    let release_probe = |dir: Option<PathBuf>| async move {
        if let Some(d) = dir {
            let _ = state.disks.backend.unmount(&d).await;
        }
    };

    match verdict {
        Verdict::New | Verdict::Foreign { .. } => {
            release_probe(probe_dir).await;
            let (st, reason) = match &verdict {
                Verdict::Foreign { reason } => (DiskState::UnknownForeign, Some(reason.clone())),
                _ => (DiskState::New, None),
            };
            let smart = read_smart(state, dev, None).await;
            let health = smart.as_ref().map(smart::evaluate);
            let (site, d, r, h, sm) = (
                state.site_id.clone(),
                dev.clone(),
                reason.clone(),
                health.clone(),
                smart.clone(),
            );
            let disk = state
                .write(move |tx| {
                    let disk = catalog::upsert_candidate(tx.conn, &site, &d, st, r.as_deref())?;
                    if let Some(h) = &h {
                        catalog::set_health(tx.conn, &disk.id, h.as_str(), health_detail(h).as_deref(),
                                            sm.as_ref().map(|s| s.device_type.as_str()))?;
                        // The first SMART reading, for disk ageing (Phase 8).
                        if sm.is_some() {
                            catalog::record(tx.conn, &disk.id, "smart", serde_json::to_value(&sm).unwrap_or_default())?;
                        }
                    }
                    let (t, title, body) = match st {
                        DiskState::New => (
                            EventType::DiskDetectedNew,
                            "New blank disk detected",
                            format!("{} is blank. Approve it on the Disks page to register it as a backup disk.", describe(&d)),
                        ),
                        _ => (
                            EventType::DiskDetectedForeign,
                            "Disk with existing data detected",
                            format!(
                                "{} {}. MagpieBox will not touch it unless an admin approves erasing it.",
                                describe(&d),
                                r.as_deref().unwrap_or("is not a MagpieBox disk")
                            ),
                        ),
                    };
                    tx.emit(NewEvent::new(t, title, body).with_payload(serde_json::json!({ "disk_id": disk.id })))?;
                    Ok(disk)
                })
                .await?;
            let status = match reason {
                Some(reason) => AttachStatus::Foreign {
                    disk_id: disk.id,
                    reason,
                },
                None => AttachStatus::New { disk_id: disk.id },
            };
            let mut a = new_attached(dev.clone(), status);
            a.health = health.map(|h| h.as_str().to_string());
            a.smart = smart;
            Ok(a)
        }
        Verdict::Quarantine { disk_id, reason } => {
            release_probe(probe_dir).await;
            let (id, r, d) = (disk_id.clone(), reason.clone(), dev.clone());
            state
                .write(move |tx| {
                    if let Some(id) = &id
                        && catalog::get(tx.conn, id)?
                            .is_some_and(|k| k.state != DiskState::Quarantine)
                    {
                        let _ = catalog::apply(tx.conn, id, DiskEvent::Quarantine);
                        catalog::record(
                            tx.conn,
                            id,
                            "quarantine",
                            serde_json::json!({ "reason": r }),
                        )?;
                    }
                    tx.emit(
                        NewEvent::new(
                            EventType::DiskQuarantined,
                            "Disk quarantined",
                            format!("{}: {r}. Nothing will be written to it.", describe(&d)),
                        )
                        .with_payload(serde_json::json!({ "disk_id": id })),
                    )?;
                    Ok(())
                })
                .await?;
            Ok(new_attached(
                dev.clone(),
                AttachStatus::Quarantined { disk_id, reason },
            ))
        }
        verdict @ (Verdict::Recognized { .. } | Verdict::HardwareChanged { .. }) => {
            let (disk_id, changed) = match verdict {
                Verdict::Recognized { disk_id } => (disk_id, None),
                Verdict::HardwareChanged { disk_id, detail } => (disk_id, Some(detail)),
                _ => unreachable!("matched above"),
            };
            // Move the read-only mount to its permanent place.
            release_probe(probe_dir).await;
            let disk = disks
                .iter()
                .find(|d| d.id == disk_id)
                .cloned()
                .ok_or(HubError::NotFound)?;
            let part = probe_part
                .as_ref()
                .map(|(p, _)| p.clone())
                .ok_or(HubError::NotFound)?;
            let user_folder = user_part.as_ref().map(|(_, f)| f.clone());
            let fs = part
                .fs_type
                .as_deref()
                .and_then(Filesystem::parse)
                .unwrap_or(Filesystem::Ext4);
            let dir = state.disks.mount_root.join(&disk_id);
            let mut status;
            let mut mount_dir = None;
            match disk.state {
                DiskState::Retired => {
                    status = AttachStatus::Ignored {
                        reason: format!("{} is retired", disk.display()),
                    };
                }
                DiskState::Quarantine => {
                    status = AttachStatus::Quarantined {
                        disk_id: Some(disk_id.clone()),
                        reason: "the disk is quarantined; an admin must release it".into(),
                    };
                }
                _ => {
                    // A user's disk stays unmounted until a job uses it.
                    if user_folder.is_none() {
                        backend.mount(&part.devnode, &dir, fs, true).await?;
                        mount_dir = Some(dir.clone());
                    }
                    status = match &changed {
                        Some(detail) => AttachStatus::HardwareChanged {
                            disk_id: disk_id.clone(),
                            detail: detail.clone(),
                        },
                        None => AttachStatus::Ready {
                            disk_id: disk_id.clone(),
                        },
                    };
                }
            }
            let space = match &mount_dir {
                Some(d) => backend.space(d).await.ok(),
                None => probe_space,
            };
            let smart = read_smart(state, dev, disk.smart_device_type.clone()).await;
            // What an admin accepted follows counts that went down (a
            // pending sector rewritten), so the same trouble warns again.
            let accepted = match (&disk.smart_accepted, &smart) {
                (Some(a), Some(r)) => Some(a.follow(r)),
                (a, _) => a.clone(),
            };
            let accepted_changed = accepted != disk.smart_accepted;
            let health = smart
                .as_ref()
                .map(|r| smart::evaluate_accepting(r, accepted.as_ref()));
            let failing = matches!(health, Some(smart::Health::Failing { .. }));
            let (id, h, sm, ch, st_name) = (
                disk_id.clone(),
                health.clone(),
                smart.clone(),
                changed.clone(),
                status.name(),
            );
            let name = disk.display();
            let user_disk = user_folder.is_some();
            state
                .write(move |tx| {
                    let mut current = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?.state;
                    if current == DiskState::Lost {
                        current = catalog::apply(tx.conn, &id, DiskEvent::Found)?;
                    }
                    if st_name == "ready" && matches!(current, DiskState::OnShelf | DiskState::Requested) {
                        catalog::apply(tx.conn, &id, DiskEvent::AttachedVerified)?;
                    }
                    catalog::touch_plugged(tx.conn, &id, space.map(|s| s.0), space.map(|s| s.1))?;
                    if accepted_changed {
                        let keep = accepted.as_ref().filter(|a| !a.is_empty());
                        catalog::set_smart_accepted(tx.conn, &id, keep)?;
                    }
                    if let Some(h) = &h {
                        catalog::set_health(tx.conn, &id, h.as_str(), health_detail(h).as_deref(),
                                            sm.as_ref().map(|s| s.device_type.as_str()))?;
                        catalog::record(tx.conn, &id, "smart", serde_json::to_value(&sm).unwrap_or_default())?;
                    }
                    let free = space.map(|s| format!(", {} free", label::human_size(s.0))).unwrap_or_default();
                    match &ch {
                        Some(detail) => tx.emit(NewEvent::new(
                            EventType::DiskHardwareChanged,
                            format!("{name}: hardware changed"),
                            format!("{name} was recognised by its identity file, but {detail}. It is mounted read-only \
                                     until an admin confirms the change (for example a new enclosure)."),
                        ).with_payload(serde_json::json!({ "disk_id": id })))?,
                        None if st_name == "ready" && user_disk => tx.emit(NewEvent::new(
                            EventType::DiskPluggedIn,
                            format!("{name} plugged in"),
                            format!("{name} was recognised{free}. MagpieBox mounts it only while a job uses it."),
                        ).with_payload(serde_json::json!({ "disk_id": id })))?,
                        None if st_name == "ready" => tx.emit(NewEvent::new(
                            EventType::DiskPluggedIn,
                            format!("{name} plugged in"),
                            format!("{name} was recognised and mounted read-only{free}."),
                        ).with_payload(serde_json::json!({ "disk_id": id })))?,
                        None => {}
                    }
                    match &h {
                        Some(smart::Health::Warning { reasons }) => tx.emit(NewEvent::new(
                            EventType::DiskSmartWarning,
                            format!("{name}: SMART warning"),
                            format!("{name} reports {}.", reasons.join(", ")),
                        ).with_payload(serde_json::json!({ "disk_id": id })))?,
                        Some(smart::Health::Failing { reasons })
                            if catalog::apply(tx.conn, &id, DiskEvent::Quarantine).is_ok() =>
                        {
                            tx.emit(NewEvent::new(
                                EventType::DiskQuarantined,
                                format!("{name} quarantined: drive failing"),
                                format!("{name}: {}. Nothing will be written to it.", reasons.join(", ")),
                            ).with_payload(serde_json::json!({ "disk_id": id })))?;
                        }
                        _ => {}
                    }
                    Ok(())
                })
                .await?;
            if failing {
                status = AttachStatus::Quarantined {
                    disk_id: Some(disk_id),
                    reason: "SMART reports the drive is failing".into(),
                };
            }
            Ok(Attached {
                key: dev.attachment_key(),
                device: dev.clone(),
                status,
                mount_dir,
                folder: user_folder.map(|path| folder::FolderMount {
                    partition: part.devnode.clone(),
                    filesystem: fs,
                    path,
                }),
                used: std::time::Instant::now(),
                health: health.map(|h| h.as_str().to_string()),
                smart,
                since: util::now_str(),
                probe: dev.probe_fingerprint(),
                checked: std::time::Instant::now(),
            })
        }
    }
}

/// Read SMART again for a plugged-in disk and update its health.
pub(crate) async fn refresh_smart(state: &Arc<AppState>, disk_id: &str) {
    let Some(a) = state.disks.find_by_disk(disk_id).await else {
        return;
    };
    let id = disk_id.to_string();
    let Ok(Some(disk)) = state.db.call(move |c| Ok(catalog::get(c, &id)?)).await else {
        return;
    };
    let Some(r) = read_smart(state, &a.device, disk.smart_device_type.clone()).await else {
        return;
    };
    let h = smart::evaluate_accepting(&r, disk.smart_accepted.as_ref());
    let (id, hh, rr) = (disk_id.to_string(), h.clone(), r.clone());
    let res = state
        .write(move |tx| {
            catalog::set_health(
                tx.conn,
                &id,
                hh.as_str(),
                health_detail(&hh).as_deref(),
                Some(rr.device_type.as_str()),
            )?;
            catalog::record(
                tx.conn,
                &id,
                "smart",
                serde_json::to_value(&rr).unwrap_or_default(),
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record a SMART reading");
    }
    let mut att = state.disks.attached.lock().await;
    if let Some(x) = att.get_mut(&a.device.name) {
        x.health = Some(h.as_str().to_string());
        x.smart = Some(r);
    }
}

fn health_detail(h: &smart::Health) -> Option<String> {
    match h {
        smart::Health::Warning { reasons } | smart::Health::Failing { reasons } => {
            Some(reasons.join(", "))
        }
        smart::Health::Unknown { reason } => Some(reason.clone()),
        smart::Health::Ok => None,
    }
}

async fn detach(state: &Arc<AppState>, a: &Attached) {
    if let Some(dir) = &a.mount_dir {
        let _ = state.disks.backend.unmount(dir).await;
    }
    let Some(id) = a.status.disk_id().map(str::to_string) else {
        return;
    };
    let ejected = matches!(a.status, AttachStatus::Ejected { .. });
    // A user's disk that was not mounted was unplugged safely.
    let resting = a.folder.is_some() && a.mount_dir.is_none() && !ejected;
    let res = state
        .write(move |tx| {
            let Some(d) = catalog::get(tx.conn, &id)? else {
                return Ok(());
            };
            let was = d.state;
            catalog::record(
                tx.conn,
                &id,
                "unplugged",
                serde_json::json!({ "ejected": ejected }),
            )?;
            if resting && was == DiskState::Mounted {
                catalog::apply(tx.conn, &id, DiskEvent::EjectRequested)?;
                catalog::apply(tx.conn, &id, DiskEvent::Ejected)?;
            }
            if !ejected
                && !resting
                && matches!(
                    was,
                    DiskState::Mounted
                        | DiskState::Writing
                        | DiskState::Verifying
                        | DiskState::EjectPending
                )
            {
                catalog::apply(tx.conn, &id, DiskEvent::Unplugged)?;
                tx.emit(
                    NewEvent::new(
                        EventType::DiskUnplugged,
                        format!("{} removed without eject", d.display()),
                        format!(
                            "{} disappeared while it was {}. Use Eject before unplugging.",
                            d.display(),
                            was.as_str()
                        ),
                    )
                    .with_severity(mb_core::events::Severity::Warning)
                    .with_payload(serde_json::json!({ "disk_id": id })),
                )?;
            } else if was.is_registered() {
                tx.emit(
                    NewEvent::new(
                        EventType::DiskUnplugged,
                        format!("{} unplugged", d.display()),
                        format!("{} was unplugged.", d.display()),
                    )
                    .with_payload(serde_json::json!({ "disk_id": id })),
                )?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record unplug");
    }
}

/// On shutdown: unmount every disk we mounted (they are read-only unless a
/// write is running, so this is a clean, fast unmount).
pub async fn unmount_all(state: &Arc<AppState>) {
    let _guard = state.disks.op.lock().await;
    for a in state.disks.attached().await {
        if let Some(dir) = &a.mount_dir {
            match state.disks.backend.unmount(dir).await {
                Ok(()) => tracing::info!(device = %a.device.devnode, "unmounted on shutdown"),
                Err(e) => {
                    tracing::warn!(device = %a.device.devnode, error = %e, "could not unmount on shutdown")
                }
            }
        }
    }
}

// ------------------------------------------------- used by the backup engine

async fn ensure_not_busy(state: &Arc<AppState>, disk_id: &str) -> HubResult<()> {
    if let Some(what) = checks::running_on(state, disk_id).await {
        return Err(HubError::Conflict(format!(
            "a {what} is running on this disk; wait for it to finish or stop it (disk page, Tools)"
        )));
    }
    if crate::backup::disk_busy(state, disk_id).await? {
        return Err(HubError::Conflict(
            "a job is using this disk; wait for it to finish or cancel it".into(),
        ));
    }
    Ok(())
}

/// Mount point of a plugged-in registered disk. `writable`: only a disk
/// that is ready for writing (identity verified, not quarantined, hardware
/// unchanged); otherwise any mounted, non-quarantined registered disk.
pub(crate) async fn mounted(
    state: &Arc<AppState>,
    disk_id: &str,
    writable: bool,
) -> HubResult<PathBuf> {
    let a = state
        .disks
        .find_by_disk(disk_id)
        .await
        .ok_or_else(|| HubError::Conflict("the disk is not plugged in".into()))?;
    if writable && let Some(what) = checks::running_on(state, disk_id).await {
        return Err(HubError::Conflict(format!(
            "a {what} is running on the disk"
        )));
    }
    let ok = match a.status {
        AttachStatus::Ready { .. } => true,
        AttachStatus::HardwareChanged { .. } => !writable,
        _ => false,
    };
    match (&a.folder, &a.mount_dir, ok) {
        (Some(f), _, true) => folder::open(state, &a, f).await,
        (None, Some(dir), true) => Ok(dir.clone()),
        _ => Err(HubError::Conflict(format!(
            "the disk is {}, not ready{}",
            a.status.name().replace('_', " "),
            if writable { " for writing" } else { "" }
        ))),
    }
}

/// A job found damage (failed verification): quarantine the disk, unmount
/// it and tell everyone. Nothing is written to it afterwards.
pub(crate) async fn quarantine(state: &Arc<AppState>, disk_id: &str, reason: &str) {
    let _guard = state.disks.op.lock().await;
    if let Some(a) = state.disks.find_by_disk(disk_id).await {
        if let Some(dir) = &a.mount_dir
            && let Err(e) = state.disks.backend.unmount(dir).await
        {
            tracing::warn!(error = %e, "could not unmount quarantined disk");
        }
        let mut q = a.clone();
        q.mount_dir = None;
        q.status = AttachStatus::Quarantined {
            disk_id: Some(disk_id.to_string()),
            reason: reason.to_string(),
        };
        state.disks.set(q).await;
    }
    let (id, r) = (disk_id.to_string(), reason.to_string());
    let res = state
        .write(move |tx| {
            let Some(d) = catalog::get(tx.conn, &id)? else {
                return Ok(());
            };
            if d.state != DiskState::Quarantine {
                let _ = catalog::apply(tx.conn, &id, DiskEvent::Quarantine);
            }
            catalog::record(
                tx.conn,
                &id,
                "quarantine",
                serde_json::json!({ "reason": r }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::DiskQuarantined,
                    format!("{} quarantined", d.display()),
                    format!(
                        "{}: {r}. Nothing will be written to it until an admin releases it.",
                        d.display()
                    ),
                )
                .with_payload(serde_json::json!({ "disk_id": id })),
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::error!(error = ?e, "could not record quarantine");
    }
}

// ---------------------------------------------------------------- actions

#[derive(Debug, Clone)]
pub struct ApproveInput {
    pub serial_confirm: String,
    pub size_confirm: String,
    pub erase_confirm: String,
    pub filesystem: Filesystem,
}

/// The size typed back before formatting: the exact byte count, or the
/// size as shown ("5.00 TB"; also "5.0 TB", "5.00tb", "5,00 TB"). The
/// number must be the disk's size rounded to the digits typed, with at
/// least one decimal unless it is 100 or more in that unit ("500 GB"), so
/// a different disk of about the same size is still told apart.
pub(crate) fn size_matches(typed: &str, bytes: u64) -> bool {
    let t = typed.trim();
    if t == bytes.to_string() {
        return true;
    }
    let t = t.replace(',', ".");
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = (t[..split].trim(), t[split..].trim());
    let scale: u32 = match unit.to_ascii_lowercase().as_str() {
        "kb" => 1,
        "mb" => 2,
        "gb" => 3,
        "tb" => 4,
        _ => return false,
    };
    let (whole, frac) = num.split_once('.').unwrap_or((num, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || frac.len() > 2 {
        return false;
    }
    let Ok(typed_v) = num.parse::<f64>() else {
        return false;
    };
    let value = bytes as f64 / 1000f64.powi(scale as i32);
    if frac.is_empty() && value < 100.0 {
        return false;
    }
    let f = 10f64.powi(frac.len() as i32);
    ((value * f).round() - (typed_v * f).round()).abs() < 0.5
}

#[cfg(test)]
mod size_tests {
    use super::size_matches;

    #[test]
    fn the_size_can_be_typed_as_shown() {
        let five = 5_000_947_302_400; // 5.00 TB
        for ok in [
            "5.00 TB",
            "5.0 TB",
            "5.00tb",
            "5,00 TB",
            " 5.0  TB ",
            "5000947302400",
            "5000.9 GB",
        ] {
            assert!(size_matches(ok, five), "{ok}");
        }
        for bad in [
            "5 TB", "4.9 TB", "5.01 TB", "5.000 TB", "5.00 TiB", "5.00", "TB", "", "-5.00 TB",
            "5.0.0 TB",
        ] {
            assert!(!size_matches(bad, five), "{bad}");
        }
        // Whole numbers only where they still tell disks apart.
        assert!(size_matches("500 GB", 500_107_862_016));
        assert!(!size_matches("4 TB", 4_000_787_030_016));
        assert!(size_matches("4.00 TB", 4_000_787_030_016));
    }
}

/// Approve formatting of a plugged-in new or foreign disk. Returns at once;
/// formatting continues in the background and ends with `disk.registered`
/// or `disk.format_failed`.
pub async fn approve_format(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    input: ApproveInput,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    if crate::upgrade::held() {
        return Err(HubError::Conflict(crate::upgrade::HELD_MESSAGE.into()));
    }
    let _guard = state.disks.op.lock().await;
    let a = state.disks.find_by_disk(disk_id).await.ok_or_else(|| {
        HubError::Conflict(
            "the disk is not plugged in (or not ready); plug it in and wait for it to appear"
                .into(),
        )
    })?;
    let foreign = match &a.status {
        AttachStatus::New { .. } => false,
        AttachStatus::Foreign { .. } => true,
        _ => {
            return Err(HubError::Conflict(format!(
                "this disk cannot be formatted (status {})",
                a.status.name()
            )));
        }
    };
    let disk = {
        let id = disk_id.to_string();
        state
            .db
            .call(move |c| Ok(catalog::get(c, &id)?))
            .await?
            .ok_or(HubError::NotFound)?
    };
    if !disk.state.may_format() {
        return Err(HubError::Conflict(format!(
            "state {} cannot be formatted",
            disk.state.as_str()
        )));
    }
    if let Some(what) = checks::running_on(state, disk_id).await {
        return Err(HubError::Conflict(format!(
            "a {what} is running on this disk: wait for it to finish"
        )));
    }
    // Only a disk that passed its quick scan is formatted.
    {
        let (id, health, name) = (disk_id.to_string(), disk.health.clone(), disk.display());
        state
            .db
            .call(move |c| checks::may_format(c, &id, &health, &name))
            .await?;
    }
    // Typed confirmation (plan B.9.2).
    let expected_id = a
        .device
        .serial
        .clone()
        .or(a.device.wwn.clone())
        .unwrap_or_default();
    if expected_id.is_empty()
        || !input
            .serial_confirm
            .trim()
            .eq_ignore_ascii_case(&expected_id)
    {
        return Err(HubError::BadRequest(
            "the serial number you typed does not match the disk".into(),
        ));
    }
    if !size_matches(&input.size_confirm, a.device.size_bytes) {
        return Err(HubError::BadRequest(format!(
            "the size you typed does not match ({} or {} bytes)",
            label::human_size(a.device.size_bytes),
            a.device.size_bytes
        )));
    }
    if foreign && input.erase_confirm.trim() != "ERASE" {
        return Err(HubError::BadRequest(
            "this disk has data on it: type ERASE to confirm it may be destroyed".into(),
        ));
    }
    // Re-scan: still the same device, still eligible, still not in use.
    let rules: Vec<AllowRule> = state
        .db
        .call(|c| Ok(catalog::rules(c)?))
        .await?
        .into_iter()
        .map(|r| r.rule)
        .collect();
    let fresh = scan(state)
        .await
        .into_iter()
        .find(|d| d.name == a.device.name)
        .ok_or_else(|| HubError::Conflict("the disk is no longer attached".into()))?;
    if fresh.attachment_key() != a.key
        || fresh.serial != a.device.serial
        || fresh.wwn != a.device.wwn
        || fresh.size_bytes != a.device.size_bytes
    {
        return Err(HubError::Conflict(
            "the device changed since it was identified; re-plug it and try again".into(),
        ));
    }
    if eligibility::check(&rules, &fresh.facts()) != Eligibility::Eligible {
        return Err(HubError::Conflict(format!(
            "the device is not eligible any more{}",
            fresh
                .in_use_reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        )));
    }
    // Needs the vault: the identity file is signed with the hub's key.
    let st = state.clone();
    let key = tokio::task::spawn_blocking(move || signing_key(&st))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))??;

    let fs_uuid = uuid::Uuid::new_v4().to_string();
    let (id, actor, ip, fsys, uuid_s, dev) = (
        disk_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
        input.filesystem,
        fs_uuid.clone(),
        fresh.clone(),
    );
    let (seq, name) = state
        .write(move |tx| {
            let current = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            let (seq, name) = match (current.seq_number, current.name.clone()) {
                (Some(s), Some(n)) => (s, n),
                _ => catalog::allocate_name(tx.conn)?,
            };
            catalog::apply(tx.conn, &id, DiskEvent::ApproveFormat)?;
            catalog::set_registration(
                tx.conn,
                &id,
                &catalog::Registration {
                    seq,
                    name: &name,
                    filesystem: fsys.as_str(),
                    fs_uuid: &uuid_s,
                },
            )?;
            let details = serde_json::json!({
                "name": name, "serial": dev.serial, "wwn": dev.wwn, "size_bytes": dev.size_bytes,
                "devnode": dev.devnode, "erased_foreign_data": foreign, "filesystem": fsys.as_str(),
            });
            catalog::record(tx.conn, &id, "format_approved", details.clone())?;
            tx.audit(
                &actor,
                "disk.format_approved",
                Some(&name),
                Some(&ip),
                details,
            )?;
            Ok((seq, name))
        })
        .await?;
    let mut updated = a.clone();
    updated.status = AttachStatus::Formatting {
        disk_id: disk_id.to_string(),
    };
    state.disks.set(updated).await;

    let st = state.clone();
    let id = disk_id.to_string();
    tokio::spawn(async move {
        format_task(st, id, fresh, seq, name, fs_uuid, input.filesystem, key).await;
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn format_task(
    state: Arc<AppState>,
    disk_id: String,
    dev: BlockDevice,
    seq: i64,
    name: String,
    fs_uuid: String,
    fs: Filesystem,
    key: SigningKey,
) {
    let _guard = state.disks.op.lock().await;
    let backend = state.disks.backend.clone();
    let dir = state.disks.mount_root.join(&disk_id);
    let result: Result<(u64, u64), String> = async {
        let opts = FormatOptions { filesystem: fs, label: name.clone(), fs_uuid: fs_uuid.clone() };
        let part = backend.format(&dev.devnode, &opts).await.map_err(|e| e.to_string())?;
        backend.mount(&part, &dir, fs, false).await.map_err(|e| e.to_string())?;
        let payload = identity_file::Payload {
            disk_id: disk_id.clone(),
            seq_number: seq,
            name: name.clone(),
            site_id: state.site_id.clone(),
            fs_uuid: fs_uuid.clone(),
            serial: dev.serial.clone(),
            wwn: dev.wwn.clone(),
            model: dev.model.clone(),
            size_bytes: dev.size_bytes,
            created_at: util::now_str(),
        };
        let bytes = identity_file::encode(&payload, &key).map_err(|e| e.to_string())?;
        backend.write_file(&dir, mb_disk::IDENTITY_FILE, &bytes).await.map_err(|e| e.to_string())?;
        let catalog_export = serde_json::json!({
            "format": "magpiebox-catalog/1",
            "exported_at": util::now_str(),
            "site": { "id": state.site_id, "name": state.site_name() },
            "disk": payload,
            "repositories": [],
            "restore": "Repositories on this disk are plain restic repositories under magpiebox/repos/. \
                        The Recovery Kit holds their passwords.",
        });
        backend
            .write_file(&dir, mb_disk::CATALOG_FILE, &serde_json::to_vec_pretty(&catalog_export).unwrap_or_default())
            .await
            .map_err(|e| e.to_string())?;
        backend.remount(&dir, true).await.map_err(|e| e.to_string())?;
        backend.space(&dir).await.map_err(|e| e.to_string())
    }
    .await;

    let mut entry = state
        .disks
        .attached
        .lock()
        .await
        .get(&dev.name)
        .cloned()
        .unwrap_or_else(|| {
            new_attached(
                dev.clone(),
                AttachStatus::Formatting {
                    disk_id: disk_id.clone(),
                },
            )
        });
    match result {
        Ok((free, total)) => {
            let (id, n) = (disk_id.clone(), name.clone());
            let res = state
                .write(move |tx| {
                    catalog::apply(tx.conn, &id, DiskEvent::FormatSucceeded)?;
                    catalog::mark_registered(tx.conn, &id)?;
                    catalog::touch_plugged(tx.conn, &id, Some(free), Some(total))?;
                    catalog::record(tx.conn, &id, "registered", serde_json::json!({ "name": n }))?;
                    tx.audit(&Actor::System, "disk.registered", Some(&n), None, serde_json::json!({ "disk_id": id }))?;
                    tx.emit(NewEvent::new(
                        EventType::DiskRegistered,
                        format!("{n} registered"),
                        format!("The disk is formatted and registered as {n}. Print its label from the disk page, \
                                 then Eject it before unplugging."),
                    ).with_payload(serde_json::json!({ "disk_id": id })))?;
                    Ok(())
                })
                .await;
            if let Err(e) = res {
                tracing::error!(error = ?e, "could not record registration");
            }
            entry.status = AttachStatus::Ready {
                disk_id: disk_id.clone(),
            };
            entry.mount_dir = Some(dir);
            // Re-read the device: it now has a partition.
            if let Some(d) = scan(&state).await.into_iter().find(|d| d.name == dev.name) {
                entry.device = d;
            }
        }
        Err(message) => {
            tracing::error!(disk = %name, error = %message, "format failed");
            let _ = backend.unmount(&dir).await;
            let (id, n, m) = (disk_id.clone(), name.clone(), message.clone());
            let _ = state
                .write(move |tx| {
                    let _ = catalog::apply(tx.conn, &id, DiskEvent::FormatFailed);
                    catalog::record(tx.conn, &id, "format_failed", serde_json::json!({ "error": m }))?;
                    tx.audit(&Actor::System, "disk.format_failed", Some(&n), None, serde_json::json!({ "error": m }))?;
                    tx.emit(NewEvent::new(
                        EventType::DiskFormatFailed,
                        format!("Formatting {n} failed"),
                        format!("Formatting failed: {m}. The disk is treated as foreign until approved again."),
                    ).with_payload(serde_json::json!({ "disk_id": id })))?;
                    Ok(())
                })
                .await;
            entry.status = AttachStatus::Foreign {
                disk_id: disk_id.clone(),
                reason: format!("format failed: {message}"),
            };
            entry.mount_dir = None;
        }
    }
    state.disks.set(entry).await;
}

/// Unmount, power down and announce "safe to unplug".
pub async fn eject(state: &Arc<AppState>, caller: &Caller, disk_id: &str) -> HubResult<()> {
    caller.require(Permission::OperateDisks)?;
    eject_as(state, caller.actor.clone(), caller.ip.clone(), disk_id).await
}

/// Eject on behalf of `actor` (a user, or the system after a job whose
/// schedule says "eject after").
pub(crate) async fn eject_as(
    state: &Arc<AppState>,
    actor: Actor,
    ip: String,
    disk_id: &str,
) -> HubResult<()> {
    let _guard = state.disks.op.lock().await;
    let a = state
        .disks
        .find_by_disk(disk_id)
        .await
        .ok_or_else(|| HubError::Conflict("the disk is not plugged in".into()))?;
    if matches!(a.status, AttachStatus::Formatting { .. }) {
        return Err(HubError::Conflict("the disk is being formatted".into()));
    }
    ensure_not_busy(state, disk_id).await?;
    crate::peers::serve::release(state, disk_id).await?;
    let id = disk_id.to_string();
    let disk = state
        .db
        .call(move |c| catalog::get(c, &id).map_err(Into::into))
        .await?
        .ok_or(HubError::NotFound)?;
    let lifecycle = disk.state == DiskState::Mounted;
    let backend = &state.disks.backend;
    // Unmount first; the lifecycle only moves once the disk is really free.
    if let Some(dir) = &a.mount_dir
        && let Err(e) = backend.unmount(dir).await
    {
        return Err(HubError::Conflict(format!("could not unmount: {e}")));
    }
    let power = backend.power_off(&a.device.name).await;
    let (id, name) = (disk_id.to_string(), disk.display());
    let power_note = match &power {
        Ok(()) => "The drive was powered down.".to_string(),
        Err(e) => format!(
            "The drive could not be powered down ({e}); it is unmounted and safe to unplug."
        ),
    };
    state
        .write(move |tx| {
            if lifecycle {
                catalog::apply(tx.conn, &id, DiskEvent::EjectRequested)?;
                catalog::apply(tx.conn, &id, DiskEvent::Ejected)?;
            }
            catalog::record(tx.conn, &id, "ejected", serde_json::json!({}))?;
            tx.audit(
                &actor,
                "disk.ejected",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "disk_id": id }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::DiskEjectSafe,
                    format!("{name} is safe to unplug"),
                    format!("{name} is unmounted. {power_note}"),
                )
                .with_payload(serde_json::json!({ "disk_id": id })),
            )?;
            Ok(())
        })
        .await?;
    let mut updated = a;
    updated.status = AttachStatus::Ejected {
        disk_id: Some(disk_id.to_string()),
    };
    updated.mount_dir = None;
    state.disks.set(updated).await;
    Ok(())
}

/// Admin confirms that a recognised disk's hardware IDs changed legitimately.
pub async fn confirm_hardware(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let _guard = state.disks.op.lock().await;
    let a = state
        .disks
        .find_by_disk(disk_id)
        .await
        .ok_or(HubError::NotFound)?;
    let AttachStatus::HardwareChanged { detail, .. } = &a.status else {
        return Err(HubError::Conflict("nothing to confirm".into()));
    };
    let (id, dev, actor, ip, detail) = (
        disk_id.to_string(),
        a.device.clone(),
        caller.actor.clone(),
        caller.ip.clone(),
        detail.clone(),
    );
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            catalog::set_hardware(tx.conn, &id, &dev)?;
            if matches!(d.state, DiskState::OnShelf | DiskState::Requested) {
                catalog::apply(tx.conn, &id, DiskEvent::AttachedVerified)?;
            }
            let details =
                serde_json::json!({ "detail": detail, "serial": dev.serial, "wwn": dev.wwn });
            catalog::record(tx.conn, &id, "hardware_confirmed", details.clone())?;
            tx.audit(
                &actor,
                "disk.hardware_confirmed",
                Some(&d.display()),
                Some(&ip),
                details,
            )?;
            Ok(())
        })
        .await?;
    let mut updated = a;
    updated.status = AttachStatus::Ready {
        disk_id: disk_id.to_string(),
    };
    state.disks.set(updated).await;
    Ok(())
}

/// Release from quarantine, retire, mark lost/found.
pub async fn admin_transition(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    event: DiskEvent,
) -> HubResult<DiskState> {
    caller.require(Permission::ManageDisks)?;
    if !matches!(
        event,
        DiskEvent::Release | DiskEvent::Retire | DiskEvent::MarkLost | DiskEvent::Found
    ) {
        return Err(HubError::BadRequest("not an admin action".into()));
    }
    ensure_not_busy(state, disk_id).await?;
    if event == DiskEvent::Retire {
        // The bigger problem first: other hubs' backups on it.
        let id = disk_id.to_string();
        let held = state
            .db
            .call(move |c| {
                let name = catalog::get(c, &id)?
                    .map(|d| d.display())
                    .unwrap_or_default();
                Ok(crate::peers::keeping_backups(c, &id)?.map(|w| (name, w)))
            })
            .await?;
        if let Some((name, who)) = held {
            return Err(HubError::Conflict(format!(
                "linked hubs keep backups on {name}: {who}. Stop sharing it with them first (Sites page)"
            )));
        }
    }
    if event == DiskEvent::Retire
        && let Some(a) = state.disks.find_by_disk(disk_id).await
        && a.mount_dir.is_some()
    {
        return Err(HubError::Conflict(
            "eject the disk before retiring it".into(),
        ));
    }
    let (id, actor, ip) = (disk_id.to_string(), caller.actor.clone(), caller.ip.clone());
    let to = state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if event == DiskEvent::Retire
                && let Some(who) = crate::peers::keeping_backups(tx.conn, &id)?
            {
                return Err(HubError::Conflict(format!(
                    "linked hubs keep backups on {}: {who}. Stop sharing it with them first (Sites page)",
                    d.display()
                )));
            }
            let to = catalog::apply(tx.conn, &id, event)?;
            if event == DiskEvent::Release {
                crate::destinations::after_release(tx.conn, &id)?;
            }
            if event == DiskEvent::Retire {
                catalog::set_retired(tx.conn, &id)?;
            }
            tx.audit(
                &actor,
                &format!("disk.{}", format!("{event:?}").to_lowercase()),
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "from": d.state.as_str(), "to": to.as_str() }),
            )?;
            Ok(to)
        })
        .await?;
    // A released disk that is still plugged in is identified again.
    if event == DiskEvent::Release
        && let Some(a) = state.disks.find_by_disk(disk_id).await
    {
        state.disks.attached.lock().await.remove(&a.device.name);
        state.disks.kick.notify_one();
    }
    Ok(to)
}

/// Accept the disk's current SMART media error counts (`accept`), or stop
/// accepting them (`!accept`). The disk then warns only when a count grows
/// past what was accepted; heat and a failed self-assessment always warn.
pub async fn accept_smart(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    accept: bool,
) -> HubResult<catalog::Disk> {
    caller.require(Permission::ManageDisks)?;
    let (id, actor, ip) = (disk_id.to_string(), caller.actor.clone(), caller.ip.clone());
    let (disk, health) = state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if d.is_online() {
                return Err(HubError::BadRequest("only USB disks have SMART readings".into()));
            }
            let reading = catalog::latest_smart(tx.conn, &id)?;
            let accepted = if accept {
                let Some(r) = &reading else {
                    return Err(HubError::Conflict(format!(
                        "{} has no SMART reading yet: plug it in first",
                        d.display()
                    )));
                };
                if r.passed == Some(false) {
                    return Err(HubError::Conflict(format!(
                        "{}: the drive's own SMART self-assessment failed; that cannot be accepted",
                        d.display()
                    )));
                }
                let a = smart::Accepted {
                    at: Some(util::now_str()),
                    ..smart::Accepted::from_report(r)
                };
                if a.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "{} reports no media errors: there is nothing to accept",
                        d.display()
                    )));
                }
                Some(a)
            } else {
                None
            };
            catalog::set_smart_accepted(tx.conn, &id, accepted.as_ref())?;
            let health = reading
                .as_ref()
                .map(|r| smart::evaluate_accepting(r, accepted.as_ref()));
            if let Some(h) = &health {
                catalog::set_health(tx.conn, &id, h.as_str(), health_detail(h).as_deref(), None)?;
            }
            tx.audit(
                &actor,
                if accept { "disk.smart_accepted" } else { "disk.smart_accept_cleared" },
                Some(&d.display()),
                Some(&ip),
                serde_json::json!({ "accepted": accepted, "health": health.as_ref().map(|h| h.as_str()) }),
            )?;
            catalog::record(
                tx.conn,
                &id,
                if accept { "smart_accepted" } else { "smart_accept_cleared" },
                serde_json::to_value(&accepted).unwrap_or_default(),
            )?;
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            Ok((d, health))
        })
        .await?;
    // A disk that is plugged in shows the new verdict at once.
    if let Some(h) = health {
        let mut att = state.disks.attached.lock().await;
        for a in att.values_mut() {
            if a.status.disk_id() == Some(disk_id) {
                a.health = Some(h.as_str().to_string());
            }
        }
    }
    Ok(disk)
}

pub async fn add_rule(
    state: &Arc<AppState>,
    caller: &Caller,
    rule: AllowRule,
) -> HubResult<catalog::RuleRow> {
    caller.require(Permission::ManageDisks)?;
    if let AllowRule::UsbPort { port } = &rule
        && (port.is_empty() || port.len() > 200)
    {
        return Err(HubError::BadRequest("invalid port".into()));
    }
    if let AllowRule::UsbModel {
        vendor_id,
        product_id,
    } = &rule
    {
        let hex4 = |s: &str| s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit());
        if !hex4(vendor_id) || !hex4(product_id) {
            return Err(HubError::BadRequest(
                "vendor and product IDs are 4 hex digits".into(),
            ));
        }
    }
    let (actor, ip, r) = (caller.actor.clone(), caller.ip.clone(), rule.clone());
    let row = state
        .write(move |tx| {
            let row = catalog::add_rule(tx.conn, &r, &actor.name())?;
            tx.audit(
                &actor,
                "disk.allow_rule_added",
                None,
                Some(&ip),
                serde_json::to_value(&r).unwrap_or_default(),
            )?;
            Ok(row)
        })
        .await?;
    state.disks.kick.notify_one();
    Ok(row)
}

pub async fn delete_rule(state: &Arc<AppState>, caller: &Caller, rule_id: &str) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), rule_id.to_string());
    state
        .write(move |tx| {
            let r = catalog::delete_rule(tx.conn, &id)?;
            tx.audit(
                &actor,
                "disk.allow_rule_deleted",
                None,
                Some(&ip),
                serde_json::to_value(&r).unwrap_or_default(),
            )?;
            Ok(())
        })
        .await
}

/// What [`remove`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Removed {
    /// A disk that was never formatted here: plugged in again it is a
    /// new disk with a new record.
    Forgotten,
    /// A registered disk (lost or retired) without backups: retired and
    /// out of the inventory.
    Hidden,
}

/// Take a USB disk that is not plugged in out of the inventory (owner
/// 2026-12-25). Only one that was never formatted here, or a lost or
/// retired disk that holds no backups and that no schedule names; typed
/// confirmation `remove <name>`; audited.
pub async fn remove(
    state: &Arc<AppState>,
    caller: &Caller,
    disk_id: &str,
    confirm: &str,
) -> HubResult<Removed> {
    caller.require(Permission::ManageDisks)?;
    ensure_not_busy(state, disk_id).await?;
    if state.disks.find_by_disk(disk_id).await.is_some() {
        return Err(HubError::Conflict(
            "the disk is plugged in: unplug it first".into(),
        ));
    }
    let (id, actor, ip, confirm) = (
        disk_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
        confirm.trim().to_string(),
    );
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if d.is_online() {
                return Err(HubError::BadRequest(
                    "online storage is removed from its own page".into(),
                ));
            }
            if d.removed_at.is_some() {
                return Err(HubError::NotFound);
            }
            let name = d.display();
            let want = format!("remove {name}");
            if confirm != want {
                return Err(HubError::BadRequest(format!("type {want} to confirm")));
            }
            let details = serde_json::json!({
                "id": d.id, "serial": d.serial, "model": d.model,
                "size_bytes": d.size_bytes, "state": d.state.as_str(),
            });
            let never_registered = d.seq_number.is_none()
                && matches!(d.state, DiskState::New | DiskState::UnknownForeign);
            // Rows stay (disk events are append-only, audit entries refer
            // to them); lists and the matching of plugged-in disks leave
            // removed ones out.
            let how = if never_registered {
                Removed::Forgotten
            } else {
                if !matches!(d.state, DiskState::Lost | DiskState::Retired) {
                    return Err(HubError::Conflict(format!(
                        "{name} is {}: only lost or retired disks, and disks never formatted here, \
                         can be removed (retire it first)",
                        d.state.as_str().replace('_', " ")
                    )));
                }
                if !crate::backup::store::repos_on_destination(tx.conn, &id)?.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "{name} holds backups: it stays listed (retired) so they can still be found and restored"
                    )));
                }
                let used = crate::destinations::users_of(tx.conn, &id)?;
                if !used.is_empty() {
                    return Err(HubError::Conflict(format!(
                        "still named by {}; change those first",
                        used.join(", ")
                    )));
                }
                if d.state == DiskState::Lost {
                    catalog::apply(tx.conn, &id, DiskEvent::Retire)?;
                    catalog::set_retired(tx.conn, &id)?;
                }
                Removed::Hidden
            };
            tx.conn.execute(
                "UPDATE destinations SET removed_at = ?2, enabled = 0 WHERE id = ?1",
                rusqlite::params![id, util::now_str()],
            )?;
            catalog::record(tx.conn, &id, "removed", serde_json::json!({ "by": actor.name() }))?;
            tx.audit(&actor, "disk.removed", Some(&name), Some(&ip), details)?;
            Ok(how)
        })
        .await
}
