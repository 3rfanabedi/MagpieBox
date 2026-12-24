//! Event outbox and in-process bus (plan B.5 `events`, B.11 event stream).
//!
//! Events are inserted inside the same transaction as the change that caused
//! them. After commit, the caller publishes the stored row on the bus, which
//! feeds SSE subscribers and wakes the notification dispatcher. The table is
//! the source of truth: subscribers that lag or reconnect re-read it by `seq`.

use mb_core::events::{EventType, Severity};
use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::sync::{Notify, broadcast};

use crate::util;

#[derive(Debug, Clone, Serialize)]
pub struct StoredEvent {
    pub seq: i64,
    #[serde(rename = "type")]
    pub event_type: String,
    pub severity: String,
    pub site_id: String,
    pub title: String,
    pub body: String,
    pub payload: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewEvent {
    pub event_type: String,
    pub severity: Severity,
    pub title: String,
    pub body: String,
    pub payload: serde_json::Value,
}

impl NewEvent {
    pub fn new(t: EventType, title: impl Into<String>, body: impl Into<String>) -> Self {
        NewEvent {
            event_type: t.as_str().to_string(),
            severity: t.default_severity(),
            title: title.into(),
            body: body.into(),
            payload: serde_json::json!({}),
        }
    }

    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    pub fn with_payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }
}

pub fn insert(c: &Connection, site_id: &str, ev: &NewEvent) -> rusqlite::Result<StoredEvent> {
    let created_at = util::now_str();
    c.execute(
        "INSERT INTO events (type, severity, site_id, title, body, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            ev.event_type,
            ev.severity.as_str(),
            site_id,
            ev.title,
            ev.body,
            ev.payload.to_string(),
            created_at
        ],
    )?;
    Ok(StoredEvent {
        seq: c.last_insert_rowid(),
        event_type: ev.event_type.clone(),
        severity: ev.severity.as_str().to_string(),
        site_id: site_id.to_string(),
        title: ev.title.clone(),
        body: ev.body.clone(),
        payload: ev.payload.clone(),
        created_at,
    })
}

fn row_to_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEvent> {
    let payload: String = r.get(6)?;
    Ok(StoredEvent {
        seq: r.get(0)?,
        event_type: r.get(1)?,
        severity: r.get(2)?,
        site_id: r.get(3)?,
        title: r.get(4)?,
        body: r.get(5)?,
        payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
        created_at: r.get(7)?,
    })
}

const COLUMNS: &str = "seq, type, severity, site_id, title, body, payload, created_at";

/// Events with `seq > since`, oldest first.
pub fn list_since(c: &Connection, since: i64, limit: u32) -> rusqlite::Result<Vec<StoredEvent>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLUMNS} FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![since, limit], row_to_event)?;
    rows.collect()
}

/// The newest `limit` events, newest first.
pub fn latest(c: &Connection, limit: u32) -> rusqlite::Result<Vec<StoredEvent>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLUMNS} FROM events ORDER BY seq DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map(params![limit], row_to_event)?;
    rows.collect()
}

pub fn max_seq(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
}

#[derive(Debug)]
pub struct EventBus {
    tx: broadcast::Sender<StoredEvent>,
    /// Wakes the notification dispatcher.
    pub dispatcher: Notify,
}

impl Default for EventBus {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(256);
        EventBus {
            tx,
            dispatcher: Notify::new(),
        }
    }
}

impl EventBus {
    pub fn publish(&self, ev: StoredEvent) {
        // No subscribers is fine; the table still has the event.
        let _ = self.tx.send(ev);
        self.dispatcher.notify_one();
    }

    pub fn subscribe(&self) -> broadcast::Receiver<StoredEvent> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn insert_list_and_seq_are_monotonic() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let a = insert(c, "site", &NewEvent::new(EventType::SystemTest, "a", "x"))?;
            let b = insert(c, "site", &NewEvent::new(EventType::SystemError, "b", "y"))?;
            assert!(b.seq > a.seq);
            assert_eq!(b.severity, "critical");
            let since = list_since(c, a.seq, 10)?;
            assert_eq!(since.len(), 1);
            assert_eq!(since[0].title, "b");
            assert_eq!(latest(c, 1)?[0].seq, b.seq);
            assert_eq!(max_seq(c)?, b.seq);
            Ok(())
        })
        .unwrap();
    }

    #[tokio::test]
    async fn bus_delivers_to_subscribers() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        bus.publish(StoredEvent {
            seq: 1,
            event_type: "system.test".into(),
            severity: "info".into(),
            site_id: "s".into(),
            title: "t".into(),
            body: "b".into(),
            payload: serde_json::json!({}),
            created_at: "now".into(),
        });
        assert_eq!(rx.recv().await.unwrap().seq, 1);
    }
}
