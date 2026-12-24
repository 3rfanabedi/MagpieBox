//! Hypervisors reached over the network (ADR-007 §1a), through an agent
//! that can reach them; nothing is installed on the hypervisor.
//! - XCP-ng: the pool's XAPI with a password; the certificate is pinned to
//!   the fingerprint the user confirmed.
//! - Hyper-V: SSH with a key MagpieBox makes for the host
//!   ([`new_key`]); the host key is pinned like an SFTP host's.
//! - VMware: an ESXi host's shell over SSH, as for Hyper-V, or the vSphere
//!   API of ESXi or vCenter with a password, as for XCP-ng.
//!
//! The secret is in the vault and goes to the agent with each task only.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use mb_core::auth::Permission;
use mb_proto::{
    agent::{JobResult, Task},
    guest::{Inventory, Platform, Remote},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    agents::{self, AgentRow, POLL_WAIT},
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    util,
    vault::Tier,
};

const LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone, Serialize)]
pub struct HypervisorRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub fingerprint: String,
    pub username: String,
    pub agent_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HypervisorInput {
    pub name: String,
    #[serde(default = "xcpng")]
    pub kind: String,
    pub url: String,
    pub fingerprint: String,
    pub username: String,
    /// XCP-ng and the vSphere API: required when adding; empty on an
    /// update keeps the stored one. SSH (Hyper-V, ESXi): always empty.
    #[serde(default)]
    pub password: String,
    /// SSH: the key from [`new_key`] the host was set up with; empty on an
    /// update keeps the stored key.
    #[serde(default)]
    pub key_id: String,
    pub agent_id: String,
}

impl std::fmt::Debug for HypervisorInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HypervisorInput")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

fn xcpng() -> String {
    "xcpng".into()
}

fn secret_name(id: &str) -> String {
    format!("hypervisor/{id}/password")
}

const COLS: &str = "id, name, kind, url, fingerprint, username, agent_id, created_at, updated_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HypervisorRow> {
    Ok(HypervisorRow {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        url: r.get(3)?,
        fingerprint: r.get(4)?,
        username: r.get(5)?,
        agent_id: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<HypervisorRow>> {
    let mut st = c.prepare(&format!("SELECT {COLS} FROM hypervisors ORDER BY name"))?;
    let rows = st.query_map([], row)?;
    rows.collect()
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<HypervisorRow>> {
    c.query_row(
        &format!("SELECT {COLS} FROM hypervisors WHERE id = ?1"),
        [id],
        row,
    )
    .optional()
}

/// `ssh://host[:port]` (a bare `host` or `host:port` is accepted).
fn check_ssh_url(url: &str) -> HubResult<String> {
    let bad =
        || HubError::BadRequest("the address is the host's name or IP, optionally :port".into());
    let u = url.trim();
    let rest = u.strip_prefix("ssh://").unwrap_or(u);
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p.parse::<u16>().map_err(|_| bad())?)),
        _ => (rest, None),
    };
    let host = host.trim_matches(['[', ']']);
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c))
    {
        return Err(bad());
    }
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Ok(match port {
        Some(p) if p != 22 => format!("ssh://{host}:{p}"),
        _ => format!("ssh://{host}"),
    })
}

/// `https://host[:port]`.
fn check_url(url: &str) -> HubResult<String> {
    let u = url.trim().trim_end_matches('/');
    let host = u.strip_prefix("https://").unwrap_or("");
    if host.is_empty() || host.contains(['/', '?', '#', '@', ' ']) || u.len() > 255 {
        return Err(HubError::BadRequest(
            "the address is https:// and the host's name or IP (the pool master, ESXi host or vCenter)".into(),
        ));
    }
    Ok(u.to_string())
}

/// Reached over SSH with a key MagpieBox made: Hyper-V hosts, and ESXi
/// hosts given an `ssh://` address.
fn uses_key(kind: &str, url: &str) -> bool {
    kind == "hyperv" || (kind == "vmware" && url.trim().starts_with("ssh://"))
}

