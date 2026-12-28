//! SNMP traps and informs, sent with net-snmp's `snmptrap` (owner's
//! decision 2026-12-24: proven code for SNMPv3). The community or the v3
//! passphrases go in a private snmp.conf for that one run, never on the
//! command line, where other local users could read them.

use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Notification, SendError};

/// The MagpieBox MIB's root by default: net-snmp's playpen, for sites
/// without an enterprise number of their own. Change it with `base_oid`.
pub const DEFAULT_BASE_OID: &str = "1.3.6.1.4.1.8072.9999.9999.7";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Version {
    V2c,
    V3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnmpTrapSettings {
    /// The receiver: `host`, `host:port` or `udp6:[addr]:port` (port 162
    /// by default).
    pub target: String,
    pub version: Version,
    /// v3: the user (security name).
    #[serde(default)]
    pub user: Option<String>,
    /// v3: SHA, SHA-256 (default) or SHA-512.
    #[serde(default)]
    pub auth: Option<String>,
    /// v3: AES (AES-128, default) or AES-256; none for authNoPriv.
    #[serde(default)]
    pub privacy: Option<String>,
    /// Send an inform (acknowledged, retried) instead of a trap. v3 informs
    /// need no engine id set up on the receiver.
    #[serde(default)]
    pub inform: bool,
    #[serde(default)]
    pub base_oid: Option<String>,
}

/// The secret part: the v2c community, or the v3 passphrases.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnmpSecret {
    #[serde(default)]
    pub community: Option<String>,
    #[serde(default)]
    pub auth_pass: Option<String>,
    #[serde(default)]
    pub priv_pass: Option<String>,
}

