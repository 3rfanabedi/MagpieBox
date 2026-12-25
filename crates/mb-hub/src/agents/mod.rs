//! Agents on other machines (ADR-007): enrolment, heartbeat, job hand-off
//! and offline detection. The agent port itself is in [`http`]; the per-job
//! repository endpoint in [`relay`].

pub mod ca;
pub mod http;
pub mod relay;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use mb_core::{auth::Permission, events::EventType};
use mb_proto::agent::{
    Assignment, EnrollRequest, EnrollResponse, HostInfo, JobResult, LinkReport, LogLine, PathsSize,
    ProbeTask, Progress, RenewResponse, Task,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc};

use crate::{
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
};

/// How long a poll waits for work before answering "nothing" (204).
pub const POLL_WAIT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Serialize)]
pub struct AgentRow {
    pub id: String,
    pub name: String,
    pub host: HostInfo,
    pub enrolled_at: String,
    pub enrolled_by: String,
    pub last_seen_at: Option<String>,
    pub last_ip: Option<String>,
    pub offline: bool,
    pub revoked_at: Option<String>,
    pub cert_not_after: String,
    pub cert_renewed_at: Option<String>,
    /// The last link test.
    pub link: Option<Link>,
}

/// A link test's result as stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub rtt_ms: f64,
    pub up_bytes_per_s: f64,
    pub down_bytes_per_s: f64,
    pub measured_at: String,
}

const COLS: &str = "id, name, host, enrolled_at, enrolled_by, last_seen_at, last_ip, offline, revoked_at, cert_not_after, cert_renewed_at, link";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRow> {
    let host: String = r.get(2)?;
    Ok(AgentRow {
        id: r.get(0)?,
        name: r.get(1)?,
        host: serde_json::from_str(&host).unwrap_or_default(),
        enrolled_at: r.get(3)?,
        enrolled_by: r.get(4)?,
        last_seen_at: r.get(5)?,
        last_ip: r.get(6)?,
        offline: r.get(7)?,
        revoked_at: r.get(8)?,
        cert_not_after: r.get(9)?,
        cert_renewed_at: r.get(10)?,
        link: r
            .get::<_, Option<String>>(11)?
            .and_then(|l| serde_json::from_str(&l).ok()),
    })
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<AgentRow>> {
    let mut st = c.prepare(&format!("SELECT {COLS} FROM agents ORDER BY name"))?;
    let rows = st.query_map([], row)?;
    rows.collect()
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<AgentRow>> {
    c.query_row(
        &format!("SELECT {COLS} FROM agents WHERE id = ?1"),
        [id],
        row,
    )
    .optional()
}

/// The agent presenting `fp`, and whether `fp` is its current certificate
/// (not the previous one, still accepted during a renewal).
fn by_fingerprint(c: &Connection, fp: &str) -> rusqlite::Result<Option<(AgentRow, bool, bool)>> {
    c.query_row(
        &format!(
            "SELECT {COLS}, cert_fingerprint = ?1, prev_cert_fingerprint IS NOT NULL FROM agents \
             WHERE (cert_fingerprint = ?1 OR prev_cert_fingerprint = ?1) AND revoked_at IS NULL"
        ),
        [fp],
        |r| Ok((row(r)?, r.get(12)?, r.get(13)?)),
    )
    .optional()
}

fn check_name(name: &str) -> HubResult<String> {
    let n = name.trim();
    if n.is_empty()
        || n.chars().count() > 64
        || !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return Err(HubError::BadRequest(
            "agent name: 1-64 letters, digits, '-', '_' or '.'".into(),
        ));
    }
    Ok(n.to_string())
}

/// What the hub keeps in memory about agents and their running jobs.
#[derive(Default)]
pub struct Registry {
    /// Work waiting for an agent's next poll (one job at a time per agent).
    pending: Mutex<HashMap<String, Assignment>>,
    wake: Mutex<HashMap<String, Arc<Notify>>>,
    /// Running jobs: messages from the agent go to the hub's job runner.
    jobs: Mutex<HashMap<String, JobChannel>>,
    /// Per-job repository endpoints (token → route).
    routes: Mutex<HashMap<String, relay::Route>>,
    /// Source sizes for first-backup estimates (source id → size, when):
    /// measured by link tests on agents, or on the hub. In memory only.
    sizes: Mutex<HashMap<String, (PathsSize, std::time::Instant)>>,
    /// The last inventory of each agent's host (agent id → it, when).
    inventories: Mutex<HashMap<String, (mb_proto::guest::Inventory, String)>>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry").finish_non_exhaustive()
    }
}

