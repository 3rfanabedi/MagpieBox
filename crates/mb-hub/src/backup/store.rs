//! Rows of the backup engine: policies, sources, repositories, snapshots,
//! verifications, jobs and job logs. Plain synchronous functions on a
//! connection; callers wrap them in `state.write` / `db.call`.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use mb_core::{
    disk::DiskState,
    job::{JobEvent, JobKind, JobState, transition},
};
use mb_planner::retention::{self, Guards, Policy};
use mb_proto::agent::{Hooks, Producer};
pub use mb_restic::Bandwidth;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    error::{HubError, HubResult},
    util,
};

fn json_vec(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

fn u(v: Option<i64>) -> Option<u64> {
    v.and_then(|v| u64::try_from(v).ok())
}

fn i(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn conflict_on_unique(e: rusqlite::Error, what: &str) -> HubError {
    match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            HubError::Conflict(format!("{what} already exists"))
        }
        e => e.into(),
    }
}

fn check_name(name: &str) -> HubResult<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 64 || n.chars().any(char::is_control) {
        return Err(HubError::BadRequest(
            "name must be 1-64 printable characters".into(),
        ));
    }
    Ok(n.to_string())
}

// ------------------------------------------------------------- policies

#[derive(Debug, Clone, Serialize)]
pub struct PolicyRow {
    pub id: String,
    pub name: String,
    pub keep_last: u32,
    pub keep_hourly: u32,
    pub keep_daily: u32,
    pub keep_weekly: u32,
    pub keep_monthly: u32,
    pub keep_yearly: u32,
    pub guard_keep_newest: u32,
    pub guard_min_age_days: u32,
    pub created_at: String,
    pub updated_at: String,
}

impl PolicyRow {
    pub fn policy(&self) -> Policy {
        Policy {
            keep_last: self.keep_last,
            keep_hourly: self.keep_hourly,
            keep_daily: self.keep_daily,
            keep_weekly: self.keep_weekly,
            keep_monthly: self.keep_monthly,
            keep_yearly: self.keep_yearly,
        }
    }

