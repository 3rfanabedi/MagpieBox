//! Running one job: hooks, restic, progress, result.

use std::{
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mb_proto::{
    agent::{
        Assignment, BackupDone, BackupTask, Hooks, ItemError, JobResult, LogLine, Producer,
        Progress, RestoreTask, Task,
    },
    guest::GuestRestore,
};
use mb_restic::{BackupSpec, Repo, Restic, StdinSource};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{Agent, guests};

/// Progress at most this often; a heartbeat at least this often.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(30);
const DEFAULT_HOOK_SECONDS: u64 = 600;

pub async fn run(agent: &Agent, a: Assignment) {
    let job_id = a.job_id.clone();
    tracing::info!(job = %job_id, "job received");
    let result = match a.task {
        Task::Backup(t) => backup(agent, &job_id, t).await,
        Task::Restore(t) => restore(agent, &job_id, t).await,
        Task::Probe(t) => crate::probe::run(agent, t).await,
        Task::Inventory { remote } => {
            JobResult::Inventory(guests::inventory(agent, remote.as_ref()).await)
        }
        Task::Fingerprint { url } => match guests::fingerprint(&url).await {
            Ok(sha256) => JobResult::Fingerprint { sha256 },
            Err(e) => failed("unreachable", e),
        },
        Task::DbInventory { conn } => JobResult::DbInventory(mb_db::inventory(&conn).await),
        Task::ListDir { path } => {
            let listing = tokio::task::spawn_blocking(move || {
                if path.is_empty() {
                    mb_proto::fs::roots()
                } else {
                    mb_proto::fs::list(std::path::Path::new(&path))
                }
            })
            .await;
            match listing {
                Ok(l) => JobResult::Listing(l),
                Err(e) => failed("internal", e.to_string()),
            }
        }
        Task::Upgrade { version } => crate::upgrade::start(agent, &version).await,
    };
    if let JobResult::Failed { message, .. } = &result {
        tracing::warn!(job = %job_id, "{message}");
    }
    for attempt in 0..10u32 {
        match agent.report(&job_id, "result", &result).await {
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(job = %job_id, error = %e, "could not send the result; retrying");
                tokio::time::sleep(Duration::from_secs(5 * u64::from(attempt + 1))).await;
            }
        }
    }
}

fn failed(reason: &str, message: impl Into<String>) -> JobResult {
    JobResult::Failed {
        message: message.into(),
        reason: reason.into(),
    }
}

async fn log(agent: &Agent, job_id: &str, level: &str, message: impl Into<String>) {
    let line = LogLine {
        level: level.into(),
        message: message.into(),
    };
    let _ = agent.report(job_id, "log", &line).await;
}

/// Run a hook command (no shell) with a time limit. It gets its own process
/// group, so a hook that times out is stopped together with everything it
/// started (a script's children would otherwise keep running).
async fn hook(argv: &[String], seconds: u64) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::os::own_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("could not start: {e}"))?;
    let group = child.id();
    // stderr is read on the side: something the hook left running in the
    // background may hold it open, and the hook is done when it exits.
    let stderr = child.stderr.take().map(|mut e| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = (&mut e).take(64 * 1024).read_to_end(&mut buf).await;
            buf
        })
    });
    let status = tokio::time::timeout(Duration::from_secs(seconds), child.wait()).await;
    if status.is_err()
        && let Some(g) = group
    {
        // Timed out: the hook and everything it started in its group. A
        // hook that finished keeps what it started (e.g. a service).
        crate::os::kill_group(g);
    }
    let last_line = || async {
        let Some(t) = stderr else {
            return String::new();
        };
        match tokio::time::timeout(Duration::from_secs(2), t).await {
            Ok(Ok(b)) => String::from_utf8_lossy(&b)
                .lines()
                .last()
                .unwrap_or("")
                .trim()
                .to_string(),
            _ => String::new(),
        }
    };
    match status {
        Err(_) => Err(format!("did not finish within {seconds} s")),
        Ok(Err(e)) => Err(format!("could not run: {e}")),
        Ok(Ok(s)) if s.success() => Ok(()),
        Ok(Ok(s)) => Err(format!("exited with {s}: {}", last_line().await)),
    }
}