struct JobChannel {
    agent_id: String,
    tx: mpsc::UnboundedSender<JobMsg>,
    cancelled: bool,
}

/// What an agent reports about a job.
#[derive(Debug)]
pub enum JobMsg {
    Progress(Progress),
    Log(LogLine),
    Result(JobResult),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Registry {
    fn wake_for(&self, agent_id: &str) -> Arc<Notify> {
        lock(&self.wake)
            .entry(agent_id.to_string())
            .or_default()
            .clone()
    }

    /// Hand `a` to the agent at its next poll; messages about the job
    /// arrive on the returned channel.
    pub fn dispatch(&self, agent_id: &str, a: Assignment) -> mpsc::UnboundedReceiver<JobMsg> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.jobs).insert(
            a.job_id.clone(),
            JobChannel {
                agent_id: agent_id.to_string(),
                tx,
                cancelled: false,
            },
        );
        lock(&self.pending).insert(agent_id.to_string(), a);
        self.wake_for(agent_id).notify_one();
        rx
    }

    pub fn set_size(&self, source_id: &str, size: PathsSize) {
        lock(&self.sizes).insert(source_id.to_string(), (size, std::time::Instant::now()));
    }

    /// A size measured at most `max_age` ago.
    pub fn size(&self, source_id: &str, max_age: Duration) -> Option<PathsSize> {
        lock(&self.sizes)
            .get(source_id)
            .filter(|(_, at)| at.elapsed() <= max_age)
            .map(|(s, _)| s.clone())
    }

    pub fn set_inventory(&self, agent_id: &str, inv: mb_proto::guest::Inventory) {
        lock(&self.inventories).insert(agent_id.to_string(), (inv, util::now_str()));
    }

    /// The last inventory and when it was taken.
    pub fn inventory(&self, agent_id: &str) -> Option<(mb_proto::guest::Inventory, String)> {
        lock(&self.inventories).get(agent_id).cloned()
    }

    /// Something is waiting for or running on the agent.
    pub fn busy(&self, agent_id: &str) -> bool {
        lock(&self.pending).contains_key(agent_id)
            || lock(&self.jobs).values().any(|j| j.agent_id == agent_id)
    }

    /// The job is over on the hub side (done, failed or given up).
    pub fn forget_job(&self, job_id: &str) {
        if let Some(j) = lock(&self.jobs).remove(job_id) {
            let mut p = lock(&self.pending);
            if p.get(&j.agent_id).is_some_and(|a| a.job_id == job_id) {
                p.remove(&j.agent_id);
            }
        }
    }

    /// Ask the agent to stop: its next progress report gets 409.
    pub fn cancel(&self, job_id: &str) {
        if let Some(j) = lock(&self.jobs).get_mut(job_id) {
            j.cancelled = true;
        }
    }

    /// A message from `agent_id` about `job_id`. `Ok(true)`: cancelled.
    pub fn deliver(&self, agent_id: &str, job_id: &str, msg: JobMsg) -> HubResult<bool> {
        let jobs = lock(&self.jobs);
        let j = jobs
            .get(job_id)
            .filter(|j| j.agent_id == agent_id)
            .ok_or(HubError::NotFound)?;
        let _ = j.tx.send(msg);
        Ok(j.cancelled)
    }

    async fn next_for(&self, agent_id: &str, wait: Duration) -> Option<Assignment> {
        let wake = self.wake_for(agent_id);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = wake.notified();
            if let Some(a) = lock(&self.pending).remove(agent_id) {
                return Some(a);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    pub fn add_route(&self, token: String, route: relay::Route) {
        lock(&self.routes).insert(token, route);
    }

    pub fn remove_route(&self, token: &str) {
        lock(&self.routes).remove(token);
    }

    pub fn route(&self, token: &str) -> Option<relay::Route> {
        lock(&self.routes).get(token).cloned()
    }
}

/// A new one-time enrolment token: the secret is returned only now.
#[derive(Debug, Serialize)]
pub struct NewToken {
    pub id: String,
    pub name: String,
    pub token: String,
    pub expires_at: String,
    pub install: Install,
}

/// How to install an agent with a token.
#[derive(Debug, Serialize)]
pub struct Install {
    pub url: String,
    pub ca_fingerprint: String,
    pub pin: String,
    pub linux: String,
    /// Upgrade an installed agent (same installer, no token).
    pub linux_upgrade: String,
    /// PowerShell as Administrator (curl.exe ships with Windows 10 1803+
    /// and Server 2019+).
    pub windows: String,
    pub windows_upgrade: String,
    /// The MSI, and the msiexec line for it (RMM and group policy).
    pub windows_msi_url: String,
    pub windows_msi: String,
}

/// The agent port's public URL: `agents.public_url`, else this host's first
/// private IPv4 address (agents often cannot resolve the hub's name).
pub fn public_url(state: &AppState) -> String {
    state.cfg.agents.public_url.clone().unwrap_or_else(|| {
        let port = state
            .agent_addr
            .get()
            .map_or(state.cfg.agents.listen.port(), |a| a.port());
        let host = ca::primary_ipv4()
            .map(|ip| ip.to_string())
            .or_else(|| {
                std::fs::read_to_string("/proc/sys/kernel/hostname")
                    .ok()
                    .map(|h| h.trim().to_string())
            })
            .unwrap_or_else(|| "localhost".into());
        format!("https://{host}:{port}")
    })
}

pub fn install(state: &AppState, token: &str) -> HubResult<Install> {
    let ca = state
        .agent_ca
        .as_ref()
        .ok_or_else(|| HubError::Conflict("agents are turned off in hub.toml".into()))?;
    let url = public_url(state);
    let pin = ca.server_pin.clone();
    Ok(Install {
        linux: format!(
            "curl -fsS -k --pinnedpubkey '{pin}' {url}/agent/v1/install.sh | sh -s -- --url {url} --pin '{pin}' --token {token}"
        ),
        linux_upgrade: format!(
            "curl -fsS -k --pinnedpubkey '{pin}' {url}/agent/v1/install.sh | sh -s -- --url {url} --pin '{pin}'"
        ),
        windows: format!(
            "{fetch}; powershell -NoProfile -ExecutionPolicy Bypass -File \"$env:TEMP\\mb-install.ps1\" -Token {token}",
            fetch = ps_fetch(&url, &pin)
        ),
        windows_upgrade: format!(
            "{fetch}; powershell -NoProfile -ExecutionPolicy Bypass -File \"$env:TEMP\\mb-install.ps1\"",
            fetch = ps_fetch(&url, &pin)
        ),
        windows_msi_url: format!("{url}/agent/v1/download/windows-x86_64/magpiebox-agent.msi"),
        windows_msi: format!(
            "msiexec /i magpiebox-agent.msi /qn HUBURL={url} PIN=\"{pin}\" TOKEN={token}"
        ),
        url,
        ca_fingerprint: ca.ca_fingerprint.clone(),
        pin,
    })
}

/// Download the Windows installer script with the pinned key.
fn ps_fetch(url: &str, pin: &str) -> String {
    format!(
        "curl.exe -fsS -k --pinnedpubkey \"{pin}\" -o \"$env:TEMP\\mb-install.ps1\" {url}/agent/v1/install.ps1"
    )
}

pub async fn create_token(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    hours: u32,
) -> HubResult<NewToken> {
    caller.require(Permission::ManageAgents)?;
    let name = check_name(name)?;
    if !(1..=24 * 30).contains(&hours) {
        return Err(HubError::BadRequest("valid for 1-720 hours".into()));
    }
    let token = format!("mba_{}", util::random_token::<24>());
    let install = install(state, &token)?;
    let (id, hash) = (util::new_id(), util::sha256(token.as_bytes()));
    let expires = util::rfc3339(util::now() + time::Duration::hours(hours.into()));
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let (n2, id2, e2) = (name.clone(), id.clone(), expires.clone());
    state
        .write(move |tx| {
            if tx
                .conn
                .query_row("SELECT 1 FROM agents WHERE name = ?1", [&n2], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(HubError::Conflict(format!("an agent is already called {n2}")));
            }
            tx.conn.execute(
                "INSERT INTO agent_tokens (id, token_hash, name, created_at, created_by, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id2, hash, n2, util::now_str(), actor.name(), e2],
            )?;
            tx.audit(&actor, "agent.token_created", Some(&n2), Some(&ip), serde_json::json!({ "expires_at": e2 }))?;
            Ok(())
        })
        .await?;
    Ok(NewToken {
        id,
        name,
        token,
        expires_at: expires,
        install,
    })
}

pub async fn enroll(
    state: &Arc<AppState>,
    req: EnrollRequest,
    ip: &str,
) -> HubResult<EnrollResponse> {
    let ca = state
        .agent_ca
        .as_ref()
        .ok_or_else(|| HubError::Conflict("agents are turned off".into()))?;
    // Wrong tokens are counted per address (five per 15 minutes, like vault
    // unlocks), and the warning is written once per address and window, so
    // guessing can neither go fast nor fill the journal (DOS-04).
    let key = format!("enrol:{ip}");
    if !state.unlock_limiter.allowed(&key) {
        return Err(HubError::RateLimited);
    }
    let hash = util::sha256(req.token.trim().as_bytes());
    let found: Option<(String, String, String)> = {
        let h = hash.clone();
        state
            .db
            .call(move |c| {
                Ok(c.query_row(
                    "SELECT id, name, created_by FROM agent_tokens WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                    params![h, util::now_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
            })
            .await?
    };
    let Some((token_id, name, created_by)) = found else {
        state.unlock_limiter.record_failure(&key);
        if state.refusal_log.allowed(&key) {
            state.refusal_log.record_failure(&key);
            tracing::warn!(%ip, "agent enrolment with an unknown, used or expired token (further ones from this address in the next 15 minutes are not logged)");
        }
        return Err(HubError::Unauthorized);
    };
    let agent_id = util::new_id();
    let issued = ca
        .sign(&req.csr_pem, &agent_id)
        .map_err(|e| HubError::BadRequest(format!("{e:#}")))?;
    let host = serde_json::to_string(&req.host).map_err(anyhow::Error::from)?;
    let (aid, n2, ip2, fp, na) = (
        agent_id.clone(),
        name.clone(),
        ip.to_string(),
        issued.fingerprint.clone(),
        issued.not_after.clone(),
    );
    let hostname = req.host.hostname.clone();
    state
        .write(move |tx| {
            let now = util::now_str();
            tx.conn.execute(
                "INSERT INTO agents (id, name, cert_fingerprint, cert_not_after, host, enrolled_at, enrolled_by, last_seen_at, last_ip) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?8)",
                params![aid, n2, fp, na, host, now, created_by, ip2],
            )?;
            // Used exactly once, even if two enrolments race (the
            // transaction is rolled back then).
            let n = tx.conn.execute(
                "UPDATE agent_tokens SET used_at = ?2, agent_id = ?3 WHERE id = ?1 AND used_at IS NULL",
                params![token_id, now, aid],
            )?;
            if n != 1 {
                return Err(HubError::Unauthorized);
            }
            tx.audit(
                &crate::audit::Actor::System,
                "agent.enrolled",
                Some(&n2),
                Some(&ip2),
                serde_json::json!({ "agent_id": aid, "hostname": hostname }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::AgentEnrolled,
                    format!("Agent {n2} enrolled"),
                    format!("{hostname} ({ip2}) can now run backups for this hub."),
                )
                .with_payload(serde_json::json!({ "agent_id": aid })),
            )?;
            Ok(())
        })
        .await?;
    Ok(EnrollResponse {
        agent_id,
        name,
        cert_pem: issued.pem,
        ca_pem: ca.ca_pem.clone(),
    })
}

/// The enrolled, not revoked agent with this certificate. The first use of
/// a renewed certificate retires the previous one.
pub async fn identify(state: &Arc<AppState>, fingerprint: &str) -> HubResult<AgentRow> {
    let fp = fingerprint.to_string();
    let (agent, current, has_prev) = state
        .db
        .call(move |c| Ok(by_fingerprint(c, &fp)?))
        .await?
        .ok_or(HubError::Unauthorized)?;
    if current && has_prev {
        let id = agent.id.clone();
        state
            .db
            .call(move |c| {
                Ok(c.execute(
                    "UPDATE agents SET prev_cert_fingerprint = NULL WHERE id = ?1",
                    [id],
                )?)
            })
            .await?;
    }
    Ok(agent)
}

/// Whether the agent should ask for a new certificate now.
pub fn needs_renewal(state: &AppState, agent: &AgentRow) -> bool {
    util::parse_rfc3339(&agent.cert_not_after).is_none_or(|t| {
        t - util::now() < time::Duration::days(i64::from(state.cfg.agents.renew_days_before))
    })
}

/// A new certificate for a new key, for the agent presenting
/// `presented` (which stays valid until the new one is used).
pub async fn renew(
    state: &Arc<AppState>,
    agent: &AgentRow,
    presented: &str,
    csr_pem: &str,
    ip: &str,
) -> HubResult<RenewResponse> {
    let ca = state
        .agent_ca
        .as_ref()
        .ok_or_else(|| HubError::Conflict("agents are turned off".into()))?;
    let issued = ca
        .sign(csr_pem, &agent.id)
        .map_err(|e| HubError::BadRequest(format!("{e:#}")))?;
    let (id, name, prev, fp, na, ip2) = (
        agent.id.clone(),
        agent.name.clone(),
        presented.to_string(),
        issued.fingerprint.clone(),
        issued.not_after.clone(),
        ip.to_string(),
    );
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE agents SET cert_fingerprint = ?2, prev_cert_fingerprint = ?3, cert_not_after = ?4, \
                 cert_renewed_at = ?5, cert_warned = 0 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, fp, prev, na, util::now_str()],
            )?;
            tx.audit(
                &crate::audit::Actor::System,
                "agent.cert_renewed",
                Some(&name),
                Some(&ip2),
                serde_json::json!({ "agent_id": id, "not_after": na }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::AgentCertRenewed,
                    format!("Agent {name} renewed its certificate"),
                    format!("The new certificate is valid until {}.", util::human_time(&na)),
                )
                .with_payload(serde_json::json!({ "agent_id": id })),
            )?;
            Ok(())
        })
        .await?;
    Ok(RenewResponse {
        cert_pem: issued.pem,
        ca_pem: ca.ca_pem.clone(),
        not_after: issued.not_after,
    })
}

