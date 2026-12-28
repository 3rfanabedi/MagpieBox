//! Start-up: open storage, unlock the vault if configured, issue the setup
//! token, build TLS, then serve HTTP and run the notification dispatcher.

use std::{sync::Arc, time::Duration, time::Instant};

use anyhow::{Context, Result};
use mb_core::events::EventType;

use crate::{
    config::Config,
    crypto::KdfParams,
    db::{self, Db},
    events::{self, EventBus, NewEvent},
    http, notify,
    ratelimit::RateLimiter,
    setup,
    state::AppState,
    tls, util,
    vault::{Vault, VaultMode, VaultState},
};

#[derive(Debug)]
pub struct Hub {
    pub state: Arc<AppState>,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    /// Present until the first admin exists.
    pub setup_token: Option<String>,
}

pub fn build(cfg: Config, kdf: KdfParams) -> Result<Hub> {
    let helper = mb_disk::helper::Client::new(cfg.disks.helper_socket.clone());
    let backend = if cfg.disks.enabled && helper.present() {
        tracing::info!(socket = %helper.socket().display(), "disks through the disk helper (mb-diskd)");
        mb_disk::Backend::Helper(Box::new(mb_disk::HelperDisks {
            local: mb_disk::real::RealOps::default(),
            client: helper,
        }))
    } else if cfg.disks.enabled {
        mb_disk::Backend::Real(Box::default())
    } else {
        mb_disk::Backend::Fake(mb_disk::fake::FakeDisks::default())
    };
    build_with_backend(cfg, kdf, backend)
}

