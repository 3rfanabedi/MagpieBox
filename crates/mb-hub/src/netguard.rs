//! Limits for accepted connections, shared by the web port and the agent
//! port (F-014). Slow or silent connections from one address used to hold
//! every open file the hub had: the accept loop then spun on EMFILE and the
//! admin API stopped answering.
//!
//! - At most [`MAX_TOTAL`] connections at once, [`MAX_PER_ADDRESS`] from one
//!   address (trusted reverse proxies are exempt from the second).
//! - A connection must finish its TLS handshake and send its first request
//!   within [`FIRST_REQUEST`]; later request headers within [`HEADER_READ`].
//! - Accept errors back off instead of retrying at once, and their warning
//!   is written at most every ten seconds.

use std::{
    collections::HashMap,
    future::Future,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use hyper_util::rt::{TokioExecutor, TokioTimer};
use tokio::sync::Notify;

pub const MAX_TOTAL: usize = 2048;
pub const MAX_PER_ADDRESS: usize = 256;
pub const FIRST_REQUEST: Duration = Duration::from_secs(15);
pub const HEADER_READ: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct ConnLimits {
    max_total: usize,
    max_per_address: usize,
    open: Mutex<(usize, HashMap<IpAddr, usize>)>,
}

/// One admitted connection; dropping it frees its place.
#[derive(Debug)]
pub struct Ticket {
    limits: Arc<ConnLimits>,
    ip: Option<IpAddr>,
}

impl ConnLimits {
    pub fn new(max_total: usize, max_per_address: usize) -> Arc<Self> {
        Arc::new(ConnLimits {
            max_total,
            max_per_address,
            open: Mutex::new((0, HashMap::new())),
        })
    }

    /// A place for a connection from `ip`, or `None` when the hub or that
    /// address is full. `exempt` addresses (trusted proxies) count only
    /// towards the total.
    pub fn admit(self: &Arc<Self>, ip: IpAddr, exempt: bool) -> Option<Ticket> {
        let ip = ip.to_canonical();
        let mut g = self.open.lock().ok()?;
        let (total, per) = &mut *g;
        if *total >= self.max_total {
            return None;
        }
        if !exempt {
            let n = per.entry(ip).or_default();
            if *n >= self.max_per_address {
                return None;
            }
            *n += 1;
        }
        *total += 1;
        Some(Ticket {
            limits: self.clone(),
            ip: (!exempt).then_some(ip),
        })
    }

    pub fn open(&self) -> usize {
        self.open.lock().map(|g| g.0).unwrap_or(0)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let Ok(mut g) = self.limits.open.lock() else {
            return;
        };
        let (total, per) = &mut *g;
        *total = total.saturating_sub(1);
        if let Some(ip) = self.ip
            && let Some(n) = per.get_mut(&ip)
        {
            *n -= 1;
            if *n == 0 {
                per.remove(&ip);
            }
        }
    }
}

/// The connection builder both ports use: header-read timeout on HTTP/1.
pub fn builder() -> hyper_util::server::conn::auto::Builder<TokioExecutor> {
    let mut b = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    b.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ);
    b.http2().timer(TokioTimer::new());
    b
}

/// Run `work` (handshake and serving) but give up if no request has
/// arrived (`first` notified by the service) within [`FIRST_REQUEST`].
pub async fn until_first_request<T>(
    first: Arc<Notify>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::pin!(work);
    tokio::select! {
        r = &mut work => return Some(r),
        r = tokio::time::timeout(FIRST_REQUEST, first.notified()) => {
            if r.is_err() {
                return None;
            }
        }
    }
    Some(work.await)
}

/// Accept-error handling: wait before the next try (out of files or memory
/// will not clear in a microsecond) and keep the log readable.
#[derive(Debug, Default)]
pub struct AcceptErrors {
    last_warned: Option<Instant>,
    suppressed: u64,
}

impl AcceptErrors {
    pub async fn failed(&mut self, port: &str, e: &std::io::Error) {
        let now = Instant::now();
        if self
            .last_warned
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(10))
        {
            tracing::warn!(port, error = %e, repeated = self.suppressed, "accept failed");
            self.last_warned = Some(now);
            self.suppressed = 0;
        } else {
            self.suppressed += 1;
        }
        let pause = match e.raw_os_error() {
            // EMFILE, ENFILE, ENOBUFS, ENOMEM
            Some(24 | 23 | 105 | 12) => Duration::from_millis(250),
            _ => Duration::from_millis(10),
        };
        tokio::time::sleep(pause).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_per_address_and_total_and_frees_on_drop() {
        let l = ConnLimits::new(4, 2);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let t1 = l.admit(a, false).unwrap();
        let _t2 = l.admit(a, false).unwrap();
        assert!(l.admit(a, false).is_none(), "per address");
        // The same address written as IPv4-mapped IPv6 counts as one.
        assert!(l.admit("::ffff:10.0.0.1".parse().unwrap(), false).is_none());
        let _t3 = l.admit(b, false).unwrap();
        let _p = l.admit(a, true).unwrap();
        assert!(l.admit(b, false).is_none(), "total");
        drop(t1);
        let _t4 = l.admit(a, false).unwrap();
        assert_eq!(l.open(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_connection_is_dropped() {
        let first = Arc::new(Notify::new());
        let r = until_first_request(first, std::future::pending::<()>()).await;
        assert!(r.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn connection_with_a_request_runs_to_the_end() {
        let first = Arc::new(Notify::new());
        first.notify_one();
        let r = until_first_request(first, async {
            tokio::time::sleep(Duration::from_secs(600)).await;
            7
        })
        .await;
        assert_eq!(r, Some(7));
    }
}
