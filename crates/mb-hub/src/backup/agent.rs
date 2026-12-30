//! Job steps that run on an agent (ADR-007): the hub serves the job's
//! repository through a relay, hands the agent the task, and waits for its
//! result. Everything before (repository, write lock) and after (catalogue,
//! check, retention) stays on the hub.

use std::time::Duration;

use mb_proto::{
    agent::{Assignment, BackupTask, JobResult, Producer, RestoreTask, Task},
    guest::{
        Guest, GuestKind, GuestRestore, Selection, TAG_GUEST, TAG_GUEST_KIND, TAG_GUEST_NAME,
        guest_key,
    },
};
use mb_restic::{BackupOutcome, BackupSummary, ItemError, Repo, RestoreSummary, Status};

use super::{
    Ctx, Stop,
    store::{self, SourceRow},
};
use crate::agents::{AgentRow, JobMsg, relay::Relay};

/// How long a cancelled job may take to stop on the agent.
const CANCEL_GRACE: Duration = Duration::from_secs(60);

/// The prefix of a restore job's target that restores onto an agent:
/// `agent:<agent id>:<absolute path>`.
pub(super) const TARGET_PREFIX: &str = "agent:";

pub(super) fn split_target(target: &str) -> Option<(&str, &str)> {
    target.strip_prefix(TARGET_PREFIX)?.split_once(':')
}

/// A restore job's target that restores a guest backup as a new guest:
/// `guest:<agent id>:<GuestRestore as JSON>`.
pub(super) const GUEST_PREFIX: &str = "guest:";

pub(super) fn split_guest_target(target: &str) -> Option<(&str, GuestRestore)> {
    let (agent, json) = target.strip_prefix(GUEST_PREFIX)?.split_once(':')?;
    Some((agent, serde_json::from_str(json).ok()?))
}