/// Like [`build`] with an explicit disk backend (tests use the fake one).
pub fn build_with_backend(cfg: Config, kdf: KdfParams, backend: mb_disk::Backend) -> Result<Hub> {
    let data_dir = cfg.storage.data_dir.clone();
    util::create_private_dir(&data_dir)?;
    let db = Db::open(&data_dir.join("hub.db"))?;

    let site_name = db.with_sync(|c| Ok(crate::site::load(c, &cfg.site.name)?))?;
    let site_id = db.with_sync(|c| {
        Ok(match db::get_setting(c, "site_id")? {
            Some(id) => id,
            None => {
                let id = util::new_id();
                db::set_setting(c, "site_id", &id)?;
                id
            }
        })
    })?;

    let vault = Arc::new(Vault::open(db.clone(), &data_dir.join("keys"), kdf)?);
    let mut startup_events = vec![NewEvent::new(
        EventType::SystemStarted,
        "Hub started",
        format!("MagpieBox {} started.", env!("CARGO_PKG_VERSION")),
    )];
    match vault.mode()? {
        Some(VaultMode::AutoUnlock) => match vault.try_auto_unlock() {
            Ok(true) => tracing::info!("vault unlocked from key file"),
            Ok(false) => tracing::warn!("auto-unlock mode but no key slot; vault stays locked"),
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "vault auto-unlock failed");
                startup_events.push(NewEvent::new(
                    EventType::SystemError,
                    "Vault auto-unlock failed",
                    format!("The vault could not be unlocked from its key file: {e:#}. An admin must unlock it."),
                ));
            }
        },
        Some(VaultMode::PassphraseOnly) => {
            tracing::warn!("vault is locked; an admin must unlock it");
            startup_events.push(NewEvent::new(
                EventType::VaultLocked,
                "Vault locked after start",
                "The hub started in passphrase-only mode. An admin must unlock the vault before jobs can use repository passwords.",
            ));
        }
        None => {}
    }

    crate::selfbackup::sweep(&data_dir);
    // Restored from the hub's own backup (`mb-hub restore`): say so once.
    if let Some((at, from)) = db.with_sync(|c| {
        Ok(
            match (
                db::get_setting(c, "restored_at")?,
                db::get_setting(c, "restored_announced")?,
            ) {
                (Some(at), None) => {
                    db::set_setting(c, "restored_announced", &at)?;
                    Some((at, db::get_setting(c, "restored_from")?.unwrap_or_default()))
                }
                _ => None,
            },
        )
    })? {
        startup_events.push(NewEvent::new(
            EventType::HubRestored,
            "Hub restored from its backup",
            format!("This hub was rebuilt at {at} from its own backup ({from}). Keep the old hub switched off; backups made after the copy appear when each destination is next checked."),
        ));
    }

    let setup_token = setup::prepare(&db, &data_dir)?;
    let tls_cfg = tls::server_config(&cfg).context("TLS setup")?;
    let (tls, ca_fingerprint, tls_pin) = match tls_cfg {
        Some(t) => (Some(t.config), t.ca_fingerprint, Some(t.pin)),
        None => (None, None, None),
    };

    // Nothing runs before the worker starts: jobs that were running in a
    // previous run are marked failed (queued ones resume, ADR-013).
    let interrupted = db.with_sync(|c| {
        let jobs = crate::backup::store::fail_interrupted(c)?;
        crate::disks::catalog::end_interrupted(c)?;
        Ok(jobs)
    })?;
    if interrupted > 0 {
        tracing::warn!(
            jobs = interrupted,
            "jobs from the previous run were interrupted"
        );
    }
    db.with_sync(|c| {
        for ev in &startup_events {
            events::insert(c, &site_id, ev)?;
        }
        Ok(())
    })?;

    match &backend {
        mb_disk::Backend::Real(_) => {
            util::create_private_dir(&cfg.disks.mount_root)?;
            release_stale_mounts(&cfg.disks.mount_root, None);
        }
        mb_disk::Backend::Helper(h) => {
            util::create_private_dir(&cfg.disks.mount_root)?;
            release_stale_mounts(&cfg.disks.mount_root, Some(&h.client));
            release_stale_mounts(&cfg.connections.run_dir, Some(&h.client));
        }
        mb_disk::Backend::Fake(_) => {}
    }
    let disks = Arc::new(crate::disks::DiskManager::new(
        backend,
        cfg.disks.mount_root.clone(),
    ));
    let agent_ca = if cfg.agents.enabled {
        let names = crate::agents::ca::host_names(
            cfg.agents.public_url.as_deref(),
            &cfg.server.public_names,
        );
        Some(
            crate::agents::ca::load(&data_dir.join("agents"), &names, &cfg.site.name)
                .context("agent CA")?,
        )
    } else {
        None
    };
    // Only ever switched on: one hub per process in production, and tests
    // that run several hubs at once must not switch it back and forth.
    if cfg.security.allow_internal_targets {
        mb_notify::outbound::allow_internal_targets(true);
    }
    let window = Duration::from_secs(15 * 60);
    let state = Arc::new(AppState {
        login_limiter: RateLimiter::new(cfg.security.max_failed_logins, window),
        user_limiter: RateLimiter::new(cfg.security.max_failed_logins.saturating_mul(5), window),
        refusal_log: RateLimiter::new(1, window),
        unlock_limiter: RateLimiter::new(5, window),
        hash_slots: Arc::new(tokio::sync::Semaphore::new(
            crate::service::hash_slot_count(),
        )),
        cfg,
        db,
        vault,
        disks,
        backups: Arc::default(),
        scheduler: Arc::default(),
        bus: EventBus::default(),
        site_id,
        site_name: std::sync::RwLock::new(site_name),
        kdf,
        started: Instant::now(),
        ca_fingerprint,
        tls_pin,
        agent_ca,
        agents: crate::agents::Registry::default(),
        agent_addr: std::sync::OnceLock::new(),
        peers_kick: tokio::sync::Notify::new(),
        peers_served: Default::default(),
        disk_writers: Default::default(),
        heartbeat: Default::default(),
        updates: Default::default(),
        hub_backup: Default::default(),
        peers_asked: Default::default(),
    });
    Ok(Hub {
        state,
        tls,
        setup_token,
    })
}

/// Serve until `shutdown` resolves.
pub async fn run(hub: Hub, shutdown: impl std::future::Future<Output = ()>) -> Result<()> {
    let listen = hub.state.cfg.server.listen;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("listen on {listen}"))?;
    run_on(hub, listener, shutdown).await
}