fn oid_ok(o: &str) -> bool {
    !o.is_empty()
        && o.len() <= 128
        && o.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn word_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Check the settings and secret together; tidies them.
pub fn validate(s: &mut SnmpTrapSettings, secret: &SnmpSecret) -> Result<(), String> {
    s.target = s.target.trim().to_string();
    if !target_ok(&s.target) {
        return Err("the receiver must be a host name or address, optionally with :port".into());
    }
    if s.target.is_empty()
        || s.target.len() > 255
        || !s
            .target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:[]".contains(c))
    {
        return Err("the receiver must be a host name or address, optionally with :port".into());
    }
    if let Some(b) = &s.base_oid {
        let b = b.trim().trim_start_matches('.').to_string();
        if !oid_ok(&b) {
            return Err("the base OID must be dotted numbers, e.g. 1.3.6.1.4.1.12345.1".into());
        }
        s.base_oid = Some(b);
    }
    let pass_ok = |p: &Option<String>| {
        p.as_deref()
            .is_some_and(|p| (8..=256).contains(&p.len()) && !p.contains(['\n', '\r']))
    };
    match s.version {
        Version::V2c => {
            let c = secret.community.as_deref().unwrap_or("");
            if c.is_empty() || c.len() > 128 || c.contains(['\n', '\r', ' ']) {
                return Err("v2c needs a community string (no spaces)".into());
            }
            s.user = None;
            s.auth = None;
            s.privacy = None;
        }
        Version::V3 => {
            let u = s.user.as_deref().map(str::trim).unwrap_or("");
            if !word_ok(u) {
                return Err("v3 needs a user name (letters, digits, - _ .)".into());
            }
            s.user = Some(u.to_string());
            let auth = s
                .auth
                .clone()
                .unwrap_or_else(|| "SHA-256".into())
                .to_ascii_uppercase();
            if !["SHA", "SHA-256", "SHA-512"].contains(&auth.as_str()) {
                return Err("v3 authentication: SHA, SHA-256 or SHA-512".into());
            }
            s.auth = Some(auth);
            if !pass_ok(&secret.auth_pass) {
                return Err(
                    "v3 needs an authentication passphrase of at least 8 characters".into(),
                );
            }
            match s.privacy.as_deref().map(str::to_ascii_uppercase).as_deref() {
                None | Some("") | Some("NONE") => s.privacy = None,
                Some(p @ ("AES" | "AES-128" | "AES-256")) => {
                    if !pass_ok(&secret.priv_pass) {
                        return Err("v3 privacy needs a passphrase of at least 8 characters".into());
                    }
                    s.privacy = Some(p.to_string());
                }
                Some(_) => return Err("v3 privacy: AES, AES-256 or none".into()),
            }
        }
    }
    Ok(())
}

/// The snmp.conf for one run.
fn conf(s: &SnmpTrapSettings, secret: &SnmpSecret, dir: &Path) -> String {
    let mut c = format!("persistentDir {}\nmibdirs /nonexistent\n", dir.display());
    match s.version {
        Version::V2c => {
            c.push_str("defVersion 2c\n");
            c.push_str(&format!(
                "defCommunity {}\n",
                secret.community.as_deref().unwrap_or("")
            ));
        }
        Version::V3 => {
            c.push_str("defVersion 3\n");
            c.push_str(&format!(
                "defSecurityName {}\n",
                s.user.as_deref().unwrap_or("")
            ));
            c.push_str(&format!(
                "defAuthType {}\n",
                s.auth.as_deref().unwrap_or("SHA-256")
            ));
            c.push_str(&format!(
                "defAuthPassphrase {}\n",
                secret.auth_pass.as_deref().unwrap_or("")
            ));
            match &s.privacy {
                Some(p) => {
                    c.push_str("defSecurityLevel authPriv\n");
                    c.push_str(&format!(
                        "defPrivType {}\n",
                        if p == "AES-256" { "AES-256" } else { "AES" }
                    ));
                    c.push_str(&format!(
                        "defPrivPassphrase {}\n",
                        secret.priv_pass.as_deref().unwrap_or("")
                    ));
                }
                None => c.push_str("defSecurityLevel authNoPriv\n"),
            }
        }
    }
    c
}

/// A receiver never starts with `-`: snmptrap would read it as one of its
/// own options (finding F-010; `-Dall` turned on its debug output).
fn target_ok(t: &str) -> bool {
    !t.is_empty() && !t.starts_with('-')
}

/// Trap varbinds from the MagpieBox MIB (MAGPIEBOX-MIB::mbEvent…).
pub fn args(s: &SnmpTrapSettings, n: &Notification) -> Vec<String> {
    let b = s
        .base_oid
        .clone()
        .unwrap_or_else(|| DEFAULT_BASE_OID.into());
    let sev = match n.severity.as_str() {
        "critical" => "3",
        "warning" => "2",
        _ => "1",
    };
    let clean = |t: &str, max: usize| -> String {
        t.chars().filter(|c| !c.is_control()).take(max).collect()
    };
    let mut a: Vec<String> = Vec::new();
    if s.inform {
        a.push("-Ci".into());
    }
    a.extend(["-r", "2", "-t", "5"].map(String::from));
    a.push(s.target.clone());
    // Uptime: empty means "now" to snmptrap.
    a.push(String::new());
    a.push(format!("{b}.0.1"));
    for (i, t, v) in [
        (1, "i", sev.to_string()),
        (2, "s", clean(&n.event_type, 100)),
        (3, "s", clean(&n.title, 255)),
        (4, "s", clean(&n.body, 1000)),
        (5, "s", clean(&n.site, 100)),
        (6, "s", clean(&n.occurred_at, 40)),
        (
            7,
            "u",
            u32::try_from(n.seq.max(0)).unwrap_or(u32::MAX).to_string(),
        ),
    ] {
        a.push(format!("{b}.2.{i}"));
        a.push(t.into());
        a.push(v);
    }
    a
}

/// Send one trap or inform. `snmptrap` defaults to /usr/bin/snmptrap;
/// `work` is a private directory of the hub's for the run's snmp.conf.
pub async fn send(
    s: &SnmpTrapSettings,
    secret: &SnmpSecret,
    n: &Notification,
    snmptrap: Option<&Path>,
    work: &Path,
    timeout: Duration,
) -> Result<(), SendError> {
    let tool = snmptrap
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/snmptrap"));
    if !tool.exists() {
        return Err(SendError::permanent(
            "snmptrap is not installed (every hub has it): sudo bash /usr/local/share/magpiebox/install.sh --tools-only",
        ));
    }
    let dir = work.join(format!("snmp-{}-{}", std::process::id(), n.delivery_id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)
        .map_err(|e| SendError::retryable(format!("snmp work dir: {e}")))?;
    let result = async {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("snmp.conf"))
            .map_err(|e| SendError::retryable(format!("snmp.conf: {e}")))?;
        f.write_all(conf(s, secret, &dir).as_bytes())
            .map_err(|e| SendError::retryable(format!("snmp.conf: {e}")))?;
        drop(f);
        // Settings saved before 1.2.1 were not checked for this.
        if !target_ok(&s.target) {
            return Err(SendError::permanent(
                "the SNMP receiver is not a valid host name",
            ));
        }
        let out = tokio::time::timeout(
            timeout,
            tokio::process::Command::new(&tool)
                .args(args(s, n))
                .env_clear()
                .env("SNMPCONFPATH", &dir)
                .env("SNMP_PERSISTENT_DIR", &dir)
                .env("MIBS", "")
                .env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| SendError::retryable("snmptrap timed out"))?
        .map_err(|e| SendError::retryable(format!("snmptrap: {e}")))?;
        if out.status.success() {
            Ok(())
        } else {
            // The first line only: that is snmptrap's message.
            let err: String = String::from_utf8_lossy(&out.stderr)
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            // An inform nobody acknowledged: try again later.
            Err(SendError::retryable(format!(
                "snmptrap failed: {}",
                err.trim()
            )))
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v3() -> (SnmpTrapSettings, SnmpSecret) {
        (
            SnmpTrapSettings {
                target: "nms.example.lan:162".into(),
                version: Version::V3,
                user: Some("mbtrap".into()),
                auth: None,
                privacy: Some("aes".into()),
                inform: true,
                base_oid: None,
            },
            SnmpSecret {
                community: None,
                auth_pass: Some("auth passphrase".into()),
                priv_pass: Some("priv passphrase".into()),
            },
        )
    }

    #[test]
    fn settings_are_checked_and_secrets_stay_off_the_command_line() {
        let (mut s, sec) = v3();
        validate(&mut s, &sec).unwrap();
        assert_eq!(s.auth.as_deref(), Some("SHA-256"));
        assert_eq!(s.privacy.as_deref(), Some("AES"));
        let n = Notification {
            delivery_id: "d".into(),
            seq: 9,
            event_type: "job.failed".into(),
            severity: "critical".into(),
            site: "home".into(),
            occurred_at: "2026-12-24T10:00:00Z".into(),
            title: "Backup failed".into(),
            body: "line1\nline2".into(),
            payload: serde_json::Value::Null,
        };
        let a = args(&s, &n);
        assert!(a.iter().all(|x| !x.contains("passphrase")), "{a:?}");
        assert_eq!(a[0], "-Ci");
        assert!(a.contains(&format!("{DEFAULT_BASE_OID}.0.1")));
        assert!(a.contains(&"line1line2".to_string()));
        let c = conf(&s, &sec, Path::new("/run/x"));
        assert!(
            c.contains("defSecurityLevel authPriv\n")
                && c.contains("defPrivPassphrase priv passphrase\n")
        );
        let mut bad = s.clone();
        bad.target = "host; rm -rf /".into();
        assert!(validate(&mut bad, &sec).is_err());
        for opt in ["-Dall", "-Ddefault_store", " -v"] {
            bad.target = opt.into();
            assert!(validate(&mut bad, &sec).is_err(), "{opt}");
        }
        let mut short = s.clone();
        assert!(
            validate(
                &mut short,
                &SnmpSecret {
                    auth_pass: Some("short".into()),
                    ..sec.clone()
                }
            )
            .is_err()
        );
        let mut v2 = SnmpTrapSettings {
            version: Version::V2c,
            ..s
        };
        assert!(validate(&mut v2, &SnmpSecret::default()).is_err());
        validate(
            &mut v2,
            &SnmpSecret {
                community: Some("public2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(v2.user.is_none());
    }
}
