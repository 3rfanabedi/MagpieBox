//! Which block devices MagpieBox may treat as backup disks (plan B.9.1,
//! decision 2026-10-25: admin allow-list only) — pure.

use serde::{Deserialize, Serialize};

/// An admin-created allow rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AllowRule {
    /// Any USB-attached disk.
    AnyUsb,
    /// One physical USB port, e.g. `pci-0000:02:1b.0-usb-0:1`.
    UsbPort { port: String },
    /// One enclosure model, by USB vendor and product ID (hex, lower case).
    UsbModel {
        vendor_id: String,
        product_id: String,
    },
}

/// The facts about a device that eligibility depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceFacts {
    pub is_whole_disk: bool,
    /// Holds the root filesystem, is mounted, or backs something in use.
    pub in_use_by_system: bool,
    pub usb: bool,
    pub usb_port: Option<String>,
    pub usb_vendor_id: Option<String>,
    pub usb_product_id: Option<String>,
    /// Device-mapper, loop, zram, optical, ...: never a backup disk.
    pub virtual_or_optical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    /// Could be allowed by an admin rule.
    NotAllowed,
    /// Never usable, regardless of rules.
    Never {
        reason: &'static str,
    },
}

pub fn check(rules: &[AllowRule], d: &DeviceFacts) -> Eligibility {
    if d.virtual_or_optical {
        return Eligibility::Never {
            reason: "virtual, loop or optical device",
        };
    }
    if !d.is_whole_disk {
        return Eligibility::Never {
            reason: "not a whole disk",
        };
    }
    if d.in_use_by_system {
        return Eligibility::Never {
            reason: "in use by the system (mounted, root or held by another device)",
        };
    }
    if !d.usb {
        // Phase 2 supports USB only; SATA hot-swap bays come later.
        return Eligibility::Never {
            reason: "not a USB device",
        };
    }
    let lc = |s: &Option<String>| s.as_deref().map(str::to_ascii_lowercase);
    let allowed = rules.iter().any(|r| match r {
        AllowRule::AnyUsb => true,
        AllowRule::UsbPort { port } => d.usb_port.as_deref() == Some(port.as_str()),
        AllowRule::UsbModel {
            vendor_id,
            product_id,
        } => {
            lc(&d.usb_vendor_id).as_deref() == Some(vendor_id.to_ascii_lowercase().as_str())
                && lc(&d.usb_product_id).as_deref()
                    == Some(product_id.to_ascii_lowercase().as_str())
        }
    });
    if allowed {
        Eligibility::Eligible
    } else {
        Eligibility::NotAllowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb_disk() -> DeviceFacts {
        DeviceFacts {
            is_whole_disk: true,
            in_use_by_system: false,
            usb: true,
            usb_port: Some("pci-0000:02:1b.0-usb-0:1".into()),
            usb_vendor_id: Some("125F".into()),
            usb_product_id: Some("a64a".into()),
            virtual_or_optical: false,
        }
    }

    #[test]
    fn nothing_is_eligible_without_rules() {
        assert_eq!(check(&[], &usb_disk()), Eligibility::NotAllowed);
    }

    #[test]
    fn each_rule_kind_allows() {
        let d = usb_disk();
        for r in [
            AllowRule::AnyUsb,
            AllowRule::UsbPort {
                port: "pci-0000:02:1b.0-usb-0:1".into(),
            },
            AllowRule::UsbModel {
                vendor_id: "125f".into(),
                product_id: "A64A".into(),
            },
        ] {
            assert_eq!(
                check(std::slice::from_ref(&r), &d),
                Eligibility::Eligible,
                "{r:?}"
            );
        }
        assert_eq!(
            check(
                &[AllowRule::UsbPort {
                    port: "pci-0000:02:1b.0-usb-0:2".into()
                }],
                &d
            ),
            Eligibility::NotAllowed
        );
    }

    #[test]
    fn system_partitions_virtual_and_non_usb_are_never_eligible_even_with_any_usb() {
        let rules = [AllowRule::AnyUsb];
        let mut d = usb_disk();
        d.in_use_by_system = true;
        assert!(matches!(check(&rules, &d), Eligibility::Never { .. }));
        let mut d = usb_disk();
        d.is_whole_disk = false;
        assert!(matches!(check(&rules, &d), Eligibility::Never { .. }));
        let mut d = usb_disk();
        d.virtual_or_optical = true;
        assert!(matches!(check(&rules, &d), Eligibility::Never { .. }));
        let mut d = usb_disk();
        d.usb = false;
        assert!(matches!(check(&rules, &d), Eligibility::Never { .. }));
    }

    #[test]
    fn rules_round_trip_as_json() {
        let r = AllowRule::UsbModel {
            vendor_id: "1058".into(),
            product_id: "2620".into(),
        };
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(
            j,
            r#"{"kind":"usb_model","vendor_id":"1058","product_id":"2620"}"#
        );
        assert_eq!(serde_json::from_str::<AllowRule>(&j).unwrap(), r);
    }
}