    pub fn guards(&self) -> Guards {
        Guards {
            keep_newest: self.guard_keep_newest,
            min_age: time::Duration::days(self.guard_min_age_days.into()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyInput {
    pub name: String,
    #[serde(default)]
    pub keep_last: u32,
    #[serde(default)]
    pub keep_hourly: u32,
    #[serde(default)]
    pub keep_daily: u32,
    #[serde(default)]
    pub keep_weekly: u32,
    #[serde(default)]
    pub keep_monthly: u32,
    #[serde(default)]
    pub keep_yearly: u32,
    /// Default 3 (decision 2026-10-25); at least 1.
    pub guard_keep_newest: Option<u32>,
    /// Default 7 days.
    pub guard_min_age_days: Option<u32>,
}

impl PolicyInput {
    fn validated(&self) -> HubResult<(String, Policy, u32, u32)> {
        let name = check_name(&self.name)?;
        let p = Policy {
            keep_last: self.keep_last,
            keep_hourly: self.keep_hourly,
            keep_daily: self.keep_daily,
            keep_weekly: self.keep_weekly,
            keep_monthly: self.keep_monthly,
            keep_yearly: self.keep_yearly,
        };
        p.validate()
            .map_err(|e| HubError::BadRequest(e.to_string()))?;
        let d = Guards::default();
        let newest = self.guard_keep_newest.unwrap_or(d.keep_newest);
        let days = self
            .guard_min_age_days
            .unwrap_or(u32::try_from(d.min_age.whole_days()).unwrap_or(7));
        if newest == 0 || newest > 1000 {
            return Err(HubError::BadRequest(
                "guard_keep_newest must be 1-1000: the newest snapshot is never expired".into(),
            ));
        }
        if days > 3650 {
            return Err(HubError::BadRequest(
                "guard_min_age_days must be 0-3650".into(),
            ));
        }
        Ok((name, p, newest, days))
    }
}

const POLICY_COLS: &str = "id, name, keep_last, keep_hourly, keep_daily, keep_weekly, keep_monthly, \
                           keep_yearly, guard_keep_newest, guard_min_age_days, created_at, updated_at";

fn policy_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PolicyRow> {
    Ok(PolicyRow {
        id: r.get(0)?,
        name: r.get(1)?,
        keep_last: r.get(2)?,
        keep_hourly: r.get(3)?,
        keep_daily: r.get(4)?,
        keep_weekly: r.get(5)?,
        keep_monthly: r.get(6)?,
        keep_yearly: r.get(7)?,
        guard_keep_newest: r.get(8)?,
        guard_min_age_days: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

pub fn policies(c: &Connection) -> rusqlite::Result<Vec<PolicyRow>> {
    let mut st = c.prepare(&format!("SELECT {POLICY_COLS} FROM policies ORDER BY name"))?;
    let rows = st.query_map([], policy_row)?;
    rows.collect()
}

pub fn policy(c: &Connection, id: &str) -> rusqlite::Result<Option<PolicyRow>> {
    c.query_row(
        &format!("SELECT {POLICY_COLS} FROM policies WHERE id = ?1"),
        [id],
        policy_row,
    )
    .optional()
}

pub fn insert_policy(c: &Connection, input: &PolicyInput) -> HubResult<PolicyRow> {
    let (name, p, newest, days) = input.validated()?;
    let id = util::new_id();
    let now = util::now_str();
    c.execute(
        &format!(
            "INSERT INTO policies ({POLICY_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)"
        ),
        params![
            id,
            name,
            p.keep_last,
            p.keep_hourly,
            p.keep_daily,
            p.keep_weekly,
            p.keep_monthly,
            p.keep_yearly,
            newest,
            days,
            now
        ],
    )
    .map_err(|e| conflict_on_unique(e, "a policy with this name"))?;
    policy(c, &id)?.ok_or(HubError::NotFound)
}

pub fn update_policy(c: &Connection, id: &str, input: &PolicyInput) -> HubResult<PolicyRow> {
    let (name, p, newest, days) = input.validated()?;
    let n = c
        .execute(
            "UPDATE policies SET name = ?2, keep_last = ?3, keep_hourly = ?4, keep_daily = ?5,
                 keep_weekly = ?6, keep_monthly = ?7, keep_yearly = ?8, guard_keep_newest = ?9,
                 guard_min_age_days = ?10, updated_at = ?11 WHERE id = ?1",
            params![
                id,
                name,
                p.keep_last,
                p.keep_hourly,
                p.keep_daily,
                p.keep_weekly,
                p.keep_monthly,
                p.keep_yearly,
                newest,
                days,
                util::now_str()
            ],
        )
        .map_err(|e| conflict_on_unique(e, "a policy with this name"))?;
    if n == 0 {
        return Err(HubError::NotFound);
    }
    policy(c, id)?.ok_or(HubError::NotFound)
}

pub fn delete_policy(c: &Connection, id: &str) -> HubResult<PolicyRow> {
    let p = policy(c, id)?.ok_or(HubError::NotFound)?;
    let used: i64 = c.query_row(
        "SELECT COUNT(*) FROM sources WHERE policy_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if used > 0 {
        return Err(HubError::Conflict(format!(
            "policy {} is used by {used} source(s)",
            p.name
        )));
    }
    c.execute("DELETE FROM policies WHERE id = ?1", [id])?;
    Ok(p)
}

// -------------------------------------------------------------- sources

#[derive(Debug, Clone, Serialize)]
pub struct SourceRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub paths: Vec<String>,
    pub excludes: Vec<String>,
    pub one_file_system: bool,
    pub policy_id: String,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Back up this storage connection (mounted read-only for the job);
    /// `paths` are then relative to its root, empty meaning all of it.
    pub storage_id: Option<String>,
    /// Runs on this agent instead of the hub (ADR-007).
    pub agent_id: Option<String>,
    /// Instead of `paths`: a command's output (e.g. a database dump).
    pub producer: Option<Producer>,
    /// Commands before and after the backup (agents only).
    pub hooks: Option<Hooks>,
    /// How much each backup reads again.
    pub backup_type: BackupType,
    /// The folder its backups go to on each online storage (relative to
    /// that storage's folder); a storage not named: its top.
    pub dest_folders: BTreeMap<String, String>,
    /// Speed limits when its data crosses the network.
    pub bandwidth: Bandwidth,
}

impl SourceRow {
    /// The folder chosen on this destination, "" for its top.
    pub fn folder_on(&self, destination_id: &str) -> &str {
        self.dest_folders
            .get(destination_id)
            .map_or("", String::as_str)
    }
}

/// A job's folder on a storage: plain relative path, at most 8 levels.
pub fn check_job_folder(v: &str) -> HubResult<String> {
    let v = v.trim().trim_matches('/');
    let parts: Vec<&str> = v.split('/').filter(|p| !p.is_empty()).collect();
    if v.len() > 512
        || parts.len() > 8
        || parts.iter().any(|p| {
            *p == "."
                || *p == ".."
                || p.len() > 120
                || p.starts_with('-')
                || p.chars()
                    .any(|c| c.is_control() || "\\:*?\"<>|'".contains(c))
        })
    {
        return Err(HubError::BadRequest(format!(
            "folder {v:?}: a plain path inside the storage such as Backups/hub"
        )));
    }
    Ok(parts.join("/"))
}

/// How much each backup reads. restic stores only what changed either way,
/// and every snapshot restores in full; a full backup also reads the files
/// whose size and time look unchanged (catching changes those hide).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BackupType {
    /// Unchanged files (same size and time) are not read again.
    #[default]
    Incremental,
    /// Every file is read again (restic `--force`).
    Full,
    /// Full when the last full backup to that destination is this many
    /// days old, incremental otherwise.
    FullEvery { days: u32 },
}

/// The tag of a snapshot made by a full backup.
pub const FULL_TAG: &str = "mb-full";

impl BackupType {
    fn validated(self) -> HubResult<BackupType> {
        match self {
            BackupType::FullEvery { days } if !(1..=366).contains(&days) => Err(
                HubError::BadRequest("a full backup every 1 to 366 days".into()),
            ),
            t => Ok(t),
        }
    }
}

/// This run's type: a `FullEvery` job is full when its last full backup to
/// `destination_id` is old enough (or there is none yet).
pub fn run_type(
    c: &Connection,
    s: &SourceRow,
    destination_id: &str,
) -> rusqlite::Result<BackupType> {
    let BackupType::FullEvery { days } = s.backup_type else {
        return Ok(s.backup_type);
    };
    let last: Option<String> = c.query_row(
        // Forgotten ones count too: a retention policy that removes the
        // last full backup must not make the next run full again.
        "SELECT max(time) FROM snapshots WHERE source_id = ?1 AND destination_id = ?2
           AND EXISTS (SELECT 1 FROM json_each(tags) WHERE value = ?3)",
        params![s.id, destination_id, FULL_TAG],
        |r| r.get(0),
    )?;
    // An hour of slack: a daily schedule starts a few minutes early or late.
    let due = last
        .as_deref()
        .and_then(util::parse_rfc3339)
        .is_none_or(|t| {
            time::OffsetDateTime::now_utc() - t
                >= time::Duration::days(i64::from(days)) - time::Duration::hours(1)
        });
    Ok(if due {
        BackupType::Full
    } else {
        BackupType::Incremental
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceInput {
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    /// Read from a storage connection instead of this machine's folders.
    #[serde(default)]
    pub storage_id: Option<String>,
    #[serde(default)]
    pub excludes: Vec<String>,
    pub one_file_system: Option<bool>,
    pub policy_id: String,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub agent_id: Option<String>,
    /// `{"kind": "command", "filename": …, "command": [...]}`; `paths`
    /// stays empty then.
    #[serde(default)]
    pub producer: Option<Producer>,
    #[serde(default)]
    pub hooks: Option<Hooks>,
    /// Unset: incremental for a new job, unchanged for an edit.
    #[serde(default)]
    pub backup_type: Option<BackupType>,
    /// Unset: none for a new job, unchanged for an edit.
    #[serde(default)]
    pub dest_folders: Option<BTreeMap<String, String>>,
    /// Unset: none for a new job, unchanged for an edit.
    #[serde(default)]
    pub bandwidth: Option<Bandwidth>,
}

fn check_bandwidth(b: Bandwidth) -> HubResult<Bandwidth> {
    b.check().map_err(HubError::BadRequest)?;
    Ok(b)
}

/// Checked folders, without the empty ones (the top).
fn check_folders(m: &BTreeMap<String, String>) -> HubResult<BTreeMap<String, String>> {
    if m.len() > 32 {
        return Err(HubError::BadRequest("dest_folders: at most 32".into()));
    }
    let mut out = BTreeMap::new();
    for (k, v) in m {
        if k.is_empty() || k.len() > 64 || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(HubError::BadRequest(
                "dest_folders: not a storage id".into(),
            ));
        }
        let f = check_job_folder(v)?;
        if !f.is_empty() {
            out.insert(k.clone(), f);
        }
    }
    Ok(out)
}

fn check_command(what: &str, argv: &[String]) -> HubResult<()> {
    if argv.is_empty()
        || argv.len() > 64
        || argv.iter().any(|a| a.len() > 4096 || a.contains('\0'))
        || argv[0].trim().is_empty()
    {
        return Err(HubError::BadRequest(format!(
            "{what}: a program and up to 63 arguments"
        )));
    }
    Ok(())
}

/// What a source produces, checked: `None` for plain paths.
fn check_producer(p: &Option<Producer>) -> HubResult<Option<Producer>> {
    match p {
        None | Some(Producer::Paths { .. }) => Ok(None),
        Some(Producer::Command { filename, command }) => {
            let f = filename.trim();
            if f.is_empty()
                || f.len() > 200
                || f.contains('/')
                || f.contains('\\')
                || f.starts_with('.')
                || f.chars().any(char::is_control)
            {
                return Err(HubError::BadRequest(
                    "the file name for a command's output: 1-200 characters, no '/'".into(),
                ));
            }
            check_command("command", command)?;
            Ok(Some(Producer::Command {
                filename: f.to_string(),
                command: command.clone(),
            }))
        }
        Some(Producer::Guests(sel)) => {
            let ids = sel.include.iter().chain(&sel.exclude);
            if ids.clone().count() > 1000
                || ids
                    .into_iter()
                    .any(|i| i.is_empty() || i.len() > 200 || i.chars().any(char::is_control))
            {
                return Err(HubError::BadRequest("bad guest id in the selection".into()));
            }
            if !sel.all && sel.include.is_empty() {
                return Err(HubError::BadRequest(
                    "choose the virtual machines or containers to back up, or all of them".into(),
                ));
            }
            Ok(Some(Producer::Guests(sel.clone())))
        }
        Some(Producer::Guest { .. }) => Err(HubError::BadRequest(
            "a source selects guests with \"guests\"".into(),
        )),
        Some(Producer::Databases(sel)) => {
            let names = sel.include.iter().chain(&sel.exclude);
            if names.clone().count() > 1000
                || names
                    .into_iter()
                    .any(|n| n.is_empty() || n.len() > 128 || n.contains('\0'))
            {
                return Err(HubError::BadRequest(
                    "bad database name in the selection".into(),
                ));
            }
            if !sel.all && sel.include.is_empty() {
                return Err(HubError::BadRequest(
                    "choose the databases to back up, or all of them".into(),
                ));
            }
            // MySQL: lock the tables; Neo4j: stop the server for the dump.
            if sel.options.iter().any(|(k, v)| {
                !["lock_tables", "stop_server"].contains(&k.as_str())
                    || !["true", "false"].contains(&v.as_str())
            }) {
                return Err(HubError::BadRequest(
                    "database options: lock_tables, stop_server (true or false)".into(),
                ));
            }
            Ok(Some(Producer::Databases(sel.clone())))
        }
        Some(Producer::Database { .. }) => Err(HubError::BadRequest(
            "a source selects databases with \"databases\"".into(),
        )),
    }
}

fn check_hooks(h: &Option<Hooks>, on_agent: bool) -> HubResult<Option<Hooks>> {
    let Some(h) = h
        .as_ref()
        .filter(|h| h.before.is_some() || h.after.is_some())
    else {
        return Ok(None);
    };
    if !on_agent {
        return Err(HubError::BadRequest(
            "commands before and after a backup run on agents only".into(),
        ));
    }
    if let Some(b) = &h.before {
        check_command("command before", b)?;
    }
    if let Some(a) = &h.after {
        check_command("command after", a)?;
    }
    if h.timeout_seconds
        .is_some_and(|t| !(1..=86_400).contains(&t))
    {
        return Err(HubError::BadRequest(
            "hook time limit: 1-86400 seconds".into(),
        ));
    }
    Ok(Some(h.clone()))
}

/// Absolute and normalised: `..` is refused; `.` and trailing slashes are
/// dropped.
pub fn check_abs_path(p: &str) -> HubResult<String> {
    let path = Path::new(p);
    let bad = || HubError::BadRequest(format!("{p:?} must be an absolute, normalised path"));
    if !path.is_absolute() || p.contains('\0') || p.len() > 4096 {
        return Err(bad());
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(bad());
    }
    let norm: std::path::PathBuf = path.components().collect();
    Ok(norm.display().to_string())
}

/// A Windows path on an agent: `C:\\…` (`/` is accepted and turned into
/// `\\`), absolute and normalised like [`check_abs_path`]. Checked as text,
/// so the hub (Linux) judges it the same way Windows would.
pub fn check_windows_path(p: &str) -> HubResult<String> {
    let bad = || {
        HubError::BadRequest(format!(
            "{p:?} must be an absolute Windows path like C:\\Users"
        ))
    };
    let s = p.replace('/', "\\");
    let b = s.as_bytes();
    if b.len() < 3
        || !b[0].is_ascii_alphabetic()
        || b[1] != b':'
        || b[2] != b'\\'
        || s.len() > 4096
        || s.chars().any(|c| c.is_control() || "<>\"|?*".contains(c))
        || s[2..].contains(':')
    {
        return Err(bad());
    }
    let parts: Vec<&str> = s[3..]
        .split('\\')
        .filter(|x| !x.is_empty() && *x != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(bad());
    }
    Ok(format!(
        "{}:\\{}",
        b[0].to_ascii_uppercase() as char,
        parts.join("\\")
    ))
}

/// Whether `p` is written as a Windows path (`C:\\…` or `C:/…`).
pub fn is_windows_path(p: &str) -> bool {
    let b = p.trim().as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// A path on an agent: Windows or Unix form, as the agent's system uses.
pub fn check_agent_path(p: &str, os: &str) -> HubResult<String> {
    match (os == "windows", is_windows_path(p)) {
        (true, true) => check_windows_path(p.trim()),
        (false, false) => check_abs_path(p.trim()),
        (true, false) => Err(HubError::BadRequest(format!(
            "{p:?}: this agent runs Windows; use a path like C:\\Users"
        ))),
        (false, true) => Err(HubError::BadRequest(format!(
            "{p:?}: this agent does not run Windows; use a path like /home"
        ))),
    }
}

/// A folder inside a storage connection: relative, no `..`.
fn check_rel_path(p: &str) -> HubResult<String> {
    let p = p.trim().trim_matches('/');
    let bad = || {
        HubError::BadRequest(format!(
            "{p:?} must be a folder inside the storage, like photos/2024"
        ))
    };
    if p.is_empty() || p.len() > 4096 || p.chars().any(char::is_control) {
        return Err(bad());
    }
    let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    if parts.iter().any(|x| *x == ".." || *x == ".") {
        return Err(bad());
    }
    Ok(parts.join("/"))
}

impl SourceInput {
    fn validated(&self) -> HubResult<(String, Vec<String>, Vec<String>)> {
        let name = check_name(&self.name)?;
        let from_storage = self.storage_id.as_deref().is_some_and(|s| !s.is_empty());
        let on_agent = self.agent_id.as_deref().is_some_and(|s| !s.is_empty());
        if from_storage && on_agent {
            return Err(HubError::BadRequest(
                "a source reads either from a storage connection or on an agent".into(),
            ));
        }
        let guests = matches!(self.producer, Some(Producer::Guests(_)));
        if guests && !on_agent {
            return Err(HubError::BadRequest(
                "virtual machines and containers are backed up by the agent on their host".into(),
            ));
        }
        let command = guests
            || matches!(
                self.producer,
                Some(Producer::Command { .. } | Producer::Databases(_))
            );
        if command && !self.paths.is_empty() {
            return Err(HubError::BadRequest(
                "a command or guest source has no paths".into(),
            ));
        }
        if (!from_storage && !command && self.paths.is_empty()) || self.paths.len() > 100 {
            return Err(HubError::BadRequest("a source needs 1-100 paths".into()));
        }
        let mut paths = Vec::new();
        for p in &self.paths {
            // On an agent either form; `agent_columns` checks it against the
            // agent's system.
            let p = if from_storage {
                check_rel_path(p)?
            } else if on_agent && is_windows_path(p) {
                check_windows_path(p.trim())?
            } else {
                check_abs_path(p.trim())?
            };
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        let mut excludes = Vec::new();
        for e in &self.excludes {
            let e = e.trim();
            if e.is_empty() {
                continue;
            }
            if e.len() > 4096 || e.chars().any(char::is_control) {
                return Err(HubError::BadRequest(format!("bad exclude pattern {e:?}")));
            }
            excludes.push(e.to_string());
        }
        Ok((name, paths, excludes))
    }
}

const SOURCE_COLS: &str = "id, name, kind, paths, excludes, one_file_system, policy_id, enabled, \
                           created_at, updated_at, storage_id, agent_id, producer, hooks, backup_type, \
                           dest_folders, bandwidth";

fn source_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRow> {
    Ok(SourceRow {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        paths: json_vec(&r.get::<_, String>(3)?),
        excludes: json_vec(&r.get::<_, String>(4)?),
        one_file_system: r.get::<_, i64>(5)? != 0,
        policy_id: r.get(6)?,
        enabled: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        storage_id: r.get(10)?,
        agent_id: r.get(11)?,
        producer: r
            .get::<_, Option<String>>(12)?
            .and_then(|j| serde_json::from_str(&j).ok()),
        hooks: r
            .get::<_, Option<String>>(13)?
            .and_then(|j| serde_json::from_str(&j).ok()),
        backup_type: r
            .get::<_, Option<String>>(14)?
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default(),
        dest_folders: serde_json::from_str(&r.get::<_, String>(15)?).unwrap_or_default(),
        bandwidth: serde_json::from_str(&r.get::<_, String>(16)?).unwrap_or_default(),
    })
}

/// An enrolled, not revoked agent.
fn require_agent(c: &Connection, input: &SourceInput) -> HubResult<Option<String>> {
    let Some(id) = input.agent_id.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match crate::agents::get(c, id)? {
        Some(a) if a.revoked_at.is_none() => {
            for p in &input.paths {
                check_agent_path(p, &a.host.os)?;
            }
            Ok(Some(id.to_string()))
        }
        _ => Err(HubError::BadRequest("unknown or revoked agent".into())),
    }
}

/// The agent, producer and hooks columns, as stored.
fn agent_columns(
    c: &Connection,
    input: &SourceInput,
) -> HubResult<(Option<String>, Option<String>, Option<String>)> {
    let mut agent = require_agent(c, input)?;
    let producer = check_producer(&input.producer)?;
    // A remote pool is backed up by the agent its connection names.
    if let Some(Producer::Guests(sel)) = &producer {
        match (&sel.hypervisor_id, sel.platform.is_remote()) {
            (Some(h), true) => {
                let hv = crate::hypervisors::get(c, h)?
                    .ok_or_else(|| HubError::BadRequest("unknown hypervisor connection".into()))?;
                if hv.kind != sel.platform.as_str() {
                    return Err(HubError::BadRequest(format!(
                        "{} is not a {} connection",
                        hv.name,
                        sel.platform.label()
                    )));
                }
                agent = Some(hv.agent_id);
            }
            (None, true) if sel.platform.only_remote() => {
                return Err(HubError::BadRequest(format!(
                    "choose the {} connection to back up",
                    sel.platform.label()
                )));
            }
            (Some(_), false) => {
                return Err(HubError::BadRequest(format!(
                    "{} guests are on the agent's own host, not a connection",
                    sel.platform.label()
                )));
            }
            (None, _) => {}
        }
    }
    // Databases are backed up where their connection's tools run: its
    // agent, or the hub.
    if let Some(Producer::Databases(sel)) = &producer {
        let db = crate::databases::get(c, &sel.connection_id)?
            .ok_or_else(|| HubError::BadRequest("unknown database connection".into()))?;
        let engine = mb_proto::db::Engine::parse(&db.engine);
        if !engine.is_some_and(|e| e.methods().contains(&sel.method)) {
            return Err(HubError::BadRequest(format!(
                "{} backups are not available for {}",
                sel.method.as_str(),
                engine.map_or("this engine", |e| e.label())
            )));
        }
        if sel.point_in_time {
            match (engine, sel.method) {
                (Some(mb_proto::db::Engine::Postgresql), mb_proto::db::Method::Physical)
                | (
                    Some(
                        mb_proto::db::Engine::Mysql
                        | mb_proto::db::Engine::Sqlserver
                        | mb_proto::db::Engine::Mongodb,
                    ),
                    mb_proto::db::Method::Logical,
                ) => {}
                (Some(mb_proto::db::Engine::Postgresql), _) => {
                    return Err(HubError::BadRequest(
                        "PostgreSQL point in time builds on physical backups".into(),
                    ));
                }
                _ => {
                    return Err(HubError::BadRequest(
                        "point in time is available for PostgreSQL, MySQL, SQL Server and MongoDB \
                         (per database)"
                            .into(),
                    ));
                }
            }
            if db.container.is_some() {
                return Err(HubError::BadRequest(
                    "point in time is not available for servers in containers yet".into(),
                ));
            }
        }
        agent = db.agent_id;
    }
    let producer = producer.map(|p| serde_json::to_string(&p).unwrap_or_default());
    let hooks = check_hooks(&input.hooks, agent.is_some())?
        .map(|h| serde_json::to_string(&h).unwrap_or_default());
    Ok((agent, producer, hooks))
}

pub fn sources(c: &Connection) -> rusqlite::Result<Vec<SourceRow>> {
    let mut st = c.prepare(&format!("SELECT {SOURCE_COLS} FROM sources ORDER BY name"))?;
    let rows = st.query_map([], source_row)?;
    rows.collect()
}

pub fn source(c: &Connection, id: &str) -> rusqlite::Result<Option<SourceRow>> {
    c.query_row(
        &format!("SELECT {SOURCE_COLS} FROM sources WHERE id = ?1"),
        [id],
        source_row,
    )
    .optional()
}

fn require_policy(c: &Connection, id: &str) -> HubResult<()> {
    policy(c, id)?.map(drop).ok_or_else(|| {
        HubError::BadRequest("unknown policy; create a retention policy first".into())
    })
}

/// A storage connection that can be read as a source.
fn require_storage(c: &Connection, input: &SourceInput) -> HubResult<Option<String>> {
    let Some(id) = input.storage_id.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let d = crate::disks::catalog::get(c, id)?
        .filter(|d| d.is_online() && d.state != mb_core::disk::DiskState::Retired)
        .ok_or_else(|| HubError::BadRequest("unknown storage connection".into()))?;
    if !crate::destinations::spec_of(&d)?.can_be_source() {
        return Err(HubError::BadRequest(format!(
            "{} cannot be backed up as a source",
            d.display()
        )));
    }
    if !d.use_from {
        return Err(HubError::BadRequest(format!(
            "{} is not a source yet; add it under Sources first",
            d.display()
        )));
    }
    Ok(Some(id.to_string()))
}

pub fn insert_source(c: &Connection, id: &str, input: &SourceInput) -> HubResult<SourceRow> {
    let (name, paths, excludes) = input.validated()?;
    require_policy(c, &input.policy_id)?;
    let storage = require_storage(c, input)?;
    let (agent, producer, hooks) = agent_columns(c, input)?;
    let kind = input.backup_type.unwrap_or_default().validated()?;
    let folders = check_folders(&input.dest_folders.clone().unwrap_or_default())?;
    let bandwidth = check_bandwidth(input.bandwidth.unwrap_or_default())?;
    let now = util::now_str();
    c.execute(
        &format!("INSERT INTO sources ({SOURCE_COLS}) VALUES (?1, ?2, 'fs_paths', ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"),
        params![
            id,
            name,
            serde_json::to_string(&paths).unwrap_or_default(),
            serde_json::to_string(&excludes).unwrap_or_default(),
            input.one_file_system.unwrap_or(true),
            input.policy_id,
            input.enabled.unwrap_or(true),
            now,
            storage,
            agent,
            producer,
            hooks,
            serde_json::to_string(&kind).unwrap_or_default(),
            serde_json::to_string(&folders).unwrap_or_default(),
            serde_json::to_string(&bandwidth).unwrap_or_default()
        ],
    )
    .map_err(|e| conflict_on_unique(e, "a source with this name"))?;
    source(c, id)?.ok_or(HubError::NotFound)
}

pub fn update_source(c: &Connection, id: &str, input: &SourceInput) -> HubResult<SourceRow> {
    let (name, paths, excludes) = input.validated()?;
    require_policy(c, &input.policy_id)?;
    let storage = require_storage(c, input)?;
    let (agent, producer, hooks) = agent_columns(c, input)?;
    let old = source(c, id)?.ok_or(HubError::NotFound)?;
    let kind = input.backup_type.unwrap_or(old.backup_type).validated()?;
    let folders = check_folders(input.dest_folders.as_ref().unwrap_or(&old.dest_folders))?;
    let bandwidth = check_bandwidth(input.bandwidth.unwrap_or(old.bandwidth))?;
    c.execute(
        "UPDATE sources SET name = ?2, paths = ?3, excludes = ?4, one_file_system = ?5,
             policy_id = ?6, enabled = ?7, updated_at = ?8, storage_id = ?9,
             agent_id = ?10, producer = ?11, hooks = ?12, backup_type = ?13,
             dest_folders = ?14, bandwidth = ?15 WHERE id = ?1",
        params![
            id,
            name,
            serde_json::to_string(&paths).unwrap_or_default(),
            serde_json::to_string(&excludes).unwrap_or_default(),
            input.one_file_system.unwrap_or(old.one_file_system),
            input.policy_id,
            input.enabled.unwrap_or(old.enabled),
            util::now_str(),
            storage,
            agent,
            producer,
            hooks,
            serde_json::to_string(&kind).unwrap_or_default(),
            serde_json::to_string(&folders).unwrap_or_default(),
            serde_json::to_string(&bandwidth).unwrap_or_default()
        ],
    )
    .map_err(|e| conflict_on_unique(e, "a source with this name"))?;
    source(c, id)?.ok_or(HubError::NotFound)
}

/// Only sources that never wrote a repository can be deleted; others are
/// disabled instead, so their snapshots stay restorable and accounted for.
pub fn delete_source(c: &Connection, id: &str) -> HubResult<SourceRow> {
    let s = source(c, id)?.ok_or(HubError::NotFound)?;
    let repos: i64 = c.query_row(
        "SELECT COUNT(*) FROM repositories WHERE source_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if repos > 0 {
        return Err(HubError::Conflict(format!(
            "{} has backups on {repos} disk(s); disable it instead",
            s.name
        )));
    }
    c.execute(
        "DELETE FROM jobs WHERE source_id = ?1 AND state IN ('cancelled','failed')",
        [id],
    )?;
    c.execute("DELETE FROM copy_status WHERE source_id = ?1", [id])?;
    crate::index::forget_job(c, id)?;
    c.execute("DELETE FROM sources WHERE id = ?1", [id])?;
    Ok(s)
}

// --------------------------------------------------------- repositories

#[derive(Debug, Clone, Serialize)]
pub struct RepoRow {
    pub id: String,
    pub source_id: String,
    pub destination_id: String,
    pub rel_path: String,
    pub created_at: String,
    pub last_backup_at: Option<String>,
    pub last_verify_subset: Option<u32>,
    pub last_verify_at: Option<String>,
    pub last_verify_ok: Option<bool>,
}

const REPO_COLS: &str = "id, source_id, destination_id, rel_path, created_at, last_backup_at, \
                         last_verify_subset, last_verify_at, last_verify_ok";

fn repo_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RepoRow> {
    Ok(RepoRow {
        id: r.get(0)?,
        source_id: r.get(1)?,
        destination_id: r.get(2)?,
        rel_path: r.get(3)?,
        created_at: r.get(4)?,
        last_backup_at: r.get(5)?,
        last_verify_subset: r.get(6)?,
        last_verify_at: r.get(7)?,
        last_verify_ok: r.get::<_, Option<i64>>(8)?.map(|v| v != 0),
    })
}

/// Where a source's repository lives on a disk.
/// Where repositories live on a destination; excluded when a storage is
/// read as a source.
pub const REPOS_DIR: &str = "magpiebox/repos";

pub fn repo_rel_path(source_id: &str) -> String {
    format!("{REPOS_DIR}/{source_id}")
}

pub fn repo(c: &Connection, id: &str) -> rusqlite::Result<Option<RepoRow>> {
    c.query_row(
        &format!("SELECT {REPO_COLS} FROM repositories WHERE id = ?1"),
        [id],
        repo_row,
    )
    .optional()
}

pub fn repo_for(
    c: &Connection,
    source_id: &str,
    destination_id: &str,
) -> rusqlite::Result<Option<RepoRow>> {
    c.query_row(
        &format!(
            "SELECT {REPO_COLS} FROM repositories WHERE source_id = ?1 AND destination_id = ?2"
        ),
        params![source_id, destination_id],
        repo_row,
    )
    .optional()
}

pub fn repos_on_destination(
    c: &Connection,
    destination_id: &str,
) -> rusqlite::Result<Vec<RepoRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {REPO_COLS} FROM repositories WHERE destination_id = ?1 ORDER BY created_at"
    ))?;
    let rows = st.query_map([destination_id], repo_row)?;
    rows.collect()
}

pub fn repos_of_source(c: &Connection, source_id: &str) -> rusqlite::Result<Vec<RepoRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {REPO_COLS} FROM repositories WHERE source_id = ?1 ORDER BY created_at"
    ))?;
    let rows = st.query_map([source_id], repo_row)?;
    rows.collect()
}

pub fn insert_repo(
    c: &Connection,
    source_id: &str,
    destination_id: &str,
    rel_path: &str,
) -> rusqlite::Result<RepoRow> {
    let id = util::new_id();
    c.execute(
        "INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, source_id, destination_id, rel_path, util::now_str()],
    )?;
    repo(c, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

pub fn touch_backup(c: &Connection, repo_id: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE repositories SET last_backup_at = ?2 WHERE id = ?1",
        params![repo_id, util::now_str()],
    )?;
    Ok(())
}

pub fn record_verification(
    c: &Connection,
    repo_id: &str,
    n: u32,
    m: u32,
    ok: bool,
    detail: Option<&str>,
    job_id: &str,
) -> rusqlite::Result<()> {
    let now = util::now_str();
    c.execute(
        "INSERT INTO verifications (repo_id, subset_n, subset_m, ok, detail, job_id, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![repo_id, n, m, ok, detail, job_id, now],
    )?;
    c.execute(
        "UPDATE repositories SET last_verify_subset = ?2, last_verify_at = ?3, last_verify_ok = ?4
         WHERE id = ?1",
        params![repo_id, n, now, ok],
    )?;
    Ok(())
}

/// Per subset, when it last passed (for coverage).
pub fn passed_subsets(
    c: &Connection,
    repo_id: &str,
) -> rusqlite::Result<Vec<(u32, time::OffsetDateTime)>> {
    let mut st = c.prepare(
        "SELECT subset_n, MAX(at) FROM verifications
         WHERE repo_id = ?1 AND ok = 1 AND subset_m = ?2 GROUP BY subset_n",
    )?;
    let rows = st.query_map(params![repo_id, mb_planner::verify::SUBSETS], |r| {
        Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
    })?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(n, at)| Some((n, util::parse_rfc3339(&at)?)))
        .collect())
}

// ------------------------------------------------------------ snapshots

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRow {
    pub repo_id: String,
    pub id: String,
    pub short_id: String,
    pub source_id: String,
    pub destination_id: String,
    pub time: String,
    pub hostname: String,
    pub paths: Vec<String>,
    pub tags: Vec<String>,
    pub program_version: Option<String>,
    pub files_new: Option<u64>,
    pub files_changed: Option<u64>,
    pub data_added: Option<u64>,
    pub data_added_packed: Option<u64>,
    pub total_files: Option<u64>,
    pub total_bytes: Option<u64>,
    pub job_id: Option<String>,
    pub partial: bool,
    pub status: String,
    pub expired_at: Option<String>,
    pub forgotten_at: Option<String>,
    pub first_seen_at: String,
    /// On a fallback: waiting to be moved to this destination.
    pub move_to: Option<String>,
}

const SNAP_COLS: &str = "repo_id, id, short_id, source_id, destination_id, time, hostname, paths, tags, \
                         program_version, files_new, files_changed, data_added, data_added_packed, \
                         total_files, total_bytes, job_id, partial, status, expired_at, \
                         forgotten_at, first_seen_at, move_to";

fn snap_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRow> {
    Ok(SnapshotRow {
        repo_id: r.get(0)?,
        id: r.get(1)?,
        short_id: r.get(2)?,
        source_id: r.get(3)?,
        destination_id: r.get(4)?,
        time: r.get(5)?,
        hostname: r.get(6)?,
        paths: json_vec(&r.get::<_, String>(7)?),
        tags: json_vec(&r.get::<_, String>(8)?),
        program_version: r.get(9)?,
        files_new: u(r.get(10)?),
        files_changed: u(r.get(11)?),
        data_added: u(r.get(12)?),
        data_added_packed: u(r.get(13)?),
        total_files: u(r.get(14)?),
        total_bytes: u(r.get(15)?),
        job_id: r.get(16)?,
        partial: r.get::<_, i64>(17)? != 0,
        status: r.get(18)?,
        expired_at: r.get(19)?,
        forgotten_at: r.get(20)?,
        first_seen_at: r.get(21)?,
        move_to: r.get(22)?,
    })
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct SnapshotFilter {
    pub source_id: Option<String>,
    pub destination_id: Option<String>,
    pub repo_id: Option<String>,
    /// Include forgotten snapshots (history).
    #[serde(default)]
    pub all: bool,
}

/// Newest first, at most 5000. Only the filters given are in the query, so
/// SQLite uses the matching index: `(?1 IS NULL OR source_id = ?1)` would
/// scan every snapshot (Phase 9 performance run: 1 million snapshots,
/// 1000 repositories, 61 s for the repository list).
pub fn snapshots(c: &Connection, f: &SnapshotFilter) -> rusqlite::Result<Vec<SnapshotRow>> {
    let mut wh: Vec<&str> = Vec::new();
    let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
    if let Some(v) = &f.source_id {
        wh.push("source_id = ?");
        args.push(v);
    }
    if let Some(v) = &f.destination_id {
        wh.push("destination_id = ?");
        args.push(v);
    }
    if let Some(v) = &f.repo_id {
        wh.push("repo_id = ?");
        args.push(v);
    }
    if !f.all {
        wh.push("status != 'forgotten'");
    }
    let wh = if wh.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", wh.join(" AND "))
    };
    let mut st = c.prepare(&format!(
        "SELECT {SNAP_COLS} FROM snapshots {wh} ORDER BY time DESC LIMIT 5000"
    ))?;
    let rows = st.query_map(args.as_slice(), snap_row)?;
    rows.collect()
}

/// Snapshots of these repositories by status: (present, expired). A few
/// repositories: one indexed count each; many: one pass over the table.
pub fn snapshot_counts(
    c: &Connection,
    repo_ids: &[&str],
) -> rusqlite::Result<std::collections::HashMap<String, (usize, usize)>> {
    let row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, (usize, usize))> {
        Ok((
            r.get::<_, String>(0)?,
            (
                r.get::<_, Option<i64>>(1)?.unwrap_or(0) as usize,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0) as usize,
            ),
        ))
    };
    if repo_ids.len() <= 50 {
        let mut st = c.prepare(
            "SELECT ?1, SUM(status = 'present'), SUM(status = 'expired') FROM snapshots WHERE repo_id = ?1",
        )?;
        return repo_ids.iter().map(|id| st.query_row([id], row)).collect();
    }
    let mut st = c.prepare(
        "SELECT repo_id, SUM(status = 'present'), SUM(status = 'expired') FROM snapshots
          WHERE status != 'forgotten' GROUP BY repo_id",
    )?;
    let rows = st.query_map([], row)?;
    rows.collect()
}

