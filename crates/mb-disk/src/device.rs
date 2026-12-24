//! Block-device discovery from sysfs and the udev database.
//!
//! Only reads files: `/sys/class/block`, `/run/udev/data/b<maj>:<min>` and
//! `/proc/self/mountinfo`. Roots are parameters so tests can use fixtures.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

use mb_core::{eligibility::DeviceFacts, identity::Hardware};
use serde::Serialize;

/// Where to read system state from.
#[derive(Debug, Clone)]
pub struct Roots {
    pub sys_class_block: PathBuf,
    pub udev_data: PathBuf,
    pub mountinfo: PathBuf,
    pub swaps: PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Roots {
            sys_class_block: PathBuf::from("/sys/class/block"),
            udev_data: PathBuf::from("/run/udev/data"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            swaps: PathBuf::from("/proc/swaps"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Partition {
    pub name: String,
    pub devnode: String,
    pub majmin: String,
    pub size_bytes: u64,
    pub fs_type: Option<String>,
    pub fs_uuid: Option<String>,
    pub fs_label: Option<String>,
    /// GPT partition name (`magpiebox` for partitions we created).
    pub part_name: Option<String>,
    pub part_type: Option<String>,
}

/// A whole disk as the system sees it right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockDevice {
    pub name: String,
    pub devnode: String,
    pub majmin: String,
    /// Kernel disk sequence number: changes on every re-attach, so the
    /// same `sdb` after a replug is recognisably a new attachment.
    pub diskseq: Option<u64>,
    pub size_bytes: u64,
    pub read_only: bool,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub bus: Option<String>,
    pub usb: bool,
    pub usb_driver: Option<String>,
    pub usb_vendor_id: Option<String>,
    pub usb_product_id: Option<String>,
    pub usb_serial: Option<String>,
    /// Physical USB port, e.g. `pci-0000:02:1b.0-usb-0:1`.
    pub usb_port: Option<String>,
    pub id_path: Option<String>,
    pub part_table: Option<String>,
    /// Filesystem/volume signature on the whole disk (e.g. `LVM2_member`).
    pub whole_disk_fs: Option<String>,
    pub partitions: Vec<Partition>,
    pub virtual_or_optical: bool,
    pub in_use_by_system: bool,
    pub in_use_reason: Option<String>,
}

impl BlockDevice {
    pub fn hardware(&self) -> Hardware {
        Hardware {
            serial: self.serial.clone(),
            wwn: self.wwn.clone(),
            model: self.model.clone(),
            size_bytes: self.size_bytes,
        }
    }

    pub fn facts(&self) -> DeviceFacts {
        DeviceFacts {
            is_whole_disk: true,
            in_use_by_system: self.in_use_by_system,
            usb: self.usb,
            usb_port: self.usb_port.clone(),
            usb_vendor_id: self.usb_vendor_id.clone(),
            usb_product_id: self.usb_product_id.clone(),
            virtual_or_optical: self.virtual_or_optical,
        }
    }

    /// Any partition table, filesystem or volume signature.
    pub fn has_signatures(&self) -> bool {
        self.part_table.is_some() || self.whole_disk_fs.is_some() || !self.partitions.is_empty()
    }

    /// The partition MagpieBox created, if this looks like one of ours.
    pub fn magpiebox_partition(&self) -> Option<&Partition> {
        match self.partitions.as_slice() {
            [p] if p.part_name.as_deref() == Some(crate::PARTITION_NAME) => Some(p),
            _ => None,
        }
    }

    /// What the kernel and udev report that decides how the hub treats
    /// the disk. When it changes while the disk stays plugged in (a disk
    /// read before it was ready, a new probe), the hub looks again.
    pub fn probe_fingerprint(&self) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{}|{:?}|{:?}|{:?}|{:?}|{}|{}",
            self.size_bytes,
            self.read_only,
            self.model,
            self.serial,
            self.wwn,
            self.usb,
            self.usb_port,
            self.part_table,
            self.whole_disk_fs,
            self.partitions,
            self.virtual_or_optical,
            self.in_use_by_system
        )
    }

    /// A key that changes whenever the device is re-attached.
    pub fn attachment_key(&self) -> String {
        format!(
            "{}#{}",
            self.name,
            self.diskseq
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.majmin.clone())
        )
    }
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Parse a udev database file into `E:` properties.
pub fn parse_udev_db(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("E:"))
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn udev_props(roots: &Roots, majmin: &str) -> BTreeMap<String, String> {
    std::fs::read_to_string(roots.udev_data.join(format!("b{majmin}")))
        .map(|t| parse_udev_db(&t))
        .unwrap_or_default()
}

/// `pci-0000:02:1b.0-usb-0:1:1.0-scsi-0:0:0:0` → `pci-0000:02:1b.0-usb-0:1`.
/// Hub chains like `0:1.4:1.0` keep the chain (`usb-0:1.4`).
pub fn usb_port_from_id_path(id_path: &str) -> Option<String> {
    let (controller, rest) = id_path.split_once("-usb-")?;
    let first = rest.split('-').next()?;
    let mut parts = first.split(':');
    let bus = parts.next()?;
    let chain = parts.next()?;
    if chain.is_empty() {
        return None;
    }
    Some(format!("{controller}-usb-{bus}:{chain}"))
}

/// `major:minor` of every mounted filesystem.
pub fn mounted_majmins(mountinfo: &str) -> HashSet<String> {
    mountinfo
        .lines()
        .filter_map(|l| l.split_whitespace().nth(2))
        .map(str::to_string)
        .collect()
}

fn swap_devnodes(swaps: &str) -> HashSet<String> {
    swaps
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

fn is_virtual(name: &str, sys_path: &str) -> bool {
    const PREFIXES: [&str; 8] = ["loop", "dm-", "zram", "sr", "md", "nbd", "ram", "fd"];
    PREFIXES.iter().any(|p| name.starts_with(p)) || sys_path.contains("/devices/virtual/")
}

fn has_holders(dir: &Path) -> bool {
    std::fs::read_dir(dir.join("holders"))
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

/// Scan all whole disks.
pub fn scan(roots: &Roots) -> Vec<BlockDevice> {
    let mounted = std::fs::read_to_string(&roots.mountinfo)
        .map(|t| mounted_majmins(&t))
        .unwrap_or_default();
    let swaps = std::fs::read_to_string(&roots.swaps)
        .map(|t| swap_devnodes(&t))
        .unwrap_or_default();
    let Ok(entries) = std::fs::read_dir(&roots.sys_class_block) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let dir = roots.sys_class_block.join(&name);
        if dir.join("partition").exists() {
            continue;
        }
        let Some(majmin) = read_trim(&dir.join("dev")) else {
            continue;
        };
        let sys_path = std::fs::read_link(&dir)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let props = udev_props(roots, &majmin);
        let get = |k: &str| props.get(k).cloned().filter(|v| !v.is_empty());
        let sectors: u64 = read_trim(&dir.join("size"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut partitions = Vec::new();
        if let Ok(children) = std::fs::read_dir(&dir) {
            for c in children.flatten() {
                let cname = c.file_name().to_string_lossy().to_string();
                let cdir = dir.join(&cname);
                if !cdir.join("partition").exists() {
                    continue;
                }
                let Some(cmm) = read_trim(&cdir.join("dev")) else {
                    continue;
                };
                let p = udev_props(roots, &cmm);
                let pget = |k: &str| p.get(k).cloned().filter(|v| !v.is_empty());
                partitions.push(Partition {
                    devnode: format!("/dev/{cname}"),
                    size_bytes: read_trim(&cdir.join("size"))
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0)
                        * 512,
                    fs_type: pget("ID_FS_TYPE"),
                    fs_uuid: pget("ID_FS_UUID"),
                    fs_label: pget("ID_FS_LABEL"),
                    part_name: pget("ID_PART_ENTRY_NAME"),
                    part_type: pget("ID_PART_ENTRY_TYPE"),
                    name: cname,
                    majmin: cmm,
                });
            }
        }
        partitions.sort_by(|a, b| a.name.cmp(&b.name));

        let devnode = format!("/dev/{name}");
        let mut reasons = Vec::new();
        if mounted.contains(&majmin) || partitions.iter().any(|p| mounted.contains(&p.majmin)) {
            reasons.push("mounted");
        }
        if swaps.contains(&devnode) || partitions.iter().any(|p| swaps.contains(&p.devnode)) {
            reasons.push("swap");
        }
        if has_holders(&dir) || partitions.iter().any(|p| has_holders(&dir.join(&p.name))) {
            reasons.push("held by another device (LVM, RAID, crypt)");
        }
        let id_path = get("ID_PATH");
        let usb = get("ID_USB_DRIVER").is_some()
            || id_path.as_deref().is_some_and(|p| p.contains("-usb-"))
            || sys_path.contains("/usb");
        out.push(BlockDevice {
            diskseq: read_trim(&dir.join("diskseq")).and_then(|s| s.parse().ok()),
            size_bytes: sectors * 512,
            read_only: read_trim(&dir.join("ro")).as_deref() == Some("1"),
            model: get("ID_MODEL")
                .map(|m| m.replace('_', " "))
                .or_else(|| read_trim(&dir.join("device/model"))),
            serial: get("ID_SERIAL_SHORT"),
            wwn: get("ID_WWN"),
            bus: get("ID_BUS"),
            usb,
            usb_driver: get("ID_USB_DRIVER"),
            usb_vendor_id: get("ID_USB_VENDOR_ID").map(|s| s.to_ascii_lowercase()),
            usb_product_id: get("ID_USB_MODEL_ID").map(|s| s.to_ascii_lowercase()),
            usb_serial: get("ID_USB_SERIAL"),
            usb_port: id_path.as_deref().and_then(usb_port_from_id_path),
            id_path,
            part_table: get("ID_PART_TABLE_TYPE"),
            whole_disk_fs: get("ID_FS_TYPE"),
            partitions,
            virtual_or_optical: is_virtual(&name, &sys_path),
            in_use_by_system: !reasons.is_empty(),
            in_use_reason: (!reasons.is_empty()).then(|| reasons.join(", ")),
            devnode,
            name,
            majmin,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build a fake /sys/class/block + /run/udev/data tree.
    pub(crate) struct Tree {
        pub dir: tempfile::TempDir,
    }

    impl Tree {
        pub(crate) fn new() -> Tree {
            let dir = tempfile::tempdir().unwrap();
            for d in ["sys", "udev"] {
                std::fs::create_dir_all(dir.path().join(d)).unwrap();
            }
            std::fs::write(dir.path().join("mountinfo"), "").unwrap();
            std::fs::write(
                dir.path().join("swaps"),
                "Filename Type Size Used Priority\n",
            )
            .unwrap();
            Tree { dir }
        }
        pub(crate) fn roots(&self) -> Roots {
            Roots {
                sys_class_block: self.dir.path().join("sys"),
                udev_data: self.dir.path().join("udev"),
                mountinfo: self.dir.path().join("mountinfo"),
                swaps: self.dir.path().join("swaps"),
            }
        }
        pub(crate) fn disk(&self, name: &str, majmin: &str, sectors: u64, udev: &str) -> PathBuf {
            let d = self.dir.path().join("sys").join(name);
            std::fs::create_dir_all(d.join("holders")).unwrap();
            std::fs::write(d.join("dev"), format!("{majmin}\n")).unwrap();
            std::fs::write(d.join("size"), format!("{sectors}\n")).unwrap();
            std::fs::write(d.join("ro"), "0\n").unwrap();
            std::fs::write(d.join("diskseq"), "12\n").unwrap();
            std::fs::write(
                self.dir.path().join("udev").join(format!("b{majmin}")),
                udev,
            )
            .unwrap();
            d
        }
        pub(crate) fn part(&self, disk: &str, name: &str, majmin: &str, sectors: u64, udev: &str) {
            let d = self.dir.path().join("sys").join(disk).join(name);
            std::fs::create_dir_all(d.join("holders")).unwrap();
            std::fs::write(d.join("partition"), "1\n").unwrap();
            std::fs::write(d.join("dev"), format!("{majmin}\n")).unwrap();
            std::fs::write(d.join("size"), format!("{sectors}\n")).unwrap();
            std::fs::write(
                self.dir.path().join("udev").join(format!("b{majmin}")),
                udev,
            )
            .unwrap();
        }
    }

    // Real udev data recorded on the hub VM (S2, WD Elements 5 TB).
    pub(crate) const WD_ELEMENTS: &str = "E:ID_TYPE=disk\nE:ID_BUS=ata\nE:ID_MODEL=WDC_WD50NDZW-11A8JS1\n\
E:ID_SERIAL_SHORT=WD-WXF6G7H8J9K0\nE:ID_WWN=0x50014ee123456789\nE:ID_USB_MODEL_ID=2620\n\
E:ID_USB_SERIAL=WD_Elements_2620_57584636473748384A394B30-0:0\nE:ID_USB_VENDOR_ID=1058\n\
E:ID_USB_DRIVER=usb-storage\nE:ID_PATH=pci-0000:02:1b.0-usb-0:1:1.0-scsi-0:0:0:0\n\
E:ID_PART_TABLE_TYPE=gpt\n";

    #[test]
    fn port_key_from_id_path() {
        assert_eq!(
            usb_port_from_id_path("pci-0000:02:1b.0-usb-0:1:1.0-scsi-0:0:0:0").as_deref(),
            Some("pci-0000:02:1b.0-usb-0:1")
        );
        assert_eq!(
            usb_port_from_id_path("pci-0000:00:14.0-usb-0:1.4:1.0-scsi-0:0:0:0").as_deref(),
            Some("pci-0000:00:14.0-usb-0:1.4")
        );
        assert_eq!(usb_port_from_id_path("pci-0000:00:17.0-ata-1"), None);
    }

    #[test]
    fn scans_usb_disk_with_partition() {
        let t = Tree::new();
        t.disk("sdb", "8:16", 9_767_475_200, WD_ELEMENTS);
        t.part(
            "sdb",
            "sdb1",
            "8:17",
            9_767_473_152,
            "E:ID_FS_TYPE=ext4\nE:ID_FS_UUID=00000000-0000-4000-8000-000000000001\n",
        );
        let devs = scan(&t.roots());
        assert_eq!(devs.len(), 1);
        let d = &devs[0];
        assert_eq!(d.size_bytes, 5_000_947_302_400);
        assert_eq!(d.serial.as_deref(), Some("WD-WXF6G7H8J9K0"));
        assert_eq!(d.wwn.as_deref(), Some("0x50014ee123456789"));
        assert_eq!(d.model.as_deref(), Some("WDC WD50NDZW-11A8JS1"));
        assert!(d.usb);
        assert_eq!(d.usb_vendor_id.as_deref(), Some("1058"));
        assert_eq!(d.usb_port.as_deref(), Some("pci-0000:02:1b.0-usb-0:1"));
        assert_eq!(d.partitions.len(), 1);
        assert_eq!(d.partitions[0].fs_type.as_deref(), Some("ext4"));
        assert!(d.has_signatures());
        assert!(d.magpiebox_partition().is_none());
        assert!(!d.in_use_by_system);
        assert_eq!(d.attachment_key(), "sdb#12");
    }

    #[test]
    fn mounted_partition_marks_disk_in_use_and_holders_too() {
        let t = Tree::new();
        t.disk("sda", "8:0", 1000, "E:ID_BUS=scsi\n");
        t.part("sda", "sda1", "8:1", 900, "E:ID_FS_TYPE=ext4\n");
        std::fs::write(
            t.dir.path().join("mountinfo"),
            "25 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n",
        )
        .unwrap();
        t.disk(
            "sdc",
            "8:32",
            1000,
            "E:ID_USB_DRIVER=uas\nE:ID_FS_TYPE=LVM2_member\n",
        );
        std::fs::write(t.dir.path().join("sys/sdc/holders/dm-0"), "").unwrap();
        let devs = scan(&t.roots());
        let sda = devs.iter().find(|d| d.name == "sda").unwrap();
        assert!(sda.in_use_by_system);
        assert!(!sda.usb);
        let sdc = devs.iter().find(|d| d.name == "sdc").unwrap();
        assert!(sdc.in_use_by_system);
        assert_eq!(sdc.whole_disk_fs.as_deref(), Some("LVM2_member"));
    }

    #[test]
    fn blank_disk_has_no_signatures_and_loop_is_virtual() {
        let t = Tree::new();
        t.disk(
            "sdd",
            "8:48",
            2048,
            "E:ID_USB_DRIVER=uas\nE:ID_SERIAL_SHORT=X\n",
        );
        t.disk("loop0", "7:0", 2048, "");
        let devs = scan(&t.roots());
        let sdd = devs.iter().find(|d| d.name == "sdd").unwrap();
        assert!(!sdd.has_signatures());
        assert!(
            devs.iter()
                .find(|d| d.name == "loop0")
                .unwrap()
                .virtual_or_optical
        );
    }
}