async fn backup(agent: &Agent, job_id: &str, t: BackupTask) -> JobResult {
    let Hooks {
        before,
        after,
        timeout_seconds,
    } = t.hooks.clone();
    let limit = timeout_seconds.unwrap_or(DEFAULT_HOOK_SECONDS);
    if let Some(b) = before.as_deref() {
        log(
            agent,
            job_id,
            "info",
            format!("running before-hook {}", b.join(" ")),
        )
        .await;
        if let Err(e) = hook(b, limit).await {
            return failed(
                "hook_failed",
                format!("the command before the backup failed: {e}"),
            );
        }
    }
    let result = match &t.what {
        Producer::Guest {
            platform,
            guest_kind,
            id,
            mode,
            remote,
            ..
        } => {
            let g = guests::GuestRef {
                platform: *platform,
                kind: *guest_kind,
                id,
                mode: *mode,
                remote: remote.as_ref(),
            };
            let sayer = Sayer::new(agent, job_id);
            let say = sayer.say();
            // Shutting a guest down can take minutes before restic runs.
            let r = match beating(agent, job_id, guests::prepare(agent, &g, &say)).await {
                Err(e) => failed("guest", e),
                Ok(p) => {
                    let r = run_restic(agent, job_id, &t, p.paths, p.stdin).await;
                    // Always undone, also when restic failed.
                    if let Err(e) = beating(agent, job_id, guests::finish(p.undo, &say)).await {
                        say(format!("error: {e}"));
                    }
                    r
                }
            };
            drop(say);
            sayer.flush().await;
            r
        }
        Producer::Guests(_) => failed("internal", "the hub sends one guest per task"),
        Producer::Databases(_) => failed("internal", "the hub sends one database per task"),
        Producer::Database {
            conn,
            item: mb_proto::db::DbItem::Logs,
            options,
            ..
        } => {
            // A stable folder per slot, so restic sees the same path
            // every run.
            let key = options
                .get("slot")
                .cloned()
                .unwrap_or_else(|| "logs".into());
            let dir = match mb_db::logs_dir(conn, &agent.work_dir.join("db-logs"), &key) {
                Ok(d) => d,
                Err(e) => return failed("database", e),
            };
            // The server may take long: keep the hub informed meanwhile.
            let r = match beating(agent, job_id, mb_db::logs(conn, options, &dir)).await {
                Err(e) => failed("database", e),
                Ok(n) => {
                    log(
                        agent,
                        job_id,
                        "info",
                        format!("{n} change log file(s) fetched"),
                    )
                    .await;
                    run_restic(agent, job_id, &t, vec![dir.clone()], None).await
                }
            };
            let _ = std::fs::remove_dir_all(&dir);
            r
        }
        Producer::Database {
            conn,
            item,
            method,
            options,
        } if mb_db::staged(conn.engine, item) => {
            let key = options
                .get("stage")
                .cloned()
                .unwrap_or_else(|| "stage".into());
            let dir = match mb_db::stage_dir(conn, &key) {
                Ok(d) => d,
                Err(e) => return failed("database", e),
            };
            let r = match beating(
                agent,
                job_id,
                mb_db::stage(conn, item, *method, options, &dir),
            )
            .await
            {
                Err(e) => failed("database", e),
                Ok(file) => run_restic(agent, job_id, &t, vec![file], None).await,
            };
            let _ = std::fs::remove_dir_all(&dir);
            r
        }
        Producer::Database {
            conn,
            item,
            method,
            options,
        } => match mb_db::dump(conn, item, *method, options) {
            Err(e) => failed("database", e),
            Ok(d) => {
                let stdin = StdinSource {
                    filename: d.filename,
                    env: d.cmd.env,
                    command: d.cmd.argv,
                };
                run_restic(agent, job_id, &t, Vec::new(), Some(stdin)).await
            }
        },
        Producer::Paths { paths } => {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            if paths.iter().all(|p| !p.exists()) {
                failed(
                    "source_missing",
                    "none of the source paths exist on this machine",
                )
            } else {
                run_restic(agent, job_id, &t, paths, None).await
            }
        }
        Producer::Command { filename, command } => {
            let stdin = StdinSource {
                filename: filename.clone(),
                env: Vec::new(),
                command: command.clone(),
            };
            run_restic(agent, job_id, &t, Vec::new(), Some(stdin)).await
        }
    };
    if let Some(a) = after.as_deref() {
        log(
            agent,
            job_id,
            "info",
            format!("running after-hook {}", a.join(" ")),
        )
        .await;
        if let Err(e) = hook(a, limit).await {
            log(
                agent,
                job_id,
                "warning",
                format!("the command after the backup failed: {e}"),
            )
            .await;
        }
    }
    result
}