/// A poll: record that the agent is alive, then wait for work.
pub async fn poll(
    state: &Arc<AppState>,
    agent: &AgentRow,
    host: HostInfo,
    ip: &str,
) -> HubResult<Option<Assignment>> {
    let (id, name, ip2, was_offline) = (
        agent.id.clone(),
        agent.name.clone(),
        ip.to_string(),
        agent.offline,
    );
    let host_json = serde_json::to_string(&host).map_err(anyhow::Error::from)?;
    // An upgrade's outcome, reported once (the agent may repeat it if a
    // poll is lost: only a new report makes an event).
    let upgraded = host
        .upgrade
        .clone()
        .filter(|u| agent.host.upgrade.as_ref() != Some(u));
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE agents SET last_seen_at = ?2, last_ip = ?3, host = ?4, offline = 0 WHERE id = ?1",
                params![id, util::now_str(), ip2, host_json],
            )?;
            if let Some(u) = &upgraded {
                let ev = if u.ok {
                    NewEvent::new(
                        EventType::AgentUpgraded,
                        format!("Agent {name} upgraded to {}", u.to),
                        format!("It ran {} before.", u.from),
                    )
                } else {
                    NewEvent::new(
                        EventType::AgentUpgradeFailed,
                        format!("Agent {name} could not upgrade to {}", u.to),
                        format!("{}. It runs {} again.", u.message.trim_end_matches('.'), u.from),
                    )
                };
                tx.emit(ev.with_payload(serde_json::json!({ "agent_id": id, "from": u.from, "to": u.to })))?;
            }
            if was_offline {
                tx.emit(
                    NewEvent::new(
                        EventType::AgentOnline,
                        format!("Agent {name} is back online"),
                        format!("It connected from {ip2}."),
                    )
                    .with_payload(serde_json::json!({ "agent_id": id })),
                )?;
            }
            Ok(())
        })
        .await?;
    Ok(state.agents.next_for(&agent.id, POLL_WAIT).await)
}

