//! SMART via `smartctl --json`: parsing and a health verdict.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmartReport {
    /// What worked: `auto` (no `-d`) or `sat` (`-d sat`), learned per disk.
    pub device_type: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub passed: Option<bool>,
    pub power_on_hours: Option<u64>,
    pub temperature_c: Option<i64>,
    pub reallocated_sectors: Option<u64>,
    pub pending_sectors: Option<u64>,
    pub offline_uncorrectable: Option<u64>,
    pub reported_uncorrectable: Option<u64>,
    pub udma_crc_errors: Option<u64>,
    pub exit_status: i64,
    /// The drive's self-test: running, or its last result (readings before
    /// 1.0.1 have none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_test: Option<SelfTest>,
}

/// `smartctl -c -l selftest`: the drive's own test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTest {
    pub running: bool,
    /// While running.
    pub remaining_percent: Option<u64>,
    /// The drive's words, e.g. "completed without error".
    pub status: Option<String>,
    /// How long the drive says each test takes.
    pub short_minutes: Option<u64>,
    pub long_minutes: Option<u64>,
    /// The newest entry of the drive's self-test log.
    pub last: Option<SelfTestResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestResult {
    /// "Short offline", "Extended offline", …
    pub kind: String,
    pub passed: bool,
    pub status: String,
    /// The drive's power-on hours when it ran.
    pub lifetime_hours: Option<u64>,
    /// The first sector that failed, if the test stopped at one.
    pub lba_first_error: Option<u64>,
}

