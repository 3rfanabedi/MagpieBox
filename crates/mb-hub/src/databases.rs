//! Database connections (ADR-008): a server or file, how its tools reach
//! it, and the agent that runs them (none: the hub itself). The password,
//! if any, is in the vault and goes to the agent with each task only.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use mb_core::auth::Permission;
use mb_proto::{
    agent::{JobResult, Task},
    db::{Container, DbConn, DbInventory, Engine},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    agents::{self, AgentRow, POLL_WAIT},
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    util,
    vault::Tier,
};

const LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize)]
pub struct DbConnectionRow {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub address: String,
    pub username: String,
    pub os_user: String,
    pub container: Option<Container>,
    pub options: BTreeMap<String, String>,
    pub has_password: bool,
    /// `None`: the hub runs the tools.
    pub agent_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbConnectionInput {
    pub name: String,
    pub engine: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub username: String,
    /// Empty on an update keeps the stored one (see `clear_password`).
    #[serde(default)]
    pub password: String,
    /// Update: remove the stored password (a login without one).
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default)]
    pub os_user: String,
    #[serde(default)]
    pub container: Option<Container>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub agent_id: Option<String>,
}

impl std::fmt::Debug for DbConnectionInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConnectionInput")
            .field("name", &self.name)
            .field("engine", &self.engine)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

fn secret_name(id: &str) -> String {
    format!("database/{id}/password")
}

const COLS: &str = "id, name, engine, address, username, os_user, container, options, \
                    has_password, agent_id, created_at, updated_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DbConnectionRow> {
    let container: Option<String> = r.get(6)?;
    let options: String = r.get(7)?;
    Ok(DbConnectionRow {
        id: r.get(0)?,
        name: r.get(1)?,
        engine: r.get(2)?,
        address: r.get(3)?,
        username: r.get(4)?,
        os_user: r.get(5)?,
        container: container.and_then(|c| serde_json::from_str(&c).ok()),
        options: serde_json::from_str(&options).unwrap_or_default(),
        has_password: r.get(8)?,
        agent_id: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<DbConnectionRow>> {
    let mut st = c.prepare(&format!("SELECT {COLS} FROM db_connections ORDER BY name"))?;
    let rows = st.query_map([], row)?;
    rows.collect()
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<DbConnectionRow>> {
    c.query_row(
        &format!("SELECT {COLS} FROM db_connections WHERE id = ?1"),
        [id],
        row,
    )
    .optional()
}

/// The checked input and the connection the tools get (`password` as
/// given, maybe empty).
fn check(input: &DbConnectionInput) -> HubResult<(DbConnectionInput, DbConn)> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(HubError::BadRequest("name: 1-64 characters".into()));
    }
    let engine = Engine::parse(&input.engine).ok_or_else(|| {
        HubError::BadRequest(format!(
            "engine: one of {}",
            Engine::ALL.map(Engine::as_str).join(", ")
        ))
    })?;
    if input.password.len() > 1024 || input.password.contains('\0') {
        return Err(HubError::BadRequest("password: up to 1024 bytes".into()));
    }
    let i = DbConnectionInput {
        name: name.to_string(),
        engine: engine.as_str().to_string(),
        address: input.address.trim().to_string(),
        username: input.username.trim().to_string(),
        password: input.password.clone(),
        clear_password: input.clear_password,
        os_user: input.os_user.trim().to_string(),
        container: input.container.clone(),
        options: input.options.clone(),
        agent_id: input.agent_id.clone().filter(|a| !a.is_empty()),
    };
    let conn = DbConn {
        engine,
        address: i.address.clone(),
        username: i.username.clone(),
        password: i.password.clone(),
        os_user: i.os_user.clone(),
        container: i.container.clone(),
        options: i.options.clone(),
    };
    mb_db::check(&conn).map_err(HubError::BadRequest)?;
    Ok((i, conn))
}

async fn usable_agent(state: &Arc<AppState>, agent_id: &str) -> HubResult<AgentRow> {
    let aid = agent_id.to_string();
    let a = state
        .db
        .call(move |c| Ok(agents::get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or_else(|| HubError::BadRequest("no such agent".into()))?;
    if a.offline {
        return Err(HubError::Conflict(format!("agent {} is offline", a.name)));
    }
    if state.agents.busy(&a.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; try again when it is done",
            a.name
        )));
    }
    Ok(a)
}

