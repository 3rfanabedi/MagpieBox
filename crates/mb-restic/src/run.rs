//! Running restic: every call has a deadline and, optionally, an inactivity
//! limit (spike S3: restic retries forever on some errors, and a lock attempt
//! on a read-only repository never returns). On timeout or cancel restic gets
//! SIGINT, so it can remove its lock, and is killed after a grace period.
//! Windows has no SIGINT for a service's children: restic and what it
//! started are ended at once there (restic sees the stale lock of a dead
//! process on the same host and ignores it).

use std::{process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::watch,
    time::{Instant, sleep_until},
};

use crate::{
    ResticError,
    json::{ItemError, StderrLine, parse_stderr_line},
};

/// How long restic gets after SIGINT before it is killed.
const GRACE: Duration = Duration::from_secs(30);
/// How long to keep reading output after restic has exited.
const DRAIN: Duration = Duration::from_secs(2);
/// Bounds on what is kept in memory from a single run.
const MAX_STDOUT: usize = 256 * 1024 * 1024;
const MAX_ITEM_ERRORS: usize = 1000;
const MAX_MESSAGES: usize = 200;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Hard deadline for the whole call.
    pub timeout: Duration,
    /// Stop when restic prints nothing for this long (backup progress lines
    /// arrive every few seconds).
    pub idle: Option<Duration>,
    /// Stop when restic keeps retrying a failing backend request for this
    /// long (Phase 4b spike: restic retries an unreachable server or a
    /// rejected key for many minutes).
    pub unreachable: Option<Duration>,
}

/// A retry streak ends when no retry message came for this long.
const RETRY_QUIET: Duration = Duration::from_secs(120);

impl Limits {
    pub const fn new(timeout: Duration) -> Limits {
        Limits {
            timeout,
            idle: None,
            unreachable: None,
        }
    }

    #[must_use]
    pub const fn unreachable_after(mut self, d: Duration) -> Limits {
        self.unreachable = Some(d);
        self
    }
}

/// The cause in a restic retry message, e.g. `Stat(<config/>) returned
/// error, retrying after 2.1s: dial tcp …: connect: connection refused`.
pub fn retry_reason(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once(" returned error, retrying after ")?;
    Some(rest.split_once(": ").map_or(rest, |(_, why)| why).trim())
}

#[derive(Debug, Default)]
pub struct Output {
    pub code: Option<i32>,
    /// Stdout lines the caller chose to keep.
    pub stdout: String,
    pub exit_error: Option<(i32, String)>,
    pub item_errors: Vec<ItemError>,
    /// Item errors beyond [`MAX_ITEM_ERRORS`] are only counted.
    pub item_errors_dropped: u64,
    pub messages: Vec<String>,
    /// The latest stderr line that reports an error, kept even past
    /// [`MAX_MESSAGES`]: a failing `--stdin-from-command` program says why
    /// only there (e.g. vzdump's `ERROR: …` after many progress lines).
    pub last_error_line: Option<String>,
}

impl Output {
    /// The most useful one-line reason for a failure.
    pub fn reason(&self) -> String {
        if let Some((_, m)) = &self.exit_error {
            let m = first_line(m);
            return match &self.last_error_line {
                Some(e) if m.contains("command failed") => format!("{m}: {e}"),
                _ => m,
            };
        }
        self.messages
            .iter()
            .rev()
            .find(|m| !m.is_empty())
            .map(|m| first_line(m))
            .unwrap_or_else(|| format!("restic exited with code {:?}", self.code))
    }
}

fn first_line(s: &str) -> String {
    s.trim().lines().next().unwrap_or_default().to_string()
}

enum Stop {
    Timeout,
    Idle,
    Cancelled,
    Unreachable,
    Full,
}