/// Job log lines from code that cannot wait: sent in order in the
/// background, all of them before the job's result ([`Sayer::flush`]).
struct Sayer {
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    task: tokio::task::JoinHandle<()>,
}

impl Sayer {
    fn new(agent: &Agent, job_id: &str) -> Sayer {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (agent, job_id) = (agent.clone(), job_id.to_string());
        let task = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                log(&agent, &job_id, "info", m).await;
            }
        });
        Sayer { tx, task }
    }

    fn say(&self) -> impl Fn(String) + Sync + use<> {
        let tx = self.tx.clone();
        move |m| {
            let _ = tx.send(m);
        }
    }

    async fn flush(self) {
        drop(self.tx);
        let _ = self.task.await;
    }
}

/// Run `f` with a heartbeat to the hub (it gives up on a silent job).
async fn beating<F: std::future::Future>(agent: &Agent, job_id: &str, f: F) -> F::Output {
    let heartbeat = {
        let (agent, job_id) = (agent.clone(), job_id.to_string());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                let _ = agent
                    .report(&job_id, "progress", &Progress::default())
                    .await;
            }
        })
    };
    let out = f.await;
    heartbeat.abort();
    out
}

async fn run_restic(
    agent: &Agent,
    job_id: &str,
    t: &BackupTask,
    paths: Vec<PathBuf>,
    stdin: Option<StdinSource>,
) -> JobResult {
    let restic = match Restic::detect(
        &agent.restic,
        &agent.work_dir.join("tmp"),
        &agent.work_dir.join("cache"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return failed("restic", format!("restic on this machine: {e}")),
    };
    let repo = hub_repo(agent, &t.repo_path, &t.password)
        .with_bandwidth(bandwidth(t.limit_upload_kib, t.limit_download_kib));
    let spec = BackupSpec {
        paths,
        excludes: t.excludes.clone(),
        tags: t.tags.clone(),
        host: t.host.clone(),
        one_file_system: t.one_file_system,
        ignore_inode: false,
        stdin,
        force: t.full,
    };

    // restic's progress goes to the hub from a separate task, so a slow
    // hub never stalls restic.
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let latest: Arc<Mutex<Option<Progress>>> = Arc::default();
    let reporter = {
        let (agent, job_id, latest, cancel_tx) = (
            agent.clone(),
            job_id.to_string(),
            latest.clone(),
            cancel_tx.clone(),
        );
        tokio::spawn(async move {
            let mut last_sent = Instant::now() - HEARTBEAT;
            loop {
                tokio::time::sleep(PROGRESS_EVERY).await;
                let p = latest
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if p.is_none() && last_sent.elapsed() < HEARTBEAT {
                    continue;
                }
                if let Ok(true) = agent
                    .report(&job_id, "progress", &p.unwrap_or_default())
                    .await
                {
                    let _ = cancel_tx.send(true);
                }
                last_sent = Instant::now();
            }
        })
    };
    let mut on_progress = {
        let latest = latest.clone();
        move |s: &mb_restic::Status| {
            *latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Progress {
                percent_done: s.percent_done,
                bytes_done: s.bytes_done,
                total_bytes: s.total_bytes,
                files_done: s.files_done,
                total_files: s.total_files,
                seconds_remaining: s.seconds_remaining,
                seconds_elapsed: s.seconds_elapsed,
                current_files: mb_proto::agent::current_files(&s.current_files),
            });
        }
    };
    let out = restic
        .backup(&repo, &spec, &mut on_progress, Some(cancel_rx))
        .await;
    reporter.abort();
    match out {
        Ok(o) => JobResult::Backup(BackupDone {
            snapshot_id: o.snapshot_id,
            summary: serde_json::to_value(&o.summary).unwrap_or_default(),
            partial: o.partial,
            missing_paths: o.missing_paths,
            item_errors: o
                .item_errors
                .into_iter()
                .map(|e| ItemError {
                    item: e.item,
                    during: e.during,
                    message: e.message,
                })
                .collect(),
            item_errors_dropped: o.item_errors_dropped,
        }),
        Err(mb_restic::ResticError::Cancelled) => failed("cancelled", "cancelled by the hub"),
        Err(e @ mb_restic::ResticError::Unreachable(_)) => failed("unreachable", e.to_string()),
        Err(e) => failed("restic", e.to_string()),
    }
}