/// Log in and list the databases, on the agent or here.
pub async fn inventory_with(
    state: &Arc<AppState>,
    agent: Option<&AgentRow>,
    conn: DbConn,
) -> HubResult<DbInventory> {
    match agent {
        None => {
            let mut inv = mb_db::inventory(&conn).await;
            inv.problems = inv.problems.into_iter().map(crate::tools::hint).collect();
            Ok(inv)
        }
        Some(a) => match agents::ask(
            state,
            a,
            Task::DbInventory { conn },
            POLL_WAIT + LIMIT,
            "listing the databases",
        )
        .await?
        {
            JobResult::DbInventory(i) => Ok(i),
            JobResult::Failed { message, .. } => Err(HubError::BadRequest(message)),
            _ => Err(HubError::Internal(anyhow::anyhow!(
                "unexpected answer to a database listing"
            ))),
        },
    }
}

/// [`inventory_with`] for a connection being saved: a problem stops it.
async fn try_login(
    state: &Arc<AppState>,
    agent_id: Option<&str>,
    conn: DbConn,
) -> HubResult<DbInventory> {
    let agent = match agent_id {
        Some(a) => Some(usable_agent(state, a).await?),
        None => None,
    };
    let inv = inventory_with(state, agent.as_ref(), conn).await?;
    match inv.problems.first() {
        Some(p) => Err(HubError::BadRequest(p.clone())),
        None => Ok(inv),
    }
}

async fn password(state: &Arc<AppState>, id: &str) -> HubResult<Zeroizing<String>> {
    let name = secret_name(id);
    let v = state
        .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
        .await?;
    match v {
        None => Ok(Zeroizing::new(String::new())),
        Some(v) => String::from_utf8(v.to_vec())
            .map(Zeroizing::new)
            .map_err(|_| HubError::Internal(anyhow::anyhow!("stored secret is not UTF-8"))),
    }
}

/// The connection for a task, and the agent that runs it.
pub async fn conn(state: &Arc<AppState>, id: &str) -> HubResult<(DbConn, Option<String>)> {
    let cid = id.to_string();
    let r = state
        .db
        .call(move |c| Ok(get(c, &cid)?))
        .await?
        .ok_or_else(|| HubError::Conflict("the database connection was removed".into()))?;
    let engine = Engine::parse(&r.engine)
        .ok_or_else(|| HubError::Internal(anyhow::anyhow!("unknown engine {}", r.engine)))?;
    let pw = if r.has_password {
        password(state, &r.id).await?
    } else {
        Zeroizing::new(String::new())
    };
    Ok((
        DbConn {
            engine,
            address: r.address,
            username: r.username,
            password: pw.to_string(),
            os_user: r.os_user,
            container: r.container,
            options: r.options,
        },
        r.agent_id,
    ))
}

fn container_json(c: &Option<Container>) -> Option<String> {
    c.as_ref()
        .map(|c| serde_json::to_string(c).unwrap_or_default())
}

fn options_json(o: &BTreeMap<String, String>) -> String {
    serde_json::to_string(o).unwrap_or_else(|_| "{}".into())
}

