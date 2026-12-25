//! `/api/v1/monitoring`: the exporters (OTLP, syslog), the `/metrics`
//! address, and the figures `mbctl snmp-pass` serves to snmpd.

use std::sync::Arc;

use axum::{Json, extract::State};
use mb_core::auth::Permission;
use serde::{Deserialize, Serialize};

use super::auth::ApiAuth;
use crate::{
    error::{HubError, HubResult},
    monitoring::{
        export::{self, Status},
        settings::{self, Settings},
        snapshot::{self, Snapshot},
    },
    state::AppState,
    vault::Tier,
};

#[derive(Debug, Serialize)]
pub struct View {
    pub settings: Settings,
    /// OTLP headers are stored (they are never shown again).
    pub otlp_headers_set: bool,
    pub status: Status,
    /// `/metrics` needs a token (false: anyone who reaches the hub).
    pub metrics_token_required: bool,
    pub snmp_base_oid: &'static str,
}

fn view(state: &AppState) -> HubResult<View> {
    let headers = state
        .db
        .with_sync(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM secrets WHERE name = ?1",
                [settings::OTLP_HEADERS_SECRET],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap_or(0);
    Ok(View {
        settings: export::load(state),
        otlp_headers_set: headers > 0,
        status: export::status(),
        metrics_token_required: !state.cfg.metrics.public,
        snmp_base_oid: mb_notify::snmp::DEFAULT_BASE_OID,
    })
}

pub async fn api_get(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<View>> {
    p.caller.require(Permission::Read)?;
    let mut v = view(&state)?;
    // The endpoint may carry a token in its path (F-008).
    if !p.caller.role.allows(Permission::ManageNotifications)
        && !v.settings.otlp.endpoint.is_empty()
    {
        v.settings.otlp.endpoint = mb_notify::outbound::redact_url(&v.settings.otlp.endpoint);
    }
    Ok(Json(v))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetReq {
    pub settings: Settings,
    /// New OTLP headers ("Name: value" lines); "" removes them; absent
    /// keeps what is stored.
    #[serde(default)]
    pub otlp_headers: Option<String>,
}

pub async fn api_set(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
    Json(mut r): Json<SetReq>,
) -> HubResult<Json<View>> {
    p.caller.require(Permission::ManageNotifications)?;
    r.settings.validate().map_err(HubError::BadRequest)?;
    if let Some(h) = &r.otlp_headers {
        settings::parse_headers(h).map_err(HubError::BadRequest)?;
        if h.trim().is_empty() {
            state
                .vault
                .delete_secret(settings::OTLP_HEADERS_SECRET)
                .map_err(HubError::Internal)?;
        } else {
            state.vault.put_secret(
                Tier::Ops,
                settings::OTLP_HEADERS_SECRET,
                h.trim().as_bytes(),
            )?;
        }
    }
    let json = serde_json::to_string(&r.settings).map_err(|e| HubError::Internal(e.into()))?;
    let (actor, ip) = (p.caller.actor.clone(), p.caller.ip.clone());
    let s = &r.settings;
    let detail = serde_json::json!({
        "otlp": { "enabled": s.otlp.enabled, "endpoint": s.otlp.endpoint,
                  "headers_changed": r.otlp_headers.is_some() },
        "syslog": { "enabled": s.syslog.enabled, "host": s.syslog.host,
                    "transport": s.syslog.transport },
    });
    state
        .write(move |tx| {
            crate::db::set_setting(tx.conn, settings::SETTING, &json)?;
            tx.audit(&actor, "monitoring.set", None, Some(&ip), detail)?;
            Ok(())
        })
        .await?;
    export::kick();
    Ok(Json(view(&state)?))
}

/// The hub's figures as JSON: what `mbctl snmp-pass` turns into SNMP.
pub async fn api_snapshot(
    State(state): State<Arc<AppState>>,
    ApiAuth(p): ApiAuth,
) -> HubResult<Json<Snapshot>> {
    p.caller.require(Permission::Read)?;
    Ok(Json(snapshot::take(&state).await?))
}
