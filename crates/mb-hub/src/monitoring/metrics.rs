//! The status snapshot as metrics text: Prometheus text 0.0.4, or
//! OpenMetrics 1.0 when the scraper asks for it (`Accept:
//! application/openmetrics-text`). Metric names are stable.

use std::fmt::Write;

use super::snapshot::Snapshot;

pub const PROMETHEUS: &str = "text/plain; version=0.0.4; charset=utf-8";
pub const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// Whether an `Accept` header asks for OpenMetrics.
pub fn wants_openmetrics(accept: Option<&str>) -> bool {
    accept.is_some_and(|a| a.contains("application/openmetrics-text"))
}

/// A label value, escaped for both formats.
pub fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[derive(Debug)]
pub struct Out {
    pub text: String,
    om: bool,
    /// The same metrics as data, for OTLP.
    pub families: Vec<Family>,
}

/// One metric family as data: rows are (labels, value).
#[derive(Debug, Clone)]
pub struct Family {
    pub name: String,
    pub kind: &'static str,
    pub help: String,
    pub rows: Vec<(Vec<(String, String)>, f64)>,
}

/// `a="x",b="y"` back into pairs (values were escaped by `esc`).
fn pairs(labels: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = labels;
    while let Some((k, r)) = rest.split_once("=\"") {
        let mut v = String::new();
        let mut it = r.char_indices();
        let mut end = r.len();
        while let Some((i, c)) = it.next() {
            match c {
                '\\' => {
                    if let Some((_, n)) = it.next() {
                        v.push(if n == 'n' { '\n' } else { n });
                    }
                }
                '"' => {
                    end = i + 1;
                    break;
                }
                c => v.push(c),
            }
        }
        out.push((k.trim_start_matches(',').to_string(), v));
        rest = &r[end..];
    }
    out
}

impl Out {
    pub fn new(openmetrics: bool) -> Out {
        Out {
            text: String::new(),
            om: openmetrics,
            families: Vec::new(),
        }
    }

    /// One metric family. `rows` are (labels without braces, value).
    pub fn family(&mut self, name: &str, kind: &'static str, help: &str, rows: &[(String, f64)]) {
        self.families.push(Family {
            name: name.to_string(),
            kind,
            help: help.to_string(),
            rows: rows.iter().map(|(l, v)| (pairs(l), *v)).collect(),
        });
        // OpenMetrics names a counter family without `_total`, its samples
        // with it; Prometheus text names both with it.
        let (family, sample) = match (kind, self.om) {
            ("counter", true) => (name.to_string(), format!("{name}_total")),
            ("counter", false) => (format!("{name}_total"), format!("{name}_total")),
            _ => (name.to_string(), name.to_string()),
        };
        let _ = writeln!(self.text, "# HELP {family} {help}");
        let _ = writeln!(self.text, "# TYPE {family} {kind}");
        for (labels, v) in rows {
            let v = if v.fract() == 0.0 && v.abs() < 1e15 {
                format!("{}", *v as i64)
            } else {
                format!("{v}")
            };
            if labels.is_empty() {
                let _ = writeln!(self.text, "{sample} {v}");
            } else {
                let _ = writeln!(self.text, "{sample}{{{labels}}} {v}");
            }
        }
    }

    pub fn one(&mut self, name: &str, help: &str, v: f64) {
        self.family(name, "gauge", help, &[(String::new(), v)]);
    }

    pub fn finish(mut self) -> String {
        if self.om {
            self.text.push_str("# EOF\n");
        }
        self.text
    }
}

fn b(v: bool) -> f64 {
    f64::from(u8::from(v))
}