pub fn snapshot(c: &Connection, repo_id: &str, id: &str) -> rusqlite::Result<Option<SnapshotRow>> {
    c.query_row(
        &format!("SELECT {SNAP_COLS} FROM snapshots WHERE repo_id = ?1 AND id = ?2"),
        params![repo_id, id],
        snap_row,
    )
    .optional()
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct IngestResult {
    pub added: usize,
    /// Rows the repository no longer has (forgotten by us or by hand).
    pub vanished: usize,
    pub present: usize,
}

/// Make the catalog match `restic snapshots` for one repository.
/// `partial` names a snapshot this hub just created from a partial backup.
pub fn ingest(
    c: &Connection,
    repo: &RepoRow,
    list: &[mb_restic::Snapshot],
    job: Option<(&str, &str, bool)>,
) -> rusqlite::Result<IngestResult> {
    let now = util::now_str();
    let mut res = IngestResult {
        present: list.len(),
        ..Default::default()
    };
    for s in list {
        let sum = s.summary.clone().unwrap_or_default();
        let (mut job_id, mut partial) = match job {
            Some((sid, jid, p)) if sid == s.id => (Some(jid.to_string()), p),
            _ => (None, false),
        };
        // A copy made by a move keeps the job and warnings of its original.
        if job_id.is_none()
            && let Some(orig) = &s.original
        {
            let o: Option<(Option<String>, i64)> = c
                .query_row(
                    "SELECT job_id, partial FROM snapshots WHERE id = ?1 AND source_id = ?2",
                    params![orig, repo.source_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((j, p)) = o {
                job_id = j;
                partial = p != 0;
            }
        }
        if snapshot(c, &repo.id, &s.id)?.is_none() {
            res.added += 1;
        }
        c.execute(
            &format!(
                "INSERT INTO snapshots ({SNAP_COLS}) VALUES
                 (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,'present',NULL,NULL,?19,NULL)
                 ON CONFLICT (repo_id, id) DO UPDATE SET
                   job_id = COALESCE(snapshots.job_id, excluded.job_id),
                   partial = MAX(snapshots.partial, excluded.partial),
                   status = CASE WHEN snapshots.status = 'forgotten' THEN 'present' ELSE snapshots.status END,
                   forgotten_at = NULL"
            ),
            params![
                repo.id,
                s.id,
                if s.short_id.is_empty() { s.id.chars().take(8).collect() } else { s.short_id.clone() },
                repo.source_id,
                repo.destination_id,
                s.time,
                s.hostname,
                serde_json::to_string(&s.paths).unwrap_or_default(),
                serde_json::to_string(s.tags()).unwrap_or_default(),
                s.program_version,
                i(sum.files_new),
                i(sum.files_changed),
                i(sum.data_added),
                i(sum.data_added_packed),
                i(sum.total_files_processed),
                i(sum.total_bytes_processed),
                job_id,
                partial,
                now
            ],
        )?;
    }
    let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    let known = snapshots(
        c,
        &SnapshotFilter {
            repo_id: Some(repo.id.clone()),
            ..Default::default()
        },
    )?;
    for k in known.iter().filter(|k| !ids.contains(&k.id.as_str())) {
        c.execute(
            "UPDATE snapshots SET status = 'forgotten', forgotten_at = ?3 WHERE repo_id = ?1 AND id = ?2",
            params![repo.id, k.id, now],
        )?;
        res.vanished += 1;
    }
    Ok(res)
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct MarkResult {
    pub newly_expired: usize,
    pub unexpired: usize,
}

/// Apply the source's policy to all its snapshots on every disk (plan
/// B.7.3). Snapshots on quarantined disks never count as complete.
pub fn mark_retention(c: &Connection, source_id: &str) -> HubResult<MarkResult> {
    let src = source(c, source_id)?.ok_or(HubError::NotFound)?;
    let pol = policy(c, &src.policy_id)?.ok_or(HubError::NotFound)?;
    let snaps = snapshots(
        c,
        &SnapshotFilter {
            source_id: Some(source_id.into()),
            ..Default::default()
        },
    )?;
    let quarantined: Vec<String> = {
        let mut st = c.prepare("SELECT id FROM destinations WHERE state IN (?1, ?2)")?;
        let rows = st.query_map(
            params![DiskState::Quarantine.as_str(), DiskState::Lost.as_str()],
            |r| r.get(0),
        )?;
        rows.filter_map(Result::ok).collect()
    };
    // Snapshots waiting on a fallback are moved, then removed there; the
    // policy applies to their copies. A guest source saves one snapshot
    // per guest and run: each guest is its own history (ADR-007 §1a), and
    // so is each database (ADR-008).
    let mut groups: std::collections::BTreeMap<Option<String>, Vec<retention::Snap>> =
        Default::default();
    // A point-in-time source's change logs follow its full backups.
    let mut logs: Vec<retention::Snap> = Vec::new();
    for s in snaps.iter().filter(|s| s.move_to.is_none()) {
        let Some(time) = util::parse_rfc3339(&s.time) else {
            continue;
        };
        // A database source: each database is its own history too.
        let guest = mb_proto::guest::guest_of(&s.tags)
            .map(|(p, id, _)| mb_proto::guest::guest_key(p, &id))
            .or_else(|| {
                s.tags
                    .iter()
                    .find(|t| t.starts_with(mb_proto::db::TAG_DB))
                    .cloned()
            });
        let snap = retention::Snap {
            id: s.id.clone(),
            repo: s.repo_id.clone(),
            time,
            complete: !s.partial && !quarantined.contains(&s.destination_id),
        };
        if guest.as_deref().is_some_and(|g| g.ends_with("/@logs")) {
            logs.push(snap);
        } else {
            groups.entry(guest).or_default().push(snap);
        }
    }
    let now = util::now();
    let mut decisions: Vec<_> = Vec::new();
    // Full backups: whole servers and databases (not roles), which the
    // change log replays from.
    let mut bases: Vec<(retention::Decision, time::OffsetDateTime)> = Vec::new();
    for (key, g) in &groups {
        let d = retention::mark(&pol.policy(), &pol.guards(), now, g);
        let base = key
            .as_deref()
            .is_some_and(|k| k.starts_with(mb_proto::db::TAG_DB) && !k.ends_with("/@globals"));
        if base {
            for x in &d {
                if let Some(s) = g.iter().find(|s| s.id == x.id && s.repo == x.repo) {
                    bases.push((x.clone(), s.time));
                }
            }
        }
        decisions.extend(d);
    }
    decisions.extend(retention::follow(&bases, &logs));
    let now = util::now_str();
    let mut res = MarkResult::default();
    for d in decisions {
        let Some(s) = snaps.iter().find(|s| s.id == d.id && s.repo_id == d.repo) else {
            continue;
        };
        match (d.keep, s.status.as_str()) {
            (false, "present") => {
                c.execute(
                    "UPDATE snapshots SET status = 'expired', expired_at = ?3 WHERE repo_id = ?1 AND id = ?2",
                    params![s.repo_id, s.id, now],
                )?;
                res.newly_expired += 1;
            }
            (true, "expired") => {
                c.execute(
                    "UPDATE snapshots SET status = 'present', expired_at = NULL WHERE repo_id = ?1 AND id = ?2",
                    params![s.repo_id, s.id],
                )?;
                res.unexpired += 1;
            }
            _ => {}
        }
    }
    Ok(res)
}

/// A snapshot this job made besides its first (one per guest).
pub fn claim_snapshot(
    c: &Connection,
    repo_id: &str,
    snapshot_id: &str,
    job_id: &str,
    partial: bool,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE snapshots SET job_id = COALESCE(job_id, ?3), partial = MAX(partial, ?4)
         WHERE repo_id = ?1 AND id = ?2",
        params![repo_id, snapshot_id, job_id, partial],
    )?;
    Ok(())
}

/// Snapshots on fallbacks waiting to be moved to `destination_id`.
pub fn waiting_for(c: &Connection, destination_id: &str) -> rusqlite::Result<Vec<SnapshotRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {SNAP_COLS} FROM snapshots WHERE move_to = ?1 AND status = 'present' ORDER BY time"
    ))?;
    let rows = st.query_map([destination_id], snap_row)?;
    rows.collect()
}