pub(super) async fn usable_agent(ctx: &Ctx, agent_id: &str) -> Result<AgentRow, Stop> {
    let aid = agent_id.to_string();
    let agent = ctx
        .state
        .db
        .call(move |c| Ok(crate::agents::get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or_else(|| Stop::Failed("the agent was revoked".into()))?;
    if agent.offline {
        return Err(Stop::Failed(format!(
            "agent {} is offline (last contact {})",
            agent.name,
            agent
                .last_seen_at
                .as_deref()
                .map_or_else(|| "never".to_string(), crate::util::human_time)
        )));
    }
    crate::agents::check_protocol(&agent).map_err(|e| Stop::Failed(e.to_string()))?;
    Ok(agent)
}

/// At most this many log lines of one job are kept from its agent, each cut
/// to [`AGENT_LINE_MAX`] bytes: the job log is append-only and on the hub's
/// own disk, so a compromised agent must not be able to fill it (DOS-04).
/// The job page shows 5,000 lines in any case.
const AGENT_LINES_MAX: usize = 5000;
const AGENT_LINE_MAX: usize = 4096;

/// What to keep of the agent's `n`-th log line (counted from 1).
fn agent_line(n: usize, msg: &str) -> Option<String> {
    match n.cmp(&(AGENT_LINES_MAX + 1)) {
        std::cmp::Ordering::Less if msg.len() <= AGENT_LINE_MAX => Some(msg.to_string()),
        std::cmp::Ordering::Less => {
            let mut end = AGENT_LINE_MAX;
            while !msg.is_char_boundary(end) {
                end -= 1;
            }
            Some(format!("{}… (cut, {} bytes)", &msg[..end], msg.len()))
        }
        std::cmp::Ordering::Equal => Some(format!(
            "more than {AGENT_LINES_MAX} log lines: the rest are not kept"
        )),
        std::cmp::Ordering::Greater => None,
    }
}

/// Hand `task` to the agent and wait for its result, passing on progress,
/// log lines and cancellation.
pub(super) async fn run_on(ctx: &Ctx, agent: &AgentRow, task: Task) -> Result<JobResult, Stop> {
    let state = &ctx.state;
    let job_id = ctx.job.id.clone();
    let mut rx = state.agents.dispatch(
        &agent.id,
        Assignment {
            job_id: job_id.clone(),
            task,
        },
    );
    // The agent reports at least every 30 s while it works.
    let silence = Duration::from_secs(state.cfg.agents.offline_minutes * 60);
    let mut cancel = ctx.cancel.clone();
    let mut cancelled_at: Option<tokio::time::Instant> = None;
    let mut agent_lines = 0usize;
    let outcome = loop {
        let wait = match cancelled_at {
            Some(t) => CANCEL_GRACE.saturating_sub(t.elapsed()),
            None => silence,
        };
        tokio::select! {
            m = tokio::time::timeout(wait, rx.recv()) => match m {
                Err(_) if cancelled_at.is_some() => break Err(Stop::Cancelled),
                Err(_) => break Err(Stop::Failed(format!(
                    "agent {} stopped reporting for {} minutes", agent.name, state.cfg.agents.offline_minutes
                ))),
                Ok(None) => break Err(Stop::Failed("the job's channel closed".into())),
                Ok(Some(JobMsg::Progress(p))) => {
                    let s = Status {
                        percent_done: p.percent_done,
                        bytes_done: p.bytes_done,
                        total_bytes: p.total_bytes,
                        files_done: p.files_done,
                        total_files: p.total_files,
                        seconds_remaining: p.seconds_remaining,
                        seconds_elapsed: p.seconds_elapsed,
                        current_files: mb_proto::agent::current_files(&p.current_files),
                        ..Status::default()
                    };
                    state.backups.set_progress(&job_id, &s);
                }
                Ok(Some(JobMsg::Log(l))) => {
                    agent_lines += 1;
                    let Some(message) = agent_line(agent_lines, &l.message) else {
                        continue;
                    };
                    let level = match l.level.as_str() {
                        "error" => "error",
                        "warning" | "warn" => "warning",
                        // A restored guest that would not start.
                        _ if l.message.contains("not started: ") => "warning",
                        _ => "info",
                    };
                    ctx.log(level, format!("agent: {message}")).await;
                }
                Ok(Some(JobMsg::Result(r))) => break Ok(r),
            },
            r = cancel.changed(), if cancelled_at.is_none() => {
                if r.is_err() || *cancel.borrow() {
                    state.agents.cancel(&job_id);
                    cancelled_at = Some(tokio::time::Instant::now());
                    ctx.log("info", "asking the agent to stop").await;
                }
            }
        }
    };
    state.agents.forget_job(&job_id);
    match outcome? {
        JobResult::Failed { reason, .. } if reason == "cancelled" => Err(Stop::Cancelled),
        JobResult::Failed { message, .. } => Err(Stop::Failed(message)),
        ok => Ok(ok),
    }
}

/// What an agent saved: one snapshot, or one per guest (with the guest's
/// name), and the guests that failed.
pub(super) struct Saved {
    pub items: Vec<(Option<String>, BackupOutcome)>,
    pub failed: Vec<String>,
}

pub(super) async fn backup(
    ctx: &Ctx,
    source: &SourceRow,
    agent_id: &str,
    repo: &Repo,
) -> Result<Saved, Stop> {
    let agent = usable_agent(ctx, agent_id).await?;
    let relay = Relay::start(&ctx.state, agent_id, repo).await?;
    let r = match &source.producer {
        Some(Producer::Guests(sel)) => guests(ctx, source, &agent, &relay, repo, sel).await,
        other => {
            let what = match other {
                Some(p @ Producer::Command { .. }) => p.clone(),
                _ => Producer::Paths {
                    paths: source.paths.clone(),
                },
            };
            ctx.phase(&format!("The agent on {} is backing up", agent.name));
            ctx.log(
                "info",
                format!("handing the backup to agent {}", agent.name),
            )
            .await;
            let task = task(ctx, source, &agent, &relay, repo, what, Vec::new());
            one(ctx, &agent, task).await.map(|o| Saved {
                items: vec![(None, o)],
                failed: Vec::new(),
            })
        }
    };
    relay.stop().await;
    r
}

pub(super) fn task(
    ctx: &Ctx,
    source: &SourceRow,
    agent: &AgentRow,
    relay: &Relay,
    repo: &Repo,
    what: Producer,
    extra_tags: Vec<String>,
) -> BackupTask {
    let mut tags = vec![
        format!("mb-source={}", source.id),
        format!("mb-job={}", ctx.job.id),
    ];
    tags.extend(extra_tags);
    let full = source.backup_type == store::BackupType::Full;
    if full {
        tags.push(store::FULL_TAG.into());
    }
    BackupTask {
        repo_path: relay.path(),
        password: repo.password().to_string(),
        what,
        excludes: source.excludes.clone(),
        tags,
        host: agent.name.clone(),
        one_file_system: source.one_file_system,
        hooks: source.hooks.clone().unwrap_or_default(),
        full,
        limit_upload_kib: source.bandwidth.upload_kib,
        limit_download_kib: source.bandwidth.download_kib,
    }
}

/// The guests a source selects, as the agent finds them now; one backup
/// each. A guest that fails does not stop the others.
async fn guests(
    ctx: &Ctx,
    source: &SourceRow,
    agent: &AgentRow,
    relay: &Relay,
    repo: &Repo,
    sel: &Selection,
) -> Result<Saved, Stop> {
    ctx.log(
        "info",
        format!(
            "asking agent {} for its {} guests",
            agent.name,
            sel.platform.label()
        ),
    )
    .await;
    // A remote host or pool: its login goes with each task, never to disk.
    let remote = match (&sel.hypervisor_id, sel.platform.is_remote()) {
        (Some(h), true) => Some(crate::hypervisors::remote(&ctx.state, h).await?.0),
        (None, _) if sel.platform.only_remote() => {
            return Err(Stop::Failed(format!(
                "the source names no {} connection",
                sel.platform.label()
            )));
        }
        _ => None,
    };
    let inv = match run_on(
        ctx,
        agent,
        Task::Inventory {
            remote: remote.clone(),
        },
    )
    .await?
    {
        JobResult::Inventory(i) => i,
        other => {
            return Err(Stop::Failed(format!(
                "unexpected answer from the agent: {other:?}"
            )));
        }
    };
    match &sel.hypervisor_id {
        Some(h) if remote.is_some() => crate::hypervisors::remember(&ctx.state, h, inv.clone()),
        _ => ctx.state.agents.set_inventory(&agent.id, inv.clone()),
    }
    for p in &inv.problems {
        ctx.log("warning", format!("agent: {p}")).await;
    }
    let picked: Vec<&Guest> = inv.guests.iter().filter(|g| sel.picks(g)).collect();
    for id in sel.include.iter().filter(|i| {
        !inv.guests
            .iter()
            .any(|g| g.platform == sel.platform && &g.id == *i)
    }) {
        ctx.log("warning", format!("{id} is not on {} any more", agent.name))
            .await;
    }
    if picked.is_empty() {
        return Err(Stop::Failed(format!(
            "no {} guest on {} matches this source",
            sel.platform.label(),
            agent.name
        )));
    }
    let mut saved = Saved {
        items: Vec::new(),
        failed: Vec::new(),
    };
    for (i, g) in picked.iter().enumerate() {
        let Some(mode) = sel.mode_for(g) else {
            saved.failed.push(format!("{}: no backup method", g.name));
            continue;
        };
        if mode != sel.mode {
            ctx.log(
                "warning",
                format!(
                    "{}: {} is not possible, using {}",
                    g.name,
                    sel.mode.as_str(),
                    mode.as_str()
                ),
            )
            .await;
        }
        ctx.step(
            "Backing up a virtual machine or container",
            i + 1,
            picked.len(),
            &g.name,
        );
        ctx.log(
            "info",
            format!(
                "guest {}/{}: {} ({}, {})",
                i + 1,
                picked.len(),
                g.name,
                g.id,
                mode.as_str()
            ),
        )
        .await;
        let what = Producer::Guest {
            platform: g.platform,
            guest_kind: g.kind,
            id: g.id.clone(),
            name: g.name.clone(),
            mode,
            remote: remote.clone(),
        };
        let tags = vec![
            format!("{TAG_GUEST}{}", guest_key(g.platform, &g.id)),
            format!("{TAG_GUEST_NAME}{}", g.name),
            format!(
                "{TAG_GUEST_KIND}{}",
                match g.kind {
                    GuestKind::Vm => "vm",
                    GuestKind::Container => "container",
                }
            ),
        ];
        let t = task(ctx, source, agent, relay, repo, what, tags);
        match one(ctx, agent, t).await {
            Ok(o) => saved.items.push((Some(g.name.clone()), o)),
            Err(Stop::Failed(m)) => {
                // With one guest, the job's own error says it.
                if picked.len() > 1 {
                    ctx.log("error", format!("{}: {m}", g.name)).await;
                }
                saved.failed.push(format!("{}: {m}", g.name));
            }
            Err(e) => return Err(e),
        }
    }
    if saved.items.is_empty() {
        return Err(Stop::Failed(saved.failed.join("; ")));
    }
    Ok(saved)
}

pub(super) async fn one(
    ctx: &Ctx,
    agent: &AgentRow,
    task: BackupTask,
) -> Result<BackupOutcome, Stop> {
    match run_on(ctx, agent, Task::Backup(task)).await? {
        JobResult::Backup(d) => Ok(BackupOutcome {
            summary: serde_json::from_value::<BackupSummary>(d.summary)
                .map_err(|e| Stop::Failed(format!("agent sent an unreadable summary: {e}")))?,
            snapshot_id: d.snapshot_id,
            partial: d.partial,
            missing_paths: d.missing_paths,
            item_errors: d
                .item_errors
                .into_iter()
                .map(|e| ItemError {
                    item: e.item,
                    during: e.during,
                    message: e.message,
                })
                .collect(),
            item_errors_dropped: d.item_errors_dropped,
        }),
        other => Err(Stop::Failed(format!(
            "unexpected answer from the agent: {other:?}"
        ))),
    }
}

/// The hypervisor login of the job's source (a remote guest source).
/// The connection a guest source reaches its host through, if any.
async fn remote_of_source(ctx: &Ctx) -> Result<Option<mb_proto::guest::Remote>, Stop> {
    let sid = ctx
        .job
        .source_id
        .clone()
        .ok_or_else(|| Stop::Failed("the job has no source".into()))?;
    let src = ctx
        .state
        .db
        .call(move |c| Ok(super::store::source(c, &sid)?))
        .await?
        .ok_or_else(|| Stop::Failed("the source was removed".into()))?;
    let Some(Producer::Guests(sel)) = &src.producer else {
        return Err(Stop::Failed("the source no longer backs up guests".into()));
    };
    match sel.hypervisor_id.as_deref() {
        Some(h) => Ok(Some(crate::hypervisors::remote(&ctx.state, h).await?.0)),
        None if sel.platform.only_remote() => Err(Stop::Failed(
            "the source names no hypervisor connection".into(),
        )),
        None => Ok(None),
    }
}

/// Restore a guest backup as a new guest on the agent's host.
pub(super) async fn restore_guest(
    ctx: &Ctx,
    agent_id: &str,
    repo: &Repo,
    snapshot_id: &str,
    guest: GuestRestore,
) -> Result<String, Stop> {
    let agent = usable_agent(ctx, agent_id).await?;
    let mut guest = guest;
    if guest.platform.is_remote() {
        guest.remote = remote_of_source(ctx).await?;
    }
    let relay = Relay::start(&ctx.state, agent_id, repo).await?;
    ctx.log(
        "info",
        format!(
            "agent {} restores the backup as new guest {}",
            agent.name, guest.new_id
        ),
    )
    .await;
    let limits = ctx.agent_bandwidth().await;
    let task = RestoreTask {
        repo_path: relay.path(),
        password: repo.password().to_string(),
        snapshot_id: snapshot_id.to_string(),
        target: String::new(),
        include: Vec::new(),
        guest: Some(guest),
        database: None,
        limit_upload_kib: limits.upload_kib,
        limit_download_kib: limits.download_kib,
    };
    let result = run_on(ctx, &agent, Task::Restore(task)).await;
    relay.stop().await;
    match result? {
        JobResult::GuestRestored { new_id, message } => {
            ctx.log("info", format!("agent: {message}")).await;
            Ok(new_id)
        }
        other => Err(Stop::Failed(format!(
            "unexpected answer from the agent: {other:?}"
        ))),
    }
}

/// Restore a snapshot onto the agent's machine (read through the relay).
pub(super) async fn restore(
    ctx: &Ctx,
    agent_id: &str,
    repo: &Repo,
    snapshot_id: &str,
    target: &str,
    include: &[String],
) -> Result<RestoreSummary, Stop> {
    let agent = usable_agent(ctx, agent_id).await?;
    let relay = Relay::start(&ctx.state, agent_id, repo).await?;
    ctx.log(
        "info",
        format!("agent {} restores into {target} on its machine", agent.name),
    )
    .await;
    let limits = ctx.agent_bandwidth().await;
    let task = RestoreTask {
        repo_path: relay.path(),
        password: repo.password().to_string(),
        snapshot_id: snapshot_id.to_string(),
        target: target.to_string(),
        include: include.to_vec(),
        guest: None,
        database: None,
        limit_upload_kib: limits.upload_kib,
        limit_download_kib: limits.download_kib,
    };
    let result = run_on(ctx, &agent, Task::Restore(task)).await;
    relay.stop().await;
    match result? {
        JobResult::Restore { summary } => serde_json::from_value(summary)
            .map_err(|e| Stop::Failed(format!("agent sent an unreadable summary: {e}"))),
        other => Err(Stop::Failed(format!(
            "unexpected answer from the agent: {other:?}"
        ))),
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn agent_log_lines_are_bounded() {
        assert_eq!(agent_line(1, "hello").as_deref(), Some("hello"));
        let huge = "é".repeat(1_000_000);
        let kept = agent_line(2, &huge).unwrap();
        assert!(kept.len() < AGENT_LINE_MAX + 64, "{}", kept.len());
        assert!(agent_line(AGENT_LINES_MAX, "x").is_some());
        assert!(
            agent_line(AGENT_LINES_MAX + 1, "x")
                .unwrap()
                .contains("not kept")
        );
        assert!(agent_line(AGENT_LINES_MAX + 2, "x").is_none());
        assert!(agent_line(usize::MAX, "x").is_none());
    }
}
