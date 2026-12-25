//! The site's name: what people call this hub. It is shown in the UI,
//! notifications, disk labels, the Recovery Kit and to linked hubs.
//!
//! `[site] name` in hub.toml is only the starting value; once an admin
//! names the site (at setup or in Settings) the name is kept in the
//! catalog and wins. The hub's TLS certificates keep the name they were
//! made with: renaming changes no certificate or link.

use std::sync::Arc;

use mb_core::auth::Permission;

use crate::{
    db,
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
};

pub const SETTING: &str = "site_name";
pub const MAX_CHARS: usize = 64;

/// The name as stored: trimmed, 1 to 64 characters, no control characters.
pub fn clean(name: &str) -> HubResult<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(HubError::BadRequest("give the site a name".into()));
    }
    if n.chars().count() > MAX_CHARS {
        return Err(HubError::BadRequest(format!(
            "the site name is {MAX_CHARS} characters at most"
        )));
    }
    if n.chars().any(char::is_control) {
        return Err(HubError::BadRequest(
            "the site name cannot hold control characters".into(),
        ));
    }
    Ok(n.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The name to start with: the catalog's, else hub.toml's.
pub fn load(conn: &rusqlite::Connection, configured: &str) -> rusqlite::Result<String> {
    Ok(db::get_setting(conn, SETTING)?
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| configured.trim().to_string()))
}

/// Rename the site (admin; audited).
pub async fn rename(state: &Arc<AppState>, caller: &Caller, name: &str) -> HubResult<String> {
    caller.require(Permission::ManageVault)?;
    let name = clean(name)?;
    let old = state.site_name();
    if old == name {
        return Ok(name);
    }
    set(state, &caller.actor, Some(&caller.ip), &old, &name).await?;
    Ok(name)
}

/// Store the name and use it from now on.
pub(crate) async fn set(
    state: &Arc<AppState>,
    actor: &crate::audit::Actor,
    ip: Option<&str>,
    old: &str,
    name: &str,
) -> HubResult<()> {
    let (actor, ip, old2, name2) = (
        actor.clone(),
        ip.map(str::to_string),
        old.to_string(),
        name.to_string(),
    );
    state
        .write(move |tx| {
            db::set_setting(tx.conn, SETTING, &name2)?;
            tx.audit(
                &actor,
                "site.renamed",
                Some(&name2),
                ip.as_deref(),
                serde_json::json!({ "from": old2, "to": name2 }),
            )?;
            Ok(())
        })
        .await?;
    *state.site_name.write().unwrap_or_else(|e| e.into_inner()) = name.to_string();
    // Linked hubs learn the new name at their next sync.
    state.peers_kick.notify_one();
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_are_tidied_and_bounded() {
        assert_eq!(super::clean("  Head  office ").unwrap(), "Head office");
        assert_eq!(super::clean("Zürich – Büro").unwrap(), "Zürich – Büro");
        assert!(super::clean("   ").is_err());
        assert!(super::clean("a\u{7}b").is_err());
        assert!(super::clean(&"x".repeat(65)).is_err());
        assert!(super::clean(&"é".repeat(64)).is_ok());
    }
}
