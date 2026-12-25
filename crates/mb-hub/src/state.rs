//! Shared application state and the "write + audit + emit" transaction helper.

use std::{sync::Arc, time::Instant};

use rusqlite::Transaction;

use crate::{
    audit::{self, Actor},
    config::Config,
    crypto::KdfParams,
    db::Db,
    disks::DiskManager,
    error::HubResult,
    events::{self, EventBus, NewEvent, StoredEvent},
    ratelimit::RateLimiter,
    vault::Vault,
};

#[derive(Debug)]
pub struct AppState {
    pub cfg: Config,
    pub db: Db,
    pub vault: Arc<Vault>,
    pub disks: Arc<DiskManager>,
    pub backups: Arc<crate::backup::Engine>,
    pub scheduler: Arc<crate::scheduler::Scheduler>,
    pub bus: EventBus,
    pub site_id: String,
    /// The site's name ([`crate::site`]); read it with [`AppState::site_name`].
    pub site_name: std::sync::RwLock<String>,
    pub kdf: KdfParams,
    pub login_limiter: RateLimiter,
    /// Failed sign-ins per user name, from any address (a higher limit).
    pub user_limiter: RateLimiter,
    /// "Refused" audit entries: one per address and window.
    pub refusal_log: RateLimiter,
    pub unlock_limiter: RateLimiter,
    /// Password hashes running at once: each Argon2id check takes 64 MiB,
    /// so a flood of sign-ins must wait here instead of filling memory
    /// (F-015). See [`crate::service::hash_slot`].
    pub hash_slots: Arc<tokio::sync::Semaphore>,
    pub started: Instant,
    /// SHA-256 of the hub CA certificate when TLS is auto-managed.
    pub ca_fingerprint: Option<String>,
    /// The hub's TLS key pin (`sha256//…`); `None` with `tls = "off"`.
    pub tls_pin: Option<String>,
    /// The agent CA and port TLS (`None` when agents are turned off).
    pub agent_ca: Option<crate::agents::ca::AgentCa>,
    pub agents: crate::agents::Registry,
    /// Where the agent port listens once started (tests bind port 0).
    pub agent_addr: std::sync::OnceLock<std::net::SocketAddr>,
    /// Wakes the peer loop (a link became active).
    pub peers_kick: tokio::sync::Notify,
    /// Linked hubs' folders on this hub's destinations, being served.
    pub peers_served: crate::peers::serve::ServedMap,
    /// Writers of each removable disk now (this hub's job, linked hubs'
    /// backups): they share one write window, see
    /// [`crate::destinations::begin_disk_write`].
    pub disk_writers: tokio::sync::Mutex<std::collections::HashMap<String, usize>>,
    /// The last heartbeat ping (Phase 8).
    pub heartbeat: crate::heartbeat::Last,
    /// Wakes the update check (ADR-013 B).
    pub updates: crate::updates::Kick,
    /// The hub's own backup (Phase 9, ADR-011).
    pub hub_backup: crate::selfbackup::Shared,
    /// (peer, its destination) this hub asked it to have plugged in.
    pub peers_asked: std::sync::Mutex<std::collections::HashSet<(String, String)>>,
}

/// A write transaction that can also append audit entries and events.
pub struct Tx<'a> {
    pub conn: &'a Transaction<'a>,
    site_id: &'a str,
    events: Vec<StoredEvent>,
}

impl std::fmt::Debug for Tx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("pending_events", &self.events.len())
            .finish()
    }
}

impl Tx<'_> {
    pub fn audit(
        &self,
        actor: &Actor,
        action: &str,
        target: Option<&str>,
        source: Option<&str>,
        details: serde_json::Value,
    ) -> rusqlite::Result<()> {
        audit::record(self.conn, actor, action, target, source, details)
    }

    pub fn emit(&mut self, ev: NewEvent) -> rusqlite::Result<()> {
        let stored = events::insert(self.conn, self.site_id, &ev)?;
        self.events.push(stored);
        Ok(())
    }
}

impl AppState {
    /// What this site is called now (hub.toml's name until an admin renames it).
    pub fn site_name(&self) -> String {
        self.site_name
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Run `f` in one SQLite transaction. Events it emits are published on
    /// the bus only after the transaction commits.
    ///
    /// Never call vault methods inside `f`: they take the same database lock.
    pub async fn write<T, F>(&self, f: F) -> HubResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Tx<'_>) -> HubResult<T> + Send + 'static,
    {
        let site = self.site_id.clone();
        let (value, evs) = self
            .db
            .call(move |c| {
                let txn = c.transaction()?;
                let mut tx = Tx {
                    conn: &txn,
                    site_id: &site,
                    events: Vec::new(),
                };
                let value = f(&mut tx)?;
                let evs = std::mem::take(&mut tx.events);
                drop(tx);
                txn.commit()?;
                Ok((value, evs))
            })
            .await?;
        for e in evs {
            // Titles are written for humans and carry no secrets; payloads stay out.
            tracing::info!(event = %e.event_type, severity = %e.severity, "{}", e.title);
            self.bus.publish(e);
        }
        Ok(value)
    }

    /// Run blocking work (vault, Argon2) off the async threads.
    pub async fn blocking<T, F>(self: &Arc<Self>, f: F) -> HubResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&AppState) -> HubResult<T> + Send + 'static,
    {
        let me = self.clone();
        tokio::task::spawn_blocking(move || f(&me))
            .await
            .map_err(|e| anyhow::anyhow!("blocking task failed: {e}"))?
    }
}
