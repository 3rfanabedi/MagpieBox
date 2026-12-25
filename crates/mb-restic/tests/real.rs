//! Against a real restic binary. Found via `MB_TEST_RESTIC`, else
//! `/usr/bin/restic`, else `restic` on `PATH`. Without one the tests are
//! skipped, unless `MB_REQUIRE_RESTIC=1` (set in CI) makes that a failure.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use mb_restic::{BackupSpec, Lock, Repo, Restic, ResticError, Subset};
use zeroize::Zeroizing;

fn restic_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MB_TEST_RESTIC") {
        return Some(p.into());
    }
    let sys = PathBuf::from("/usr/bin/restic");
    if sys.exists() {
        return Some(sys);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join("restic"))
            .find(|p| p.exists())
    })
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    restic: Restic,
}

async fn env() -> Option<Env> {
    let Some(bin) = restic_binary() else {
        assert!(
            std::env::var("MB_REQUIRE_RESTIC").is_err(),
            "MB_REQUIRE_RESTIC is set but no restic binary was found"
        );
        eprintln!("restic not found; skipping");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["tmp", "cache", "src/docs", "repos"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let restic = Restic::detect(&bin, &root.join("tmp"), &root.join("cache"))
        .await
        .unwrap();
    Some(Env {
        _dir: dir,
        root,
        restic,
    })
}

fn repo(root: &Path, name: &str, pw: &str) -> Repo {
    Repo::new(root.join("repos").join(name), Zeroizing::new(pw.into()))
}

fn spec(root: &Path) -> BackupSpec {
    BackupSpec {
        paths: vec![root.join("src")],
        excludes: vec!["*.skip".into()],
        tags: vec!["mb-source=s1".into()],
        host: "test-hub".into(),
        one_file_system: true,
        ignore_inode: false,
        stdin: None,
        force: false,
    }
}

#[tokio::test]
async fn backup_from_a_command_and_a_failing_command() {
    let Some(e) = env().await else { return };
    let r = repo(&e.root, "stdin", "pw stdin");
    e.restic.init(&r).await.unwrap();
    let mut s = spec(&e.root);
    s.paths.clear();
    s.stdin = Some(mb_restic::StdinSource {
        filename: "app.sql".into(),
        env: Vec::new(),
        command: vec!["/bin/echo".into(), "CREATE TABLE t;".into()],
    });
    let out = e.restic.backup(&r, &s, &mut |_| {}, None).await.unwrap();
    assert!(!out.partial);
    let target = e.root.join("restored-stdin");
    e.restic
        .restore(&r, &out.snapshot_id, &target, &[], Lock::None, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("app.sql")).unwrap(),
        "CREATE TABLE t;\n"
    );
    // A dump that fails must not leave a snapshot that looks complete.
    s.stdin = Some(mb_restic::StdinSource {
        filename: "bad.sql".into(),
        env: Vec::new(),
        command: vec!["/bin/false".into()],
    });
    assert!(e.restic.backup(&r, &s, &mut |_| {}, None).await.is_err());
}

#[tokio::test]
async fn backup_snapshots_forget_prune_check_restore() {
    let Some(e) = env().await else { return };
    let src = e.root.join("src");
    std::fs::write(src.join("docs/a.txt"), vec![b'a'; 200_000]).unwrap();
    std::fs::write(src.join("ignored.skip"), b"x").unwrap();
    let r = repo(&e.root, "r1", "pw-one");
    e.restic.init(&r).await.unwrap();

    let mut seen = 0;
    let first = e
        .restic
        .backup(&r, &spec(&e.root), &mut |_| seen += 1, None)
        .await
        .unwrap();
    assert!(!first.partial);
    assert_eq!(first.summary.files_new, 1, "the .skip file is excluded");
    assert!(first.summary.data_added > 0);

    // Second run: nothing changed, so nothing new is stored.
    let second = e
        .restic
        .backup(&r, &spec(&e.root), &mut |_| {}, None)
        .await
        .unwrap();
    // Only directory metadata changes (the repository lives next to the
    // source); no file data is sent again.
    assert_eq!(second.summary.files_unmodified, 1);
    assert_eq!(second.summary.files_new + second.summary.files_changed, 0);
    assert!(second.summary.data_added < 10_000);

    let snaps = e.restic.snapshots(&r, Lock::None).await.unwrap();
    assert_eq!(snaps.len(), 2);
    assert!(snaps.iter().all(|s| s.hostname == "test-hub"));
    assert!(snaps[0].tags().contains(&"mb-source=s1".to_string()));

    e.restic
        .forget(&r, std::slice::from_ref(&first.snapshot_id))
        .await
        .unwrap();
    e.restic.prune(&r, None).await.unwrap();
    let snaps = e.restic.snapshots(&r, Lock::Normal).await.unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].id, second.snapshot_id);

    let ok = e
        .restic
        .check(&r, Some(Subset { n: 1, m: 1 }), Lock::None, None)
        .await
        .unwrap();
    assert!(ok.ok);

    let target = e.root.join("restored");
    let res = e
        .restic
        .restore(&r, &second.snapshot_id, &target, &[], Lock::None, None)
        .await
        .unwrap();
    assert!(res.files_restored >= 1);
    let restored = target
        .join(src.strip_prefix("/").unwrap())
        .join("docs/a.txt");
    assert_eq!(std::fs::read(restored).unwrap().len(), 200_000);
}