/// Destinations that have snapshots waiting for them.
pub fn move_targets(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT DISTINCT move_to FROM snapshots WHERE move_to IS NOT NULL AND status = 'present'",
    )?;
    let rows = st.query_map([], |r| r.get(0))?;
    rows.collect()
}

pub fn set_move_to(
    c: &Connection,
    repo_id: &str,
    snapshot_id: &str,
    destination_id: Option<&str>,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE snapshots SET move_to = ?3 WHERE repo_id = ?1 AND id = ?2",
        params![repo_id, snapshot_id, destination_id],
    )?;
    Ok(())
}

/// Expired snapshots of a repository (to forget at the next chance).
pub fn expired_in_repo(c: &Connection, repo_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT id FROM snapshots WHERE repo_id = ?1 AND status = 'expired' ORDER BY time",
    )?;
    let rows = st.query_map([repo_id], |r| r.get(0))?;
    rows.collect()
}

/// Rough upper bound of what pruning the expired snapshots on a disk would
/// free: the data they added. Shared chunks make the real number smaller.
pub fn reclaimable_estimate(c: &Connection, destination_id: &str) -> rusqlite::Result<u64> {
    let v: Option<i64> = c.query_row(
        "SELECT SUM(data_added_packed) FROM snapshots WHERE destination_id = ?1 AND status = 'expired'",
        [destination_id],
        |r| r.get(0),
    )?;
    Ok(u(v).unwrap_or(0))
}