/// The job's speed limits, as the hub sent them (0: none).
fn bandwidth(upload_kib: u32, download_kib: u32) -> mb_restic::Bandwidth {
    let b = mb_restic::Bandwidth {
        upload_kib,
        download_kib,
    };
    // The hub checked them; anything else is ignored, not trusted.
    if b.check().is_ok() {
        b
    } else {
        mb_restic::Bandwidth::default()
    }
}

/// The job's repository through the hub, with this agent's certificate.
fn hub_repo(agent: &Agent, repo_path: &str, password: &str) -> Repo {
    let location = PathBuf::from(format!("rest:{}{}", agent.state.url, repo_path));
    let args: Vec<OsString> = vec![
        "--cacert".into(),
        agent.dir.join(crate::CA_FILE).into(),
        "--tls-client-cert".into(),
        agent.dir.join(crate::CLIENT_PEM).into(),
    ];
    Repo::new(PathBuf::new(), Zeroizing::new(password.to_string())).with_backend(
        location,
        Vec::new(),
        args,
    )
}

/// Never restore over existing files: the target is new or empty.
fn check_target(target: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(target);
    if !p.is_absolute() || target.split('/').any(|c| c == "..") {
        return Err(format!("{target} must be an absolute path"));
    }
    match std::fs::read_dir(&p).map(|mut d| d.next().is_some()) {
        Ok(true) => Err(format!("{target} is not empty; restore into a new folder")),
        Ok(false) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&p).map_err(|e| format!("could not create {target}: {e}"))?;
            Ok(p)
        }
        Err(e) => Err(format!("{target}: {e}")),
    }
}

async fn restore(agent: &Agent, job_id: &str, t: RestoreTask) -> JobResult {
    if let Some(g) = t.guest.clone() {
        return restore_guest(agent, job_id, t, g).await;
    }
    if let Some(d) = t.database.clone() {
        return restore_db(agent, job_id, t, d).await;
    }
    let target = match check_target(&t.target) {
        Ok(p) => p,
        Err(e) => return failed("bad_target", e),
    };
    let restic = match Restic::detect(
        &agent.restic,
        &agent.work_dir.join("tmp"),
        &agent.work_dir.join("cache"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return failed("restic", format!("restic on this machine: {e}")),
    };
    let repo = hub_repo(agent, &t.repo_path, &t.password)
        .with_bandwidth(bandwidth(t.limit_upload_kib, t.limit_download_kib));
    log(
        agent,
        job_id,
        "info",
        format!("restoring into {}", target.display()),
    )
    .await;
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let heartbeat = {
        let (agent, job_id) = (agent.clone(), job_id.to_string());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                if let Ok(true) = agent
                    .report(&job_id, "progress", &Progress::default())
                    .await
                {
                    let _ = cancel_tx.send(true);
                }
            }
        })
    };
    let out = restic
        .restore(
            &repo,
            &t.snapshot_id,
            &target,
            &t.include,
            mb_restic::Lock::None,
            Some(cancel_rx),
        )
        .await;
    heartbeat.abort();
    match out {
        Ok(summary) => JobResult::Restore {
            summary: serde_json::to_value(&summary).unwrap_or_default(),
        },
        Err(mb_restic::ResticError::Cancelled) => failed("cancelled", "cancelled by the hub"),
        Err(e) => failed("restic", e.to_string()),
    }
}