/// The agent is alive (a report during a job).
pub async fn touch(state: &Arc<AppState>, agent_id: &str, ip: &str) {
    let (id, ip) = (agent_id.to_string(), ip.to_string());
    let _ = state
        .db
        .call(move |c| {
            Ok(c.execute(
                "UPDATE agents SET last_seen_at = ?2, last_ip = ?3 WHERE id = ?1",
                params![id, util::now_str(), ip],
            )?)
        })
        .await;
}

/// How long each direction of a link test runs.
pub const PROBE_SECONDS: u32 = 5;

/// Test the link to an idle, online agent (and measure `paths` there, for
/// first-backup estimates). The result is stored with the agent.
pub async fn probe(
    state: &Arc<AppState>,
    caller: &Caller,
    agent_id: &str,
    paths: Vec<String>,
) -> HubResult<LinkReport> {
    caller.require(Permission::RunJobs)?;
    let aid = agent_id.to_string();
    let agent = state
        .db
        .call(move |c| Ok(get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or(HubError::NotFound)?;
    if agent.offline {
        return Err(HubError::Conflict(format!(
            "agent {} is offline",
            agent.name
        )));
    }
    if state.agents.busy(&agent.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; test the link when it is done",
            agent.name
        )));
    }
    // Next poll (up to the long-poll wait) + the test + measuring paths.
    let limit = POLL_WAIT + Duration::from_secs(u64::from(PROBE_SECONDS) * 2 + 90);
    let task = Task::Probe(ProbeTask {
        seconds: PROBE_SECONDS,
        paths,
    });
    let report = match ask(state, &agent, task, limit, "the link test").await? {
        JobResult::Probe(r) => r,
        _ => {
            return Err(HubError::Internal(anyhow::anyhow!(
                "unexpected answer to a link test"
            )));
        }
    };
    let link = serde_json::to_string(&Link {
        rtt_ms: report.rtt_ms,
        up_bytes_per_s: report.up_bytes_per_s,
        down_bytes_per_s: report.down_bytes_per_s,
        measured_at: util::now_str(),
    })
    .map_err(anyhow::Error::from)?;
    let aid = agent.id.clone();
    state
        .db
        .call(move |c| {
            Ok(c.execute(
                "UPDATE agents SET link = ?2 WHERE id = ?1",
                params![aid, link],
            )?)
        })
        .await?;
    Ok(report)
}

