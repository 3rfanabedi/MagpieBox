//! Upgrading the agent from its hub (ADR-013 C).
//!
//! The running agent ([`start`]) fetches the new `mb-agent` and `restic`
//! from `/agent/v1/download/`, checks them against `SHA256SUMS`, which must
//! carry the release key's signature, runs the new program once, and keeps
//! a copy of itself (`mb-agent.previous`). It then starts the guard, that
//! copy run as `mb-agent upgrade-apply`, outside the agent's service
//! (`systemd-run` on Linux, a process that leaves the agent's job object on
//! Windows), and reports [`JobResult::UpgradeStarted`].
//!
//! The guard ([`apply`]) stops the service, puts the new files in place,
//! starts it and waits for the new agent to reach the hub (it writes
//! [`OK`] after its first poll). If that does not happen in [`TRIAL`], the
//! guard puts the previous files back and starts the service again; that
//! agent reports the failure ([`FAILED`]). Either outcome reaches the hub in
//! [`HostInfo::upgrade`](mb_proto::agent::HostInfo::upgrade).

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mb_proto::{
    agent::{AGENT_SUMS, JobResult, UpgradeReport},
    release,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Agent;

/// Written by the guard while the new agent is on trial.
pub const PENDING: &str = "upgrade-pending.json";
/// Written by the new agent after its first poll.
pub const OK: &str = "upgrade-ok";
/// Written by the guard after it put the previous agent back.
pub const FAILED: &str = "upgrade-failed.json";
const LOG: &str = "upgrade.log";
/// How long the new agent has to reach the hub.
pub const TRIAL: Duration = Duration::from_secs(150);

#[cfg(windows)]
const SERVICE: &str = "MagpieBoxAgent";
#[cfg(not(windows))]
const SERVICE: &str = "mb-agent";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pending {
    from: String,
    to: String,
}

fn ours() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// `x` → `x.previous` / `x.new` (before `.exe` on Windows).
fn sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match name.strip_suffix(".exe") {
        Some(stem) => format!("{stem}.{tag}.exe"),
        None => format!("{name}.{tag}"),
    };
    path.with_file_name(name)
}

/// What the agent reports on its next poll about the last upgrade.
pub fn report(dir: &Path) -> Option<UpgradeReport> {
    if let Ok(s) = std::fs::read_to_string(dir.join(FAILED)) {
        return serde_json::from_str(&s).ok();
    }
    let p: Pending =
        serde_json::from_str(&std::fs::read_to_string(dir.join(PENDING)).ok()?).ok()?;
    (p.to == ours()).then(|| UpgradeReport {
        from: p.from,
        to: p.to,
        ok: true,
        message: String::new(),
    })
}

/// After a poll the hub answered: the new agent tells the guard it works;
/// a delivered failure report is done.
pub fn after_poll(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(FAILED));
    if let Some(p) = std::fs::read_to_string(dir.join(PENDING))
        .ok()
        .and_then(|s| serde_json::from_str::<Pending>(&s).ok())
        && p.to == ours()
    {
        let _ = std::fs::write(dir.join(OK), ours());
    }
}

fn failed(message: impl Into<String>) -> JobResult {
    JobResult::Failed {
        message: message.into(),
        reason: "upgrade".into(),
    }
}