// ----------------------------------------------------------------- jobs

#[derive(Debug, Clone, Serialize)]
pub struct JobRow {
    pub id: String,
    pub kind: JobKind,
    pub state: JobState,
    pub source_id: Option<String>,
    pub destination_id: Option<String>,
    pub repo_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub target: Option<String>,
    pub requested_by: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub restic_version: Option<String>,
    pub result: serde_json::Value,
    pub error: Option<String>,
    /// Set for jobs created by a schedule (Phase 4).
    pub schedule_id: Option<String>,
    pub due_at: Option<String>,
    pub window_end: Option<String>,
    pub plug_request_id: Option<String>,
    pub eject_after: bool,
    pub plan_reason: Option<String>,
    /// Backups to a fallback: the destination they move to afterwards.
    pub move_to: Option<String>,
    /// Restores of some paths of the snapshot only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// A failed, partial or missed run someone set aside: it no longer
    /// needs attention (see [`crate::backup::dismiss_job`]).
    pub dismissed_at: Option<String>,
    pub dismissed_by: Option<String>,
    pub dismiss_note: Option<String>,
}

const JOB_COLS: &str = "id, kind, state, source_id, destination_id, repo_id, snapshot_id, target, \
                        requested_by, created_at, started_at, finished_at, restic_version, result, error, \
                        schedule_id, due_at, window_end, plug_request_id, eject_after, plan_reason, move_to, include, \
                        dismissed_at, dismissed_by, dismiss_note";

