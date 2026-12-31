//! Hub ↔ agent protocol (ADR-007). The agent connects out to the hub's
//! agent port with its client certificate; all paths are under `/agent/v1`.
//!
//! | Call | Purpose |
//! |---|---|
//! | `GET /ca.pem` | the agent CA (no client certificate needed) |
//! | `POST /enroll` | one-time token + CSR → client certificate |
//! | `POST /poll` | heartbeat and long-poll for the next job (204: none); [`RENEW_HEADER`] asks for a renewal |
//! | `POST /renew` | CSR for a new key → a new client certificate |
//! | `POST /jobs/{id}/progress` | throttled progress; 409 = cancelled |
//! | `POST /jobs/{id}/log` | a log line |
//! | `POST /jobs/{id}/result` | how the job ended |
//! | `* /repo/{token}/…` | restic's REST backend for this job only |
//! | `GET /probe/ping`, `POST /probe/sink`, `GET /probe/source?bytes=` | link test (latency, upload, download) |

use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "/agent/v1";

/// Where the Linux agent's memory limit lives: a drop-in of its systemd
/// unit, written by the installer, and by the agent itself at start-up
/// when it is missing (agents installed before 1.2.10; an upgrade only
/// replaces the program). `systemctl edit mb-agent` (override.conf, read
/// after it) changes the limit.
pub const MEMORY_DROPIN_PATH: &str =
    "/etc/systemd/system/mb-agent.service.d/10-magpiebox-memory.conf";

/// The drop-in: a soft limit for the agent and the restic and hooks it
/// runs. A backup reads every file it saves, and Linux keeps them as cache
/// charged to the agent, pushing the machine's own useful cache (its
/// databases, its applications) out. Above the limit the kernel evicts the
/// agent's cache first; the programs are slowed only if their own memory
/// reaches it.
pub const MEMORY_DROPIN: &str = "# Written by MagpieBox. To change the limit: systemctl edit mb-agent\n[Service]\nMemoryHigh=1G\n";

/// The agent protocol this build speaks (ADR-013). Raised when a hub needs
/// something an older agent cannot do; a hub works with agents of its own
/// protocol and the one before ([`MIN_PROTOCOL`]).
pub const PROTOCOL: u32 = 1;
/// The oldest agent protocol this hub still works with.
pub const MIN_PROTOCOL: u32 = 1;

/// The agent files a hub offers, with their checksums and signature: under
/// `/agent/v1/download/` as `SHA256SUMS` and `SHA256SUMS.sig`; the names in
/// it are `<platform>/<file>` (e.g. `linux-x86_64/mb-agent`).
pub const AGENT_SUMS: &str = "SHA256SUMS";

/// Set on a poll answer when the agent's certificate should be renewed.
pub const RENEW_HEADER: &str = "x-mb-renew-certificate";

/// `POST /agent/v1/renew`, with the current client certificate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewRequest {
    /// PKCS#10 certificate request for a new key (PEM).
    pub csr_pem: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewResponse {
    pub cert_pem: String,
    pub ca_pem: String,
    /// RFC 3339.
    pub not_after: String,
}

/// `POST /agent/v1/enroll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    /// The one-time token from the hub's "Add agent" page.
    pub token: String,
    /// PKCS#10 certificate request for the agent's own key (PEM).
    pub csr_pem: String,
    pub host: HostInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollResponse {
    pub agent_id: String,
    pub name: String,
    pub cert_pem: String,
    pub ca_pem: String,
}

/// What the agent reports about its machine (enrolment and every poll).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    pub hostname: String,
    /// `linux`, `windows`, `macos`.
    pub os: String,
    /// `x86_64`, `aarch64`.
    pub arch: String,
    /// e.g. "Debian GNU/Linux 13 (trixie)".
    #[serde(default)]
    pub os_release: String,
    pub agent_version: String,
    #[serde(default)]
    pub restic_version: Option<String>,
    /// Virtualization and container platforms found on the machine, e.g.
    /// `proxmox`, `libvirt`, `incus`, `lxc`, `docker`, `xcpng`, `hyperv`,
    /// `virtualbox`.
    #[serde(default)]
    pub platforms: Vec<String>,
    /// [`PROTOCOL`] of the agent; 0 from agents before ADR-013 (protocol 1).
    #[serde(default)]
    pub protocol: u32,
    /// How the last upgrade ended, reported once after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<UpgradeReport>,
}