fn check(input: &HypervisorInput) -> HubResult<HypervisorInput> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(HubError::BadRequest("name: 1-64 characters".into()));
    }
    let (url, fp) = match (input.kind.as_str(), uses_key(&input.kind, &input.url)) {
        ("xcpng", _) | ("vmware", false) => {
            let fp: String = input
                .fingerprint
                .chars()
                .filter(|c| *c != ':')
                .collect::<String>()
                .to_ascii_lowercase();
            if fp.len() != 64 || !fp.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(HubError::BadRequest(
                    "fingerprint: the certificate's SHA-256 (64 hex digits)".into(),
                ));
            }
            (check_url(&input.url)?, fp)
        }
        ("hyperv", _) | ("vmware", true) => {
            if !input.password.is_empty() {
                return Err(HubError::BadRequest(
                    "over SSH a host is reached with a key, not a password".into(),
                ));
            }
            (
                check_ssh_url(&input.url)?,
                crate::sshkey::host_key(&input.fingerprint)?,
            )
        }
        _ => {
            return Err(HubError::BadRequest("kind: xcpng, hyperv or vmware".into()));
        }
    };
    let user = input.username.trim();
    if user.is_empty() || user.len() > 128 {
        return Err(HubError::BadRequest("user name: 1-128 characters".into()));
    }
    Ok(HypervisorInput {
        name: name.to_string(),
        kind: input.kind.clone(),
        url,
        fingerprint: fp,
        username: user.to_string(),
        password: input.password.clone(),
        key_id: input.key_id.clone(),
        agent_id: input.agent_id.clone(),
    })
}

/// A key pair made for a Hyper-V host that is being set up: kept in memory
/// (never on disk) until the connection is saved, for at most an hour.
struct Draft {
    made: Instant,
    private: Zeroizing<String>,
}

const DRAFT_LIFE: Duration = Duration::from_secs(3600);
static DRAFTS: LazyLock<Mutex<HashMap<String, Draft>>> = LazyLock::new(Mutex::default);

fn drafts() -> std::sync::MutexGuard<'static, HashMap<String, Draft>> {
    let mut d = DRAFTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    d.retain(|_, k| k.made.elapsed() < DRAFT_LIFE);
    d
}

#[derive(Debug, Serialize)]
pub struct NewKey {
    pub key_id: String,
    pub public_key: String,
    /// For the host's administrator. Hyper-V: PowerShell (as
    /// Administrator) for OpenSSH Server, a local user in Hyper-V
    /// Administrators, folder access, and this key. ESXi: shell commands
    /// that let the account log in with this key.
    pub setup_script: String,
}

/// The local account the Hyper-V setup script creates.
const DEFAULT_USER: &str = "magpiebox";
/// ESXi only lets accounts with the Administrator role use its shell.
const ESXI_USER: &str = "root";

/// A key pair for a new Hyper-V or ESXi (`kind` `vmware`) host connection
/// over SSH, and how to set the host up.
pub fn new_key(caller: &Caller, kind: &str, user: &str) -> HubResult<NewKey> {
    caller.require(Permission::ManageSources)?;
    let esxi = match kind {
        "" | "hyperv" => false,
        "vmware" => true,
        _ => {
            return Err(HubError::BadRequest(
                "keys are for hyperv and vmware hosts".into(),
            ));
        }
    };
    let user = match user.trim() {
        "" if esxi => ESXI_USER,
        "" => DEFAULT_USER,
        u if u.len() <= 20
            && u.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) =>
        {
            u
        }
        _ => {
            return Err(HubError::BadRequest(
                "user name: letters, digits, - _ . (at most 20)".into(),
            ));
        }
    };
    // ESXi's SSH server runs in FIPS mode: no Ed25519.
    let kp = if esxi {
        crate::sshkey::generate_ecdsa("magpiebox")?
    } else {
        crate::sshkey::generate("magpiebox")?
    };
    let key_id = util::random_token::<16>();
    {
        let mut d = drafts();
        if d.len() >= 32 {
            return Err(HubError::Conflict(
                "too many keys waiting; try again in an hour".into(),
            ));
        }
        d.insert(
            key_id.clone(),
            Draft {
                made: Instant::now(),
                private: kp.private,
            },
        );
    }
    Ok(NewKey {
        setup_script: if esxi {
            esxi_setup_script(user, &kp.public)
        } else {
            setup_script(user, &kp.public)
        },
        key_id,
        public_key: kp.public,
    })
}

