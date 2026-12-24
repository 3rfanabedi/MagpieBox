//! The hub's own log lines, for the exporters (syslog, OTLP logs). A
//! tracing layer copies each record into a broadcast channel; with no
//! exporter listening it costs one atomic load. Never blocks: a slow
//! exporter loses the oldest lines, not the hub's time.

use std::{fmt::Write, sync::OnceLock};

use tokio::sync::broadcast;
use tracing::{Event, Level, Subscriber, field::Field};
use tracing_subscriber::{layer::Context, registry::LookupSpan};

#[derive(Debug, Clone)]
pub struct LogRecord {
    pub time: time::OffsetDateTime,
    pub level: Level,
    pub target: String,
    pub message: String,
    /// The other fields, `key=value`.
    pub fields: Vec<(String, String)>,
}

fn bus() -> &'static broadcast::Sender<LogRecord> {
    static BUS: OnceLock<broadcast::Sender<LogRecord>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(1024).0)
}

pub fn subscribe() -> broadcast::Receiver<LogRecord> {
    bus().subscribe()
}

/// The exporters' own messages are not exported (no loops).
pub const OWN_TARGET: &str = "mb_hub::monitoring";

/// Library targets never exported.
const QUIET: [&str; 6] = ["reqwest", "hyper", "h2", "rustls", "tokio_rustls", "tower"];

#[derive(Debug, Default)]
pub struct Layer;

#[derive(Default)]
struct Visitor {
    message: String,
    fields: Vec<(String, String)>,
}

impl tracing::field::Visit for Visitor {
    fn record_str(&mut self, f: &Field, v: &str) {
        if f.name() == "message" {
            self.message.push_str(v);
        } else {
            self.fields.push((f.name().to_string(), v.to_string()));
        }
    }
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        if f.name() == "message" {
            let _ = write!(self.message, "{v:?}");
        } else {
            self.fields.push((f.name().to_string(), format!("{v:?}")));
        }
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Layer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let tx = bus();
        if tx.receiver_count() == 0 {
            return;
        }
        let meta = event.metadata();
        // Not the exporters' own lines, nor the HTTP and TLS libraries'
        // (at debug level each OTLP post would log, and be posted again).
        let t = meta.target();
        if t.starts_with(OWN_TARGET) || QUIET.iter().any(|q| t.starts_with(q)) {
            return;
        }
        let mut v = Visitor::default();
        event.record(&mut v);
        let _ = tx.send(LogRecord {
            time: time::OffsetDateTime::now_utc(),
            level: *meta.level(),
            target: meta.target().to_string(),
            message: v.message,
            fields: v.fields,
        });
    }
}

/// The record as one line: message, then `key=value` fields.
pub fn line(r: &LogRecord) -> String {
    let mut s = r.message.clone();
    for (k, v) in &r.fields {
        let _ = write!(s, " {k}={v}");
    }
    s
}