pub async fn create(
    state: &Arc<AppState>,
    caller: &Caller,
    input: DbConnectionInput,
) -> HubResult<DbConnectionRow> {
    caller.require(Permission::ManageSources)?;
    let (i, conn) = check(&input)?;
    let inv = try_login(state, i.agent_id.as_deref(), conn).await?;
    let id = util::new_id();
    let has_password = !i.password.is_empty();
    if has_password {
        let (name, pw) = (secret_name(&id), Zeroizing::new(i.password.clone()));
        state
            .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
            .await?;
    }
    let (actor, ip, id2, now) = (
        caller.actor.clone(),
        caller.ip.clone(),
        id.clone(),
        util::now_str(),
    );
    let r = state
        .write(move |tx| {
            if tx
                .conn
                .query_row(
                    "SELECT 1 FROM db_connections WHERE name = ?1",
                    [&i.name],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
            {
                return Err(HubError::Conflict(format!(
                    "a database connection is already called {}",
                    i.name
                )));
            }
            tx.conn.execute(
                &format!(
                    "INSERT INTO db_connections ({COLS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)"
                ),
                params![
                    id2,
                    i.name,
                    i.engine,
                    i.address,
                    i.username,
                    i.os_user,
                    container_json(&i.container),
                    options_json(&i.options),
                    has_password,
                    i.agent_id,
                    now
                ],
            )?;
            tx.audit(
                &actor,
                "database.added",
                Some(&i.name),
                Some(&ip),
                serde_json::json!({
                    "engine": i.engine, "address": i.address, "username": i.username,
                    "agent_id": i.agent_id,
                }),
            )?;
            get(tx.conn, &id2)?.ok_or(HubError::NotFound)
        })
        .await;
    if r.is_err() && has_password {
        let name = secret_name(&id);
        let _ = state
            .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
            .await;
    } else if r.is_ok() {
        remember(&id, inv);
    }
    r
}

/// The result of trying a connection's details without saving them.
#[derive(Debug, Clone, Serialize)]
pub struct Trial {
    pub ok: bool,
    pub message: String,
    /// What the login found (server version, databases).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<DbInventory>,
}

/// `POST /databases/test`: log in with these details and list the
/// databases, saving nothing. `id`: the saved connection being edited (an
/// empty password then means its stored one). Wrong details come back as
/// `ok: false` with what to change.
pub async fn test(
    state: &Arc<AppState>,
    caller: &Caller,
    input: DbConnectionInput,
    id: Option<&str>,
) -> HubResult<Trial> {
    caller.require(Permission::ManageSources)?;
    let r = async {
        let (i, mut conn) = check(&input)?;
        if let Some(id) = id
            && i.password.is_empty()
            && !i.clear_password
        {
            let cid = id.to_string();
            let old = state
                .db
                .call(move |c| Ok(get(c, &cid)?))
                .await?
                .ok_or(HubError::NotFound)?;
            if old.engine != i.engine {
                return Err(HubError::BadRequest(
                    "a connection's engine cannot change".into(),
                ));
            }
            if old.has_password {
                conn.password = password(state, id).await?.to_string();
            }
        }
        try_login(state, i.agent_id.as_deref(), conn).await
    }
    .await;
    match r {
        Ok(inv) => Ok(Trial {
            ok: true,
            message: format!(
                "Signed in to {}; {} database{} found.",
                inv.server_version,
                inv.databases.len(),
                if inv.databases.len() == 1 { "" } else { "s" }
            ),
            inventory: Some(inv),
        }),
        Err(HubError::BadRequest(m) | HubError::Unreachable(m) | HubError::Conflict(m)) => {
            Ok(Trial {
                ok: false,
                message: m,
                inventory: None,
            })
        }
        Err(e) => Err(e),
    }
}

pub async fn update(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: DbConnectionInput,
) -> HubResult<DbConnectionRow> {
    caller.require(Permission::ManageSources)?;
    let (i, mut conn) = check(&input)?;
    let cid = id.to_string();
    let old = state
        .db
        .call(move |c| Ok(get(c, &cid)?))
        .await?
        .ok_or(HubError::NotFound)?;
    if i.engine != old.engine {
        return Err(HubError::BadRequest(
            "a connection's engine cannot change".into(),
        ));
    }
    // The password the login is tried with: new, none, or the stored one.
    let new_password = !i.password.is_empty();
    let has_password = new_password || (old.has_password && !i.clear_password);
    if !new_password && has_password {
        conn.password = password(state, id).await?.to_string();
    }
    let inv = try_login(state, i.agent_id.as_deref(), conn).await?;
    let name = secret_name(id);
    if new_password {
        let pw = Zeroizing::new(i.password.clone());
        state
            .blocking(move |s| s.vault.put_secret(Tier::Data, &name, pw.as_bytes()))
            .await?;
    } else if !has_password && old.has_password {
        state
            .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
            .await?;
    }
    let (actor, ip, id2) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    let r = state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE db_connections SET name = ?2, address = ?3, username = ?4, os_user = ?5,
                 container = ?6, options = ?7, has_password = ?8, agent_id = ?9, updated_at = ?10
                 WHERE id = ?1",
                params![
                    id2,
                    i.name,
                    i.address,
                    i.username,
                    i.os_user,
                    container_json(&i.container),
                    options_json(&i.options),
                    has_password,
                    i.agent_id,
                    util::now_str()
                ],
            )?;
            // Its sources run where the connection's tools run.
            tx.conn.execute(
                "UPDATE sources SET agent_id = ?2
                 WHERE json_extract(producer, '$.connection_id') = ?1",
                params![id2, i.agent_id],
            )?;
            tx.audit(
                &actor,
                "database.changed",
                Some(&i.name),
                Some(&ip),
                serde_json::json!({
                    "address": i.address, "username": i.username, "agent_id": i.agent_id,
                    "password_changed": new_password || (old.has_password && !has_password),
                }),
            )?;
            get(tx.conn, &id2)?.ok_or(HubError::NotFound)
        })
        .await?;
    remember(id, inv);
    Ok(r)
}

