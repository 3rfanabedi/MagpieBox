//! OTLP over HTTP with JSON bodies (the OpenTelemetry protocol's
//! `application/json` encoding): logs, metrics and traces to a collector.
//! No OpenTelemetry SDK: the hub builds the few messages it sends.

use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::metrics::Family;

fn kv(k: &str, v: &str) -> Value {
    json!({ "key": k, "value": { "stringValue": v } })
}

fn nanos(t: time::OffsetDateTime) -> String {
    t.unix_timestamp_nanos().to_string()
}

/// The resource every message carries.
pub fn resource(site: &str, host: &str) -> Value {
    json!({ "attributes": [
        kv("service.name", "magpiebox-hub"),
        kv("service.version", env!("CARGO_PKG_VERSION")),
        kv("service.namespace", "magpiebox"),
        kv("host.name", host),
        kv("magpiebox.site", site),
    ] })
}

/// One log record (an event or a hub log line).
#[derive(Debug, Clone)]
pub struct Log {
    pub time: time::OffsetDateTime,
    /// OTLP severity number: 9 INFO, 13 WARN, 17 ERROR, 5 DEBUG.
    pub severity: u8,
    pub severity_text: &'static str,
    pub body: String,
    pub attributes: Vec<(String, String)>,
}

pub fn event_severity(s: &str) -> (u8, &'static str) {
    match s {
        "critical" => (17, "ERROR"),
        "warning" => (13, "WARN"),
        _ => (9, "INFO"),
    }
}

pub fn log_severity(l: tracing::Level) -> (u8, &'static str) {
    match l {
        tracing::Level::ERROR => (17, "ERROR"),
        tracing::Level::WARN => (13, "WARN"),
        tracing::Level::INFO => (9, "INFO"),
        tracing::Level::DEBUG => (5, "DEBUG"),
        tracing::Level::TRACE => (1, "TRACE"),
    }
}

pub fn logs_body(resource: &Value, logs: &[Log]) -> Value {
    let records: Vec<Value> = logs
        .iter()
        .map(|l| {
            json!({
                "timeUnixNano": nanos(l.time),
                "observedTimeUnixNano": nanos(l.time),
                "severityNumber": l.severity,
                "severityText": l.severity_text,
                "body": { "stringValue": l.body },
                "attributes": l.attributes.iter().map(|(k, v)| kv(k, v)).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "resourceLogs": [{ "resource": resource, "scopeLogs": [{
        "scope": { "name": "magpiebox", "version": env!("CARGO_PKG_VERSION") },
        "logRecords": records,
    }] }] })
}

/// The metric families as OTLP gauges (and a cumulative sum for counters).
pub fn metrics_body(
    resource: &Value,
    families: &[Family],
    now: time::OffsetDateTime,
    start: time::OffsetDateTime,
) -> Value {
    let metrics: Vec<Value> = families
        .iter()
        .filter(|f| !f.rows.is_empty())
        .map(|f| {
            let points: Vec<Value> = f
                .rows
                .iter()
                .map(|(labels, v)| {
                    json!({
                        "attributes": labels.iter().map(|(k, v)| kv(k, v)).collect::<Vec<_>>(),
                        "startTimeUnixNano": nanos(start),
                        "timeUnixNano": nanos(now),
                        "asDouble": v,
                    })
                })
                .collect();
            let unit = if f.name.ends_with("_bytes") {
                "By"
            } else if f.name.ends_with("_seconds") {
                "s"
            } else {
                "1"
            };
            if f.kind == "counter" {
                json!({ "name": format!("{}_total", f.name), "description": f.help, "unit": unit,
                        "sum": { "dataPoints": points, "aggregationTemporality": 2, "isMonotonic": true } })
            } else {
                json!({ "name": f.name, "description": f.help, "unit": unit, "gauge": { "dataPoints": points } })
            }
        })
        .collect();
    json!({ "resourceMetrics": [{ "resource": resource, "scopeMetrics": [{
        "scope": { "name": "magpiebox", "version": env!("CARGO_PKG_VERSION") },
        "metrics": metrics,
    }] }] })
}

/// One finished job as a span.
#[derive(Debug, Clone)]
pub struct Span {
    pub job_id: String,
    pub name: String,
    pub start: time::OffsetDateTime,
    pub end: time::OffsetDateTime,
    pub ok: bool,
    pub message: Option<String>,
    pub attributes: Vec<(String, String)>,
}

/// Trace and span ids from the job id: the same job always gets the
/// same ids, so a resent span is the same span.
pub fn ids(job_id: &str) -> (String, String) {
    let h = Sha256::digest(job_id.as_bytes());
    (hex::encode(&h[..16]), hex::encode(&h[16..24]))
}

pub fn traces_body(resource: &Value, spans: &[Span]) -> Value {
    let spans: Vec<Value> = spans
        .iter()
        .map(|s| {
            let (trace, span) = ids(&s.job_id);
            let mut status = json!({ "code": if s.ok { 1 } else { 2 } });
            if let Some(m) = &s.message {
                status["message"] = json!(m);
            }
            json!({
                "traceId": trace,
                "spanId": span,
                "name": s.name,
                "kind": 1,
                "startTimeUnixNano": nanos(s.start),
                "endTimeUnixNano": nanos(s.end),
                "attributes": s.attributes.iter().map(|(k, v)| kv(k, v)).collect::<Vec<_>>(),
                "status": status,
            })
        })
        .collect();
    json!({ "resourceSpans": [{ "resource": resource, "scopeSpans": [{
        "scope": { "name": "magpiebox", "version": env!("CARGO_PKG_VERSION") },
        "spans": spans,
    }] }] })
}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    endpoint: String,
    headers: Vec<(String, String)>,
}

impl Client {
    pub fn new(endpoint: &str, headers: Vec<(String, String)>) -> Result<Client, String> {
        let endpoint = endpoint.trim_end_matches('/').to_string();
        endpoint_ok(&endpoint)?;
        let http = mb_notify::outbound::client_builder(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Client {
            http,
            endpoint,
            headers,
        })
    }

    /// POST one body to /v1/logs, /v1/metrics or /v1/traces.
    pub async fn post(&self, signal: &str, body: &Value) -> Result<(), String> {
        let url = format!("{}/v1/{signal}", self.endpoint);
        mb_notify::outbound::check_url(&url)?;
        let mut rq = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(body).map_err(|e| e.to_string())?);
        for (k, v) in &self.headers {
            rq = rq.header(k.as_str(), v.as_str());
        }
        let r = rq
            .send()
            .await
            .map_err(|e| format!("{signal}: {}", e.without_url()))?;
        let st = r.status();
        if st.is_success() {
            return Ok(());
        }
        // Only the status: the answer's body is not the hub's to show
        // (viewers read the export status, F-011).
        Err(format!("{signal}: the collector answered {st}"))
    }
}