impl HostInfo {
    pub fn protocol(&self) -> u32 {
        self.protocol.max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpgradeReport {
    pub from: String,
    pub to: String,
    pub ok: bool,
    #[serde(default)]
    pub message: String,
}

/// `POST /agent/v1/poll` body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Poll {
    pub host: HostInfo,
    /// The job the agent is still running, if any (after a reconnect).
    #[serde(default)]
    pub running_job: Option<String>,
}

/// `POST /agent/v1/poll` answer (200): something to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub job_id: String,
    pub task: Task,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Task {
    /// Back up into the job's repository through the hub.
    Backup(BackupTask),
    /// Restore a snapshot onto this machine.
    Restore(RestoreTask),
    /// Measure the link to the hub (and optionally the size of a source).
    Probe(ProbeTask),
    /// List the virtual machines, containers and file systems here, or
    /// a remote pool's virtual machines.
    Inventory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<crate::guest::Remote>,
    },
    /// The SHA-256 fingerprint of an HTTPS server's certificate, or an SSH
    /// server's host key (`ssh://`), for the user to confirm before
    /// MagpieBox trusts it.
    Fingerprint { url: String },
    /// Log in to a database server and list its databases.
    DbInventory { conn: crate::db::DbConn },
    /// One folder's entries (empty: the roots), for choosing what to back
    /// up.
    ListDir {
        #[serde(default)]
        path: String,
    },
    /// Upgrade this agent (and its restic) to the hub's release: the agent
    /// fetches the files from `/agent/v1/download/`, checks them against
    /// the release key's signature, and swaps itself; it goes back if the
    /// new program cannot reach the hub.
    Upgrade { version: String },
}

/// A short link test: a few round trips, then upload and download for
/// `seconds` each. `paths`: also add up the files there (first-backup
/// estimates), within a time limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeTask {
    pub seconds: u32,
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkReport {
    /// Median round trip of a small request.
    pub rtt_ms: f64,
    pub up_bytes_per_s: f64,
    pub down_bytes_per_s: f64,
    #[serde(default)]
    pub size: Option<PathsSize>,
}

/// Regular files under a source's paths (symlinks not followed).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PathsSize {
    pub bytes: u64,
    pub files: u64,
    /// `false`: the time limit ran out; the numbers are a lower bound.
    pub complete: bool,
}

/// Restore `snapshot_id` into `target`, a new or empty directory on the
/// agent's machine. `Debug` hides the password.
#[derive(Clone, Serialize, Deserialize)]
pub struct RestoreTask {
    pub repo_path: String,
    pub password: String,
    pub snapshot_id: String,
    pub target: String,
    /// Only these paths of the snapshot (empty: all of it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Restore a guest backup as a new guest instead of into `target`.
    #[serde(default)]
    pub guest: Option<crate::guest::GuestRestore>,
    /// Restore a database backup into a server or a folder instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<crate::db::DbRestore>,
    /// restic `--limit-upload` / `--limit-download` in KiB/s, 0: none.
    /// Older agents ignore them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub limit_upload_kib: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub limit_download_kib: u32,
}

impl std::fmt::Debug for RestoreTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestoreTask")
            .field("snapshot_id", &self.snapshot_id)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// Secrets in here (the repository password) live only in memory on the
/// agent. `Debug` is implemented by hand and hides them.
#[derive(Clone, Serialize, Deserialize)]
pub struct BackupTask {
    /// Path of the job's restic REST backend on the agent port, e.g.
    /// `/agent/v1/repo/<token>/`; valid only while the job runs.
    pub repo_path: String,
    pub password: String,
    pub what: Producer,
    #[serde(default)]
    pub excludes: Vec<String>,
    pub tags: Vec<String>,
    /// restic `--host`.
    pub host: String,
    #[serde(default)]
    pub one_file_system: bool,
    #[serde(default)]
    pub hooks: Hooks,
    /// A full backup: read every file again (restic `--force`).
    #[serde(default)]
    pub full: bool,
    /// restic `--limit-upload` / `--limit-download` in KiB/s, 0: none.
    /// Older agents ignore them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub limit_upload_kib: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub limit_download_kib: u32,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

impl std::fmt::Debug for BackupTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupTask")
            .field("repo_path", &"<per-job>")
            .field("what", &self.what)
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

/// What the agent gives restic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Producer {
    /// Files and folders (absolute paths on the agent's machine).
    Paths { paths: Vec<String> },
    /// One file from a command's output, e.g. a database dump.
    Command {
        filename: String,
        command: Vec<String>,
    },
    /// Virtual machines or containers on the agent's host (a source): one
    /// snapshot per guest and run.
    Guests(crate::guest::Selection),
    /// One of them (a task; the hub resolves the selection first).
    Guest {
        platform: crate::guest::Platform,
        guest_kind: crate::guest::GuestKind,
        id: String,
        name: String,
        mode: crate::guest::GuestMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<crate::guest::Remote>,
    },
    /// Databases on a server (a source): one snapshot per database and run.
    Databases(crate::db::DbSelection),
    /// One of them, or the server's globals or files (a task).
    Database {
        conn: crate::db::DbConn,
        #[serde(flatten)]
        item: crate::db::DbItem,
        method: crate::db::Method,
        #[serde(default)]
        options: std::collections::BTreeMap<String, String>,
    },
}