/// Sources that back up databases through `id`.
fn users_of(c: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT name FROM sources WHERE json_extract(producer, '$.connection_id') = ?1 ORDER BY name",
    )?;
    let rows = st.query_map([id], |r| r.get(0))?;
    rows.collect()
}

pub async fn delete(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id2) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let h = get(tx.conn, &id2)?.ok_or(HubError::NotFound)?;
            let used = users_of(tx.conn, &id2)?;
            if !used.is_empty() {
                return Err(HubError::Conflict(format!(
                    "sources use this database connection: {}",
                    used.join(", ")
                )));
            }
            tx.conn
                .execute("DELETE FROM db_connections WHERE id = ?1", [&id2])?;
            tx.audit(
                &actor,
                "database.removed",
                Some(&h.name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await?;
    lock().remove(id);
    let name = secret_name(id);
    state
        .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
        .await
}

/// The last listing of each connection, with when it was taken.
static CACHE: LazyLock<Mutex<HashMap<String, (DbInventory, String)>>> =
    LazyLock::new(Mutex::default);

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, (DbInventory, String)>> {
    CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Cache a fresh listing (also one taken by a backup).
pub fn remember(id: &str, inv: DbInventory) {
    lock().insert(id.to_string(), (inv, util::now_str()));
}

/// The connection's databases (cached; `refresh` asks again).
pub async fn inventory(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    refresh: bool,
) -> HubResult<serde_json::Value> {
    caller.require(Permission::Read)?;
    if !refresh && let Some((inv, at)) = lock().get(id).cloned() {
        return Ok(serde_json::json!({ "inventory": inv, "taken_at": at }));
    }
    caller.require(Permission::ManageSources)?;
    let (conn, agent_id) = conn(state, id).await?;
    let agent = match agent_id {
        Some(a) => Some(usable_agent(state, &a).await?),
        None => None,
    };
    let inv = inventory_with(state, agent.as_ref(), conn).await?;
    remember(id, inv.clone());
    let at = lock().get(id).map(|(_, at)| at.clone()).unwrap_or_default();
    Ok(serde_json::json!({ "inventory": inv, "taken_at": at }))
}

/// The engines, for the UI's picker.
pub fn engines() -> serde_json::Value {
    serde_json::Value::Array(
        Engine::ALL
            .into_iter()
            .map(|e| {
                serde_json::json!({
                    "engine": e.as_str(), "label": e.label(), "supported": e.supported(),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(engine: &str) -> DbConnectionInput {
        DbConnectionInput {
            name: " pg1 ".into(),
            engine: engine.into(),
            address: "db1:5432".into(),
            username: "backup".into(),
            password: "pw".into(),
            clear_password: false,
            os_user: String::new(),
            container: None,
            options: BTreeMap::new(),
            agent_id: Some(String::new()),
        }
    }

    #[test]
    fn inputs_are_checked() {
        let (i, c) = check(&input("postgresql")).unwrap();
        assert_eq!(i.name, "pg1");
        assert_eq!(i.agent_id, None, "empty: the hub");
        assert_eq!(c.password, "pw");
        assert!(check(&input("nosql")).is_err());
        assert!(check(&input("oracle")).is_err(), "not available yet");
        let mut bad = input("mysql");
        bad.address = "db1;rm".into();
        assert!(check(&bad).is_err());
        assert!(!format!("{:?}", input("mysql")).contains("pw\""));
    }
}