/// An OTLP endpoint is a base address: no user name or password, query or
/// fragment, which would let it choose the whole path the hub posts to
/// (F-011), and no internal address unless hub.toml allows it.
pub fn endpoint_ok(endpoint: &str) -> Result<(), String> {
    let u = reqwest::Url::parse(endpoint)
        .map_err(|_| "the OTLP endpoint is not a valid address".to_string())?;
    if u.query().is_some() || u.fragment().is_some() || endpoint.contains(['?', '#']) {
        return Err("give the OTLP endpoint without ?… or #…; put a token in a header".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(
            "give the OTLP endpoint without user:password@; put a token in a header".into(),
        );
    }
    mb_notify::outbound::check_url(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_follow_otlp_json() {
        let r = resource("home", "hub1");
        let t = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let l = logs_body(
            &r,
            &[Log {
                time: t,
                severity: 13,
                severity_text: "WARN",
                body: "x".into(),
                attributes: vec![("event.type".into(), "job.partial".into())],
            }],
        );
        let rec = &l["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(rec["timeUnixNano"], "1800000000000000000");
        assert_eq!(rec["severityNumber"], 13);
        assert_eq!(rec["attributes"][0]["value"]["stringValue"], "job.partial");
        let fam = Family {
            name: "mb_events".into(),
            kind: "counter",
            help: "h".into(),
            rows: vec![(vec![], 4.0)],
        };
        let g = Family {
            name: "mb_destination_free_bytes".into(),
            kind: "gauge",
            help: "h".into(),
            rows: vec![(vec![("destination".into(), "nas".into())], 5.0)],
        };
        let m = metrics_body(&r, &[fam, g], t, t);
        let ms = &m["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
        assert_eq!(ms[0]["name"], "mb_events_total");
        assert_eq!(ms[0]["sum"]["isMonotonic"], true);
        assert_eq!(ms[1]["unit"], "By");
        assert_eq!(ms[1]["gauge"]["dataPoints"][0]["asDouble"], 5.0);
        let (tr, sp) = ids("job-1");
        assert_eq!((tr.len(), sp.len()), (32, 16));
        let s = traces_body(
            &r,
            &[Span {
                job_id: "job-1".into(),
                name: "backup".into(),
                start: t,
                end: t,
                ok: false,
                message: Some("disk full".into()),
                attributes: vec![],
            }],
        );
        let sp0 = &s["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(sp0["traceId"], tr);
        assert_eq!(sp0["status"]["code"], 2);
    }
}