fn self_test(d: &serde_json::Value) -> Option<SelfTest> {
    let st = &d["ata_smart_data"]["self_test"];
    let log = d["ata_smart_self_test_log"]["standard"]["table"].as_array();
    if st.is_null() && log.is_none() {
        return None;
    }
    let value = st["status"]["value"].as_u64();
    // ATA: 0xF0..=0xFF in the high nibble (240-255) = a test in progress.
    let running = value.is_some_and(|v| (240..=255).contains(&v))
        || st["status"]["remaining_percent"].is_u64();
    let last = log.and_then(|t| t.first()).map(|e| SelfTestResult {
        kind: e["type"]["string"]
            .as_str()
            .unwrap_or("self-test")
            .to_string(),
        passed: e["status"]["passed"].as_bool().unwrap_or(false),
        status: e["status"]["string"].as_str().unwrap_or("").to_string(),
        lifetime_hours: u(&e["lifetime_hours"]),
        lba_first_error: u(&e["lba"]),
    });
    Some(SelfTest {
        running,
        remaining_percent: u(&st["status"]["remaining_percent"]),
        status: st["status"]["string"].as_str().map(str::to_string),
        short_minutes: u(&st["polling_minutes"]["short"]),
        long_minutes: u(&st["polling_minutes"]["extended"]),
        last,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum Health {
    Ok,
    Warning { reasons: Vec<String> },
    Failing { reasons: Vec<String> },
    Unknown { reason: String },
}

impl Health {
    pub fn as_str(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warning { .. } => "warning",
            Health::Failing { .. } => "failing",
            Health::Unknown { .. } => "unknown",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SmartError {
    #[error("smartctl output is not JSON: {0}")]
    Json(String),
    #[error(
        "smartctl could not identify the device (exit status {0}); the bridge may need another -d type"
    )]
    NoIdentity(i64),
}

fn u(v: &serde_json::Value) -> Option<u64> {
    v.as_u64()
}

/// Parse `smartctl --json -i -H -A` output.
pub fn parse(json: &str, device_type: &str) -> Result<SmartReport, SmartError> {
    let d: serde_json::Value =
        serde_json::from_str(json).map_err(|e| SmartError::Json(e.to_string()))?;
    let exit_status = d["smartctl"]["exit_status"].as_i64().unwrap_or(-1);
    let model = d["model_name"].as_str().map(str::to_string);
    let serial = d["serial_number"].as_str().map(str::to_string);
    if model.is_none() && serial.is_none() {
        return Err(SmartError::NoIdentity(exit_status));
    }
    let wwn = match (u(&d["wwn"]["naa"]), u(&d["wwn"]["oui"]), u(&d["wwn"]["id"])) {
        (Some(naa), Some(oui), Some(id)) => Some(format!("0x{:x}", (naa << 60) | (oui << 36) | id)),
        _ => None,
    };
    let attr = |id: u64| -> Option<u64> {
        d["ata_smart_attributes"]["table"]
            .as_array()?
            .iter()
            .find(|a| a["id"].as_u64() == Some(id))
            .and_then(|a| a["raw"]["value"].as_u64())
    };
    Ok(SmartReport {
        device_type: device_type.to_string(),
        model,
        serial,
        wwn,
        passed: d["smart_status"]["passed"].as_bool(),
        power_on_hours: u(&d["power_on_time"]["hours"]),
        temperature_c: d["temperature"]["current"].as_i64(),
        reallocated_sectors: attr(5),
        pending_sectors: attr(197),
        offline_uncorrectable: attr(198),
        reported_uncorrectable: attr(187),
        udma_crc_errors: attr(199),
        exit_status,
        self_test: self_test(&d),
    })
}

/// Media-error counts an admin has looked at and accepted for one disk
/// (owner 2026-11-19): the disk warns again only when a count grows past
/// what was accepted. Temperature and a failed self-assessment are never
/// accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    #[serde(default)]
    pub reallocated_sectors: u64,
    #[serde(default)]
    pub pending_sectors: u64,
    #[serde(default)]
    pub offline_uncorrectable: u64,
    #[serde(default)]
    pub reported_uncorrectable: u64,
    /// When it was accepted (set by the hub).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl Accepted {
    /// The counts of one reading.
    pub fn from_report(r: &SmartReport) -> Accepted {
        Accepted {
            reallocated_sectors: r.reallocated_sectors.unwrap_or(0),
            pending_sectors: r.pending_sectors.unwrap_or(0),
            offline_uncorrectable: r.offline_uncorrectable.unwrap_or(0),
            reported_uncorrectable: r.reported_uncorrectable.unwrap_or(0),
            at: None,
        }
    }

    /// The accepted counts after a new reading: a count that went down
    /// (a pending sector rewritten) lowers what is accepted, so the same
    /// problem coming back warns again.
    pub fn follow(&self, r: &SmartReport) -> Accepted {
        let low = |a: u64, now: Option<u64>| now.map_or(a, |n| a.min(n));
        Accepted {
            reallocated_sectors: low(self.reallocated_sectors, r.reallocated_sectors),
            pending_sectors: low(self.pending_sectors, r.pending_sectors),
            offline_uncorrectable: low(self.offline_uncorrectable, r.offline_uncorrectable),
            reported_uncorrectable: low(self.reported_uncorrectable, r.reported_uncorrectable),
            at: self.at.clone(),
        }
    }

    /// Nothing is accepted (every count is zero).
    pub fn is_empty(&self) -> bool {
        self.reallocated_sectors == 0
            && self.pending_sectors == 0
            && self.offline_uncorrectable == 0
            && self.reported_uncorrectable == 0
    }
}

/// Health verdict. Conservative: anything suggesting media errors is a
/// warning; a failed overall assessment is failing.
pub fn evaluate(r: &SmartReport) -> Health {
    evaluate_accepting(r, None)
}

/// Health verdict with the counts an admin accepted for this disk: a media
/// error count warns only above what was accepted.
pub fn evaluate_accepting(r: &SmartReport, accepted: Option<&Accepted>) -> Health {
    if r.passed == Some(false) {
        return Health::Failing {
            reasons: vec!["the drive's own SMART self-assessment failed".into()],
        };
    }
    let acc = accepted.cloned().unwrap_or_default();
    let mut reasons = Vec::new();
    for (value, ok, what) in [
        (
            r.reallocated_sectors,
            acc.reallocated_sectors,
            "reallocated sectors",
        ),
        (
            r.pending_sectors,
            acc.pending_sectors,
            "sectors pending reallocation",
        ),
        (
            r.offline_uncorrectable,
            acc.offline_uncorrectable,
            "offline uncorrectable sectors",
        ),
        (
            r.reported_uncorrectable,
            acc.reported_uncorrectable,
            "reported uncorrectable errors",
        ),
    ] {
        if let Some(n) = value.filter(|n| *n > ok) {
            if ok > 0 {
                reasons.push(format!("{n} {what} ({ok} accepted)"));
            } else {
                reasons.push(format!("{n} {what}"));
            }
        }
    }
    if let Some(t) = r.temperature_c.filter(|t| *t >= 60) {
        reasons.push(format!("temperature {t} °C"));
    }
    if r.passed.is_none() {
        return Health::Unknown {
            reason: "SMART status not available through this enclosure".into(),
        };
    }
    if reasons.is_empty() {
        Health::Ok
    } else {
        Health::Warning { reasons }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WD_ELEMENTS: &str = include_str!("../tests/fixtures/smartctl/wd-elements-5tb.json");

    #[test]
    fn parses_real_wd_elements_output() {
        let r = parse(WD_ELEMENTS, "auto").unwrap();
        assert_eq!(r.model.as_deref(), Some("WDC WD50NDZW-11A8JS1"));
        assert_eq!(r.serial.as_deref(), Some("WD-WXF6G7H8J9K0"));
        // Must equal the kernel/udev WWN for the same drive (S2).
        assert_eq!(r.wwn.as_deref(), Some("0x50014ee123456789"));
        assert_eq!(r.passed, Some(true));
        assert_eq!(r.reallocated_sectors, Some(0));
        assert!(r.power_on_hours.is_some());
        assert_eq!(evaluate(&r), Health::Ok);
    }

    #[test]
    fn self_test_status_and_log() {
        let mut d: serde_json::Value = serde_json::from_str(WD_ELEMENTS).unwrap();
        d["ata_smart_data"]["self_test"] = serde_json::json!({
            "status": { "value": 249, "string": "in progress, 90% of test remaining", "remaining_percent": 90 },
            "polling_minutes": { "short": 2, "extended": 611 }
        });
        d["ata_smart_self_test_log"] = serde_json::json!({ "standard": { "table": [
            { "type": { "string": "Extended offline" }, "status": { "string": "Completed: read failure", "passed": false },
              "lifetime_hours": 9001, "lba": 123456 },
            { "type": { "string": "Short offline" }, "status": { "string": "Completed without error", "passed": true },
              "lifetime_hours": 8000 }
        ] } });
        let r = parse(&d.to_string(), "sat").unwrap();
        let t = r.self_test.unwrap();
        assert!(t.running);
        assert_eq!(t.remaining_percent, Some(90));
        assert_eq!(t.long_minutes, Some(611));
        let last = t.last.unwrap();
        assert!(!last.passed);
        assert_eq!(last.lba_first_error, Some(123456));
        assert_eq!(last.kind, "Extended offline");
    }

    #[test]
    fn accepted_counts_warn_only_when_they_grow() {
        let mut r = parse(WD_ELEMENTS, "auto").unwrap();
        r.pending_sectors = Some(1);
        assert!(matches!(evaluate(&r), Health::Warning { .. }));
        let acc = Accepted::from_report(&r);
        assert_eq!(acc.pending_sectors, 1);
        assert_eq!(evaluate_accepting(&r, Some(&acc)), Health::Ok);
        // More of the same: warns again, saying what was accepted.
        r.pending_sectors = Some(3);
        match evaluate_accepting(&r, Some(&acc)) {
            Health::Warning { reasons } => {
                assert_eq!(
                    reasons,
                    vec!["3 sectors pending reallocation (1 accepted)".to_string()]
                )
            }
            other => panic!("{other:?}"),
        }
        // The sector was rewritten: what is accepted follows it down, so a
        // new pending sector warns.
        r.pending_sectors = Some(0);
        let acc = acc.follow(&r);
        assert_eq!(acc.pending_sectors, 0);
        assert!(acc.is_empty());
        r.pending_sectors = Some(1);
        assert!(matches!(
            evaluate_accepting(&r, Some(&acc)),
            Health::Warning { .. }
        ));
        // Heat and a failed self-assessment are never accepted.
        let acc = Accepted::from_report(&r);
        r.temperature_c = Some(65);
        assert!(matches!(
            evaluate_accepting(&r, Some(&acc)),
            Health::Warning { .. }
        ));
        r.passed = Some(false);
        assert!(matches!(
            evaluate_accepting(&r, Some(&acc)),
            Health::Failing { .. }
        ));
    }

    #[test]
    fn media_errors_warn_and_failed_assessment_fails() {
        let mut r = parse(WD_ELEMENTS, "auto").unwrap();
        r.reallocated_sectors = Some(8);
        r.pending_sectors = Some(2);
        match evaluate(&r) {
            Health::Warning { reasons } => assert_eq!(reasons.len(), 2),
            other => panic!("{other:?}"),
        }
        r.passed = Some(false);
        assert!(matches!(evaluate(&r), Health::Failing { .. }));
    }

    #[test]
    fn unknown_bridge_is_reported_as_no_identity() {
        // Shape of smartctl's answer for the ADATA HV620S without -d sat (S2).
        let json = r#"{"smartctl":{"exit_status":1,"messages":[{"string":"/dev/sdb: Unknown USB bridge [0x125f:0xa64a (0x100)]","severity":"error"}]}}"#;
        assert!(matches!(
            parse(json, "auto"),
            Err(SmartError::NoIdentity(1))
        ));
    }
}