/// The agent speaks a protocol this hub still works with (ADR-013: its own
/// and the one before).
pub fn check_protocol(agent: &AgentRow) -> HubResult<()> {
    if agent.host.protocol() < mb_proto::agent::MIN_PROTOCOL {
        return Err(HubError::Conflict(format!(
            "agent {} ({}) is too old for this hub ({}): upgrade it on the Agents page",
            agent.name,
            agent.host.agent_version,
            env!("CARGO_PKG_VERSION")
        )));
    }
    Ok(())
}

/// How an agent's version compares with the hub's (ADR-013).
#[derive(Debug, Clone, Serialize)]
pub struct UpgradeStatus {
    /// `current`, `available` (older, still works), `needed` (too old to
    /// work with this hub), `newer` (newer than the hub).
    pub status: &'static str,
    pub hub_version: String,
    /// The Upgrade button can do it; otherwise `why_not` says why.
    pub can_upgrade: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
}

/// The hub offers signed agent files for this platform.
pub fn upgrade_files(state: &AppState, host: &HostInfo) -> Result<(), String> {
    let dir = bin_dir(state);
    let sums = std::fs::read_to_string(dir.join(mb_proto::agent::AGENT_SUMS)).map_err(|_| {
        "this hub has no agent checksums (an older release or a development build)".to_string()
    })?;
    if !dir
        .join(format!("{}.sig", mb_proto::agent::AGENT_SUMS))
        .exists()
    {
        return Err("this hub's agent files are not signed (a development build)".into());
    }
    let exe = if host.os == "windows" { ".exe" } else { "" };
    let plat = format!("{}-{}", host.os, host.arch);
    for f in ["mb-agent", "restic"] {
        let name = format!("{plat}/{f}{exe}");
        if mb_proto::release::checksum_of(&sums, &name).is_none() {
            return Err(format!("this hub has no agent for {plat}"));
        }
    }
    Ok(())
}