/// A VM or container backup restored as a new guest on this host.
async fn restore_guest(agent: &Agent, job_id: &str, t: RestoreTask, g: GuestRestore) -> JobResult {
    let restic = match Restic::detect(
        &agent.restic,
        &agent.work_dir.join("tmp"),
        &agent.work_dir.join("cache"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return failed("restic", format!("restic on this machine: {e}")),
    };
    let repo = hub_repo(agent, &t.repo_path, &t.password)
        .with_bandwidth(bandwidth(t.limit_upload_kib, t.limit_download_kib));
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let heartbeat = {
        let (agent, job_id) = (agent.clone(), job_id.to_string());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                if let Ok(true) = agent
                    .report(&job_id, "progress", &Progress::default())
                    .await
                {
                    let _ = cancel_tx.send(true);
                }
            }
        })
    };
    let sayer = Sayer::new(agent, job_id);
    let say = sayer.say();
    let ctx = guests::RestoreCtx {
        agent,
        restic: &restic,
        repo: &repo,
        snapshot_id: &t.snapshot_id,
        cancel: cancel_rx,
        say: &say,
    };
    let r = guests::restore(&ctx, &g).await;
    drop(ctx);
    drop(say);
    sayer.flush().await;
    heartbeat.abort();
    match r {
        Ok(message) => JobResult::GuestRestored {
            new_id: g.new_id,
            message,
        },
        Err(e) if e == "cancelled" => failed("cancelled", "cancelled by the hub"),
        Err(e) => failed("guest", e),
    }
}

/// A database backup loaded into a server, or written to a folder.
async fn restore_db(
    agent: &Agent,
    job_id: &str,
    t: RestoreTask,
    d: mb_proto::db::DbRestore,
) -> JobResult {
    let restic = match Restic::detect(
        &agent.restic,
        &agent.work_dir.join("tmp"),
        &agent.work_dir.join("cache"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return failed("restic", format!("restic on this machine: {e}")),
    };
    let repo = hub_repo(agent, &t.repo_path, &t.password)
        .with_bandwidth(bandwidth(t.limit_upload_kib, t.limit_download_kib));
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let heartbeat = {
        let (agent, job_id) = (agent.clone(), job_id.to_string());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                if let Ok(true) = agent
                    .report(&job_id, "progress", &Progress::default())
                    .await
                {
                    let _ = cancel_tx.send(true);
                }
            }
        })
    };
    let sayer = Sayer::new(agent, job_id);
    let say = sayer.say();
    let ctx = crate::db::RestoreCtx {
        restic: &restic,
        repo: &repo,
        snapshot_id: &t.snapshot_id,
        work: agent.work_dir.join("tmp"),
        cancel: cancel_rx,
        say: &say,
    };
    let r = crate::db::restore(&ctx, &d).await;
    drop(ctx);
    drop(say);
    sayer.flush().await;
    heartbeat.abort();
    match r {
        Ok(message) => JobResult::DbRestored { message },
        Err(e) if e == "cancelled" => failed("cancelled", "cancelled by the hub"),
        Err(e) => failed("database", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    }

    #[tokio::test]
    async fn hooks_report_failures_and_never_leave_a_timed_out_tree_running() {
        assert!(hook(&sh("exit 0"), 5).await.is_ok());
        let e = hook(&sh("echo broken >&2; exit 3"), 5).await.unwrap_err();
        assert!(e.contains("broken"), "{e}");
        // A hook that starts something in the background is done when it
        // exits, not when the background job closes stderr.
        let started = std::time::Instant::now();
        assert!(hook(&sh("sleep 30 & exit 0"), 20).await.is_ok());
        assert!(started.elapsed() < Duration::from_secs(5));
        // Timed out: its child goes too.
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let e = hook(
            &sh(&format!("sleep 60 & echo $! > {}; wait", pidfile.display())),
            1,
        )
        .await
        .unwrap_err();
        assert!(e.contains("within 1 s"), "{e}");
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let stat =
            std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
        assert!(
            stat.is_empty() || stat.contains(") Z "),
            "the hook's child still runs: {stat}"
        );
    }
}
