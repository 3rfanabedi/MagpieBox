//! Append-only audit log (plan B.10). Written in the same transaction as the
//! change it describes, so an audited change and its entry commit together.

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::util;

/// Who performed an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    User {
        username: String,
    },
    Token {
        name: String,
        username: String,
    },
    System,
    Anonymous,
    /// A user of a linked hub, acting through the link (ADR-010).
    Peer {
        site: String,
        username: String,
    },
}

impl Actor {
    pub fn name(&self) -> String {
        match self {
            Actor::User { username } => username.clone(),
            Actor::Token { name, username } => format!("{username} (token {name})"),
            Actor::System => "system".into(),
            Actor::Anonymous => "anonymous".into(),
            Actor::Peer { site, username } => format!("{username} at {site} (linked hub)"),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Actor::User { .. } => "user",
            Actor::Token { .. } => "token",
            Actor::System => "system",
            Actor::Anonymous => "anonymous",
            Actor::Peer { .. } => "peer",
        }
    }
}

pub fn record(
    c: &Connection,
    actor: &Actor,
    action: &str,
    target: Option<&str>,
    source: Option<&str>,
    details: serde_json::Value,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO audit_log (at, actor, actor_kind, action, target, source, details)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            util::now_str(),
            actor.name(),
            actor.kind(),
            action,
            target,
            source,
            details.to_string()
        ],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: String,
    pub actor: String,
    pub actor_kind: String,
    pub action: String,
    pub target: Option<String>,
    pub source: Option<String>,
    pub details: serde_json::Value,
}

/// Newest first. `before` pages backwards by id.
pub fn list(c: &Connection, limit: u32, before: Option<i64>) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut stmt = c.prepare(
        "SELECT id, at, actor, actor_kind, action, target, source, details FROM audit_log
         WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![before.unwrap_or(i64::MAX), limit], |r| {
        let details: String = r.get(7)?;
        Ok(AuditEntry {
            id: r.get(0)?,
            at: r.get(1)?,
            actor: r.get(2)?,
            actor_kind: r.get(3)?,
            action: r.get(4)?,
            target: r.get(5)?,
            source: r.get(6)?,
            details: serde_json::from_str(&details).unwrap_or(serde_json::Value::Null),
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn record_and_list_newest_first() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let a = Actor::User {
                username: "alice".into(),
            };
            record(
                c,
                &a,
                "user.login",
                None,
                Some("10.0.0.1"),
                serde_json::json!({}),
            )?;
            record(
                c,
                &Actor::System,
                "vault.unlocked",
                Some("vault"),
                None,
                serde_json::json!({"mode": "auto"}),
            )?;
            let all = list(c, 10, None)?;
            assert_eq!(all.len(), 2);
            assert_eq!(all[0].action, "vault.unlocked");
            assert_eq!(all[0].details["mode"], "auto");
            assert_eq!(all[1].actor, "alice");
            assert_eq!(all[1].source.as_deref(), Some("10.0.0.1"));
            let older = list(c, 10, Some(all[0].id))?;
            assert_eq!(older.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
