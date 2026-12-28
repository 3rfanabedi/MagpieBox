//! SNMP polling, turned on and off from Settings > Monitoring.
//!
//! The machine's own snmpd (net-snmp, installed with every hub and off
//! until an admin turns it on) answers for MagpieBox through `mbctl
//! snmp-pass`. The hub is sandboxed and cannot configure snmpd itself: it
//! writes a request into `<data>/snmp/request`, and the root service
//! `magpiebox-snmp` (packaging/snmp/magpiebox-snmp.sh) checks and applies
//! it, then reports in `<data>/snmp/status`. Only SNMP v3 with
//! authentication and privacy is offered.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mb_core::auth::{Permission, Role};
use serde::{Deserialize, Serialize};

use crate::{
    config::TlsMode,
    db,
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    users,
};

/// The data folder the root service reads (it is fixed there).
const INSTALLED_DATA: &str = "/var/lib/magpiebox";
const UNIT: &str = "/etc/systemd/system/magpiebox-snmp.path";
const SNMPD: &str = "/usr/sbin/snmpd";
/// The read-only token `mbctl snmp-pass` uses (its id, to revoke it).
const TOKEN_SETTING: &str = "snmp_agent_token";
const TOKEN_NAME: &str = "SNMP polling (snmpd)";

#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    /// snmpd and the MagpieBox service are installed.
    pub available: bool,
    /// Why not, and how to fix it.
    pub why_not: Option<String>,
    /// on, off or error (as the root service last reported).
    pub state: String,
    pub listen: String,
    pub user: String,
    pub message: String,
    pub at: String,
    /// A request is waiting for the root service.
    pub pending: bool,
}

/// Holds the passwords: its Debug leaves them out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub on: bool,
    #[serde(default)]
    pub listen: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub auth_password: String,
    #[serde(default)]
    pub priv_password: String,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("on", &self.on)
            .field("listen", &self.listen)
            .field("user", &self.user)
            .field("auth_password", &"<redacted>")
            .field("priv_password", &"<redacted>")
            .finish()
    }
}

fn dir(state: &AppState) -> PathBuf {
    state.cfg.storage.data_dir.join("snmp")
}

fn read_status(dir: &Path) -> Status {
    let mut s = Status {
        state: "off".into(),
        ..Status::default()
    };
    if let Ok(text) = std::fs::read_to_string(dir.join("status")) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let v = v.to_string();
                match k {
                    "state" => s.state = v,
                    "listen" => s.listen = v,
                    "user" => s.user = v,
                    "message" => s.message = v,
                    "at" => s.at = v,
                    _ => {}
                }
            }
        }
    }
    s.pending = dir.join("request").exists();
    s
}

pub fn status(state: &AppState, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Read)?;
    let mut s = read_status(&dir(state));
    s.why_not = if !Path::new(SNMPD).exists() {
        Some(format!(
            "snmpd is not installed; install it with: {}",
            crate::tools::REPAIR
        ))
    } else if !Path::new(UNIT).exists() {
        Some(
            "the magpiebox-snmp service is missing; run the installer again: sudo bash /usr/local/share/magpiebox/install.sh"
                .into(),
        )
    } else if state.cfg.storage.data_dir != Path::new(INSTALLED_DATA) {
        Some(format!(
            "only a hub with its data in {INSTALLED_DATA} can turn SNMP polling on here; set up snmpd by hand (docs/monitoring.md)"
        ))
    } else {
        None
    };
    s.available = s.why_not.is_none();
    Ok(s)
}

const PW_CHARS: &str = "._~!@#%^*+=:,/-";

fn check_password(what: &str, pw: &str) -> HubResult<()> {
    let ok = (8..=64).contains(&pw.len())
        && pw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || PW_CHARS.contains(c));
    if ok {
        Ok(())
    } else {
        Err(HubError::BadRequest(format!(
            "the {what} password needs 8 to 64 characters: letters, digits and {PW_CHARS}"
        )))
    }
}