#[tokio::test]
async fn missing_path_is_a_partial_backup() {
    let Some(e) = env().await else { return };
    std::fs::write(e.root.join("src/f"), b"data").unwrap();
    let r = repo(&e.root, "r2", "pw-two");
    e.restic.init(&r).await.unwrap();
    let mut s = spec(&e.root);
    s.paths.push(e.root.join("does-not-exist"));
    let out = e.restic.backup(&r, &s, &mut |_| {}, None).await.unwrap();
    assert!(out.partial, "restic exits 0 here; the wrapper must notice");
    assert_eq!(
        out.missing_paths,
        vec![e.root.join("does-not-exist").display().to_string()]
    );
}

#[tokio::test]
async fn corrupted_pack_fails_read_data_check() {
    let Some(e) = env().await else { return };
    // Incompressible data, so the damage lands in a data pack (trees are
    // packed separately and read by every check).
    std::fs::write(e.root.join("src/blob"), noise(2_000_000)).unwrap();
    let r = repo(&e.root, "r3", "pw-three");
    e.restic.init(&r).await.unwrap();
    e.restic
        .backup(&r, &spec(&e.root), &mut |_| {}, None)
        .await
        .unwrap();

    // Flip bytes in the middle of the largest pack file (the data pack).
    let mut packs: Vec<_> = walk(&r.location.join("data"));
    packs.sort_by_key(|p| std::fs::metadata(p).unwrap().len());
    let pack = packs.last().unwrap();
    let mut bytes = std::fs::read(pack).unwrap();
    let mid = bytes.len() / 2;
    for b in &mut bytes[mid..mid + 16] {
        *b ^= 0xff;
    }
    let mode = std::fs::metadata(pack).unwrap().permissions();
    let mut w = mode.clone();
    w.set_mode(0o600);
    std::fs::set_permissions(pack, w).unwrap();
    std::fs::write(pack, &bytes).unwrap();
    std::fs::set_permissions(pack, mode).unwrap();

    let structure = e.restic.check(&r, None, Lock::Normal, None).await.unwrap();
    assert!(structure.ok, "structure-only check misses data damage (S3)");
    let full = e
        .restic
        .check(&r, Some(Subset { n: 1, m: 1 }), Lock::Normal, None)
        .await
        .unwrap();
    assert!(!full.ok);
    assert_eq!(full.summary.broken_packs.map(|p| p.len()), Some(1));
}