/// Run `cmd`. `keep` sees every stdout line and returns whether to keep it in
/// [`Output::stdout`] (progress lines are usually consumed and dropped).
pub async fn run(
    mut cmd: Command,
    limits: Limits,
    mut cancel: Option<watch::Receiver<bool>>,
    keep: &mut (dyn FnMut(&str) -> bool + Send),
) -> Result<Output, ResticError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| ResticError::Spawn(e.to_string()))?;
    let pid = child.id();
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(ResticError::Spawn("no pipes".into()));
    };
    let mut out = BufReader::new(out).lines();
    let mut err = BufReader::new(err).lines();
    let (mut out_open, mut err_open) = (true, true);

    let started = Instant::now();
    let deadline = started + limits.timeout;
    let mut last_output = started;
    // (first, latest) retry message of the current streak, and its cause.
    let mut retrying: Option<(Instant, Instant, String)> = None;
    let mut stopping: Option<(Stop, Instant)> = None;
    let mut exited: Option<(std::process::ExitStatus, Instant)> = None;
    let mut o = Output::default();

    loop {
        if !out_open && !err_open && exited.is_some() {
            break;
        }
        if retrying
            .as_ref()
            .is_some_and(|(_, last, _)| last.elapsed() > RETRY_QUIET)
        {
            retrying = None;
        }
        let idle_at = limits.idle.map(|d| last_output + d);
        let unreachable_at = limits
            .unreachable
            .zip(retrying.as_ref())
            .map(|(d, (first, _, _))| *first + d);
        let wake = match (&exited, &stopping) {
            // restic is gone; give its pipes a moment, in case a child of
            // it still holds them open.
            (Some((_, at)), _) => *at + DRAIN,
            (None, Some((_, kill_at))) => *kill_at,
            (None, None) => [idle_at, unreachable_at]
                .into_iter()
                .flatten()
                .fold(deadline, Instant::min),
        };
        let cancelled = async {
            match cancel.as_mut() {
                Some(rx) => {
                    if rx.wait_for(|c| *c).await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            line = out.next_line(), if out_open => match line {
                Ok(Some(l)) => {
                    last_output = Instant::now();
                    if keep(&l) {
                        if o.stdout.len() + l.len() > MAX_STDOUT {
                            return Err(ResticError::Parse("restic output too large".into()));
                        }
                        o.stdout.push_str(&l);
                        o.stdout.push('\n');
                    }
                }
                _ => out_open = false,
            },
            line = err.next_line(), if err_open => match line {
                Ok(Some(l)) => {
                    last_output = Instant::now();
                    if let Some(why) = retry_reason(&l) {
                        let first = retrying.as_ref().map_or(last_output, |r| r.0);
                        retrying = Some((first, last_output, why.to_string()));
                        if why.contains("(507)") && stopping.is_none() {
                            interrupt(pid);
                            stopping = Some((Stop::Full, Instant::now() + GRACE));
                        }
                    }
                    match parse_stderr_line(&l) {
                        StderrLine::ExitError { code, message } => o.exit_error = Some((code, message)),
                        StderrLine::Item(e) if o.item_errors.len() < MAX_ITEM_ERRORS => o.item_errors.push(e),
                        StderrLine::Item(_) => o.item_errors_dropped += 1,
                        StderrLine::Message(m) => {
                            if m.to_ascii_lowercase().contains("error") {
                                o.last_error_line = Some(first_line(&m));
                            }
                            if !m.is_empty() && o.messages.len() < MAX_MESSAGES {
                                o.messages.push(m);
                            }
                        }
                    }
                }
                _ => err_open = false,
            },
            status = child.wait(), if exited.is_none() => {
                let status = status.map_err(|e| ResticError::Spawn(e.to_string()))?;
                exited = Some((status, Instant::now()));
            }
            _ = cancelled, if stopping.is_none() && exited.is_none() => {
                interrupt(pid);
                stopping = Some((Stop::Cancelled, Instant::now() + GRACE));
            }
            _ = sleep_until(wake) => {
                if exited.is_some() {
                    break;
                }
                if stopping.is_some() {
                    let _ = child.start_kill();
                } else {
                    let now = Instant::now();
                    let why = if now >= deadline {
                        Stop::Timeout
                    } else if unreachable_at.is_some_and(|u| now >= u) {
                        Stop::Unreachable
                    } else {
                        Stop::Idle
                    };
                    interrupt(pid);
                    stopping = Some((why, Instant::now() + GRACE));
                }
            }
        }
    }
    o.code = exited.and_then(|(s, _)| s.code());
    // Stopped while retrying: the backend is the problem, say why.
    if let (Some((stop, _)), Some((_, _, why))) = (&stopping, &retrying)
        && !matches!(stop, Stop::Cancelled | Stop::Full)
    {
        return Err(ResticError::Unreachable(why.clone()));
    }
    match stopping {
        Some((Stop::Unreachable, _)) => Err(ResticError::Unreachable(
            "the storage did not answer".into(),
        )),
        Some((Stop::Timeout, _)) => Err(ResticError::Timeout(limits.timeout)),
        Some((Stop::Idle, _)) => Err(ResticError::Idle(limits.idle.unwrap_or_default())),
        Some((Stop::Cancelled, _)) => Err(ResticError::Cancelled),
        Some((Stop::Full, _)) => Err(ResticError::Full(
            "it refused more data (HTTP 507: no space left, or a quota is used up)".into(),
        )),
        None => Ok(o),
    }
}

#[cfg(unix)]
fn interrupt(pid: Option<u32>) {
    use nix::{sys::signal, unistd::Pid};
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        let _ = signal::kill(Pid::from_raw(pid), signal::Signal::SIGINT);
    }
}

#[cfg(windows)]
fn interrupt(pid: Option<u32>) {
    if let Some(pid) = pid {
        crate::kill_tree(pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_reasons() {
        let l = "Stat(<config/>) returned error, retrying after 2.12s: Head \"http://:***@127.0.0.1:18099/r/config\": dial tcp 127.0.0.1:18099: connect: connection refused";
        assert_eq!(
            retry_reason(l),
            Some(
                "Head \"http://:***@127.0.0.1:18099/r/config\": dial tcp 127.0.0.1:18099: connect: connection refused"
            )
        );
        assert_eq!(
            retry_reason("Load(<lock/1>) returned error, retrying after 1s: Stat: Access Denied"),
            Some("Stat: Access Denied")
        );
        assert_eq!(retry_reason("scan finished"), None);
    }
}
