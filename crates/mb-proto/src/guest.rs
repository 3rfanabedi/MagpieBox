//! Virtual machines and containers on an agent's host (ADR-007 §1): what
//! the agent finds there (inventory), which of them a source backs up and
//! how, and how one is restored as a new guest.

use serde::{Deserialize, Serialize};

/// The platform a guest lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    /// Proxmox VE: `qm` VMs and `pct` containers, through `vzdump`.
    Proxmox,
    /// KVM/QEMU through libvirt (`virsh`).
    Libvirt,
    /// Incus containers and VMs.
    Incus,
    /// LXD (its `lxc` command).
    Lxd,
    /// XCP-ng / XenServer pools, agentless through XAPI ([`Remote`]).
    Xcpng,
    /// VirtualBox (each user's VMs on a Linux host).
    Virtualbox,
    /// Hyper-V: by the Windows agent on the host, or agentless over SSH
    /// with a key ([`Remote`]).
    Hyperv,
    /// VMware ESXi hosts and vCenter, agentless: over SSH to an ESXi host,
    /// or through the vSphere API (ESXi or vCenter) ([`Remote`]).
    Vmware,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Proxmox => "proxmox",
            Platform::Libvirt => "libvirt",
            Platform::Incus => "incus",
            Platform::Lxd => "lxd",
            Platform::Xcpng => "xcpng",
            Platform::Virtualbox => "virtualbox",
            Platform::Hyperv => "hyperv",
            Platform::Vmware => "vmware",
        }
    }

    /// Can be reached over the network with a stored login (a hypervisor
    /// connection) instead of on the agent's own host.
    pub fn is_remote(self) -> bool {
        matches!(self, Platform::Xcpng | Platform::Hyperv | Platform::Vmware)
    }

    /// Only through a connection (no agent runs on XCP-ng or ESXi hosts).
    pub fn only_remote(self) -> bool {
        matches!(self, Platform::Xcpng | Platform::Vmware)
    }

    pub const ALL: [Platform; 8] = [
        Platform::Proxmox,
        Platform::Libvirt,
        Platform::Incus,
        Platform::Lxd,
        Platform::Xcpng,
        Platform::Virtualbox,
        Platform::Hyperv,
        Platform::Vmware,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Platform::Proxmox => "Proxmox VE",
            Platform::Libvirt => "KVM / libvirt",
            Platform::Incus => "Incus",
            Platform::Lxd => "LXD",
            Platform::Xcpng => "XCP-ng",
            Platform::Virtualbox => "VirtualBox",
            Platform::Hyperv => "Hyper-V",
            Platform::Vmware => "VMware ESXi / vCenter",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestKind {
    Vm,
    Container,
}

/// How a running guest is backed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestMode {
    /// Keep it running; a storage or disk snapshot gives a consistent copy
    /// (with the guest agent's file-system freeze where there is one).
    #[default]
    Snapshot,
    /// Pause it briefly (Proxmox `suspend`).
    Suspend,
    /// Shut it down for the backup and start it again afterwards.
    Stop,
}

impl GuestMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GuestMode::Snapshot => "snapshot",
            GuestMode::Suspend => "suspend",
            GuestMode::Stop => "stop",
        }
    }
}

/// One guest the agent found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guest {
    pub platform: Platform,
    pub kind: GuestKind,
    /// Stable key on its platform: the VMID on Proxmox, the name on libvirt
    /// and Incus.
    pub id: String,
    pub name: String,
    /// `running`, `stopped`, `paused`, …
    pub state: String,
    /// Allocated disk size, when the platform says.
    #[serde(default)]
    pub disk_bytes: Option<u64>,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// The modes that work for this guest, best first.
    pub modes: Vec<GuestMode>,
    /// Anything the user should know (e.g. "no guest agent: crash-consistent").
    #[serde(default)]
    pub note: Option<String>,
}

/// A mounted file system the agent could back up as folders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    pub path: String,
    pub fs_type: String,
    pub device: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// `Task::Inventory` answer: everything on the host that can be backed up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Inventory {
    pub guests: Vec<Guest>,
    pub mounts: Vec<Mount>,
    /// Platforms that are installed but could not be listed, with why.
    #[serde(default)]
    pub problems: Vec<String>,
}

/// Which guests of one platform a source backs up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub platform: Platform,
    /// Every guest on the platform, also ones added later…
    #[serde(default)]
    pub all: bool,
    /// …or these ids,
    #[serde(default)]
    pub include: Vec<String>,
    /// …minus these.
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub mode: GuestMode,
    /// Remote platforms: the hypervisor connection (hub side) to reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypervisor_id: Option<String>,
}