/// Checks a request as the root service will (it checks again).
fn check(r: &Request) -> HubResult<()> {
    if !matches!(r.listen.as_str(), "local" | "all") {
        return Err(HubError::BadRequest(
            "listen must be local (this hub only) or all (every interface)".into(),
        ));
    }
    let u = r.user.trim();
    if u.is_empty()
        || u.len() > 32
        || !u
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(HubError::BadRequest(
            "the SNMP user name may have letters, digits, - and _ (up to 32)".into(),
        ));
    }
    check_password("authentication", &r.auth_password)?;
    check_password("privacy", &r.priv_password)?;
    if r.auth_password == r.priv_password {
        return Err(HubError::BadRequest(
            "use two different passwords for authentication and privacy".into(),
        ));
    }
    Ok(())
}

/// How snmpd's `mbctl snmp-pass` reaches this hub: on this machine.
/// What magpiebox-snmp.sh reads. snmpd writes OIDs with a leading dot.
fn request_text(r: &Request, hub: &str, token: &str) -> String {
    format!(
        "action=on\nlisten={}\nuser={}\nauth={}\npriv={}\nhub={hub}\ntoken={token}\nbase=.{}\n",
        r.listen,
        r.user.trim(),
        r.auth_password,
        r.priv_password,
        mb_notify::snmp::DEFAULT_BASE_OID.trim_start_matches('.'),
    )
}

fn hub_url(state: &AppState) -> String {
    let l = state.cfg.server.listen;
    let scheme = if matches!(state.cfg.server.tls, TlsMode::Off) {
        "http"
    } else {
        "https"
    };
    let host = if l.ip().is_unspecified() || l.ip().is_loopback() {
        "127.0.0.1".to_string()
    } else if l.is_ipv6() {
        format!("[{}]", l.ip())
    } else {
        l.ip().to_string()
    };
    format!("{scheme}://{host}:{}", l.port())
}

