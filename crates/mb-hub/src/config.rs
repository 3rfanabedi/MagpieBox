//! Hub configuration: a TOML file with documented defaults.
//!
//! Unknown keys are rejected so that typos fail loudly at start-up.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/magpiebox/hub.toml";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub site: SiteConfig,
    pub log: LogConfig,
    pub security: SecurityConfig,
    pub metrics: MetricsConfig,
    pub disks: DisksConfig,
    pub backup: BackupConfig,
    pub scheduler: SchedulerConfig,
    pub connections: ConnectionsConfig,
    pub agents: AgentsConfig,
    pub peers: PeersConfig,
    pub updates: UpdatesConfig,
    pub tools: ToolsConfig,
    /// The file's text, as loaded (kept in the hub's own backup).
    #[serde(skip)]
    pub source_text: Option<String>,
}

/// The programs the hub runs (packaging/hub-tools.txt), installed by
/// install.sh. `check = false` stops reporting missing ones (for a
/// development hub that has only some of them).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ToolsConfig {
    pub check: bool,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        ToolsConfig { check: true }
    }
}

/// Checking for new releases (ADR-013 B). Releases are looked up on
/// GitHub only, never anywhere else. Whether the hub checks is a setting
/// on the Settings page (on by default); `check = false` here turns it off
/// for good (no outside calls at all).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdatesConfig {
    pub check: bool,
    /// Before 1.2.3 this chose the release list. `url = ""` still turns
    /// the check off; any other value is ignored (and logged at start-up).
    pub url: Option<String>,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        UpdatesConfig {
            check: true,
            url: None,
        }
    }
}

impl UpdatesConfig {
    /// Whether hub.toml allows the update check at all.
    pub fn allowed(&self) -> bool {
        self.check && self.url.as_deref().map(str::trim) != Some("")
    }

    /// A release list other than GitHub's that hub.toml still names.
    pub fn ignored_url(&self) -> Option<&str> {
        self.url.as_deref().map(str::trim).filter(|u| !u.is_empty())
    }
}

/// Links to other MagpieBox hubs (ADR-010, Phase 7).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PeersConfig {
    /// Accept pairing requests and peer calls.
    pub enabled: bool,
    /// How other hubs reach this one, e.g. `https://backup.site-a.lan:8443`.
    /// Default: offered at pairing from this host's names and the port.
    pub public_url: Option<String>,
    /// How often each peer's inventory is fetched.
    pub sync_seconds: u64,
    /// Warn at pairing when the clocks differ by more than this.
    pub max_clock_skew_seconds: u64,
    /// Allow links over plain HTTP (no pinned key). Only for tests.
    pub allow_http: bool,
    /// A call to a linked hub (pairing, sync, actions) gives up after this.
    pub call_timeout_seconds: u64,
}

impl Default for PeersConfig {
    fn default() -> Self {
        PeersConfig {
            enabled: true,
            public_url: None,
            sync_seconds: 60,
            max_clock_skew_seconds: 120,
            allow_http: false,
            call_timeout_seconds: 30,
        }
    }
}

/// Agents on other machines (ADR-007, Phase 5).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AgentsConfig {
    /// Accept agents. Off: no agent port is opened.
    pub enabled: bool,
    /// The agent port: mutual TLS with certificates from the agent CA.
    pub listen: SocketAddr,
    /// How agents reach this port, e.g. `https://backup.lan:8444`; shown
    /// in the install command. Default: this host's name and the port.
    pub public_url: Option<String>,
    /// No poll for this long: the agent is offline (`agent.offline`).
    pub offline_minutes: u64,
    /// Agents renew their certificate (valid two years) when it has fewer
    /// than this many days left.
    pub renew_days_before: u32,
    /// Agent and restic binaries served to installers, as
    /// `<os>-<arch>/mb-agent` and `<os>-<arch>/restic`
    /// (default `<data_dir>/agents/bin`).
    pub bin_dir: Option<PathBuf>,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        AgentsConfig {
            enabled: true,
            listen: SocketAddr::from(([0, 0, 0, 0], 8444)),
            public_url: None,
            offline_minutes: 10,
            renew_days_before: 90,
            bin_dir: None,
        }
    }
}

