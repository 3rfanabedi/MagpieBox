//! The start-up sweep stops a real orphaned rclone that names our
//! directory and leaves an unrelated one alone. Needs rclone
//! (`MB_TEST_RCLONE`, else `/usr/local/bin/rclone`); skipped without it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{path::PathBuf, process::Command, time::Duration};

fn rclone() -> Option<PathBuf> {
    let p = std::env::var_os("MB_TEST_RCLONE")
        .map_or_else(|| PathBuf::from("/usr/local/bin/rclone"), PathBuf::from);
    p.exists().then_some(p)
}

/// Start `rclone serve restic` on a socket in `dir` from a shell that exits
/// at once, so rclone is orphaned. Returns its PID once its parent is 1.
async fn orphan(rclone: &std::path::Path, dir: &std::path::Path) -> i32 {
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    let pidfile = dir.join("pid");
    let script = format!(
        "'{}' serve restic '{}' --addr 'unix://{}' >/dev/null 2>&1 & echo $! > '{}'",
        rclone.display(),
        dir.join("repo").display(),
        dir.join("s.sock").display(),
        pidfile.display()
    );
    assert!(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .status()
            .unwrap()
            .success()
    );
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for _ in 0..100 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let ppid = stat
            .rfind(')')
            .and_then(|i| stat[i + 1..].split_whitespace().nth(1).map(str::to_string));
        if ppid.as_deref() == Some("1") {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("rclone {pid} was not orphaned (a subreaper?)");
}

#[tokio::test]
async fn sweep_stops_only_our_orphans() {
    let Some(rclone) = rclone() else {
        eprintln!("rclone missing; skipping");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let ours = tmp.path().join("ours");
    let theirs = tmp.path().join("theirs");
    let a = orphan(&rclone, &ours).await;
    let b = orphan(&rclone, &theirs).await;
    let n = mb_restic::orphans::reap(&[ours.as_path()]).await;
    let alive = |p: i32| std::path::Path::new(&format!("/proc/{p}")).exists();
    let (a_alive, b_alive) = (alive(a), alive(b));
    // Our own test's leftover: clean it up whatever happened.
    let _ = Command::new("/bin/kill").arg(b.to_string()).status();
    let _ = Command::new("/bin/kill")
        .args(["-9", &a.to_string()])
        .status();
    assert_eq!(n, 1);
    assert!(!a_alive, "our orphan is still running");
    assert!(b_alive, "an unrelated process was stopped");
}