#[tokio::test]
async fn password_and_missing_repository_errors() {
    let Some(e) = env().await else { return };
    let r = repo(&e.root, "r4", "right");
    e.restic.init(&r).await.unwrap();
    let wrong = repo(&e.root, "r4", "wrong");
    assert!(matches!(
        e.restic.snapshots(&wrong, Lock::None).await,
        Err(ResticError::WrongPassword)
    ));
    let missing = repo(&e.root, "nope", "x");
    assert!(matches!(
        e.restic.snapshots(&missing, Lock::None).await,
        Err(ResticError::RepoMissing(_))
    ));
    assert!(matches!(
        e.restic.forget(&r, &["--prune".into()]).await,
        Err(ResticError::Invalid(_))
    ));
}

fn noise(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

// ------------------------------------------------ without a real restic

fn fake_restic(dir: &Path, version: &str) -> PathBuf {
    let p = dir.join("restic");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nif [ \"$1\" = version ]; then echo 'restic {version} compiled with go'; exit 0; fi\n\
             trap 'exit 130' INT\nsleep 30 &\nwait\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// `detect`, retrying ETXTBSY: another test thread may fork while our
/// freshly written script is still open for writing.
async fn detect(bin: &Path, dir: &Path) -> Result<Restic, ResticError> {
    for _ in 0..50 {
        match Restic::detect(bin, dir, dir).await {
            Err(ResticError::Spawn(m)) if m.contains("Text file busy") => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => return other,
        }
    }
    Restic::detect(bin, dir, dir).await
}

#[tokio::test]
async fn too_old_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_restic(dir.path(), "0.16.4");
    let err = detect(&bin, dir.path()).await.unwrap_err();
    assert!(matches!(err, ResticError::TooOld { .. }), "{err}");
}

#[tokio::test]
async fn hanging_restic_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_restic(dir.path(), "0.18.0");
    let mut r = detect(&bin, dir.path()).await.unwrap();
    r.timeouts.quick = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let err = r
        .snapshots(&repo(dir.path(), "x", "pw"), Lock::None)
        .await
        .unwrap_err();
    assert!(matches!(err, ResticError::Timeout(_)), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));

    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn({
        let r = r.clone();
        async move {
            r.prune(&repo(Path::new("/nonexistent"), "x", "pw"), Some(rx))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    tx.send(true).unwrap();
    assert!(matches!(task.await.unwrap(), Err(ResticError::Cancelled)));
}

#[tokio::test]
async fn probe_reports_empty_present_and_unreachable() {
    let Some(mut e) = env().await else { return };
    let r = repo(&e.root, "p", "pw");
    assert_eq!(e.restic.probe(&r).await.unwrap(), mb_restic::Probe::Empty);
    e.restic.init(&r).await.unwrap();
    assert_eq!(
        e.restic.probe(&r).await.unwrap(),
        mb_restic::Probe::Repository
    );

    // Nothing listens on this port: restic retries; the probe gives up with
    // the cause instead of hanging.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut t = e.restic.timeouts();
    t.probe = Duration::from_secs(8);
    e.restic.set_timeouts(t);
    let gone = r.with_location(format!("rest:http://127.0.0.1:{port}/r").into());
    let started = std::time::Instant::now();
    match e.restic.probe(&gone).await {
        Err(ResticError::Unreachable(why)) => assert!(why.contains("connection refused"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(45));
}

/// A run that was killed (disk pulled out, crash) leaves its lock; restic
/// then refuses check and prune ("the `unlock` command can be used to
/// remove stale locks"). They remove such locks once and carry on, while
/// a live lock is never removed (Phase 8 acceptance run).
#[tokio::test]
async fn stale_locks_from_a_killed_run_are_cleared() {
    let Some(e) = env().await else { return };
    std::fs::write(e.root.join("src/docs/a.txt"), b"a").unwrap();
    let r = repo(&e.root, "locked", "pw-lock");
    e.restic.init(&r).await.unwrap();
    e.restic
        .backup(&r, &spec(&e.root), &mut |_| {}, None)
        .await
        .unwrap();
    // A backup reading stdin keeps its lock while the pipe stays open.
    let mut held = std::process::Command::new(restic_binary().unwrap())
        .args(["backup", "--stdin", "--stdin-filename", "x"])
        .env("RESTIC_REPOSITORY", e.root.join("repos/locked"))
        .env("RESTIC_PASSWORD", "pw-lock")
        .env("RESTIC_CACHE_DIR", e.root.join("cache"))
        .env("TMPDIR", e.root.join("tmp"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let locks = e.root.join("repos/locked/locks");
    // A finished lock file: a 64-hex name with content (restic may write
    // it under another name first; CI was fast enough to see that).
    let held_lock = || {
        std::fs::read_dir(&locks).unwrap().flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.len() == 64
                && n.chars().all(|c| c.is_ascii_hexdigit())
                && e.metadata().is_ok_and(|m| m.len() > 0)
        })
    };
    for _ in 0..200 {
        if held_lock() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(held_lock(), "a live lock");
    // While it lives, its lock stays and the check is refused.
    let r2 = e.restic.check(&r, None, Lock::Normal, None).await;
    assert!(matches!(r2, Err(ResticError::Locked(_))), "{r2:?}");
    assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 1, "kept");
    // Killed: the lock is left behind, and cleared by the next check.
    held.kill().unwrap();
    held.wait().unwrap();
    assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 1, "left behind");
    let c = e.restic.check(&r, None, Lock::Normal, None).await.unwrap();
    assert!(c.ok);
    e.restic.prune(&r, None).await.unwrap();
    // The streaming listing: every node, one line each.
    let out = e.root.join("tmp/ls.jsonl");
    let snaps = e.restic.snapshots(&r, Lock::None).await.unwrap();
    let n = e
        .restic
        .ls_all_to(&r, &snaps[0].id, &out, None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert_eq!(n as usize, text.lines().count());
    assert!(text.contains("\"name\":\"a.txt\""), "{text}");
}

/// F-013: a large sparse file comes back sparse, not written out in full.
#[cfg(unix)]
#[tokio::test]
async fn restore_keeps_sparse_files_sparse() {
    use std::os::unix::fs::MetadataExt;
    let Some(e) = env().await else { return };
    let src = e.root.join("src");
    let f = std::fs::File::create(src.join("docs/sparse.img")).unwrap();
    f.set_len(256 << 20).unwrap();
    drop(f);
    let r = repo(&e.root, "sparse", "pw-sparse");
    e.restic.init(&r).await.unwrap();
    let out = e
        .restic
        .backup(&r, &spec(&e.root), &mut |_| {}, None)
        .await
        .unwrap();
    let target = e.root.join("restored");
    e.restic
        .restore(&r, &out.snapshot_id, &target, &[], Lock::None, None)
        .await
        .unwrap();
    let m = std::fs::metadata(
        target
            .join(src.strip_prefix("/").unwrap())
            .join("docs/sparse.img"),
    )
    .unwrap();
    assert_eq!(m.len(), 256 << 20);
    assert!(
        m.blocks() * 512 < 8 << 20,
        "restored file uses {} bytes on disk",
        m.blocks() * 512
    );
    // The size check before a restore counts the zeros once.
    let unique = e
        .restic
        .unique_data_size(&r, &out.snapshot_id, Lock::None)
        .await
        .unwrap();
    assert!(unique < 8 << 20, "unique data {unique}");
    assert!(unique > 0);
    // What a restore writes at most counts the image at its full size,
    // for the whole snapshot and for a chosen path.
    let docs = src.join("docs").to_string_lossy().into_owned();
    let image = src.join("docs/sparse.img").to_string_lossy().into_owned();
    let all = e
        .restic
        .restore_size(&r, &out.snapshot_id, &[], Lock::None)
        .await
        .unwrap();
    let only = e
        .restic
        .restore_size(&r, &out.snapshot_id, &[image], Lock::None)
        .await
        .unwrap();
    let in_docs = e
        .restic
        .restore_size(&r, &out.snapshot_id, &[docs], Lock::None)
        .await
        .unwrap();
    assert_eq!(only, 256 << 20);
    assert!(in_docs >= only && all >= in_docs, "{all} {in_docs} {only}");
}