async fn fetch(agent: &Agent, name: &str) -> Result<Vec<u8>, String> {
    let resp = agent
        .client()
        .get(agent.url(&format!("/download/{name}")))
        .send()
        .await
        .map_err(|e| format!("could not download {name} from the hub: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("the hub does not offer {name} ({})", resp.status()));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("could not download {name} from the hub: {e}"))
}

/// The service manager can restart the agent with the guard outside it.
fn supervised() -> Result<(), String> {
    if cfg!(windows) {
        return Ok(());
    }
    if std::env::var_os("INVOCATION_ID").is_none() || !Path::new("/run/systemd/system").exists() {
        return Err("this agent does not run as a systemd service; upgrade it with the install command from the hub".into());
    }
    Ok(())
}

/// [`Task::Upgrade`](mb_proto::agent::Task::Upgrade).
pub async fn start(agent: &Agent, version: &str) -> JobResult {
    match prepare(agent, version).await {
        Ok(r) => r,
        Err(e) => failed(e),
    }
}

async fn prepare(agent: &Agent, version: &str) -> Result<JobResult, String> {
    match release::version_cmp(version, ours()) {
        std::cmp::Ordering::Equal => return Err(format!("this agent already runs {version}")),
        std::cmp::Ordering::Less => {
            return Err(format!(
                "{version} is older than this agent ({}): not going back",
                ours()
            ));
        }
        std::cmp::Ordering::Greater => {}
    }
    supervised()?;
    // The checksums, signed by the release key.
    let sums = fetch(agent, AGENT_SUMS).await?;
    let sig = fetch(agent, &format!("{AGENT_SUMS}.sig"))
        .await
        .map_err(|_| {
            "the hub's agent files carry no release signature (a development build of the hub); \
         upgrade this agent with the install command from the hub"
                .to_string()
        })?;
    release::verify(
        release::release_key(),
        release::NAMESPACE,
        &sums,
        &String::from_utf8_lossy(&sig),
    )
    .map_err(|e| format!("the hub's agent files are not a MagpieBox release: {e}"))?;
    let sums = String::from_utf8_lossy(&sums).into_owned();
    let plat = platform();
    let exe = std::env::current_exe().map_err(|e| format!("where is this agent? {e}"))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let mut files = Vec::new();
    for (base, target) in [("mb-agent", exe.clone()), ("restic", agent.restic.clone())] {
        let name = format!("{plat}/{}", exe_name(base));
        let want = release::checksum_of(&sums, &name)
            .ok_or_else(|| format!("the release has no {name}"))?
            .to_ascii_lowercase();
        let data = fetch(agent, &name).await?;
        if hex::encode(Sha256::digest(&data)) != want {
            return Err(format!(
                "{name} from the hub does not match the signed checksum"
            ));
        }
        files.push((data, target));
    }
    // Write the new files next to the old ones, then keep the old ones.
    for (data, target) in &files {
        let new = sibling(target, "new");
        std::fs::write(&new, data)
            .map_err(|e| format!("could not write {}: {e}", new.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("{}: {e}", new.display()))?;
        }
        if target.exists() {
            std::fs::copy(target, sibling(target, "previous"))
                .map_err(|e| format!("could not keep the previous {}: {e}", target.display()))?;
        }
    }
    // The new program must run and be the version asked for.
    let new_exe = sibling(&exe, "new");
    let out = tokio::process::Command::new(&new_exe)
        .arg("--version")
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("the new agent does not run here: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout);
    if said.split_whitespace().nth(1) != Some(version) {
        return Err(format!(
            "the new agent says {:?}, not {version}",
            said.trim()
        ));
    }
    let _ = std::fs::remove_file(agent.dir.join(FAILED));
    let _ = std::fs::remove_file(agent.dir.join(OK));
    spawn_guard(
        &sibling(&exe, "previous"),
        &exe,
        &agent.restic,
        &agent.dir,
        version,
    )?;
    tracing::info!(from = ours(), to = version, "upgrading this agent");
    Ok(JobResult::UpgradeStarted {
        from: ours().into(),
        to: version.into(),
    })
}

fn spawn_guard(
    guard: &Path,
    exe: &Path,
    restic: &Path,
    dir: &Path,
    to: &str,
) -> Result<(), String> {
    let args: Vec<std::ffi::OsString> = vec![
        "upgrade-apply".into(),
        "--exe".into(),
        exe.into(),
        "--restic-file".into(),
        restic.into(),
        "--state".into(),
        dir.into(),
        "--from".into(),
        ours().into(),
        "--to".into(),
        to.into(),
    ];
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        std::process::Command::new(guard)
            .args(&args)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
            .map_err(|e| format!("could not start the upgrade: {e}"))?;
    }
    #[cfg(not(windows))]
    {
        let run = ["/usr/bin/systemd-run", "/bin/systemd-run"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .ok_or("systemd-run is missing")?;
        let unit = format!(
            "mb-agent-upgrade-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        );
        let st = std::process::Command::new(run)
            .args(["--unit", &unit, "--collect", "--quiet", "--"])
            .arg(guard)
            .args(&args)
            .status()
            .map_err(|e| format!("could not start the upgrade: {e}"))?;
        if !st.success() {
            return Err(format!("could not start the upgrade (systemd-run: {st})"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- guard

#[derive(Debug)]
pub struct Apply {
    pub exe: PathBuf,
    pub restic: PathBuf,
    pub dir: PathBuf,
    pub from: String,
    pub to: String,
}

/// UTC as `YYYY-MM-DD HH:MM:SS` (no time crate in the agent).
fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn log(dir: &Path, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOG))
    {
        let _ = writeln!(f, "{} {msg}", utc_now());
    }
}

fn service(action: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("sc.exe")
            .args([action, SERVICE])
            .output();
        let want = if action == "stop" {
            "STOPPED"
        } else {
            "RUNNING"
        };
        let end = Instant::now() + Duration::from_secs(90);
        while Instant::now() < end {
            let q = std::process::Command::new("sc.exe")
                .args(["query", SERVICE])
                .output();
            if q.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(want)) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(format!("the service did not reach {want}"))
    }
    #[cfg(not(windows))]
    {
        let st = std::process::Command::new("systemctl")
            .args([action, SERVICE])
            .status()
            .map_err(|e| e.to_string())?;
        if st.success() {
            Ok(())
        } else {
            Err(format!("systemctl {action} {SERVICE}: {st}"))
        }
    }
}

/// Replace `to` with `from`, retrying while Windows still holds the file.
fn put(from: &Path, to: &Path, copy: bool) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let r = if copy {
            std::fs::copy(from, to).map(|_| ())
        } else {
            std::fs::rename(from, to)
        };
        match r {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= end => {
                return Err(format!("{} → {}: {e}", from.display(), to.display()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

/// `mb-agent upgrade-apply`, run from the previous program.
pub fn apply(a: Apply) -> Result<(), String> {
    let dir = &a.dir;
    log(dir, &format!("upgrade {} -> {}: starting", a.from, a.to));
    // Let the agent send its answer to the hub first.
    std::thread::sleep(Duration::from_secs(3));
    let pending = Pending {
        from: a.from.clone(),
        to: a.to.clone(),
    };
    let _ = std::fs::remove_file(dir.join(OK));
    std::fs::write(
        dir.join(PENDING),
        serde_json::to_vec(&pending).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let files = [&a.exe, &a.restic];
    let swapped = (|| -> Result<(), String> {
        service("stop")?;
        for f in files {
            put(&sibling(f, "new"), f, false)?;
        }
        service("start")
    })();
    let worked = swapped.is_ok() && {
        let end = Instant::now() + TRIAL;
        loop {
            if dir.join(OK).exists() {
                break true;
            }
            if Instant::now() >= end {
                break false;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    };
    if worked {
        log(dir, "the new agent reached the hub: done");
        let _ = std::fs::remove_file(dir.join(PENDING));
        let _ = std::fs::remove_file(dir.join(OK));
        return Ok(());
    }
    let why = match &swapped {
        Err(e) => format!(
            "the upgrade to {} did not finish ({e}); the previous agent was put back",
            a.to
        ),
        Ok(()) => format!(
            "the new agent ({}) did not reach the hub within {} s; the previous agent was put back",
            a.to,
            TRIAL.as_secs()
        ),
    };
    log(dir, &why);
    let _ = service("stop");
    let mut back = Ok(());
    for f in files {
        let prev = sibling(f, "previous");
        if prev.exists()
            && let Err(e) = put(&prev, f, true)
        {
            back = Err(e);
        }
    }
    let report = UpgradeReport {
        from: a.from,
        to: a.to,
        ok: false,
        message: why,
    };
    let _ = std::fs::write(
        dir.join(FAILED),
        serde_json::to_vec(&report).unwrap_or_default(),
    );
    let _ = std::fs::remove_file(dir.join(PENDING));
    let _ = std::fs::remove_file(dir.join(OK));
    let started = service("start");
    log(
        dir,
        &format!("previous agent back: {back:?}, started: {started:?}"),
    );
    back.and(started)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_time_is_a_date() {
        let t = utc_now();
        assert!(
            t.len() == 23 && t.starts_with("20") && t.ends_with(" UTC"),
            "{t}"
        );
    }

    #[test]
    fn sibling_names() {
        assert_eq!(
            sibling(Path::new("/usr/local/bin/mb-agent"), "new"),
            PathBuf::from("/usr/local/bin/mb-agent.new")
        );
        assert_eq!(
            sibling(Path::new(r"C:\MagpieBox\restic.exe"), "previous"),
            PathBuf::from(r"C:\MagpieBox\restic.previous.exe")
        );
    }

    #[test]
    fn reports_after_an_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert!(report(d).is_none());
        // The new agent (this build) on trial: it reports success and, after
        // a poll, tells the guard.
        let p = Pending {
            from: "0.0.1".into(),
            to: ours().into(),
        };
        std::fs::write(d.join(PENDING), serde_json::to_vec(&p).unwrap()).unwrap();
        let r = report(d).unwrap();
        assert!(r.ok && r.to == ours());
        after_poll(d);
        assert!(d.join(OK).exists());
        // An older agent put back: it reports the failure once.
        std::fs::remove_file(d.join(PENDING)).unwrap();
        let f = UpgradeReport {
            from: ours().into(),
            to: "99.0.0".into(),
            ok: false,
            message: "did not reach the hub".into(),
        };
        std::fs::write(d.join(FAILED), serde_json::to_vec(&f).unwrap()).unwrap();
        assert_eq!(report(d), Some(f));
        after_poll(d);
        assert!(report(d).is_none());
    }
}