/// Commands run on the agent before and after the backup (no shell).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Hooks {
    #[serde(default)]
    pub before: Option<Vec<String>>,
    /// Runs whether or not the backup worked (e.g. restart a service).
    #[serde(default)]
    pub after: Option<Vec<String>>,
    /// Per hook; default 600 s.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// `POST /agent/v1/jobs/{id}/progress`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    pub percent_done: f64,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub files_done: u64,
    pub total_files: u64,
    #[serde(default)]
    pub seconds_remaining: Option<u64>,
    /// Since this restic run started (agents before 1.0.1 send none).
    #[serde(default)]
    pub seconds_elapsed: u64,
    /// The files being read right now (at most a few, paths shortened).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_files: Vec<String>,
}

/// At most this many current files, each at most this long, are sent.
pub const CURRENT_FILES_MAX: usize = 4;
pub const CURRENT_FILE_CHARS: usize = 300;

/// The current files as sent: a few, each shortened from the front (the
/// end of a path says the most).
pub fn current_files(files: &[String]) -> Vec<String> {
    files
        .iter()
        .take(CURRENT_FILES_MAX)
        .map(|f| {
            let n = f.chars().count();
            if n <= CURRENT_FILE_CHARS {
                f.clone()
            } else {
                let tail: String = f.chars().skip(n - CURRENT_FILE_CHARS + 1).collect();
                format!("…{tail}")
            }
        })
        .collect()
}

/// `POST /agent/v1/jobs/{id}/log`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    /// `info`, `warning`, `error`.
    pub level: String,
    pub message: String,
}

/// `POST /agent/v1/jobs/{id}/result`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum JobResult {
    Backup(BackupDone),
    /// restic's restore summary (`mb_restic::RestoreSummary` as JSON).
    Restore {
        summary: serde_json::Value,
    },
    Probe(LinkReport),
    Inventory(crate::guest::Inventory),
    /// A guest restored as a new guest.
    GuestRestored {
        new_id: String,
        message: String,
    },
    /// Answer to [`Task::Fingerprint`].
    Fingerprint {
        sha256: String,
    },
    DbInventory(crate::db::DbInventory),
    /// Answer to [`Task::ListDir`].
    Listing(crate::fs::Listing),
    /// A database backup restored.
    DbRestored {
        message: String,
    },
    /// Answer to [`Task::Upgrade`]: checked, the swap starts now; the
    /// outcome comes in [`HostInfo::upgrade`] at a later poll.
    UpgradeStarted {
        from: String,
        to: String,
    },
    Failed {
        message: String,
        /// `hook_failed`, `source_missing`, `restic`, `unreachable`,
        /// `cancelled`, `internal`.
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupDone {
    pub snapshot_id: String,
    /// restic's backup summary (`mb_restic::BackupSummary` as JSON).
    pub summary: serde_json::Value,
    pub partial: bool,
    #[serde(default)]
    pub missing_paths: Vec<String>,
    #[serde(default)]
    pub item_errors: Vec<ItemError>,
    #[serde(default)]
    pub item_errors_dropped: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemError {
    pub item: String,
    pub during: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_limits_are_optional_both_ways() {
        // From a hub that does not know them: no limits.
        let old = r#"{"repo_path":"/r/","password":"x","what":{"kind":"paths","paths":["/a"]},"tags":[],"host":"h"}"#;
        let t: BackupTask = serde_json::from_str(old).unwrap();
        assert_eq!((t.limit_upload_kib, t.limit_download_kib), (0, 0));
        // No limits are not sent, so older agents see the same task.
        let j = serde_json::to_value(&t).unwrap();
        assert!(j.get("limit_upload_kib").is_none() && j.get("limit_download_kib").is_none());
        let t = BackupTask {
            limit_upload_kib: 512,
            ..t
        };
        let j = serde_json::to_value(&t).unwrap();
        assert_eq!(j["limit_upload_kib"], 512);
        assert!(j.get("limit_download_kib").is_none());
        let r: RestoreTask = serde_json::from_str(
            r#"{"repo_path":"/r/","password":"x","snapshot_id":"s","target":"/t","limit_download_kib":64}"#,
        )
        .unwrap();
        assert_eq!((r.limit_upload_kib, r.limit_download_kib), (0, 64));
    }
}