/// Like [`run`] on an already-bound listener (tests bind port 0).
pub async fn run_on(
    hub: Hub,
    listener: tokio::net::TcpListener,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<()> {
    let state = hub.state.clone();
    {
        // restic/rclone/ssh left over from a run that did not end cleanly.
        let c = &state.cfg;
        let dirs = [
            c.storage.data_dir.clone(),
            c.connections.run_dir.clone(),
            c.disks.mount_root.clone(),
        ];
        tokio::spawn(async move {
            let markers: Vec<&std::path::Path> = dirs.iter().map(|d| d.as_path()).collect();
            mb_restic::orphans::reap(&markers).await;
        });
    }
    let listen = listener.local_addr()?;
    let scheme = if hub.tls.is_some() { "https" } else { "http" };
    tracing::info!(%listen, scheme, "MagpieBox hub listening");
    crate::tools::log_missing(&state);
    if let Some(url) = state.cfg.updates.ignored_url() {
        tracing::warn!(
            url = %url,
            "[updates] url in hub.toml is no longer used: MagpieBox checks for releases on GitHub only"
        );
    }
    if let Some(fp) = &state.ca_fingerprint {
        tracing::info!(
            ca = %state.cfg.storage.data_dir.join("tls/ca.crt").display(),
            sha256 = %fp,
            "hub TLS CA (trust this in your browser or pass it to mbctl --cacert)"
        );
    }
    if hub.tls.is_none() {
        tracing::warn!(
            "TLS is off: only run like this behind a TLS reverse proxy on the same host"
        );
    }
    if hub.setup_token.is_some() {
        tracing::warn!(
            "Setup required. Open {scheme}://<this host>:{}/setup and enter the setup token from {}",
            listen.port(),
            state.cfg.storage.data_dir.join(setup::TOKEN_FILE).display()
        );
    }
    if state.vault.state()? == VaultState::Locked {
        tracing::warn!("vault is locked");
    }
    // Wake the dispatcher for the start-up events.
    state.bus.dispatcher.notify_one();
    let dispatcher = tokio::spawn(notify::run_dispatcher(state.clone()));
    let backups = tokio::spawn(crate::backup::run(state.clone()));
    let scheduler = tokio::spawn(crate::scheduler::run(state.clone()));
    let disks = tokio::spawn(crate::disks::run(state.clone()));
    let (agent_stop, agent_stopped) = tokio::sync::oneshot::channel::<()>();
    let mut agent_tasks = Vec::new();
    if state.agent_ca.is_some() {
        match tokio::net::TcpListener::bind(state.cfg.agents.listen).await {
            Ok(l) => {
                if let Ok(a) = l.local_addr() {
                    let _ = state.agent_addr.set(a);
                }
                agent_tasks.push(tokio::spawn(crate::agents::http::serve(
                    state.clone(),
                    l,
                    async {
                        let _ = agent_stopped.await;
                    },
                )));
            }
            Err(e) => {
                tracing::error!(listen = %state.cfg.agents.listen, error = %e, "agent port not available; agents cannot connect")
            }
        }
    }
    let monitor = tokio::spawn(crate::agents::run_monitor(state.clone()));
    let peer_loop = tokio::spawn(crate::peers::run(state.clone()));
    let copies = tokio::spawn(crate::assurance::run(state.clone()));
    let heartbeat = tokio::spawn(crate::heartbeat::run(state.clone()));
    let updates = tokio::spawn(crate::updates::run(state.clone()));
    let hub_backup = tokio::spawn(crate::selfbackup::run(state.clone()));
    let exporters = tokio::spawn(crate::monitoring::export::run(state.clone()));
    let result = http::serve(state.clone(), listener, hub.tls, shutdown).await;
    let _ = agent_stop.send(());
    monitor.abort();
    peer_loop.abort();
    copies.abort();
    heartbeat.abort();
    updates.abort();
    hub_backup.abort();
    exporters.abort();
    for t in agent_tasks {
        t.abort();
    }
    dispatcher.abort();
    disks.abort();
    scheduler.abort();
    crate::backup::shutdown(&state).await;
    backups.abort();
    crate::disks::unmount_all(&state).await;
    result
}

/// A previous run (crash, kill) may have left disks mounted under our mount
/// root. Unmount them so identification starts from a clean state.
fn release_stale_mounts(root: &std::path::Path, helper: Option<&mb_disk::helper::Client>) {
    let Ok(mi) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return;
    };
    let root = root.display().to_string();
    for mp in mi.lines().filter_map(|l| l.split_whitespace().nth(4)) {
        if mp.starts_with(&root) {
            tracing::warn!(
                mountpoint = mp,
                "unmounting stale mount from a previous run"
            );
            match helper {
                Some(h) => {
                    let _ = h.call_blocking(&mb_disk::helper::Request::Unmount {
                        dir: mp.into(),
                        lazy: true,
                    });
                }
                None => {
                    let _ = std::process::Command::new("/usr/bin/umount")
                        .arg(mp)
                        .status();
                }
            }
        }
    }
}
