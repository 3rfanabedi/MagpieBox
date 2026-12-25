//! The Recovery Kit (Phase 6, owner's decision 2026-10-31): a printable
//! sheet with every repository's location and password, so the backups
//! can be restored with plain restic when the hub is gone. It holds the
//! keys to all backups, so it is given out only to an administrator who
//! types their password and a two-factor code again, never kept by the
//! hub, and every export is audited and announced as an event.

use std::sync::Arc;

use mb_core::{auth::Permission, events::EventType};
use serde::Serialize;

use crate::{
    backup::store,
    crypto, destinations,
    disks::catalog,
    error::{HubError, HubResult},
    events::NewEvent,
    service::{self, Caller},
    state::AppState,
    vault::Tier,
};

#[derive(Debug, Serialize)]
pub struct Kit {
    pub generated_at: String,
    pub generated_by: String,
    pub site_name: String,
    pub site_id: String,
    pub version: String,
    pub jobs: Vec<KitJob>,
    /// Rebuilding this hub from its own backup (ADR-011).
    pub hub_backup: KitHubBackup,
}

#[derive(Serialize)]
pub struct KitHubBackup {
    /// The recovery code: opens every copy of the hub's own backup and
    /// unlocks its vault.
    pub code: String,
    /// Where the copies are.
    pub places: Vec<String>,
}

impl std::fmt::Debug for KitHubBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KitHubBackup")
            .field("places", &self.places)
            .finish_non_exhaustive()
    }
}

/// One backup job: one restic password, used by all its repositories.
#[derive(Serialize)]
pub struct KitJob {
    pub name: String,
    pub id: String,
    pub password: String,
    pub repositories: Vec<KitRepo>,
}

impl std::fmt::Debug for KitJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KitJob")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize)]
pub struct KitRepo {
    /// `MBX-03`, or the storage connection's name.
    pub destination: String,
    /// `removable`, or the storage kind (`s3`, `sftp`, …).
    pub kind: String,
    /// Where the storage is: the disk's serial number, or the
    /// connection's address (`s3:https://host/bucket/prefix`, `//nas/share`).
    pub location: String,
    /// The repository's folder below that location.
    pub path: String,
    pub last_backup_at: Option<String>,
}

/// Check the caller's password and two-factor code, then build the kit.
pub async fn export(
    state: &Arc<AppState>,
    caller: &Caller,
    password: &str,
    code: &str,
) -> HubResult<Kit> {
    caller.require(Permission::ManageVault)?;
    let user = caller.user.clone();
    if !user.totp_enabled {
        return Err(HubError::Conflict(
            "turn on two-factor sign-in for your account first (Settings › Account)".into(),
        ));
    }
    service::check_rate(state, &user.username, &caller.ip).await?;
    let slot = service::hash_slot(state).await?;
    let (pw, hash) = (password.to_string(), user.password_hash.clone());
    let pw_ok = state
        .blocking(move |_| {
            let _slot = slot;
            Ok(crypto::verify_password(&pw, &hash))
        })
        .await?;
    let (u, c) = (user.clone(), code.trim().to_string());
    let step = if pw_ok {
        state
            .blocking(move |s| service::verify_user_totp(s, &u, &c))
            .await?
    } else {
        None
    };
    let Some(step) = step else {
        let e = service::login_failed(state, &user.username, &caller.ip, "recovery kit").await;
        let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
        state
            .write(move |tx| {
                tx.audit(
                    &actor,
                    "recovery_kit.refused",
                    None,
                    Some(&ip),
                    serde_json::json!({}),
                )?;
                Ok(())
            })
            .await?;
        return Err(match e {
            HubError::RateLimited => e,
            _ => HubError::BadRequest("the password or the code is wrong".into()),
        });
    };

    let (sources, repos, dests) = state
        .db
        .call(|c| {
            let sources = store::sources(c)?;
            let mut repos = Vec::new();
            for s in &sources {
                repos.extend(store::repos_of_source(c, &s.id)?);
            }
            let mut dests = std::collections::HashMap::new();
            for r in &repos {
                if !dests.contains_key(&r.destination_id)
                    && let Some(d) = catalog::get(c, &r.destination_id)?
                {
                    dests.insert(r.destination_id.clone(), d);
                }
            }
            Ok((sources, repos, dests))
        })
        .await?;
    let mut jobs = Vec::new();
    for s in sources {
        let mine: Vec<_> = repos.iter().filter(|r| r.source_id == s.id).collect();
        if mine.is_empty() {
            continue;
        }
        let name = crate::backup::password_secret_name(&s.id);
        let secret = state
            .blocking(move |st| st.vault.get_secret(Tier::Data, &name))
            .await?;
        let password = secret
            .and_then(|p| String::from_utf8(p.to_vec()).ok())
            .unwrap_or_else(|| "(missing from the vault)".into());
        let repositories = mine
            .iter()
            .map(|r| {
                let d = dests.get(&r.destination_id);
                let (kind, location) = match d {
                    Some(d) if d.class == "online" => (
                        d.kind.clone(),
                        destinations::spec_of(d)
                            .map(|sp| sp.location(&d.id))
                            .unwrap_or_default(),
                    ),
                    Some(d) => (
                        "removable".to_string(),
                        format!(
                            "USB disk, serial {}",
                            d.serial.as_deref().unwrap_or("unknown")
                        ),
                    ),
                    None => ("unknown".into(), String::new()),
                };
                KitRepo {
                    destination: d.map_or_else(|| r.destination_id.clone(), |d| d.display()),
                    kind,
                    location,
                    path: r.rel_path.clone(),
                    last_backup_at: r.last_backup_at.clone(),
                }
            })
            .collect();
        jobs.push(KitJob {
            name: s.name.clone(),
            id: s.id.clone(),
            password,
            repositories,
        });
    }

    let (actor, ip, uid, who) = (
        caller.actor.clone(),
        caller.ip.clone(),
        user.id.clone(),
        user.username.clone(),
    );
    let n = jobs.len();
    let hub_backup = KitHubBackup {
        code: crate::selfbackup::printable_code(state).await?,
        places: crate::selfbackup::kit_places(state).await,
    };
    state
        .write(move |tx| {
            // One code exports once, even when sent twice at the same
            // moment (F-016).
            if !crate::users::use_totp_step(tx.conn, &uid, step)? {
                return Err(HubError::BadRequest("the password or the code is wrong".into()));
            }
            crate::db::set_setting(tx.conn, crate::selfbackup::KIT_SETTING, &crate::util::now_str())?;
            tx.audit(
                &actor,
                "recovery_kit.exported",
                None,
                Some(&ip),
                serde_json::json!({ "jobs": n }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::RecoveryKitExported,
                    "Recovery Kit exported",
                    format!(
                        "{who} exported the Recovery Kit from {ip}: the passwords of {n} backup jobs. \
                         If that was not expected, change the repository passwords."
                    ),
                )
                .with_payload(serde_json::json!({ "user": who, "ip": ip, "jobs": n })),
            )?;
            Ok(())
        })
        .await?;
    service::rate_reset(state, &user.username, &caller.ip);

    Ok(Kit {
        generated_at: crate::util::rfc3339(crate::util::now()),
        generated_by: user.username,
        site_name: state.cfg.site.name.clone(),
        site_id: state.site_id.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        jobs,
        hub_backup,
    })
}