pub fn render(s: &Snapshot, out: &mut Out) {
    out.family(
        "mb_build_info",
        "gauge",
        "MagpieBox hub build.",
        &[(
            format!("version=\"{}\",site=\"{}\"", esc(&s.version), esc(&s.site)),
            1.0,
        )],
    );
    out.one(
        "mb_uptime_seconds",
        "Seconds since the hub started.",
        s.uptime_seconds as f64,
    );
    out.one(
        "mb_vault_unlocked",
        "1 if the vault is unlocked.",
        b(s.vault_unlocked),
    );
    out.one(
        "mb_restic_available",
        "1 if restic is usable.",
        b(s.restic_available),
    );
    out.one(
        "mb_health_status",
        "Hub health as the Overview shows it: 0 healthy, 1 degraded, 2 down.",
        f64::from(s.health),
    );
    out.family(
        "mb_issues",
        "gauge",
        "Open issues by severity.",
        &[
            ("severity=\"error\"".into(), f64::from(s.issues_error)),
            ("severity=\"warning\"".into(), f64::from(s.issues_warning)),
        ],
    );
    out.one(
        "mb_jobs_running",
        "Jobs running or verifying now.",
        f64::from(s.jobs_running),
    );
    out.one(
        "mb_jobs_waiting_for_disk",
        "Backups waiting for their disk to be plugged in.",
        f64::from(s.jobs_waiting_for_disk),
    );
    let outcomes: Vec<(String, f64)> = ["succeeded", "partial", "failed", "missed"]
        .iter()
        .map(|o| {
            (
                format!("outcome=\"{o}\""),
                f64::from(s.jobs_24h.get(*o).copied().unwrap_or(0)),
            )
        })
        .collect();
    out.family(
        "mb_backup_runs_24h",
        "gauge",
        "Backup runs that finished in the last 24 hours, by outcome.",
        &outcomes,
    );
    out.one(
        "mb_plug_requests_open",
        "Open requests to plug a disk in.",
        f64::from(s.plug_requests_open),
    );
    out.one(
        "mb_disks_waiting_decision",
        "Plugged-in USB disks waiting for a decision (new, not allowed, unreadable).",
        f64::from(s.disks_waiting),
    );
    let deliveries: Vec<(String, f64)> = ["pending", "sent", "failed", "gave_up"]
        .iter()
        .map(|st| {
            (
                format!("status=\"{st}\""),
                s.deliveries.get(*st).copied().unwrap_or(0) as f64,
            )
        })
        .collect();
    out.family(
        "mb_notification_deliveries",
        "gauge",
        "Notification deliveries by status.",
        &deliveries,
    );
    out.one(
        "mb_events_seq",
        "Highest event sequence number.",
        s.events_total as f64,
    );
    out.family(
        "mb_events",
        "counter",
        "Events recorded by the hub.",
        &[(String::new(), s.events_total as f64)],
    );
    out.one("mb_users", "Number of users.", s.users as f64);
    out.family(
        "mb_agents",
        "gauge",
        "Enrolled agents by state.",
        &[
            (
                "state=\"online\"".into(),
                f64::from(s.agents_total.saturating_sub(s.agents_offline)),
            ),
            ("state=\"offline\"".into(), f64::from(s.agents_offline)),
        ],
    );
    out.family(
        "mb_peers",
        "gauge",
        "Linked hubs: active, and how many of them cannot be reached.",
        &[
            ("state=\"active\"".into(), f64::from(s.peers_active)),
            ("state=\"stale\"".into(), f64::from(s.peers_stale)),
        ],
    );

    let src = |x: &super::snapshot::SourceStat| format!("source=\"{}\"", esc(&x.name));
    let rows = |f: &dyn Fn(&super::snapshot::SourceStat) -> Option<f64>| -> Vec<(String, f64)> {
        s.sources
            .iter()
            .filter_map(|x| f(x).map(|v| (src(x), v)))
            .collect()
    };
    out.family(
        "mb_source_enabled",
        "gauge",
        "1 if the backup job is enabled.",
        &rows(&|x| Some(b(x.enabled))),
    );
    out.family(
        "mb_source_last_success_timestamp_seconds",
        "gauge",
        "Unix time of the newest succeeded backup of the job.",
        &rows(&|x| x.last_success.map(|t| t as f64)),
    );
    out.family(
        "mb_source_last_run_ok",
        "gauge",
        "1 if the newest run to every destination succeeded, 0 if one did not.",
        &rows(&|x| x.last_ok.map(b)),
    );
    out.family(
        "mb_source_snapshots",
        "gauge",
        "Snapshots of the job in the catalogue.",
        &rows(&|x| Some(x.snapshots as f64)),
    );

    let dst = |x: &super::snapshot::DestinationStat| {
        format!(
            "destination=\"{}\",kind=\"{}\",class=\"{}\"",
            esc(&x.name),
            esc(&x.kind),
            esc(&x.class)
        )
    };
    let drows =
        |f: &dyn Fn(&super::snapshot::DestinationStat) -> Option<f64>| -> Vec<(String, f64)> {
            s.destinations
                .iter()
                .filter_map(|x| f(x).map(|v| (dst(x), v)))
                .collect()
        };
    out.family(
        "mb_destination_available",
        "gauge",
        "1 if the destination can be written now (disk plugged in, storage enabled).",
        &drows(&|x| Some(b(x.available))),
    );
    out.family(
        "mb_destination_health",
        "gauge",
        "Destination health: 0 ok, 1 warning or unknown, 2 failing or quarantined.",
        &drows(&|x| Some(f64::from(x.health_value()))),
    );
    out.family(
        "mb_destination_size_bytes",
        "gauge",
        "Size of the disk or storage, as last measured.",
        &drows(&|x| (x.size_bytes > 0).then_some(x.size_bytes as f64)),
    );
    out.family(
        "mb_destination_free_bytes",
        "gauge",
        "Free space, as last measured (removable disks: at their last mount).",
        &drows(&|x| x.free_bytes.map(|v| v as f64)),
    );
    out.family(
        "mb_destination_oldest_verify_timestamp_seconds",
        "gauge",
        "Unix time of the oldest last verification among the destination's repositories.",
        &drows(&|x| x.oldest_verify.map(|t| t as f64)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_follow_each_format() {
        let mut p = Out::new(false);
        p.family("mb_events", "counter", "h", &[(String::new(), 3.0)]);
        let p = p.finish();
        assert!(
            p.contains("# TYPE mb_events_total counter\nmb_events_total 3\n"),
            "{p}"
        );
        let mut o = Out::new(true);
        o.family("mb_events", "counter", "h", &[(String::new(), 3.0)]);
        o.one("mb_up", "h", 1.5);
        let o = o.finish();
        assert!(
            o.contains("# TYPE mb_events counter\nmb_events_total 3\n"),
            "{o}"
        );
        assert!(o.contains("mb_up 1.5\n") && o.ends_with("# EOF\n"), "{o}");
        assert_eq!(esc("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
        assert!(wants_openmetrics(Some(
            "application/openmetrics-text;version=1.0.0,text/plain;q=0.5"
        )));
        assert!(!wants_openmetrics(Some("text/plain")));
        assert_eq!(
            pairs(&format!("a=\"{}\",b=\"2\"", esc("x\"y,z=\"w"))),
            vec![("a".into(), "x\"y,z=\"w".into()), ("b".into(), "2".into())]
        );
    }
}
