//! Child processes left behind by an earlier run that did not end cleanly
//! (killed, crashed, power cut while not under systemd). Under systemd the
//! unit's control group already takes them down; this sweep is the second
//! line of defence, run once at start-up by the hub and the agent.
//!
//! A process is ours only if all three hold: it is orphaned (parent PID 1),
//! its program is one MagpieBox starts (restic, rclone, ssh), and its command
//! line or environment names one of our own directories. Nothing else is
//! touched.
//!
//! On Windows the agent sits in a job object that ends every child with
//! it, so nothing can be left behind and there is nothing to sweep.

use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use nix::{sys::signal, unistd::Pid};

/// Programs MagpieBox runs that may outlive a crashed parent.
pub const PROGRAMS: &[&str] = &["restic", "rclone", "ssh", "magpiebox-restic"];

/// Whether `/proc/<pid>` describes one of our orphans.
#[cfg_attr(not(unix), allow(dead_code))]
fn is_ours(stat: &str, cmdline: &[u8], environ: &[u8], markers: &[&Path]) -> bool {
    // `pid (comm) state ppid …`; comm may contain spaces and parentheses.
    let Some(after) = stat.rfind(')').map(|i| &stat[i + 1..]) else {
        return false;
    };
    let ppid = after.split_whitespace().nth(1);
    if ppid != Some("1") {
        return false;
    }
    let program = cmdline
        .split(|b| *b == 0)
        .next()
        .and_then(|a| std::str::from_utf8(a).ok())
        .and_then(|a| Path::new(a).file_name()?.to_str())
        .unwrap_or("");
    if !PROGRAMS.contains(&program) {
        return false;
    }
    let mentions = |hay: &[u8], m: &[u8]| hay.windows(m.len()).any(|w| w == m);
    markers.iter().any(|m| {
        let m = m.as_os_str().as_encoded_bytes();
        !m.is_empty() && (mentions(cmdline, m) || mentions(environ, m))
    })
}

/// Stop orphaned restic/rclone/ssh processes that name one of `markers`
/// (e.g. the hub's run and data directories). Returns how many were found.
#[cfg(not(unix))]
pub async fn reap(_markers: &[&Path]) -> usize {
    0
}

/// Stop orphaned restic/rclone/ssh processes that name one of `markers`
/// (e.g. the hub's run and data directories). Returns how many were found.
#[cfg(unix)]
pub async fn reap(markers: &[&Path]) -> usize {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let me = std::process::id();
    let mut found = Vec::new();
    for e in dir.filter_map(Result::ok) {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        if u32::try_from(pid).ok() == Some(me) {
            continue;
        }
        let p = e.path();
        let (Ok(stat), Ok(cmdline)) = (
            std::fs::read_to_string(p.join("stat")),
            std::fs::read(p.join("cmdline")),
        ) else {
            continue;
        };
        let environ = std::fs::read(p.join("environ")).unwrap_or_default();
        if is_ours(&stat, &cmdline, &environ, markers) {
            let shown = String::from_utf8_lossy(cmdline.split(|b| *b == 0).next().unwrap_or(&[]))
                .into_owned();
            // The program only: arguments can hold secrets.
            tracing::warn!(pid, program = %shown, "stopping a process left over from an earlier run");
            let _ = signal::kill(Pid::from_raw(pid), signal::Signal::SIGTERM);
            found.push(pid);
        }
    }
    if !found.is_empty() {
        tokio::time::sleep(Duration::from_secs(3)).await;
        for pid in &found {
            if Path::new(&format!("/proc/{pid}")).exists() {
                let _ = signal::kill(Pid::from_raw(*pid), signal::Signal::SIGKILL);
            }
        }
    }
    found.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "/var/lib/magpiebox";

    fn ours(stat: &str, cmd: &str, env: &str) -> bool {
        is_ours(
            stat,
            cmd.replace(' ', "\0").as_bytes(),
            env.as_bytes(),
            &[Path::new(MARK)],
        )
    }

    #[test]
    fn only_orphaned_magpiebox_children_are_ours() {
        let orphan = "4242 (rclone) S 1 4242 4242 0 -1";
        let cmd = "/usr/local/bin/rclone serve restic /x --addr unix:///var/lib/magpiebox/run/relay-1/restic.sock";
        assert!(ours(orphan, cmd, ""));
        // Still has its parent: not an orphan.
        assert!(!ours("4242 (rclone) S 900 4242 4242 0 -1", cmd, ""));
        // Not ours: someone else's rclone.
        assert!(!ours(
            orphan,
            "/usr/bin/rclone mount gdrive: /home/me/drive",
            ""
        ));
        // A program we never start, even if it names our directory.
        assert!(!ours(
            "7 (vim) S 1 7 7 0 -1",
            "/usr/bin/vim /var/lib/magpiebox/x",
            ""
        ));
        // restic names our cache only in its environment.
        assert!(ours(
            "77 (restic) S 1 77 77 0 -1",
            "/usr/bin/restic backup /etc",
            "PATH=/usr/bin\0RESTIC_CACHE_DIR=/var/lib/magpiebox/restic/cache\0"
        ));
        // A comm with spaces and parentheses.
        assert!(ours("5 (a) b) S 1 5 5 0 -1", cmd, ""));
        assert!(!ours("garbage", cmd, ""));
    }
}
