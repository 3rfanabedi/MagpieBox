//! Disk identity decision (ADR-004) — pure.
//!
//! The hub gathers what it observes on a plugged-in disk and what the
//! catalog says, and this module decides what the disk is.

/// Hardware identity as reported by the drive through its bridge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hardware {
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub model: Option<String>,
    /// Exact size in bytes from the kernel (not from SMART).
    pub size_bytes: u64,
}

/// What the on-disk identity file (`/mb-disk.json`) said, after the hub
/// checked its signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityFile {
    /// No MagpieBox partition / no file.
    Absent,
    /// Present but the signature did not verify, or it was unreadable.
    Invalid,
    /// Signed by a key this hub does not know (another installation).
    UnknownSigner { disk_id: String },
    /// Signed by this hub (or a paired peer).
    Valid { disk_id: String, fs_uuid: String },
}

/// What the plugged-in device looks like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub hardware: Hardware,
    /// Filesystem UUID of the MagpieBox partition, if one exists.
    pub fs_uuid: Option<String>,
    pub identity: IdentityFile,
    /// The device has a partition table, filesystem or volume signature
    /// (LVM, MD, LUKS, ZFS, …) of any kind.
    pub has_signatures: bool,
}

/// What the catalog knows about a registered disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub disk_id: String,
    pub hardware: Hardware,
    pub fs_uuid: String,
    /// Learned at registration: this bridge model hides or duplicates
    /// serials, so hardware IDs are not trusted.
    pub unreliable_serial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Blank: offer the new-disk approval flow.
    New,
    /// Has data MagpieBox did not write (or from another installation).
    Foreign { reason: String },
    /// A known disk, everything matches.
    Recognized { disk_id: String },
    /// Known disk (identity file + filesystem match) but the hardware IDs
    /// differ — usually a new enclosure. Read-only until an admin confirms.
    HardwareChanged { disk_id: String, detail: String },
    /// Something is wrong: no writes, notify.
    Quarantine {
        disk_id: Option<String>,
        reason: String,
    },
}

fn same(a: &Option<String>, b: &Option<String>) -> Option<bool> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.eq_ignore_ascii_case(b)),
        _ => None,
    }
}

fn hardware_matches(known: &Hardware, seen: &Hardware) -> Result<(), String> {
    if known.size_bytes != seen.size_bytes {
        return Err(format!(
            "size {} bytes, catalog says {}",
            seen.size_bytes, known.size_bytes
        ));
    }
    match same(&known.wwn, &seen.wwn) {
        Some(true) => return Ok(()),
        Some(false) => return Err("WWN differs".into()),
        None => {}
    }
    match (
        same(&known.serial, &seen.serial),
        same(&known.model, &seen.model),
    ) {
        (Some(true), Some(true)) | (Some(true), None) => Ok(()),
        (Some(false), _) => Err("serial number differs".into()),
        (_, Some(false)) => Err("model differs".into()),
        (None, _) => Err("no serial number to compare".into()),
    }
}