pub fn upgrade_status(state: &AppState, agent: &AgentRow) -> UpgradeStatus {
    use std::cmp::Ordering;
    let hub = env!("CARGO_PKG_VERSION");
    let status = if agent.host.protocol() < mb_proto::agent::MIN_PROTOCOL {
        "needed"
    } else {
        match mb_proto::release::version_cmp(&agent.host.agent_version, hub) {
            Ordering::Less => "available",
            Ordering::Equal => "current",
            Ordering::Greater => "newer",
        }
    };
    let why_not = if !matches!(status, "available" | "needed") {
        None
    } else if agent.revoked_at.is_some() {
        Some("the agent was revoked".into())
    } else if !matches!(agent.host.os.as_str(), "linux" | "windows") {
        Some(format!(
            "agents on {} are upgraded with the install command",
            agent.host.os
        ))
    } else if mb_proto::release::version_cmp(&agent.host.agent_version, "0.9.1") == Ordering::Less {
        // Agents from before ADR-013 cannot upgrade themselves.
        Some("this agent is older than 0.9.1 and cannot upgrade itself: run the install command on it once".into())
    } else {
        upgrade_files(state, &agent.host).err()
    };
    UpgradeStatus {
        status,
        hub_version: hub.into(),
        can_upgrade: matches!(status, "available" | "needed") && why_not.is_none(),
        why_not,
    }
}