fn job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    let kind: String = r.get(1)?;
    let state: String = r.get(2)?;
    let result: Option<String> = r.get(13)?;
    Ok(JobRow {
        id: r.get(0)?,
        kind: JobKind::parse(&kind).unwrap_or(JobKind::Backup),
        state: JobState::parse(&state).unwrap_or(JobState::Failed),
        source_id: r.get(3)?,
        destination_id: r.get(4)?,
        repo_id: r.get(5)?,
        snapshot_id: r.get(6)?,
        target: r.get(7)?,
        requested_by: r.get(8)?,
        created_at: r.get(9)?,
        started_at: r.get(10)?,
        finished_at: r.get(11)?,
        restic_version: r.get(12)?,
        result: result
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::Value::Null),
        error: r.get(14)?,
        schedule_id: r.get(15)?,
        due_at: r.get(16)?,
        window_end: r.get(17)?,
        plug_request_id: r.get(18)?,
        eject_after: r.get::<_, i64>(19)? != 0,
        plan_reason: r.get(20)?,
        move_to: r.get(21)?,
        include: r
            .get::<_, Option<String>>(22)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        dismissed_at: r.get(23)?,
        dismissed_by: r.get(24)?,
        dismiss_note: r.get(25)?,
    })
}

#[derive(Debug, Clone, Default)]
pub struct NewJob<'a> {
    pub source_id: Option<&'a str>,
    pub destination_id: Option<&'a str>,
    pub repo_id: Option<&'a str>,
    pub snapshot_id: Option<&'a str>,
    pub target: Option<&'a str>,
}

