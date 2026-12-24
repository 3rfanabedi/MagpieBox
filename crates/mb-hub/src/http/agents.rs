//! `/api/v1/agents`: list, enrolment tokens, revoke, link test; and the
//! backup-time estimate for a source.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

use super::auth::ApiAuth;
use mb_proto::agent::{LinkReport, PathsSize};

use crate::{
    agents::{self, AgentRow, NewToken},
    backup::{
        estimate::{self, Estimate, FirstRun, PastRun},
        store,
    },
    error::{HubError, HubResult},
    state::AppState,
    util,
};

#[derive(Debug, Serialize)]
pub struct AgentView {
    #[serde(flatten)]
    pub agent: AgentRow,
    /// Polled within the offline limit.
    pub online: bool,
    /// Its version against the hub's, and whether the Upgrade button works.
    pub upgrade: agents::UpgradeStatus,
}

pub async fn api_list(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
) -> HubResult<Json<Vec<AgentView>>> {
    let limit = time::Duration::minutes(state.cfg.agents.offline_minutes as i64);
    let rows = state.db.call(|c| Ok(agents::list(c)?)).await?;
    Ok(Json(
        rows.into_iter()
            .map(|a| AgentView {
                online: a.revoked_at.is_none()
                    && a.last_seen_at
                        .as_deref()
                        .and_then(util::parse_rfc3339)
                        .is_some_and(|t| util::now() - t < limit),
                upgrade: agents::upgrade_status(&state, &a),
                agent: a,
            })
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TokenReq {
    name: String,
    #[serde(default = "default_hours")]
    hours: u32,
}

fn default_hours() -> u32 {
    24
}

pub async fn api_create_token(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(req): Json<TokenReq>,
) -> HubResult<(StatusCode, Json<NewToken>)> {
    Ok((
        StatusCode::CREATED,
        Json(agents::create_token(&state, &p.caller, &req.name, req.hours).await?),
    ))
}

/// `POST /agents/{id}/upgrade` (admin): see [`agents::upgrade`].
pub async fn api_upgrade(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<(StatusCode, Json<mb_proto::agent::JobResult>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(agents::upgrade(&state, &p.caller, &id).await?),
    ))
}

pub async fn api_revoke(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<StatusCode> {
    agents::revoke(&state, &p.caller, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The agent port and the upgrade command (no token needed).
pub async fn api_install(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<agents::Install>> {
    p.caller.require(mb_core::auth::Permission::ManageAgents)?;
    Ok(Json(agents::install(&state, "<TOKEN>")?))
}

#[derive(Debug, Deserialize, Default)]
pub struct ProbeReq {
    /// Also measure this source's paths on the agent.
    #[serde(default)]
    source_id: Option<String>,
}

/// `POST /api/v1/agents/{id}/probe`: a short link test (about 10 s plus
/// the wait for the agent's next poll).
pub async fn api_probe(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    body: Option<Json<ProbeReq>>,
) -> HubResult<Json<LinkReport>> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let paths = match &req.source_id {
        None => Vec::new(),
        Some(sid) => {
            let sid = sid.clone();
            let src = state
                .db
                .call(move |c| Ok(store::source(c, &sid)?))
                .await?
                .ok_or(HubError::NotFound)?;
            if src.agent_id.as_deref() != Some(id.as_str()) {
                return Err(HubError::BadRequest(
                    "that source does not read from this agent".into(),
                ));
            }
            if src.producer.is_some() {
                Vec::new()
            } else {
                src.paths
            }
        }
    };
    let report = agents::probe(&state, &p.caller, &id, paths).await?;
    if let (Some(sid), Some(size)) = (&req.source_id, &report.size) {
        state.agents.set_size(sid, size.clone());
    }
    Ok(Json(report))
}

#[derive(Debug, Deserialize, Default)]
pub struct InventoryQuery {
    #[serde(default)]
    pub refresh: bool,
}

/// `GET /api/v1/agents/{id}/inventory[?refresh=true]`: the virtual
/// machines, containers and file systems on the agent's host (the last
/// list, or a new one from the agent).
pub async fn api_inventory(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<InventoryQuery>,
) -> HubResult<Json<serde_json::Value>> {
    Ok(Json(
        agents::inventory(&state, &p.caller, &id, q.refresh).await?,
    ))
}

/// `GET /api/v1/backup-jobs/{id}/estimate`: how long the next backup should
/// take ([`estimate::estimate`]), from recent runs, else the measured size
/// and link.
pub async fn api_estimate(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    Path(id): Path<String>,
) -> HubResult<Json<Estimate>> {
    let sid = id.clone();
    let (src, runs, agent) = state
        .db
        .call(move |c| {
            let src = store::source(c, &sid)?.ok_or(HubError::NotFound)?;
            let mut st = c.prepare(
                "SELECT started_at, finished_at, result FROM jobs
                  WHERE source_id = ?1 AND kind = 'backup' AND state IN ('succeeded', 'partial')
                    AND started_at IS NOT NULL AND finished_at IS NOT NULL
                  ORDER BY finished_at DESC LIMIT ?2",
            )?;
            let runs: Vec<PastRun> = st
                .query_map(rusqlite::params![sid, estimate::HISTORY as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .filter_map(Result::ok)
                .filter_map(|(a, b, res)| {
                    let secs =
                        (util::parse_rfc3339(&b)? - util::parse_rfc3339(&a)?).as_seconds_f64();
                    let added = res
                        .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
                        .and_then(|v| v["summary"]["data_added"].as_u64())
                        .unwrap_or(0);
                    Some(PastRun {
                        seconds: secs,
                        bytes_added: added,
                    })
                })
                .collect();
            let agent = match &src.agent_id {
                Some(a) => agents::get(c, a)?,
                None => None,
            };
            Ok((src, runs, agent))
        })
        .await?;
    let mut first = FirstRun::default();
    if runs.is_empty() {
        if src.agent_id.is_some() {
            first.up_bytes_per_s = agent.and_then(|a| a.link).map(|l| l.up_bytes_per_s);
            // Measured on request ("Measure size and link"); kept a day.
            if let Some(s) = state
                .agents
                .size(&id, std::time::Duration::from_secs(86_400))
            {
                first.bytes = Some(s.bytes);
                first.complete = s.complete;
            }
        } else if src.storage_id.is_none() && src.producer.is_none() {
            // Walking the tree costs disk reads: once per 10 minutes.
            let size = match state.agents.size(&id, std::time::Duration::from_secs(600)) {
                Some(s) => s,
                None => {
                    let paths: Vec<std::path::PathBuf> = src.paths.iter().map(Into::into).collect();
                    let bytes = tokio::task::spawn_blocking(move || {
                        crate::scheduler::tree_size(&paths, crate::scheduler::SIZE_BUDGET)
                    })
                    .await
                    .map_err(|e| HubError::Internal(e.into()))?;
                    let s = PathsSize {
                        bytes,
                        files: 0,
                        complete: true,
                    };
                    state.agents.set_size(&id, s.clone());
                    s
                }
            };
            first.bytes = Some(size.bytes);
            first.complete = size.complete;
        }
    }
    Ok(Json(estimate::estimate(&runs, first)))
}
