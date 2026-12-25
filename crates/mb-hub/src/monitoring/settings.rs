//! What the admin set on the Monitoring page. Stored as one JSON setting;
//! the OTLP headers (they carry tokens) are a vault secret.

use serde::{Deserialize, Serialize};

pub const SETTING: &str = "monitoring";
pub const OTLP_HEADERS_SECRET: &str = "monitoring/otlp-headers";

/// The least serious record an exporter sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MinLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
}

impl MinLevel {
    /// A hub log line passes.
    pub fn passes_log(self, l: tracing::Level) -> bool {
        let rank = match l {
            tracing::Level::ERROR => MinLevel::Error,
            tracing::Level::WARN => MinLevel::Warning,
            tracing::Level::INFO => MinLevel::Info,
            _ => MinLevel::Debug,
        };
        rank >= self
    }
    /// An event (info, warning, critical) passes.
    pub fn passes_event(self, severity: &str) -> bool {
        let rank = match severity {
            "critical" => MinLevel::Error,
            "warning" => MinLevel::Warning,
            _ => MinLevel::Info,
        };
        rank >= self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Otlp {
    pub enabled: bool,
    /// The collector's OTLP/HTTP base, e.g. `http://otel.lan:4318`; the
    /// hub adds `/v1/logs`, `/v1/metrics` and `/v1/traces`.
    pub endpoint: String,
    pub logs: bool,
    pub metrics: bool,
    pub traces: bool,
    /// Hub log lines too, not only events.
    pub hub_logs: bool,
    pub min_level: MinLevel,
    pub interval_seconds: u32,
}

impl Default for Otlp {
    fn default() -> Self {
        Otlp {
            enabled: false,
            endpoint: String::new(),
            logs: true,
            metrics: true,
            traces: true,
            hub_logs: true,
            min_level: MinLevel::Info,
            interval_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    Udp,
    Tcp,
    Tls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Syslog {
    pub enabled: bool,
    pub host: String,
    /// 0: the transport's usual port (514, or 6514 for TLS).
    pub port: u16,
    pub transport: Transport,
    /// local0 … local7, daemon or user.
    pub facility: String,
    /// Hub log lines too, not only events.
    pub hub_logs: bool,
    pub min_level: MinLevel,
    /// For TLS: a CA certificate (PEM) to trust besides the system's.
    pub ca_pem: Option<String>,
}

impl Default for Syslog {
    fn default() -> Self {
        Syslog {
            enabled: false,
            host: String::new(),
            port: 0,
            transport: Transport::Udp,
            facility: "local0".into(),
            hub_logs: true,
            min_level: MinLevel::Info,
            ca_pem: None,
        }
    }
}

impl Syslog {
    pub fn port(&self) -> u16 {
        match (self.port, self.transport) {
            (0, Transport::Tls) => 6514,
            (0, _) => 514,
            (p, _) => p,
        }
    }
    pub fn facility_code(&self) -> u8 {
        match self.facility.as_str() {
            "user" => 1,
            "daemon" => 3,
            f => f
                .strip_prefix("local")
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| *n <= 7)
                .map(|n| 16 + n)
                .unwrap_or(16),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub otlp: Otlp,
    pub syslog: Syslog,
}

fn host_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.:[]".contains(c))
}

impl Settings {
    /// Check and tidy what the admin entered.
    pub fn validate(&mut self) -> Result<(), String> {
        let o = &mut self.otlp;
        o.endpoint = o.endpoint.trim().trim_end_matches('/').to_string();
        if o.enabled || !o.endpoint.is_empty() {
            let rest = o
                .endpoint
                .strip_prefix("https://")
                .or_else(|| o.endpoint.strip_prefix("http://"));
            let host = rest.and_then(|r| r.split('/').next()).unwrap_or("");
            if !host_ok(host) || o.endpoint.len() > 2048 || o.endpoint.contains(char::is_whitespace)
            {
                return Err("the OTLP endpoint must be an http:// or https:// address, e.g. http://otel.lan:4318".into());
            }
            if o.endpoint.ends_with("/v1/logs")
                || o.endpoint.ends_with("/v1/metrics")
                || o.endpoint.ends_with("/v1/traces")
            {
                return Err("give the OTLP endpoint without /v1/… (the hub adds it)".into());
            }
            super::otlp::endpoint_ok(&o.endpoint)?;
        }
        if !(10..=3600).contains(&o.interval_seconds) {
            return Err("send metrics every 10 to 3600 seconds".into());
        }
        if o.enabled && !(o.logs || o.metrics || o.traces) {
            return Err("choose at least one of logs, metrics and traces".into());
        }
        let s = &mut self.syslog;
        s.host = s.host.trim().to_string();
        if (s.enabled || !s.host.is_empty()) && !host_ok(&s.host) {
            return Err("the syslog server must be a host name or address".into());
        }
        let fac_ok = matches!(s.facility.as_str(), "user" | "daemon")
            || s.facility
                .strip_prefix("local")
                .is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7"));
        if !fac_ok {
            return Err("the syslog facility: local0 … local7, daemon or user".into());
        }
        if let Some(p) = &s.ca_pem {
            let p = p.trim();
            if p.is_empty() {
                s.ca_pem = None;
            } else if !p.starts_with("-----BEGIN CERTIFICATE-----") || p.len() > 64 * 1024 {
                return Err("the CA certificate must be PEM (-----BEGIN CERTIFICATE-----)".into());
            } else {
                s.ca_pem = Some(p.to_string());
            }
        }
        Ok(())
    }
}

/// "Name: value" lines: the OTLP headers (e.g. Authorization). Returns
/// them parsed, or why not.
pub fn parse_headers(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (k, v) = line
            .split_once(':')
            .or_else(|| line.split_once('='))
            .ok_or_else(|| {
                format!(
                    "a header line needs a colon: {}",
                    line.chars().take(20).collect::<String>()
                )
            })?;
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty()
            || !k
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
            || v.contains(['\r', '\n'])
        {
            return Err(format!("not a valid header name: {k}"));
        }
        out.push((k.to_string(), v.to_string()));
    }
    if out.len() > 20 {
        return Err("at most 20 headers".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_endpoints_and_headers() {
        assert!(MinLevel::Warning.passes_event("critical"));
        assert!(!MinLevel::Warning.passes_event("info"));
        assert!(MinLevel::Info.passes_log(tracing::Level::WARN));
        assert!(!MinLevel::Error.passes_log(tracing::Level::WARN));
        let mut s = Settings::default();
        s.otlp.enabled = true;
        s.otlp.endpoint = "http://otel.lan:4318/".into();
        s.validate().unwrap();
        assert_eq!(s.otlp.endpoint, "http://otel.lan:4318");
        s.otlp.endpoint = "http://otel.lan:4318/v1/logs".into();
        assert!(s.validate().is_err());
        s.otlp.endpoint = "otel.lan".into();
        assert!(s.validate().is_err());
        // F-011: no query, fragment or credentials in the base address.
        for bad in [
            "http://otel.lan:4318/secret/page?x=",
            "http://otel.lan:4318#x",
            "http://u:p@otel.lan:4318",
        ] {
            s.otlp.endpoint = bad.into();
            assert!(s.validate().is_err(), "{bad}");
        }
        let mut y = Settings::default();
        y.syslog.enabled = true;
        y.syslog.host = "log.lan".into();
        y.syslog.facility = "local9".into();
        assert!(y.validate().is_err());
        y.syslog.facility = "local3".into();
        y.validate().unwrap();
        assert_eq!(y.syslog.facility_code(), 19);
        assert_eq!(y.syslog.port(), 514);
        y.syslog.transport = Transport::Tls;
        assert_eq!(y.syslog.port(), 6514);
        assert_eq!(
            parse_headers("Authorization: Bearer abc\n\nx-api-key=k").unwrap(),
            vec![
                ("Authorization".into(), "Bearer abc".into()),
                ("x-api-key".into(), "k".into())
            ]
        );
        assert!(parse_headers("no colon here").is_err());
    }
}