pub fn insert_job(
    c: &Connection,
    kind: JobKind,
    by: &str,
    j: &NewJob<'_>,
) -> rusqlite::Result<JobRow> {
    let id = util::new_id();
    c.execute(
        "INSERT INTO jobs (id, kind, state, source_id, destination_id, repo_id, snapshot_id, target, requested_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            kind.as_str(),
            JobState::Ready.as_str(),
            j.source_id,
            j.destination_id,
            j.repo_id,
            j.snapshot_id,
            j.target,
            by,
            util::now_str()
        ],
    )?;
    job(c, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

pub fn job(c: &Connection, id: &str) -> rusqlite::Result<Option<JobRow>> {
    c.query_row(
        &format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"),
        [id],
        job_row,
    )
    .optional()
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct JobFilter {
    pub source_id: Option<String>,
    pub destination_id: Option<String>,
    pub limit: Option<u32>,
}

pub fn jobs(c: &Connection, f: &JobFilter) -> rusqlite::Result<Vec<JobRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {JOB_COLS} FROM jobs WHERE (?1 IS NULL OR source_id = ?1) AND (?2 IS NULL OR destination_id = ?2)
         ORDER BY created_at DESC, id DESC LIMIT ?3"
    ))?;
    let rows = st.query_map(
        params![
            f.source_id,
            f.destination_id,
            f.limit.unwrap_or(100).min(1000)
        ],
        job_row,
    )?;
    rows.collect()
}

/// Backup runs that started (or were due, or made) in `[from, to)`, RFC 3339
/// UTC bounds, oldest first; at most 5000. For the calendar.
pub fn backups_between(c: &Connection, from: &str, to: &str) -> rusqlite::Result<Vec<JobRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {JOB_COLS} FROM jobs WHERE kind = 'backup'
           AND COALESCE(started_at, due_at, created_at) >= ?1
           AND COALESCE(started_at, due_at, created_at) < ?2
         ORDER BY COALESCE(started_at, due_at, created_at), id LIMIT 5000"
    ))?;
    let rows = st.query_map(params![from, to], job_row)?;
    rows.collect()
}

/// Jobs that hold or wait for a disk.
pub fn active_jobs_on_destination(
    c: &Connection,
    destination_id: &str,
) -> rusqlite::Result<Vec<JobRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {JOB_COLS} FROM jobs WHERE destination_id = ?1 AND state IN ('ready', 'running', 'verifying')"
    ))?;
    let rows = st.query_map([destination_id], job_row)?;
    rows.collect()
}

/// Move a job through its state machine; illegal transitions are refused.
pub fn apply_job(c: &Connection, id: &str, ev: JobEvent) -> HubResult<JobRow> {
    let j = job(c, id)?.ok_or(HubError::NotFound)?;
    let to = transition(j.state, ev).map_err(|e| HubError::Conflict(e.to_string()))?;
    let now = util::now_str();
    c.execute(
        "UPDATE jobs SET state = ?2,
             started_at = CASE WHEN ?3 THEN COALESCE(started_at, ?4) ELSE started_at END,
             finished_at = CASE WHEN ?5 THEN ?4 ELSE finished_at END
         WHERE id = ?1",
        params![id, to.as_str(), to == JobState::Running, now, to.is_final()],
    )?;
    job(c, id)?.ok_or(HubError::NotFound)
}

pub fn set_job_result(
    c: &Connection,
    id: &str,
    result: Option<&serde_json::Value>,
    error: Option<&str>,
    restic_version: Option<&str>,
    repo_id: Option<&str>,
    snapshot_id: Option<&str>,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE jobs SET result = COALESCE(?2, result), error = COALESCE(?3, error),
             restic_version = COALESCE(?4, restic_version), repo_id = COALESCE(?5, repo_id),
             snapshot_id = COALESCE(?6, snapshot_id) WHERE id = ?1",
        params![
            id,
            result.map(serde_json::Value::to_string),
            error,
            restic_version,
            repo_id,
            snapshot_id
        ],
    )?;
    Ok(())
}

