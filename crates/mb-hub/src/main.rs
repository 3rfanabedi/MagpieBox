//! MagpieBox hub server: API, scheduler, catalog, vault, peers and web UI.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use mb_hub::{
    app,
    config::{Config, DEFAULT_CONFIG_PATH, LogFormat},
    crypto::KdfParams,
};
use tracing_subscriber::{EnvFilter, fmt};

#[derive(Parser)]
#[command(name = "mb-hub", version, about = "MagpieBox hub server")]
struct Cli {
    /// Configuration file (TOML). A missing file at the default path means
    /// "use defaults".
    #[arg(long, short, env = "MB_HUB_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the hub (default).
    Run,
    /// Validate the configuration and exit.
    CheckConfig,
    /// For the installer (ADR-013): read the database without changing it
    /// and say whether stopping the hub now would cut off running work.
    /// Exit 0: idle; 3: busy; 4: the database is newer than this build.
    UpgradeCheck {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The disk helper `mb-diskd` (ADR-012): run as root by
    /// mb-diskd.service; formats, mounts and reads SMART for the hub.
    DiskHelper,
    /// Rebuild this hub from its own backup (ADR-011), with the recovery
    /// code from the Recovery Kit. Run it with the hub stopped, as root.
    Restore {
        /// Where the copy is: a USB disk's partition (`/dev/sdb1`), a folder
        /// holding `magpiebox-hub/`, a restic repository location (e.g.
        /// `s3:https://host/bucket/magpiebox-hub/<site id>`, credentials from
        /// the usual restic variables), or an `.mbhub` file.
        #[arg(long)]
        from: String,
        /// The hub's site id, when the place holds several hubs' backups.
        #[arg(long)]
        site: Option<String>,
        /// A snapshot id from `--list` (default: the newest copy).
        #[arg(long)]
        snapshot: Option<String>,
        /// Only list the copies there.
        #[arg(long)]
        list: bool,
        /// Replace a hub that is already set up here (its data folder is
        /// kept aside).
        #[arg(long)]
        replace: bool,
        /// Set a new vault passphrase (asked for).
        #[arg(long)]
        new_passphrase: bool,
    },
}

fn init_logging(cfg: &Config) {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
    let filter =
        EnvFilter::try_from_env("MB_LOG").unwrap_or_else(|_| EnvFilter::new(&cfg.log.level));
    // The exporters (syslog, OTLP) get the same lines as the journal.
    let export = mb_hub::monitoring::logs::Layer;
    let reg = tracing_subscriber::registry().with(filter).with(export);
    match cfg.log.format {
        LogFormat::Json => reg.with(fmt::layer().json().with_target(false)).init(),
        LogFormat::Text => reg
            .with(
                fmt::layer()
                    .with_target(false)
                    .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout())),
            )
            .init(),
    }
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => {
                    let _ = ctrl_c.await;
                    return;
                }
            };
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
    tracing::info!("shutting down");
}

/// Many default systems allow a service 1,024 open files, which a few
/// hundred slow connections used up (F-014). Raise the soft limit to the
/// hard one, at most 65,536; the unit sets `LimitNOFILE` too.
fn raise_open_file_limit() {
    #[cfg(unix)]
    {
        use nix::sys::resource::{Resource, getrlimit, setrlimit};
        if let Ok((soft, hard)) = getrlimit(Resource::RLIMIT_NOFILE) {
            let want = hard.min(65_536);
            if want > soft {
                let _ = setrlimit(Resource::RLIMIT_NOFILE, want, hard);
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Never write a core file: this process holds the vault key and
    // repository passwords (finding F-002). The unit also sets LimitCORE=0,
    // which covers restic and the other children.
    #[cfg(target_os = "linux")]
    let _ = nix::sys::prctl::set_dumpable(false);
    raise_open_file_limit();
    let cli = Cli::parse();
    let explicit = cli.config.is_some();
    let path = cli
        .config
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    let cfg = Config::load(&path, explicit)?;

    if matches!(cli.command, Some(Command::CheckConfig)) {
        eprintln!("configuration OK: {}", path.display());
        return Ok(());
    }
    if let Some(Command::UpgradeCheck { json }) = cli.command {
        let r = mb_hub::upgrade::check(&cfg.storage.data_dir.join("hub.db"))?;
        // Read by install.sh: plain lines on stdout.
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        if json {
            writeln!(out, "{}", serde_json::to_string(&r)?)?;
        } else {
            writeln!(
                out,
                "database schema {} (this build: up to {})",
                r.schema, r.supported
            )?;
            for w in &r.running {
                writeln!(out, "running: {w}")?;
            }
            if r.queued > 0 {
                writeln!(out, "waiting to start: {} job(s)", r.queued)?;
            }
        }
        drop(out);
        std::process::exit(if r.too_new() {
            4
        } else if r.busy() {
            3
        } else {
            0
        });
    }
    if matches!(cli.command, Some(Command::DiskHelper)) {
        init_logging(&cfg);
        let fuse_user = nix::unistd::User::from_name("magpiebox-fuse")
            .ok()
            .flatten()
            .map(|u| (u.uid.as_raw(), u.gid.as_raw()));
        let rclone = Some(cfg.connections.rclone.clone()).filter(|p| p.exists());
        let dcfg = mb_disk::diskd::Config {
            socket: cfg.disks.helper_socket.clone(),
            disks_root: cfg.disks.mount_root.clone(),
            net_root: cfg.connections.run_dir.clone(),
            stage: cfg
                .disks
                .helper_socket
                .parent()
                .unwrap_or(std::path::Path::new("/run/magpiebox-diskd"))
                .join("stage"),
            mount_tool: "/usr/bin/mount".into(),
            rclone,
            fuse_user,
        };
        return mb_disk::diskd::serve(dcfg, mb_disk::real::RealOps::default()).await;
    }
    if let Some(Command::Restore {
        from,
        site,
        snapshot,
        list,
        replace,
        new_passphrase,
    }) = cli.command
    {
        let opts = mb_hub::selfbackup::restore::Options {
            code: None,
            from,
            site,
            snapshot,
            list,
            replace,
            new_passphrase,
        };
        return mb_hub::selfbackup::restore::run(cfg, &path, KdfParams::PRODUCTION, opts).await;
    }

    init_logging(&cfg);
    // reqwest (webhooks) uses rustls without a built-in provider.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let hub = app::build(cfg, KdfParams::PRODUCTION)?;
    app::run(hub, shutdown_signal()).await
}
