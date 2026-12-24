//! `/healthz` (unauthenticated) and `/metrics` (Prometheus text format).

use std::{fmt::Write, sync::Arc};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};

use crate::{error::HubError, state::AppState, users};

/// A Prometheus label value: backslash, quote and new line escaped.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Phase 8: copies, recovery, capacity, drills and disk ageing, for
/// dashboards and alerting rules (`packaging/grafana/magpiebox.json`).
async fn assurance_metrics(state: &Arc<AppState>, out: &mut String) {
    let (site, name) = (state.site_id.clone(), state.cfg.site.name.clone());
    let copies = state
        .db
        .call(move |c| crate::assurance::gather(c, &site, &name, None))
        .await
        .unwrap_or_default();
    let mut put = |help: &str, kind: &str, metric: &str, rows: Vec<(String, f64)>| {
        let _ = writeln!(out, "# HELP {metric} {help}\n# TYPE {metric} {kind}");
        for (labels, v) in rows {
            let _ = writeln!(out, "{metric}{{{labels}}} {v}");
        }
    };
    put(
        "Copies of a backup job that count (usable, not damaged, recent enough).",
        "gauge",
        "mb_job_copies",
        copies
            .iter()
            .map(|j| (format!("job=\"{}\"", esc(&j.job)), j.counted as f64))
            .collect(),
    );
    put(
        "1 if a backup job's copy rule is met, 0 if not (jobs with a rule only).",
        "gauge",
        "mb_job_copy_rule_met",
        copies
            .iter()
            .filter(|j| j.rule.is_some())
            .map(|j| {
                let met = j.status == mb_planner::copies::Status::Met;
                (format!("job=\"{}\"", esc(&j.job)), f64::from(u8::from(met)))
            })
            .collect(),
    );
    let mut drills = Vec::new();
    for j in &copies {
        for c in &j.copies {
            if let Some(d) = &c.last_drill {
                drills.push((
                    format!("job=\"{}\",copy=\"{}\"", esc(&j.job), esc(&c.destination)),
                    f64::from(u8::from(d.ok)),
                ));
            }
        }
    }
    put(
        "1 if the last restore drill of a copy passed.",
        "gauge",
        "mb_drill_last_ok",
        drills,
    );
    let Ok(r) = crate::reports::build(state).await else {
        return;
    };
    let now = crate::util::now();
    put(
        "Seconds since the newest snapshot on a usable copy of a backup job.",
        "gauge",
        "mb_job_newest_copy_age_seconds",
        r.recovery
            .iter()
            .filter_map(|x| {
                let t = x.newest.as_deref().and_then(crate::util::parse_rfc3339)?;
                Some((
                    format!("job=\"{}\"", esc(&x.job)),
                    (now - t).as_seconds_f64().max(0.0),
                ))
            })
            .collect(),
    );
    put(
        "1 if a backup job's newest copy is as recent as its schedules promise.",
        "gauge",
        "mb_job_recovery_point_ok",
        r.recovery
            .iter()
            .filter(|x| x.point != mb_planner::reports::PointState::Unscheduled)
            .map(|x| {
                let ok = x.point == mb_planner::reports::PointState::Ok;
                (format!("job=\"{}\"", esc(&x.job)), f64::from(u8::from(ok)))
            })
            .collect(),
    );
    put(
        "Free bytes of a destination, as last measured.",
        "gauge",
        "mb_destination_free_bytes",
        r.capacity
            .iter()
            .filter_map(|c| {
                Some((
                    format!("destination=\"{}\"", esc(&c.name)),
                    c.free_bytes? as f64,
                ))
            })
            .collect(),
    );
    put(
        "Days until a destination is full at its current growth.",
        "gauge",
        "mb_destination_days_left",
        r.capacity
            .iter()
            .filter_map(|c| {
                Some((
                    format!("destination=\"{}\"", esc(&c.name)),
                    c.days_left? as f64,
                ))
            })
            .collect(),
    );
    put(
        "Disk ageing advice: 0 fine, 1 plan a replacement, 2 replace now.",
        "gauge",
        "mb_disk_replace",
        r.disks
            .iter()
            .map(|d| {
                let v = match d.advice {
                    mb_planner::reports::Ageing::Fine => 0.0,
                    mb_planner::reports::Ageing::PlanReplacement { .. } => 1.0,
                    mb_planner::reports::Ageing::ReplaceNow { .. } => 2.0,
                };
                (format!("disk=\"{}\"", esc(&d.name)), v)
            })
            .collect(),
    );
}

pub async fn healthz(State(state): State<Arc<AppState>>) -> Response {
    let vault = state.vault.state().map(|s| s.as_str()).unwrap_or("error");
    let db_ok = state
        .db
        .call(|c| Ok(c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
        .await
        .is_ok();
    let status = if db_ok { "ok" } else { "degraded" };
    let code = if db_ok {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(serde_json::json!({
            "status": status,
            "version": env!("CARGO_PKG_VERSION"),
            "vault": vault,
        })),
    )
        .into_response()
}

pub async fn metrics(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, HubError> {
    if !state.cfg.metrics.public {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|v| v.trim().to_string())
            .ok_or(HubError::Unauthorized)?;
        state
            .db
            .call(move |c| Ok(users::lookup_token(c, &token)?))
            .await?
            .ok_or(HubError::Unauthorized)?;
    }
    let om = crate::monitoring::metrics::wants_openmetrics(
        headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()),
    );
    let snap = crate::monitoring::snapshot::take(&state).await?;
    let mut out = crate::monitoring::metrics::Out::new(om);
    crate::monitoring::metrics::render(&snap, &mut out);
    assurance_metrics(&state, &mut out.text).await;
    let ct = if om {
        crate::monitoring::metrics::OPENMETRICS
    } else {
        crate::monitoring::metrics::PROMETHEUS
    };
    Ok(([(header::CONTENT_TYPE, ct)], out.finish()).into_response())
}