/// Written whole (a new file renamed into place), readable by root only.
fn write_request(dir: &Path, text: &str) -> HubResult<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| HubError::Internal(anyhow::anyhow!("snmp folder: {e}")))?;
    let tmp = dir.join("request.new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| HubError::Internal(anyhow::anyhow!("snmp request: {e}")))?;
    f.write_all(text.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(|e| HubError::Internal(anyhow::anyhow!("snmp request: {e}")))?;
    std::fs::rename(&tmp, dir.join("request"))
        .map_err(|e| HubError::Internal(anyhow::anyhow!("snmp request: {e}")))?;
    Ok(())
}

/// Turn SNMP polling on (with a v3 user) or off. Admin; audited.
pub async fn set(state: &Arc<AppState>, caller: &Caller, r: Request) -> HubResult<Status> {
    caller.require(Permission::ManageNotifications)?;
    let now = status(state, caller)?;
    if let Some(why) = now.why_not {
        return Err(HubError::Conflict(why));
    }
    if now.pending {
        return Err(HubError::Conflict(
            "the last change is still being applied; try again in a moment".into(),
        ));
    }
    if r.on {
        check(&r)?;
    }
    let (user, actor, ip) = (caller.user.clone(), caller.actor.clone(), caller.ip.clone());
    let (on, listen, name) = (r.on, r.listen.clone(), r.user.trim().to_string());
    // A new read-only token each time; the one before is revoked.
    let token = state
        .write(move |tx| {
            if let Some(old) = db::get_setting(tx.conn, TOKEN_SETTING)? {
                if let Some((uid, tid)) = old.split_once(' ') {
                    let _ = users::revoke_token(tx.conn, uid, tid);
                }
                tx.conn
                    .execute("DELETE FROM settings WHERE key = ?1", [TOKEN_SETTING])?;
            }
            let secret = if on {
                let (secret, t) =
                    users::create_token(tx.conn, &user, TOKEN_NAME, Role::Viewer, None)?;
                db::set_setting(tx.conn, TOKEN_SETTING, &format!("{} {}", user.id, t.id))?;
                Some(secret)
            } else {
                None
            };
            tx.audit(
                &actor,
                if on {
                    "snmp.polling_on"
                } else {
                    "snmp.polling_off"
                },
                None,
                Some(&ip),
                if on {
                    serde_json::json!({ "listen": listen, "user": name })
                } else {
                    serde_json::json!({})
                },
            )?;
            Ok(secret)
        })
        .await?;
    let text = match token {
        Some(token) => request_text(&r, &hub_url(state), &token),
        None => "action=off\n".to_string(),
    };
    write_request(&dir(state), &text)?;
    status(state, caller)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(user: &str, a: &str, p: &str, listen: &str) -> Request {
        Request {
            on: true,
            listen: listen.into(),
            user: user.into(),
            auth_password: a.into(),
            priv_password: p.into(),
        }
    }

    #[test]
    fn requests_are_checked_like_the_root_service_does() {
        assert!(check(&req("monitor", "Authpass-1", "Privpass-2", "local")).is_ok());
        assert!(check(&req("monitor", "Authpass-1", "Privpass-2", "all")).is_ok());
        assert!(check(&req("monitor", "Authpass-1", "Privpass-2", "any")).is_err());
        assert!(check(&req("mon itor", "Authpass-1", "Privpass-2", "local")).is_err());
        assert!(check(&req("", "Authpass-1", "Privpass-2", "local")).is_err());
        assert!(check(&req("monitor", "short", "Privpass-2", "local")).is_err());
        // Quotes and spaces would break snmpd's configuration line.
        assert!(check(&req("monitor", "Auth\"pass1", "Privpass-2", "local")).is_err());
        assert!(check(&req("monitor", "Auth pass1", "Privpass-2", "local")).is_err());
        assert!(check(&req("monitor", "Same-pass1", "Same-pass1", "local")).is_err());
    }

    /// The root script takes what the hub writes, and refuses what `check`
    /// refuses (it runs the real script in its --validate mode).
    #[test]
    fn the_root_service_accepts_what_the_hub_writes() {
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packaging/snmp/magpiebox-snmp.sh"
        );
        let d = tempfile::tempdir().unwrap();
        let run = |text: &str| {
            let f = d.path().join("request");
            std::fs::write(&f, text).unwrap();
            let o = std::process::Command::new("bash")
                .arg(script)
                .arg("--validate")
                .arg(&f)
                .output()
                .unwrap();
            (
                o.status.success(),
                String::from_utf8_lossy(&o.stderr).to_string(),
            )
        };
        let token = format!("{}{}", crate::users::API_TOKEN_PREFIX, "a".repeat(32));
        for hub in [
            "https://127.0.0.1:8443",
            "http://127.0.0.1:8080",
            "https://[fd00::5]:8443",
            "https://10.1.2.3:443",
        ] {
            for listen in ["local", "all"] {
                let text = request_text(
                    &req("monitor", "Auth.pass~1", "Priv:pass/2", listen),
                    hub,
                    &token,
                );
                assert_eq!(run(&text), (true, String::new()), "{hub} {listen}");
            }
        }
        assert!(run("action=off\n").0);
        let bad = request_text(
            &req("monitor", "Auth\"pass1", "Privpass-2", "local"),
            "https://127.0.0.1:8443",
            &token,
        );
        assert!(!run(&bad).0);
        let bad = request_text(
            &req("monitor", "Authpass-1", "Privpass-2", "local"),
            "https://x:1;reboot",
            &token,
        );
        assert!(!run(&bad).0);
    }

    #[test]
    fn the_status_file_is_read() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(read_status(d.path()).state, "off");
        std::fs::write(
            d.path().join("status"),
            "state=on\nlisten=all\nuser=monitor\nmessage=SNMP polling is on\nat=2026-12-28T10:00:00Z\n",
        )
        .unwrap();
        std::fs::write(d.path().join("request"), "action=off\n").unwrap();
        let s = read_status(d.path());
        assert_eq!(
            (s.state.as_str(), s.listen.as_str(), s.user.as_str()),
            ("on", "all", "monitor")
        );
        assert!(s.pending);
    }
}