/// Network and cloud storage (ADR-005, Phase 4b).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ConnectionsConfig {
    /// The rclone binary: WebDAV (Nextcloud, ownCloud), Google Drive,
    /// OneDrive and other rclone remotes, and storage used as a source.
    /// Upstream rclone, 1.75.2 or newer (decision 2026-10-25).
    pub rclone: PathBuf,
    /// The OpenSSH client (SFTP); `ssh-keygen` and `ssh-keyscan` are
    /// expected next to it.
    pub ssh: PathBuf,
    /// Hub-managed mounts (NFS, SMB, rclone) and per-job credential files.
    pub run_dir: PathBuf,
    /// How long a reachability check may take.
    pub probe_seconds: u64,
    /// Stop a job when restic keeps retrying the storage this long.
    pub unreachable_minutes: u64,
}

impl Default for ConnectionsConfig {
    fn default() -> Self {
        ConnectionsConfig {
            rclone: PathBuf::from("/usr/local/bin/rclone"),
            ssh: PathBuf::from("/usr/bin/ssh"),
            run_dir: PathBuf::from("/run/magpiebox/net"),
            probe_seconds: 60,
            unreachable_minutes: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BackupConfig {
    /// Run backup, verification and restore jobs.
    pub enabled: bool,
    /// The restic binary (absolute path; restic 0.18.0 or newer).
    pub restic: PathBuf,
    /// Free space (MiB) a fallback storage keeps: a backup there is not
    /// started, or is stopped, below this (ADR-007 §4).
    pub fallback_reserve_mib: u64,
}

impl Default for BackupConfig {
    fn default() -> Self {
        BackupConfig {
            enabled: true,
            restic: PathBuf::from("/usr/bin/restic"),
            fallback_reserve_mib: 1024,
        }
    }
}

impl BackupConfig {
    pub fn fallback_reserve(&self) -> u64 {
        self.fallback_reserve_mib.saturating_mul(1 << 20)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DisksConfig {
    /// Detect and manage USB disks. Off: the hub runs without disk access
    /// (e.g. in a container used only for testing the UI).
    pub enabled: bool,
    /// Where disks are mounted (one directory per disk id).
    pub mount_root: PathBuf,
    /// The disk helper's socket (ADR-012). When it exists at start-up the
    /// hub formats, mounts and reads SMART through `mb-diskd`; otherwise it
    /// does so itself and needs the mount rights.
    pub helper_socket: PathBuf,
    /// A user's own disk with a MagpieBox folder is unmounted this many
    /// seconds after its last use, so it is safe to unplug between jobs.
    pub user_disk_idle_secs: u64,
}

impl Default for DisksConfig {
    fn default() -> Self {
        DisksConfig {
            enabled: true,
            mount_root: PathBuf::from("/run/magpiebox/mnt"),
            helper_socket: PathBuf::from(mb_disk::helper::DEFAULT_SOCKET),
            user_disk_idle_secs: 90,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// Generate and keep a self-signed certificate in `<data_dir>/tls/`.
    Auto,
    /// Use `cert_file` and `key_file`.
    Files,
    /// Plain HTTP. Only for a reverse proxy on the same host.
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub tls: TlsMode,
    pub cert_file: Option<PathBuf>,
    pub key_file: Option<PathBuf>,
    /// Extra DNS names / IPs for the auto-generated certificate.
    pub public_names: Vec<String>,
    /// Addresses of reverse proxies in front of the hub. A request from
    /// one of them is attributed to the visitor's address in its
    /// `X-Forwarded-For` header (sign-in limits, the audit log); from any
    /// other address the header is ignored.
    pub trusted_proxies: Vec<std::net::IpAddr>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SiteConfig {
    /// Human-readable site name shown in the UI and notifications.
    pub name: String,
    /// IANA time zone for schedules and displayed times (e.g.
    /// "Europe/Berlin"). Empty: the system time zone.
    pub timezone: String,
}

impl SiteConfig {
    /// The configured time zone, or the system's.
    pub fn time_zone(&self) -> Result<jiff::tz::TimeZone> {
        if self.timezone.trim().is_empty() {
            Ok(jiff::tz::TimeZone::system())
        } else {
            jiff::tz::TimeZone::get(self.timezone.trim()).with_context(|| {
                format!("site.timezone {:?} is not a known time zone", self.timezone)
            })
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerConfig {
    /// Create jobs from schedules, request disks, remind, mark missed.
    pub enabled: bool,
    /// How often the scheduler looks at the clock.
    pub tick_seconds: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        SchedulerConfig {
            enabled: true,
            tick_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing` filter, e.g. `info` or `mb_hub=debug,info`.
    pub level: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SecurityConfig {
    /// A session expires after this many minutes without activity.
    pub session_idle_minutes: u32,
    /// A session expires this many hours after login regardless of activity.
    pub session_max_hours: u32,
    /// Failed logins allowed per client address and per username in 15 min.
    pub max_failed_logins: u32,
    /// Require every admin to enable TOTP before they can do anything else.
    pub require_totp_for_admins: bool,
    /// Let webhooks, push services, the OTLP collector and the heartbeat
    /// monitor point at this machine (127.0.0.1, ::1) or a link-local
    /// address (169.254.x.x, where cloud metadata services live). Off by
    /// default so a web session cannot reach those (finding F-011); turn it
    /// on here when a collector or receiver runs on the hub machine itself.
    pub allow_internal_targets: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MetricsConfig {
    /// Serve `/metrics` without authentication (for a scraper on a trusted
    /// network). Default: require an API token.
    pub public: bool,
    /// net-snmp's `snmptrap`, for SNMP trap channels (default
    /// /usr/bin/snmptrap).
    pub snmptrap: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            listen: SocketAddr::from(([0, 0, 0, 0], 8443)),
            tls: TlsMode::Auto,
            cert_file: None,
            key_file: None,
            public_names: Vec::new(),
            trusted_proxies: Vec::new(),
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            data_dir: PathBuf::from("/var/lib/magpiebox"),
        }
    }
}

impl Default for SiteConfig {
    fn default() -> Self {
        SiteConfig {
            name: "default".to_string(),
            timezone: String::new(),
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig {
            format: LogFormat::Text,
            level: "info".to_string(),
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        SecurityConfig {
            session_idle_minutes: 12 * 60,
            session_max_hours: 7 * 24,
            max_failed_logins: 10,
            require_totp_for_admins: false,
            allow_internal_targets: false,
        }
    }
}

impl Config {
    /// Load from `path`. A missing file at the default path means "all
    /// defaults"; a missing file at an explicitly given path is an error.
    pub fn load(path: &Path, explicit: bool) -> Result<Config> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => String::new(),
            Err(e) => return Err(e).with_context(|| format!("read config {}", path.display())),
        };
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parse config {}", path.display()))?;
        cfg.validate()?;
        cfg.source_text = (!text.is_empty()).then_some(text);
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.server.tls == TlsMode::Files
            && (self.server.cert_file.is_none() || self.server.key_file.is_none())
        {
            bail!("server.tls = \"files\" needs both server.cert_file and server.key_file");
        }
        if !self.storage.data_dir.is_absolute() {
            bail!(
                "storage.data_dir must be an absolute path, got {}",
                self.storage.data_dir.display()
            );
        }
        let name = self.site.name.trim();
        if name.is_empty() || name.len() > 64 {
            bail!("site.name must be 1-64 characters");
        }
        if self.security.session_idle_minutes == 0 || self.security.session_max_hours == 0 {
            bail!("security.session_idle_minutes and session_max_hours must be > 0");
        }
        if !self.disks.mount_root.is_absolute() {
            bail!("disks.mount_root must be an absolute path");
        }
        self.site.time_zone()?;
        if !(5..=3600).contains(&self.scheduler.tick_seconds) {
            bail!("scheduler.tick_seconds must be 5-3600");
        }
        if !self.backup.restic.is_absolute() {
            bail!("backup.restic must be an absolute path");
        }
        let c = &self.connections;
        if !(c.rclone.is_absolute() && c.ssh.is_absolute() && c.run_dir.is_absolute()) {
            bail!(
                "connections.rclone, connections.ssh and connections.run_dir must be absolute paths"
            );
        }
        if !(5..=600).contains(&c.probe_seconds) {
            bail!("connections.probe_seconds must be 5-600");
        }
        if !(1..=1440).contains(&c.unreachable_minutes) {
            bail!("connections.unreachable_minutes must be 1-1440");
        }
        if !(2..=1440).contains(&self.agents.offline_minutes) {
            bail!("agents.offline_minutes must be 2-1440");
        }
        if !(1..=729).contains(&self.agents.renew_days_before) {
            bail!("agents.renew_days_before must be 1-729");
        }
        if let Some(u) = &self.agents.public_url
            && !u.starts_with("https://")
        {
            bail!("agents.public_url must start with https://");
        }
        if self.security.max_failed_logins == 0 {
            bail!("security.max_failed_logins must be > 0");
        }
        Ok(())
    }

    /// Cookies get the `Secure` flag whenever the hub itself speaks TLS.
    pub fn secure_cookies(&self) -> bool {
        self.server.tls != TlsMode::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_example_is_valid() {
        let c: Config =
            toml::from_str(include_str!("../../../packaging/hub.toml.example")).unwrap();
        c.validate().unwrap();
        assert_eq!(c.agents.renew_days_before, 90);
    }

    #[test]
    fn empty_file_gives_defaults() {
        let c: Config = toml::from_str("").unwrap();
        c.validate().unwrap();
        assert_eq!(c.server.listen.port(), 8443);
        assert_eq!(c.server.tls, TlsMode::Auto);
        assert_eq!(c.storage.data_dir, PathBuf::from("/var/lib/magpiebox"));
    }

    #[test]
    fn typos_are_rejected() {
        let err = toml::from_str::<Config>("[server]\nlisten_addr = \"0.0.0.0:1\"\n").unwrap_err();
        assert!(err.to_string().contains("listen_addr"), "{err}");
    }

    #[test]
    fn tls_files_requires_paths() {
        let c: Config = toml::from_str("[server]\ntls = \"files\"\n").unwrap();
        assert!(c.validate().is_err());
    }

    #[test]
    fn relative_data_dir_rejected() {
        let c: Config = toml::from_str("[storage]\ndata_dir = \"data\"\n").unwrap();
        assert!(c.validate().is_err());
    }

    #[test]
    fn missing_default_file_is_ok_but_explicit_is_not() {
        let p = Path::new("/nonexistent/magpiebox/hub.toml");
        assert!(Config::load(p, false).is_ok());
        assert!(Config::load(p, true).is_err());
    }

    /// hub.toml files from before 1.2.3 still load: `url = ""` turns the
    /// check off, any other release list is ignored (GitHub only).
    #[test]
    fn the_update_check_is_github_only_and_old_settings_still_load() {
        let c: Config = toml::from_str("").unwrap();
        assert!(c.updates.allowed() && c.updates.ignored_url().is_none());
        let c: Config = toml::from_str("[updates]\ncheck = false\n").unwrap();
        assert!(!c.updates.allowed());
        let c: Config = toml::from_str("[updates]\nurl = \"\"\n").unwrap();
        assert!(!c.updates.allowed());
        let c: Config =
            toml::from_str("[updates]\nurl = \"http://192.0.2.1:8480/releases.json\"\n").unwrap();
        assert!(c.updates.allowed());
        assert_eq!(
            c.updates.ignored_url(),
            Some("http://192.0.2.1:8480/releases.json")
        );
    }
}
