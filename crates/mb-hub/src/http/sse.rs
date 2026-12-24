//! `GET /api/v1/events/stream` — Server-Sent Events with resume.
//!
//! The client's `Last-Event-ID` (or `?since=`) is a `seq`. The stream first
//! replays stored events after it, then follows the live bus. If the
//! subscriber falls behind, it re-reads the table, so no event is skipped.

use std::{collections::VecDeque, convert::Infallible, sync::Arc, time::Duration};

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, stream};
use serde::Deserialize;
use tokio::sync::broadcast::{self, error::RecvError};

use super::auth::ApiAuth;
use crate::{
    error::HubResult,
    events::{self, StoredEvent},
    state::AppState,
};

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    since: Option<i64>,
}

struct StreamState {
    state: Arc<AppState>,
    rx: broadcast::Receiver<StoredEvent>,
    backlog: VecDeque<StoredEvent>,
    last: i64,
}

async fn refill(st: &mut StreamState) -> HubResult<()> {
    let since = st.last;
    let batch = st
        .state
        .db
        .call(move |c| Ok(events::list_since(c, since, 500)?))
        .await?;
    st.backlog.extend(batch);
    Ok(())
}

fn to_sse(e: &StoredEvent) -> Event {
    // Unnamed events: browsers deliver them all to `onmessage`; the type is
    // in the JSON body.
    Event::default()
        .id(e.seq.to_string())
        .data(serde_json::to_string(e).unwrap_or_else(|_| "{}".into()))
}

pub async fn stream(
    State(state): State<Arc<AppState>>,
    ApiAuth(_p): ApiAuth,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> HubResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let header_last = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok());
    // Subscribe before reading the backlog so nothing falls in between.
    let rx = state.bus.subscribe();
    let last = match header_last.or(q.since) {
        Some(s) => s,
        // New clients start at "now" rather than replaying history.
        None => state.db.call(|c| Ok(events::max_seq(c)?)).await?,
    };
    let mut st = StreamState {
        state,
        rx,
        backlog: VecDeque::new(),
        last,
    };
    refill(&mut st).await?;

    let s = stream::unfold(st, |mut st| async move {
        loop {
            if let Some(e) = st.backlog.pop_front() {
                if e.seq <= st.last {
                    continue;
                }
                st.last = e.seq;
                return Some((Ok(to_sse(&e)), st));
            }
            match st.rx.recv().await {
                Ok(e) if e.seq > st.last => {
                    if e.seq > st.last + 1 {
                        // A gap: something was committed but not seen yet.
                        if refill(&mut st).await.is_err() {
                            return None;
                        }
                        continue;
                    }
                    st.last = e.seq;
                    return Some((Ok(to_sse(&e)), st));
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => {
                    if refill(&mut st).await.is_err() {
                        return None;
                    }
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
