//! `mb-agent enroll`, `mb-agent run` and, on Windows, `mb-agent service`.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[cfg(unix)]
mod defaults {
    pub const DIR: &str = "/etc/magpiebox-agent";
    pub const RESTIC: &str = "/usr/local/lib/magpiebox-restic";
    pub const WORK: &str = "/var/lib/magpiebox-agent";
}

#[cfg(windows)]
mod defaults {
    pub const DIR: &str = r"C:\ProgramData\MagpieBox\agent";
    pub const RESTIC: &str = r"C:\Program Files\MagpieBox\restic.exe";
    pub const WORK: &str = r"C:\ProgramData\MagpieBox\agent-work";
}

#[derive(Parser)]
#[command(name = "mb-agent", version, about = "MagpieBox agent")]
struct Cli {
    /// Certificate, key and enrolment state.
    #[arg(long, global = true, default_value = defaults::DIR, env = "MB_AGENT_DIR")]
    dir: PathBuf,
    /// The restic binary.
    #[arg(long, global = true, default_value = defaults::RESTIC, env = "MB_AGENT_RESTIC")]
    restic: PathBuf,
    /// restic's scratch space and cache (on disk, not a small tmpfs).
    #[arg(long, global = true, default_value = defaults::WORK, env = "MB_AGENT_WORK")]
    work: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enrol with a hub using a one-time token.
    Enroll {
        /// The hub's agent port, e.g. https://192.168.1.10:8444
        #[arg(long)]
        url: String,
        /// The hub's agent CA (the Linux installer fetches it with a pinned
        /// key).
        #[arg(long, required_unless_present = "pin", conflicts_with = "pin")]
        ca: Option<PathBuf>,
        /// Fetch the CA from the hub, trusting only this key pin
        /// (`sha256//…`, from the install command).
        #[arg(long)]
        pin: Option<String>,
        #[arg(long, env = "MB_AGENT_TOKEN")]
        token: String,
    },
    /// Poll the hub and run jobs.
    Run,
    /// Run as the Windows service (started by the Service Control Manager).
    #[cfg(windows)]
    Service,
    /// Internal: an XCP-ng export to standard output (restic runs it).
    #[command(hide = true)]
    XapiExport,
    /// Internal: a VMware VM's files as a tar on standard output.
    #[command(hide = true)]
    VmwareExport,
    /// Internal: put an upgrade in place, run from the previous program
    /// outside the service (ADR-013).
    #[command(hide = true)]
    UpgradeApply {
        #[arg(long)]
        exe: PathBuf,
        #[arg(long)]
        restic_file: PathBuf,
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
}

fn main() -> Result<()> {
    // Never write a core file: this process holds repository passwords and
    // its certificate key (finding F-002). The unit also sets LimitCORE=0,
    // which covers restic and the other children.
    #[cfg(target_os = "linux")]
    let _ = nix::sys::prctl::set_dumpable(false);
    let cli = Cli::parse();
    #[cfg(windows)]
    if matches!(cli.cmd, Cmd::Service) {
        // The service logs to a file: it has no console.
        return mb_agent::service::start(cli.dir, cli.restic, cli.work);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("MB_LOG").unwrap_or_else(|_| "info".into()),
        )
        .init();
    tokio::runtime::Runtime::new()?.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::XapiExport => {
            if let Err(e) = mb_agent::xapi_export().await {
                // restic shows the command's standard error.
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::VmwareExport => {
            if let Err(e) = mb_agent::vmware_export().await {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::UpgradeApply {
            exe,
            restic_file,
            state,
            from,
            to,
        } => {
            let a = mb_agent::upgrade::Apply {
                exe,
                restic: restic_file,
                dir: state,
                from,
                to,
            };
            if let Err(e) = tokio::task::spawn_blocking(move || mb_agent::upgrade::apply(a)).await?
            {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Enroll {
            url,
            ca,
            pin,
            token,
        } => {
            let source = match (&ca, &pin) {
                (Some(f), _) => mb_agent::CaSource::File(f),
                (None, Some(p)) => mb_agent::CaSource::Pin(p),
                (None, None) => anyhow::bail!("give --ca or --pin"),
            };
            let e = mb_agent::enroll(&cli.dir, &url, source, &token, &cli.restic).await?;
            #[allow(clippy::print_stdout)] // the installer shows this line
            {
                println!("Enrolled as agent {} with {}.", e.name, e.url);
            }
        }
        Cmd::Run => {
            let agent = mb_agent::Agent::load(&cli.dir, cli.restic, cli.work)?;
            agent
                .run(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
        }
        #[cfg(windows)]
        Cmd::Service => unreachable!("handled in main"),
    }
    Ok(())
}