/// The setup script of an existing SSH connection, with its key (Hyper-V:
/// to run again after VMs were added in new folders).
pub async fn setup_script_of(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
) -> HubResult<String> {
    caller.require(Permission::ManageSources)?;
    let hid = id.to_string();
    let h = state
        .db
        .call(move |c| Ok(get(c, &hid)?))
        .await?
        .ok_or(HubError::NotFound)?;
    if !uses_key(&h.kind, &h.url) {
        return Err(HubError::BadRequest(
            "only hosts reached over SSH have a setup script".into(),
        ));
    }
    let key = password(state, id).await?;
    let public = crate::sshkey::public_of(&key, "magpiebox")?;
    Ok(if h.kind == "vmware" {
        esxi_setup_script(&h.username, &public)
    } else {
        setup_script(&h.username, &public)
    })
}

fn draft_key(key_id: &str) -> HubResult<Zeroizing<String>> {
    drafts()
        .get(key_id)
        .map(|d| d.private.clone())
        .ok_or_else(|| {
            HubError::BadRequest(
                "the key expired or is unknown; start again to get a new one".into(),
            )
        })
}

/// For the host's administrator: everything MagpieBox needs, nothing more.
/// The account gets a random password nobody sees; it logs in with the key
/// only.
fn setup_script(user: &str, public_key: &str) -> String {
    format!(
        r#"# MagpieBox: prepare this Hyper-V host for agentless backups.
# Run in PowerShell as Administrator. Safe to run again.
$User = '{user}'
$Key  = '{public_key}'
$ErrorActionPreference = 'Stop'

# 1. OpenSSH Server (part of Windows Server 2019+ and Windows 10/11).
if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {{
    Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 | Out-Null
}}
Set-Service sshd -StartupType Automatic
Start-Service sshd
# Windows' own rule only covers private networks.
Set-NetFirewallRule -Name OpenSSH-Server-In-TCP -Profile Any

# 2. A local account that may manage Hyper-V and nothing else.
if (-not (Get-LocalUser -Name $User -ErrorAction SilentlyContinue)) {{
    $b = New-Object byte[] 24
    [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b)
    $pw = ConvertTo-SecureString ('Mb1!' + [Convert]::ToBase64String($b)) -AsPlainText -Force
    New-LocalUser -Name $User -Password $pw -PasswordNeverExpires `
        -Description 'MagpieBox backups (SSH key only)' | Out-Null
}}
# Hyper-V Administrators, and OpenSSH Users where sshd only admits that
# group (Windows Server 2025). By SID: names are translated.
foreach ($g in 'S-1-5-32-578', 'S-1-5-32-585') {{
    if ((Get-LocalGroup -SID $g -ErrorAction SilentlyContinue) -and
        -not (Get-LocalGroupMember -SID $g | Where-Object Name -like "*\$User")) {{
        Add-LocalGroupMember -SID $g -Member $User
    }}
}}

# 3. Read the VMs' files, write configuration exports and restores.
# The VMs' folders and the folders that hold them, so VMs created there
# later are covered too (run this again for VMs in new places).
$h = Get-VMHost
$vmDirs = @(Get-VM | ForEach-Object Path) + @(Get-VM | Get-VMHardDiskDrive | ForEach-Object {{ Split-Path $_.Path }})
$dirs = @($h.VirtualMachinePath, $h.VirtualHardDiskPath) + $vmDirs + @($vmDirs | ForEach-Object {{ Split-Path $_ }})
foreach ($d in ($dirs | Where-Object {{ $_ }} | Sort-Object -Unique)) {{
    if (-not (Test-Path $d)) {{ New-Item -ItemType Directory -Path $d | Out-Null }}
    icacls.exe $d /grant "${{User}}:(OI)(CI)M" /T /C /Q | Out-Null
}}

# 4. Its SSH key (sshd reads it from ProgramData, so no profile is needed).
$keys = Join-Path $env:ProgramData "ssh\magpiebox_authorized_keys"
Set-Content -Path $keys -Value $Key -Encoding ascii
icacls.exe $keys /inheritance:r /grant 'SYSTEM:F' /grant '*S-1-5-32-544:F' /grant "${{User}}:R" | Out-Null
$conf = Join-Path $env:ProgramData 'ssh\sshd_config'
if (-not (Select-String -Path $conf -Pattern "^Match User $User$" -Quiet)) {{
    Add-Content -Path $conf -Encoding ascii -Value "`r`nMatch User $User`r`n       AuthorizedKeysFile __PROGRAMDATA__/ssh/magpiebox_authorized_keys"
}}
Restart-Service sshd

# Compare this with the fingerprint MagpieBox shows:
& "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe" -l -f (Join-Path $env:ProgramData 'ssh\ssh_host_ed25519_key.pub')
"#
    )
}

/// For an ESXi host's shell (as root): the key for `user`, limited to
/// running commands. ESXi keeps `/etc/ssh/keys-<user>` across reboots.
fn esxi_setup_script(user: &str, public_key: &str) -> String {
    format!(
        r#"# MagpieBox: let this ESXi host accept MagpieBox's key.
# 1. Turn on SSH: Host Client > Manage > Services > TSM-SSH > Start, and set
#    its policy to "Start and stop with host".
# 2. Log in over SSH (or the ESXi Shell) as root and paste these lines.
#    The account must have the Administrator role (ESXi allows no less for
#    its shell). Safe to run again.
U='{user}'
K='no-port-forwarding,no-agent-forwarding,no-X11-forwarding,no-pty {public_key}'
mkdir -p "/etc/ssh/keys-$U"
F="/etc/ssh/keys-$U/authorized_keys"
grep -qxF "$K" "$F" 2>/dev/null || echo "$K" >> "$F"
chmod 600 "$F"
# Compare this with the fingerprint MagpieBox shows:
# (ESXi's SSH server runs in FIPS mode: only these two keys are offered.)
for k in /etc/ssh/ssh_host_ecdsa_key.pub /etc/ssh/ssh_host_rsa_key.pub; do /usr/lib/vmware/openssh/bin/ssh-keygen -l -f "$k"; done
"#
    )
}

async fn usable_agent(state: &Arc<AppState>, agent_id: &str) -> HubResult<AgentRow> {
    let aid = agent_id.to_string();
    let a = state
        .db
        .call(move |c| Ok(agents::get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or_else(|| HubError::BadRequest("no such agent".into()))?;
    if a.offline {
        return Err(HubError::Conflict(format!("agent {} is offline", a.name)));
    }
    if state.agents.busy(&a.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; try again when it is done",
            a.name
        )));
    }
    Ok(a)
}

/// What the user compares before saving, as the agent sees the server:
/// `{sha256}` of an HTTPS certificate (XCP-ng, vSphere), or
/// `{host_key, sha256}` of an SSH server (Hyper-V, ESXi; `sha256` as
/// `ssh-keygen -l` prints it).
pub async fn fingerprint(
    state: &Arc<AppState>,
    caller: &Caller,
    agent_id: &str,
    kind: &str,
    url: &str,
) -> HubResult<serde_json::Value> {
    caller.require(Permission::ManageSources)?;
    let hyperv = uses_key(kind, url);
    let url = if hyperv {
        check_ssh_url(url)?
    } else {
        check_url(url)?
    };
    let agent = usable_agent(state, agent_id).await?;
    let answer = match agents::ask(
        state,
        &agent,
        Task::Fingerprint { url },
        POLL_WAIT + LIMIT,
        if hyperv {
            "reading the host key"
        } else {
            "reading the certificate"
        },
    )
    .await?
    {
        JobResult::Fingerprint { sha256 } => sha256,
        _ => {
            return Err(HubError::Internal(anyhow::anyhow!(
                "unexpected answer to a fingerprint request"
            )));
        }
    };
    Ok(if hyperv {
        let key = crate::sshkey::host_key(&answer)?;
        serde_json::json!({ "sha256": crate::sshkey::fingerprint(&key)?, "host_key": key })
    } else {
        serde_json::json!({ "sha256": answer })
    })
}

/// Log in and list the pool (checks a new or changed connection).
async fn list_with(
    state: &Arc<AppState>,
    agent: &AgentRow,
    remote: Remote,
) -> HubResult<Inventory> {
    match agents::ask(
        state,
        agent,
        Task::Inventory {
            remote: Some(remote),
        },
        POLL_WAIT + LIMIT,
        "listing the pool's VMs",
    )
    .await?
    {
        JobResult::Inventory(i) => match i.problems.first() {
            Some(p) => Err(HubError::BadRequest(p.clone())),
            None => Ok(i),
        },
        _ => Err(HubError::Internal(anyhow::anyhow!(
            "unexpected answer to an inventory"
        ))),
    }
}

async fn password(state: &Arc<AppState>, id: &str) -> HubResult<Zeroizing<String>> {
    let name = secret_name(id);
    let v = state
        .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
        .await?
        .ok_or_else(|| HubError::Conflict("the hypervisor's password is missing".into()))?;
    String::from_utf8(v.to_vec())
        .map(Zeroizing::new)
        .map_err(|_| HubError::Internal(anyhow::anyhow!("stored secret is not UTF-8")))
}

/// A connection's kind is its platform's name.
fn platform_of(kind: &str) -> Option<Platform> {
    Platform::ALL.into_iter().find(|p| p.as_str() == kind)
}

/// The login for a task, and the agent that runs it.
pub async fn remote(state: &Arc<AppState>, id: &str) -> HubResult<(Remote, String)> {
    let hid = id.to_string();
    let h = state
        .db
        .call(move |c| Ok(get(c, &hid)?))
        .await?
        .ok_or_else(|| HubError::Conflict("the hypervisor connection was removed".into()))?;
    let pw = password(state, &h.id).await?;
    Ok((
        Remote {
            platform: platform_of(&h.kind),
            url: h.url,
            fingerprint: h.fingerprint,
            username: h.username,
            password: pw.to_string(),
        },
        h.agent_id,
    ))
}

/// The result of trying a hypervisor's details without saving them.
#[derive(Debug, Clone, Serialize)]
pub struct Trial {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<Inventory>,
}

/// `POST /hypervisors/test`: sign in with these details through the agent
/// and list the VMs, saving nothing. `id`: the saved connection being
/// edited (no new password or key then means its stored one).
pub async fn test(
    state: &Arc<AppState>,
    caller: &Caller,
    input: HypervisorInput,
    id: Option<&str>,
) -> HubResult<Trial> {
    caller.require(Permission::ManageSources)?;
    let r = async {
        let i = check(&input)?;
        let key = uses_key(&i.kind, &i.url);
        let secret = match (key, i.key_id.is_empty(), i.password.is_empty(), id) {
            (true, false, _, _) => draft_key(&i.key_id)?,
            (false, _, false, _) => Zeroizing::new(i.password.clone()),
            (_, _, _, Some(id)) => {
                let hid = id.to_string();
                let old = state
                    .db
                    .call(move |c| Ok(get(c, &hid)?))
                    .await?
                    .ok_or(HubError::NotFound)?;
                if old.kind != i.kind || uses_key(&old.kind, &old.url) != key {
                    return Err(HubError::BadRequest(
                        "a connection's kind and way of signing in cannot change".into(),
                    ));
                }
                password(state, id).await?
            }
            (true, true, _, None) => {
                return Err(HubError::BadRequest(
                    "make the key for this host first".into(),
                ));
            }
            (false, _, true, None) => {
                return Err(HubError::BadRequest("password: required".into()));
            }
        };
        let agent = usable_agent(state, &i.agent_id).await?;
        list_with(
            state,
            &agent,
            Remote {
                platform: platform_of(&i.kind),
                url: i.url.clone(),
                fingerprint: i.fingerprint.clone(),
                username: i.username.clone(),
                password: secret.to_string(),
            },
        )
        .await
    }
    .await;
    match r {
        Ok(inv) => Ok(Trial {
            ok: true,
            message: format!(
                "Signed in; {} VM{} found.",
                inv.guests.len(),
                if inv.guests.len() == 1 { "" } else { "s" }
            ),
            inventory: Some(inv),
        }),
        Err(HubError::BadRequest(m) | HubError::Unreachable(m) | HubError::Conflict(m)) => {
            Ok(Trial {
                ok: false,
                message: m,
                inventory: None,
            })
        }
        Err(e) => Err(e),
    }
}

pub async fn create(
    state: &Arc<AppState>,
    caller: &Caller,
    input: HypervisorInput,
) -> HubResult<HypervisorRow> {
    caller.require(Permission::ManageSources)?;
    let i = check(&input)?;
    let secret = match uses_key(&i.kind, &i.url) {
        true => draft_key(&i.key_id)?,
        false if i.password.is_empty() => {
            return Err(HubError::BadRequest("password: required".into()));
        }
        false => Zeroizing::new(i.password.clone()),
    };
    let agent = usable_agent(state, &i.agent_id).await?;
    let inv = list_with(
        state,
        &agent,
        Remote {
            platform: platform_of(&i.kind),
            url: i.url.clone(),
            fingerprint: i.fingerprint.clone(),
            username: i.username.clone(),
            password: secret.to_string(),
        },
    )
    .await?;
    let id = util::new_id();
    let (name, pw) = (secret_name(&id), secret);
    state
        .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
        .await?;
    let (actor, ip, id2, now) = (
        caller.actor.clone(),
        caller.ip.clone(),
        id.clone(),
        util::now_str(),
    );
    let vms = inv.guests.len();
    let r = state
        .write(move |tx| {
            if tx
                .conn
                .query_row("SELECT 1 FROM hypervisors WHERE name = ?1", [&i.name], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(HubError::Conflict(format!(
                    "a hypervisor is already called {}",
                    i.name
                )));
            }
            tx.conn.execute(
                &format!("INSERT INTO hypervisors ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)"),
                params![id2, i.name, i.kind, i.url, i.fingerprint, i.username, i.agent_id, now],
            )?;
            tx.audit(
                &actor,
                "hypervisor.added",
                Some(&i.name),
                Some(&ip),
                serde_json::json!({ "url": i.url, "fingerprint": i.fingerprint, "agent_id": i.agent_id }),
            )?;
            get(tx.conn, &id2)?.ok_or(HubError::NotFound)
        })
        .await;
    if r.is_err() {
        let name = secret_name(&id);
        let _ = state
            .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
            .await;
    } else {
        drafts().remove(&input.key_id);
        state.agents.set_inventory(&cache_key(&id), inv);
        tracing::info!(hypervisor = %id, vms, "hypervisor added");
    }
    r
}

pub async fn update(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: HypervisorInput,
) -> HubResult<HypervisorRow> {
    caller.require(Permission::ManageSources)?;
    let i = check(&input)?;
    let hid = id.to_string();
    let old = state
        .db
        .call(move |c| Ok(get(c, &hid)?))
        .await?
        .ok_or(HubError::NotFound)?;
    if i.kind != old.kind {
        return Err(HubError::BadRequest(
            "a connection's kind cannot change".into(),
        ));
    }
    let key = uses_key(&i.kind, &i.url);
    if key != uses_key(&old.kind, &old.url) {
        return Err(HubError::BadRequest(
            "SSH and the vSphere API use different logins: remove the connection and add it again"
                .into(),
        ));
    }
    // A new secret: a new key (SSH) or a new password.
    let new_secret = match (key, i.key_id.is_empty(), i.password.is_empty()) {
        (true, false, _) => Some(draft_key(&i.key_id)?),
        (false, _, false) => Some(Zeroizing::new(i.password.clone())),
        _ => None,
    };
    let pw = match &new_secret {
        Some(s) => s.clone(),
        None => password(state, id).await?,
    };
    let agent = usable_agent(state, &i.agent_id).await?;
    let inv = list_with(
        state,
        &agent,
        Remote {
            platform: platform_of(&i.kind),
            url: i.url.clone(),
            fingerprint: i.fingerprint.clone(),
            username: i.username.clone(),
            password: pw.to_string(),
        },
    )
    .await?;
    let changed_password = new_secret.is_some();
    if changed_password {
        let name = secret_name(id);
        state
            .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
            .await?;
        drafts().remove(&i.key_id);
    }
    let (actor, ip, id2) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    let r = state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE hypervisors SET name = ?2, url = ?3, fingerprint = ?4, username = ?5,
                 agent_id = ?6, updated_at = ?7 WHERE id = ?1",
                params![
                    id2,
                    i.name,
                    i.url,
                    i.fingerprint,
                    i.username,
                    i.agent_id,
                    util::now_str()
                ],
            )?;
            // Its sources' backups run on the agent that reaches it.
            tx.conn.execute(
                "UPDATE sources SET agent_id = ?2
                 WHERE json_extract(producer, '$.hypervisor_id') = ?1",
                params![id2, i.agent_id],
            )?;
            tx.audit(
                &actor,
                "hypervisor.changed",
                Some(&i.name),
                Some(&ip),
                serde_json::json!({
                    "url": i.url,
                    "fingerprint": i.fingerprint,
                    "fingerprint_changed": i.fingerprint != old.fingerprint,
                    "password_changed": changed_password,
                    "agent_id": i.agent_id,
                }),
            )?;
            get(tx.conn, &id2)?.ok_or(HubError::NotFound)
        })
        .await?;
    state.agents.set_inventory(&cache_key(id), inv);
    Ok(r)
}

/// Sources that back up guests through `id`.
fn users_of(c: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT name FROM sources WHERE json_extract(producer, '$.hypervisor_id') = ?1 ORDER BY name",
    )?;
    let rows = st.query_map([id], |r| r.get(0))?;
    rows.collect()
}

pub async fn delete(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id2) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let h = get(tx.conn, &id2)?.ok_or(HubError::NotFound)?;
            let used = users_of(tx.conn, &id2)?;
            if !used.is_empty() {
                return Err(HubError::Conflict(format!(
                    "sources use this hypervisor: {}",
                    used.join(", ")
                )));
            }
            tx.conn
                .execute("DELETE FROM hypervisors WHERE id = ?1", [&id2])?;
            tx.audit(
                &actor,
                "hypervisor.removed",
                Some(&h.name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await?;
    let name = secret_name(id);
    state
        .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
        .await
}

fn cache_key(id: &str) -> String {
    format!("hypervisor:{id}")
}

/// The pool's VMs (cached; `refresh` asks again).
pub async fn inventory(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    refresh: bool,
) -> HubResult<serde_json::Value> {
    caller.require(Permission::Read)?;
    if !refresh && let Some((inv, at)) = state.agents.inventory(&cache_key(id)) {
        return Ok(serde_json::json!({ "inventory": inv, "taken_at": at }));
    }
    caller.require(Permission::ManageSources)?;
    let (remote, agent_id) = remote(state, id).await?;
    let agent = usable_agent(state, &agent_id).await?;
    let inv = list_with(state, &agent, remote).await?;
    state.agents.set_inventory(&cache_key(id), inv);
    let (inv, at) = state
        .agents
        .inventory(&cache_key(id))
        .ok_or(HubError::NotFound)?;
    Ok(serde_json::json!({ "inventory": inv, "taken_at": at }))
}

/// Cache a fresh listing taken by a backup.
pub fn remember(state: &AppState, id: &str, inv: Inventory) {
    state.agents.set_inventory(&cache_key(id), inv);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(kind: &str, url: &str, fp: &str, password: &str) -> HypervisorInput {
        HypervisorInput {
            name: "hv".into(),
            kind: kind.into(),
            url: url.into(),
            fingerprint: fp.into(),
            username: "magpiebox".into(),
            password: password.into(),
            key_id: String::new(),
            agent_id: "a".into(),
        }
    }

    const HOST_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    #[test]
    fn hyperv_addresses_are_ssh() {
        assert_eq!(check_ssh_url("hv1.lan").unwrap(), "ssh://hv1.lan");
        assert_eq!(
            check_ssh_url("ssh://10.0.0.5:22").unwrap(),
            "ssh://10.0.0.5"
        );
        assert_eq!(
            check_ssh_url("10.0.0.5:2222").unwrap(),
            "ssh://10.0.0.5:2222"
        );
        assert_eq!(check_ssh_url("fe80::1").unwrap(), "ssh://[fe80::1]");
        for bad in ["", "-oProxyCommand=x", "a b", "h:x", "https://x"] {
            assert!(check_ssh_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn each_kind_checks_its_own_fields() {
        let h = check(&input("hyperv", "hv1", &format!("{HOST_KEY} comment"), "")).unwrap();
        assert_eq!(h.url, "ssh://hv1");
        assert_eq!(h.fingerprint, HOST_KEY, "the comment is dropped");
        // A Hyper-V host never takes a password, nor a certificate hash.
        assert!(check(&input("hyperv", "hv1", HOST_KEY, "secret")).is_err());
        assert!(check(&input("hyperv", "hv1", &"ab".repeat(32), "")).is_err());
        // XCP-ng keeps its HTTPS address and certificate hash.
        assert!(check(&input("xcpng", "https://pool", &"ab".repeat(32), "pw")).is_ok());
        assert!(check(&input("xcpng", "ssh://pool", &"ab".repeat(32), "pw")).is_err());
        assert!(check(&input("esxi", "https://x", &"ab".repeat(32), "pw")).is_err());
        // VMware takes either: the address decides.
        let v = check(&input("vmware", "ssh://esx1", HOST_KEY, "")).unwrap();
        assert_eq!(v.url, "ssh://esx1");
        assert!(check(&input("vmware", "ssh://esx1", HOST_KEY, "pw")).is_err());
        assert!(check(&input("vmware", "https://vcenter", &"ab".repeat(32), "pw")).is_ok());
        assert!(check(&input("vmware", "https://vcenter", HOST_KEY, "pw")).is_err());
        assert!(uses_key("vmware", "ssh://esx1") && !uses_key("vmware", "https://vc"));
        assert!(uses_key("hyperv", "hv1") && !uses_key("xcpng", "ssh://x"));
    }

    #[test]
    fn the_esxi_script_only_allows_commands() {
        let s = esxi_setup_script("root", HOST_KEY);
        assert!(s.contains("U='root'"));
        assert!(s.contains(&format!("no-pty {HOST_KEY}")));
        assert!(s.contains("/etc/ssh/keys-$U/authorized_keys"));
    }

    #[test]
    fn the_setup_script_names_the_user_and_key() {
        let s = setup_script("magpiebox", HOST_KEY);
        assert!(s.contains("$User = 'magpiebox'"));
        assert!(s.contains(HOST_KEY));
        assert!(s.contains("S-1-5-32-578"), "Hyper-V Administrators by SID");
        assert!(
            !s.contains("Administrators -Member"),
            "never the admin group"
        );
    }
}