/// The Agents page's Upgrade button: the agent checks the files' signature
/// itself, swaps itself and goes back if the new program cannot reach the
/// hub. Refused while the agent runs a job (one task at a time). The
/// outcome arrives with a later poll (`agent.upgraded` /
/// `agent.upgrade_failed`).
pub async fn upgrade(
    state: &Arc<AppState>,
    caller: &Caller,
    agent_id: &str,
) -> HubResult<JobResult> {
    caller.require(Permission::ManageAgents)?;
    let aid = agent_id.to_string();
    let agent = state
        .db
        .call(move |c| Ok(get(c, &aid)?))
        .await?
        .ok_or(HubError::NotFound)?;
    if agent.offline {
        return Err(HubError::Conflict(format!(
            "agent {} is offline",
            agent.name
        )));
    }
    if state.agents.busy(&agent.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; upgrade it when the job is done",
            agent.name
        )));
    }
    let st = upgrade_status(state, &agent);
    if !st.can_upgrade {
        return Err(HubError::Conflict(st.why_not.unwrap_or_else(|| {
            format!(
                "agent {} already runs {}",
                agent.name, agent.host.agent_version
            )
        })));
    }
    let version = st.hub_version.clone();
    let (actor, ip, name, from, to) = (
        caller.actor.clone(),
        caller.ip.clone(),
        agent.name.clone(),
        agent.host.agent_version.clone(),
        version.clone(),
    );
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "agent.upgrade",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "from": from, "to": to }),
            )?;
            Ok(())
        })
        .await?;
    // Downloading and checking the files (tens of MB) takes a while.
    match ask(
        state,
        &agent,
        Task::Upgrade { version },
        POLL_WAIT + Duration::from_secs(300),
        "the upgrade",
    )
    .await
    {
        // The agent refused (a bad signature, a file it could not write…).
        Err(HubError::Unreachable(m)) => Err(HubError::Conflict(format!(
            "agent {} did not upgrade: {m}",
            agent.name
        ))),
        r => r,
    }
}

