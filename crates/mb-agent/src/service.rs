//! The agent as a Windows service: the Service Control Manager starts
//! `mb-agent service`, and Stop or a system shutdown ends the agent the way
//! Ctrl+C does on a console. Logs go to `agent.log` in the work folder
//! (kept below [`LOG_LIMIT`], one older file beside it).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use anyhow::{Context, Result};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

/// The service name the installers register.
pub const NAME: &str = "MagpieBoxAgent";
const LOG_LIMIT: u64 = 10 * 1024 * 1024;

/// Directories from the command line, for the service's main function
/// (which the dispatcher calls with the service's own arguments only).
static PATHS: OnceLock<(PathBuf, PathBuf, PathBuf)> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// Hand the process to the Service Control Manager; returns when the
/// service has stopped.
pub fn start(dir: PathBuf, restic: PathBuf, work: PathBuf) -> Result<()> {
    let _ = PATHS.set((dir, restic, work));
    service_dispatcher::start(NAME, ffi_service_main)
        .context("not started by the Service Control Manager (use `mb-agent run` on a console)")
}

fn log_to(work: &Path) -> Result<()> {
    crate::os::private_dir(work)?;
    let log = work.join("agent.log");
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = std::fs::rename(&log, work.join("agent.log.1"));
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("MB_LOG").unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(f))
        .init();
    Ok(())
}

/// Restart after 10 s when the agent fails (systemd's `Restart=always`),
/// whichever installer registered the service.
fn restart_on_failure() -> windows_service::Result<()> {
    use windows_service::{
        service::{
            ServiceAccess, ServiceAction, ServiceActionType, ServiceFailureActions,
            ServiceFailureResetPeriod,
        },
        service_manager::{ServiceManager, ServiceManagerAccess},
    };
    let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    // A restart action needs START as well.
    let s = m.open_service(NAME, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)?;
    s.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
        reboot_msg: None,
        command: None,
        actions: Some(
            (0..3)
                .map(|_| ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: Duration::from_secs(10),
                })
                .collect(),
        ),
    })?;
    s.set_failure_actions_on_non_crash_failures(true)
}

fn service_main(_args: Vec<OsString>) {
    let Some((dir, restic, work)) = PATHS.get().cloned() else {
        return;
    };
    let _ = log_to(&work);
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let handler = move |c| match c {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = match service_control_handler::register(NAME, handler) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("could not register the service handler: {e}");
            return;
        }
    };
    let report = |state, accept, code| {
        let _ = status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::from_secs(30),
            process_id: None,
        });
    };
    if let Err(e) = restart_on_failure() {
        tracing::warn!("could not set the service's restart actions: {e}");
    }
    report(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        0,
    );
    let ran = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|rt| {
            rt.block_on(async {
                let agent = crate::Agent::load(&dir, restic, work)?;
                agent
                    .run(async move {
                        let _ = stop_rx.wait_for(|s| *s).await;
                    })
                    .await
            })
        });
    // A non-zero exit code makes the manager apply the service's failure
    // actions (the installers set: restart).
    let code = match ran {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("the agent stopped: {e:#}");
            1
        }
    };
    report(ServiceState::Stopped, ServiceControlAccept::empty(), code);
}