/// After a restart: nothing is running any more.
/// At start-up: jobs that were running when the hub stopped failed. Jobs
/// that had not started stay: `ready` ones start again after the first disk
/// scan ([`ready_jobs`]); `planned` and `waiting_for_disk` ones stay with the
/// scheduler, which still applies their window (an upgrade or a restart no
/// longer drops a requested backup or a scheduled run, ADR-013).
pub fn fail_interrupted(c: &Connection) -> rusqlite::Result<usize> {
    let now = util::now_str();
    c.execute(
        "UPDATE jobs SET state = 'failed', finished_at = ?1,
             error = COALESCE(error, 'interrupted: the hub stopped while the job was running')
         WHERE state IN ('running', 'verifying')",
        [&now],
    )
}

/// Jobs queued to run when the hub stopped, oldest first.
pub fn ready_jobs(c: &Connection) -> rusqlite::Result<Vec<String>> {
    c.prepare("SELECT id FROM jobs WHERE state = 'ready' ORDER BY created_at, rowid")?
        .query_map([], |r| r.get(0))?
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub at: String,
    pub level: String,
    pub message: String,
}

pub fn log(c: &Connection, job_id: &str, level: &str, message: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO job_log (job_id, at, level, message) VALUES (?1, ?2, ?3, ?4)",
        params![job_id, util::now_str(), level, message],
    )?;
    Ok(())
}

pub fn job_log(c: &Connection, job_id: &str) -> rusqlite::Result<Vec<LogLine>> {
    let mut st = c.prepare(
        "SELECT at, level, message FROM job_log WHERE job_id = ?1 ORDER BY id LIMIT 5000",
    )?;
    let rows = st.query_map([job_id], |r| {
        Ok(LogLine {
            at: r.get(0)?,
            level: r.get(1)?,
            message: r.get(2)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_fails_running_jobs_and_keeps_queued_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("hub.db")).unwrap();
        db.with_sync(|c| {
            for (id, state, at) in [
                ("run", "running", "1"),
                ("ver", "verifying", "2"),
                ("r2", "ready", "4"),
                ("r1", "ready", "3"),
                ("plan", "planned", "5"),
                ("wait", "waiting_for_disk", "6"),
            ] {
                c.execute(
                    "INSERT INTO jobs (id, kind, state, requested_by, created_at) VALUES (?1, 'backup', ?2, 't', ?3)",
                    params![id, state, at],
                )?;
            }
            assert_eq!(fail_interrupted(c)?, 2);
            let state = |id: &str| -> String {
                c.query_row("SELECT state FROM jobs WHERE id = ?1", [id], |r| r.get(0)).unwrap()
            };
            assert_eq!(state("run"), "failed");
            assert_eq!(state("ver"), "failed");
            assert_eq!(state("plan"), "planned");
            assert_eq!(state("wait"), "waiting_for_disk");
            assert_eq!(ready_jobs(c)?, vec!["r1".to_string(), "r2".to_string()]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn full_every_counts_a_full_backup_that_retention_removed() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("hub.db")).unwrap();
        db.with_sync(|c| {
            c.execute_batch(
                "INSERT INTO policies (id, name, keep_last, guard_keep_newest, guard_min_age_days, created_at, updated_at) VALUES ('p', 'last', 1, 1, 0, 't', 't');
                 INSERT INTO destinations (id, size_bytes, state, site_id, first_seen_at) VALUES ('d', 1, 'online', 's', 't');
                 INSERT INTO sources (id, name, kind, paths, policy_id, created_at, updated_at, backup_type) VALUES ('s', 'g', 'fs_paths', '[]', 'p', 't', 't', '{\"kind\":\"full_every\",\"days\":7}');
                 INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at) VALUES ('r', 's', 'd', 'x', 't');",
            )?;
            let src = source(c, "s")?.unwrap();
            assert_eq!(run_type(c, &src, "d")?, BackupType::Full, "no full backup yet");
            let yesterday = (util::now() - time::Duration::days(1))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap();
            c.execute(
                "INSERT INTO snapshots (repo_id, id, short_id, source_id, destination_id, time, hostname, paths, tags, first_seen_at, status)
                 VALUES ('r', 'f1', 'f1', 's', 'd', ?1, 'h', '[]', '[\"mb-full\"]', 't', 'present')",
                params![yesterday],
            )?;
            assert_eq!(run_type(c, &src, "d")?, BackupType::Incremental);
            c.execute("UPDATE snapshots SET status = 'forgotten', forgotten_at = 't' WHERE id = 'f1'", [])?;
            assert_eq!(
                run_type(c, &src, "d")?,
                BackupType::Incremental,
                "the removed full backup still counts"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn retention_keeps_each_guest_on_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&dir.path().join("hub.db")).unwrap();
        db.with_sync(|c| {
            c.execute_batch(
                "INSERT INTO policies (id, name, keep_daily, guard_keep_newest, guard_min_age_days, created_at, updated_at) VALUES ('p', 'daily', 7, 1, 0, 't', 't');
                 INSERT INTO destinations (id, size_bytes, state, site_id, first_seen_at) VALUES ('d', 1, 'online', 's', 't');
                 INSERT INTO sources (id, name, kind, paths, policy_id, created_at, updated_at) VALUES ('s', 'g', 'fs_paths', '[]', 'p', 't', 't');
                 INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at) VALUES ('r', 's', 'd', 'x', 't');",
            )?;
            // Two runs of two guests: on one day the second guest's
            // snapshot is newer, and must not count against the first.
            let noon = util::now().replace_time(time::Time::from_hms(12, 0, 0).unwrap());
            let day = |d: i64, m: i64| (noon - time::Duration::days(d + 1) + time::Duration::minutes(m))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap();
            for (id, time, guest) in [
                ("a1", day(1, 0), "proxmox:100"),
                ("b1", day(1, 1), "proxmox:101"),
                ("a2", day(0, -2), "proxmox:100"),
                ("b2", day(0, -1), "proxmox:101"),
            ] {
                c.execute(
                    "INSERT INTO snapshots (repo_id, id, short_id, source_id, destination_id, time, hostname, paths, tags, first_seen_at, status)
                     VALUES ('r', ?1, ?1, 's', 'd', ?2, 'h', '[]', ?3, 't', 'present')",
                    params![id, time, format!("[\"mb-guest={guest}\"]")],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let r = db
            .with_sync(|c| Ok(mark_retention(c, "s").unwrap()))
            .unwrap();
        assert_eq!(r.newly_expired, 0);
    }

    #[test]
    fn paths_are_checked() {
        assert_eq!(check_abs_path("/etc/").unwrap(), "/etc");
        assert_eq!(check_abs_path("/").unwrap(), "/");
        assert!(check_abs_path("etc").is_err());
        assert!(check_abs_path("/var/../etc").is_err());
        assert_eq!(check_abs_path("/var/./x").unwrap(), "/var/x");
    }

    #[test]
    fn windows_paths_on_windows_agents_only() {
        assert_eq!(check_windows_path(r"c:\Users\").unwrap(), r"C:\Users");
        assert_eq!(check_windows_path("D:/Data/./x").unwrap(), r"D:\Data\x");
        assert_eq!(check_windows_path(r"C:\").unwrap(), r"C:\");
        for bad in [
            r"C:\a\..\b",
            "C:",
            r"C:x",
            r"\\nas\share",
            r"C:\a:b",
            r"C:\a*",
        ] {
            assert!(check_windows_path(bad).is_err(), "{bad}");
        }
        assert!(check_agent_path(r"C:\Users", "windows").is_ok());
        assert!(check_agent_path("/home", "windows").is_err());
        assert!(check_agent_path(r"C:\Users", "linux").is_err());
        assert_eq!(check_agent_path("/home/", "linux").unwrap(), "/home");
        // The hub's own paths stay Unix.
        assert!(check_abs_path(r"C:\Users").is_err());
    }

    #[test]
    fn policy_input_rules() {
        let mut p = PolicyInput {
            name: " Daily ".into(),
            keep_last: 0,
            keep_hourly: 0,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_yearly: 0,
            guard_keep_newest: None,
            guard_min_age_days: None,
        };
        assert!(p.validated().is_err(), "keeps nothing");
        p.keep_daily = 7;
        let (name, _, newest, days) = p.validated().unwrap();
        assert_eq!((name.as_str(), newest, days), ("Daily", 3, 7));
        p.guard_keep_newest = Some(0);
        assert!(p.validated().is_err(), "newest snapshot is always kept");
    }
}