/// Hand a short task (not a job) to an idle agent and wait for its answer.
pub(crate) async fn ask(
    state: &Arc<AppState>,
    agent: &AgentRow,
    task: Task,
    limit: Duration,
    what: &str,
) -> HubResult<JobResult> {
    check_protocol(agent)?;
    let id = format!("ask-{}", util::new_id());
    let mut rx = state.agents.dispatch(
        &agent.id,
        Assignment {
            job_id: id.clone(),
            task,
        },
    );
    let got = tokio::time::timeout(limit, async {
        loop {
            match rx.recv().await {
                Some(JobMsg::Result(r)) => return Some(r),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await;
    state.agents.forget_job(&id);
    match got {
        Ok(Some(JobResult::Failed { message, .. })) => Err(HubError::Unreachable(message)),
        Ok(Some(r)) => Ok(r),
        Ok(None) => Err(HubError::Internal(anyhow::anyhow!(
            "the agent's channel closed"
        ))),
        Err(_) => Err(HubError::Unreachable(format!(
            "agent {} did not finish {what} in time",
            agent.name
        ))),
    }
}

/// How long listing a host's guests may take (large hosts, slow `qm`).
const INVENTORY_LIMIT: Duration = Duration::from_secs(120);

/// What the agent's host can back up: its virtual machines, containers
/// and file systems. Cached; `refresh` asks the agent again.
pub async fn inventory(
    state: &Arc<AppState>,
    caller: &Caller,
    agent_id: &str,
    refresh: bool,
) -> HubResult<serde_json::Value> {
    caller.require(Permission::Read)?;
    let aid = agent_id.to_string();
    let agent = state
        .db
        .call(move |c| Ok(get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or(HubError::NotFound)?;
    if !refresh && let Some((inv, at)) = state.agents.inventory(&agent.id) {
        return Ok(serde_json::json!({ "inventory": inv, "taken_at": at }));
    }
    caller.require(Permission::ManageSources)?;
    if agent.offline {
        return Err(HubError::Conflict(format!(
            "agent {} is offline",
            agent.name
        )));
    }
    if state.agents.busy(&agent.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; look again when it is done",
            agent.name
        )));
    }
    let inv = match ask(
        state,
        &agent,
        Task::Inventory { remote: None },
        POLL_WAIT + INVENTORY_LIMIT,
        "listing its guests",
    )
    .await?
    {
        JobResult::Inventory(i) => i,
        _ => {
            return Err(HubError::Internal(anyhow::anyhow!(
                "unexpected answer to an inventory"
            )));
        }
    };
    state.agents.set_inventory(&agent.id, inv);
    let (inv, at) = state
        .agents
        .inventory(&agent.id)
        .ok_or(HubError::NotFound)?;
    Ok(serde_json::json!({ "inventory": inv, "taken_at": at }))
}

/// Agents' certificates this close to expiry get a warning (once): an
/// agent that is offline for long cannot renew on its own.
pub const CERT_WARN_DAYS: i64 = 14;

/// Every 30 s: [`check`].
pub async fn run_monitor(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Err(e) = check(&state, util::now()).await {
            tracing::warn!(error = %e, "agent check failed");
        }
    }
}

/// Mark agents that stopped polling as offline (`agent.offline`, once) and
/// warn about certificates close to expiry (`agent.cert_expiring`, once).
pub async fn check(state: &Arc<AppState>, now: time::OffsetDateTime) -> HubResult<()> {
    let limit = time::Duration::minutes(state.cfg.agents.offline_minutes as i64);
    let cutoff = util::rfc3339(now - limit);
    let expiring = util::rfc3339(now + time::Duration::days(CERT_WARN_DAYS));
    state
        .write(move |tx| {
            let late: Vec<(String, String, Option<String>)> = {
                let mut st = tx.conn.prepare(
                    "SELECT id, name, last_seen_at FROM agents WHERE revoked_at IS NULL AND offline = 0 AND (last_seen_at IS NULL OR last_seen_at < ?1)",
                )?;
                st.query_map([&cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (id, name, seen) in late {
                tx.conn.execute("UPDATE agents SET offline = 1 WHERE id = ?1", [&id])?;
                tx.emit(
                    NewEvent::new(
                        EventType::AgentOffline,
                        format!("Agent {name} is offline"),
                        format!(
                            "No contact since {}. Its backups cannot run until it is back.",
                            seen.as_deref().map_or_else(|| "enrolment".to_string(), util::human_time)
                        ),
                    )
                    .with_payload(serde_json::json!({ "agent_id": id })),
                )?;
            }
            let old: Vec<(String, String, String)> = {
                let mut st = tx.conn.prepare(
                    "SELECT id, name, cert_not_after FROM agents WHERE revoked_at IS NULL AND cert_warned = 0 AND cert_not_after < ?1",
                )?;
                st.query_map([&expiring], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (id, name, until) in old {
                tx.conn.execute("UPDATE agents SET cert_warned = 1 WHERE id = ?1", [&id])?;
                tx.emit(
                    NewEvent::new(
                        EventType::AgentCertExpiring,
                        format!("Agent {name}'s certificate expires soon"),
                        format!(
                            "It is valid until {}. The agent renews it by itself when it is online; \
                             if it stays offline past that date, enrol it again.",
                            util::human_time(&until)
                        ),
                    )
                    .with_payload(serde_json::json!({ "agent_id": id })),
                )?;
            }
            Ok(())
        })
        .await
}

pub async fn revoke(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageAgents)?;
    let (id, actor, ip) = (id.to_string(), caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            let a = get(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if a.revoked_at.is_some() {
                return Err(HubError::Conflict(format!("{} is already revoked", a.name)));
            }
            tx.conn.execute(
                "UPDATE agents SET revoked_at = ?2 WHERE id = ?1",
                params![id, util::now_str()],
            )?;
            tx.conn.execute(
                "UPDATE sources SET enabled = 0, updated_at = ?2 WHERE agent_id = ?1",
                params![id, util::now_str()],
            )?;
            tx.audit(
                &actor,
                "agent.revoked",
                Some(&a.name),
                Some(&ip),
                serde_json::json!({ "agent_id": id }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::AgentRevoked,
                    format!("Agent {} revoked", a.name),
                    "Its certificate is refused from now on; its sources are disabled.".to_string(),
                )
                .with_payload(serde_json::json!({ "agent_id": id })),
            )?;
            Ok(())
        })
        .await
}

/// Where the binaries for installers are.
pub fn bin_dir(state: &AppState) -> PathBuf {
    state
        .cfg
        .agents
        .bin_dir
        .clone()
        .unwrap_or_else(|| state.cfg.storage.data_dir.join("agents/bin"))
}