/// Decide what a plugged-in device is.
///
/// * `known` — catalog entries to compare with (the hub passes all
///   registered disks; only the matching one matters).
/// * `same_identity_attached` — another attached device already claims the
///   same identity file (block-level clone).
pub fn decide(observed: &Observed, known: &[Known], same_identity_attached: bool) -> Verdict {
    match &observed.identity {
        IdentityFile::Absent => {
            if observed.has_signatures {
                Verdict::Foreign {
                    reason: "has a partition table, filesystem or volume not written by MagpieBox"
                        .into(),
                }
            } else {
                Verdict::New
            }
        }
        IdentityFile::Invalid => Verdict::Quarantine {
            disk_id: None,
            reason: "MagpieBox partition with a missing or invalid identity signature".into(),
        },
        IdentityFile::UnknownSigner { disk_id } => Verdict::Foreign {
            reason: format!("MagpieBox disk {disk_id} from another, unpaired installation"),
        },
        IdentityFile::Valid { disk_id, fs_uuid } => {
            let Some(k) = known.iter().find(|k| &k.disk_id == disk_id) else {
                return Verdict::Quarantine {
                    disk_id: Some(disk_id.clone()),
                    reason: "signed by this hub but not in the catalog".into(),
                };
            };
            if same_identity_attached {
                return Verdict::Quarantine {
                    disk_id: Some(disk_id.clone()),
                    reason: "two attached devices claim the same identity (clone?)".into(),
                };
            }
            let fs_ok = observed.fs_uuid.as_deref() == Some(fs_uuid.as_str())
                && fs_uuid.eq_ignore_ascii_case(&k.fs_uuid);
            if !fs_ok {
                return Verdict::Quarantine {
                    disk_id: Some(disk_id.clone()),
                    reason: "filesystem UUID does not match the identity file or catalog".into(),
                };
            }
            match hardware_matches(&k.hardware, &observed.hardware) {
                Ok(()) => Verdict::Recognized {
                    disk_id: disk_id.clone(),
                },
                Err(detail)
                    if k.unreliable_serial
                        && k.hardware.size_bytes == observed.hardware.size_bytes =>
                {
                    Verdict::HardwareChanged {
                        disk_id: disk_id.clone(),
                        detail: format!("{detail} (bridge marked as unreliable serials)"),
                    }
                }
                Err(detail) => Verdict::HardwareChanged {
                    disk_id: disk_id.clone(),
                    detail,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(serial: &str, wwn: Option<&str>) -> Hardware {
        Hardware {
            serial: Some(serial.into()),
            wwn: wwn.map(Into::into),
            model: Some("WDC WD40NPJZ-00CCDT0".into()),
            size_bytes: 4_000_787_030_016,
        }
    }

    fn known() -> Known {
        Known {
            disk_id: "d1".into(),
            hardware: hw("WD-WXA1B2C3D4E5", Some("0x50014ee987654321")),
            fs_uuid: "fs-1".into(),
            unreliable_serial: false,
        }
    }

    fn valid(h: Hardware, fs: &str) -> Observed {
        Observed {
            hardware: h,
            fs_uuid: Some(fs.into()),
            identity: IdentityFile::Valid {
                disk_id: "d1".into(),
                fs_uuid: "fs-1".into(),
            },
            has_signatures: true,
        }
    }

    #[test]
    fn blank_is_new_and_anything_else_is_foreign() {
        let mut o = Observed {
            hardware: hw("X", None),
            fs_uuid: None,
            identity: IdentityFile::Absent,
            has_signatures: false,
        };
        assert_eq!(decide(&o, &[], false), Verdict::New);
        o.has_signatures = true;
        assert!(matches!(decide(&o, &[], false), Verdict::Foreign { .. }));
    }

    #[test]
    fn full_match_is_recognized() {
        let o = valid(hw("WD-WXA1B2C3D4E5", Some("0x50014ee987654321")), "fs-1");
        assert_eq!(
            decide(&o, &[known()], false),
            Verdict::Recognized {
                disk_id: "d1".into()
            }
        );
    }

    #[test]
    fn serial_case_and_missing_wwn_tolerated() {
        let o = valid(hw("wd-wxa1b2c3d4e5", None), "fs-1");
        assert!(matches!(
            decide(&o, &[known()], false),
            Verdict::Recognized { .. }
        ));
    }

    #[test]
    fn wwn_mismatch_or_size_mismatch_is_hardware_changed() {
        let o = valid(hw("WD-WXA1B2C3D4E5", Some("0x5000000000000000")), "fs-1");
        assert!(matches!(
            decide(&o, &[known()], false),
            Verdict::HardwareChanged { .. }
        ));
        let mut h = hw("WD-WXA1B2C3D4E5", Some("0x50014ee987654321"));
        h.size_bytes -= 512;
        assert!(matches!(
            decide(&valid(h, "fs-1"), &[known()], false),
            Verdict::HardwareChanged { .. }
        ));
    }

    #[test]
    fn filesystem_mismatch_clone_invalid_or_uncatalogued_is_quarantine() {
        let good = hw("WD-WXA1B2C3D4E5", Some("0x50014ee987654321"));
        assert!(matches!(
            decide(&valid(good.clone(), "fs-other"), &[known()], false),
            Verdict::Quarantine { .. }
        ));
        assert!(matches!(
            decide(&valid(good.clone(), "fs-1"), &[known()], true),
            Verdict::Quarantine { .. }
        ));
        assert!(matches!(
            decide(&valid(good.clone(), "fs-1"), &[], false),
            Verdict::Quarantine { .. }
        ));
        let mut o = valid(good, "fs-1");
        o.identity = IdentityFile::Invalid;
        assert!(matches!(
            decide(&o, &[known()], false),
            Verdict::Quarantine { .. }
        ));
    }

    #[test]
    fn other_installation_is_foreign() {
        let mut o = valid(hw("X", None), "fs-1");
        o.identity = IdentityFile::UnknownSigner {
            disk_id: "zz".into(),
        };
        assert!(matches!(
            decide(&o, &[known()], false),
            Verdict::Foreign { .. }
        ));
    }

    #[test]
    fn never_recognized_without_a_valid_identity_file() {
        // Even a perfect hardware match is not enough on its own.
        for identity in [
            IdentityFile::Absent,
            IdentityFile::Invalid,
            IdentityFile::UnknownSigner {
                disk_id: "d1".into(),
            },
        ] {
            let mut o = valid(hw("WD-WXA1B2C3D4E5", Some("0x50014ee987654321")), "fs-1");
            o.identity = identity.clone();
            assert!(
                !matches!(decide(&o, &[known()], false), Verdict::Recognized { .. }),
                "{identity:?}"
            );
        }
    }
}