/// A hypervisor the agent reaches over the network: the hub sends the
/// login with each task and never stores it on the agent.
///
/// XCP-ng (XAPI): `url` is `https://host`, `fingerprint` the SHA-256 of its
/// certificate (hex), `password` the account's password.
/// Hyper-V (SSH): `url` is `ssh://host[:port]`, `fingerprint` the host's
/// public key line (`ssh-ed25519 AAAA…`), `password` the OpenSSH private
/// key MagpieBox made for this connection.
/// VMware: `ssh://host[:port]` as for Hyper-V (an ESXi host's shell), or
/// `https://host` as for XCP-ng (the vSphere API of ESXi or vCenter).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    /// What is at the address (hubs before VMware support leave it out:
    /// then `ssh://` is Hyper-V and `https://` XCP-ng).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    pub url: String,
    /// Confirmed by the user when the connection was added.
    pub fingerprint: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("url", &self.url)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl Selection {
    pub fn picks(&self, g: &Guest) -> bool {
        g.platform == self.platform
            && (self.all || self.include.contains(&g.id))
            && !self.exclude.contains(&g.id)
    }

    /// The mode for `g`: the chosen one if it works there, else its best.
    pub fn mode_for(&self, g: &Guest) -> Option<GuestMode> {
        if g.modes.contains(&self.mode) {
            Some(self.mode)
        } else {
            g.modes.first().copied()
        }
    }
}

/// Snapshot tags of a guest backup.
pub const TAG_GUEST: &str = "mb-guest=";
pub const TAG_GUEST_NAME: &str = "mb-guest-name=";
pub const TAG_GUEST_KIND: &str = "mb-guest-kind=";

/// The guest a snapshot holds, from its tags: (platform, id, kind).
pub fn guest_of(tags: &[String]) -> Option<(Platform, String, GuestKind)> {
    let key = tags.iter().find_map(|t| t.strip_prefix(TAG_GUEST))?;
    let (p, id) = key.split_once(':')?;
    let platform = Platform::ALL.into_iter().find(|x| x.as_str() == p)?;
    let kind = match tags.iter().find_map(|t| t.strip_prefix(TAG_GUEST_KIND)) {
        Some("container") => GuestKind::Container,
        _ => GuestKind::Vm,
    };
    Some((platform, id.to_string(), kind))
}

/// `platform:id` in [`TAG_GUEST`].
pub fn guest_key(platform: Platform, id: &str) -> String {
    format!("{}:{id}", platform.as_str())
}

/// Restore a guest backup as a new guest on the agent's host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestRestore {
    pub platform: Platform,
    pub kind: GuestKind,
    /// The new VMID (Proxmox) or name (libvirt, Incus). Must not exist.
    pub new_id: String,
    /// Proxmox: target storage (empty: as in the backup).
    #[serde(default)]
    pub storage: String,
    /// Start the new guest when it is restored.
    #[serde(default)]
    pub start: bool,
    /// The snapshot's paths (filled in by the hub): the dump file of a
    /// stream backup, or the files of a libvirt guest.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Remote platforms: added by the hub when the job runs (never kept in
    /// the job's row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(id: &str, modes: Vec<GuestMode>) -> Guest {
        Guest {
            platform: Platform::Proxmox,
            kind: GuestKind::Vm,
            id: id.into(),
            name: format!("vm{id}"),
            state: "running".into(),
            disk_bytes: None,
            memory_bytes: None,
            modes,
            note: None,
        }
    }

    #[test]
    fn selection() {
        let all = Selection {
            platform: Platform::Proxmox,
            all: true,
            include: vec![],
            exclude: vec!["101".into()],
            mode: GuestMode::Stop,
            hypervisor_id: None,
        };
        assert!(all.picks(&g("100", vec![])));
        assert!(!all.picks(&g("101", vec![])));
        let some = Selection {
            all: false,
            include: vec!["101".into()],
            exclude: vec![],
            ..all.clone()
        };
        assert!(some.picks(&g("101", vec![])));
        assert!(!some.picks(&g("100", vec![])));
        let mut other = g("100", vec![]);
        other.platform = Platform::Incus;
        assert!(!all.picks(&other));
        // A mode the guest cannot do falls back to its best one.
        assert_eq!(
            all.mode_for(&g("1", vec![GuestMode::Snapshot, GuestMode::Stop])),
            Some(GuestMode::Stop)
        );
        assert_eq!(
            all.mode_for(&g("1", vec![GuestMode::Snapshot])),
            Some(GuestMode::Snapshot)
        );
    }
}
