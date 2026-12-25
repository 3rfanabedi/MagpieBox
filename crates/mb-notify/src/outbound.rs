//! Rules for every HTTP call the hub makes to an address someone typed in
//! (webhooks, push and chat services, the OTLP collector, the heartbeat
//! monitor), finding F-011:
//!
//! - redirects are never followed: a receiver cannot send the hub on to
//!   another address;
//! - loopback, link-local (which holds cloud metadata services) and
//!   unspecified addresses are refused, whether written in the URL or
//!   found through DNS. Addresses on the local network stay allowed: that
//!   is where a home lab's ntfy, n8n or collector lives.
//!
//! Loopback and link-local can be allowed again only on the hub machine
//! itself (`[security] allow_internal_targets = true` in hub.toml),
//! not from the web UI.

use std::{
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

static ALLOW_INTERNAL: AtomicBool = AtomicBool::new(false);

/// Set once at start-up from the hub's configuration.
pub fn allow_internal_targets(allow: bool) {
    ALLOW_INTERNAL.store(allow, Ordering::Relaxed);
}

fn allowed_internal() -> bool {
    ALLOW_INTERNAL.load(Ordering::Relaxed)
}

/// True for addresses the hub will not call unless allowed in hub.toml.
pub fn is_internal(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                // fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                // AWS's IPv6 metadata address
                || v6 == std::net::Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)
        }
    }
}

fn refused(ip: IpAddr) -> bool {
    !allowed_internal() && is_internal(ip)
}

/// Check a URL before calling it: http(s) only, and no literal internal
/// address (those never reach the DNS resolver below).
pub fn check_url(url: &str) -> Result<(), String> {
    let u = reqwest::Url::parse(url).map_err(|_| "the address is not a valid URL".to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("the address must start with http:// or https://".into());
    }
    let host = u
        .host_str()
        .ok_or_else(|| "the address has no host".to_string())?;
    let Ok(ip) = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    else {
        return Ok(());
    };
    if refused(ip) {
        return Err(internal_message());
    }
    Ok(())
}

fn internal_message() -> String {
    "the address points at this machine or a link-local address; \
     allow that in hub.toml ([security] allow_internal_targets) if it is intended"
        .into()
}

/// A resolver that drops internal addresses from DNS answers.
#[derive(Debug, Clone, Copy, Default)]
pub struct GuardedResolver;

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let kept: Vec<SocketAddr> =
                found.iter().copied().filter(|a| !refused(a.ip())).collect();
            if kept.is_empty() && !found.is_empty() {
                return Err(internal_message().into());
            }
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

/// The client builder for calls to typed-in addresses.
pub fn client_builder(timeout: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(GuardedResolver)
        .user_agent(concat!("MagpieBox/", env!("CARGO_PKG_VERSION")))
}

/// A URL with its user name, password, query and fragment removed, for
/// error texts and for people who may only read (F-008).
pub fn redact_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => match u.host_str() {
            Some(h) => {
                let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
                format!("{}://{h}{port}/…", u.scheme())
            }
            None => "(hidden)".into(),
        },
        Err(_) => "(hidden)".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_addresses() {
        for a in [
            "127.0.0.1",
            "127.8.9.1",
            "169.254.169.254",
            "0.0.0.0",
            "::1",
            "::ffff:127.0.0.1",
            "fe80::1",
            "fd00:ec2::254",
            "::",
        ] {
            assert!(is_internal(a.parse().unwrap()), "{a}");
        }
        for a in [
            "192.168.1.5",
            "10.0.0.1",
            "100.64.0.1",
            "8.8.8.8",
            "fd12::1",
            "2001:db8::1",
        ] {
            assert!(!is_internal(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn urls() {
        assert!(check_url("https://ntfy.example.org/topic").is_ok());
        assert!(check_url("http://192.168.1.20:8080/hook").is_ok());
        assert!(check_url("ftp://example.org/").is_err());
        assert!(check_url("not a url").is_err());
        // The global switch is off by default in this test binary.
        if !allowed_internal() {
            assert!(check_url("http://127.0.0.1:4318").is_err());
            assert!(check_url("http://[::1]/x").is_err());
            assert!(check_url("http://169.254.169.254/latest").is_err());
        }
    }

    #[test]
    fn redaction_keeps_only_scheme_host_port() {
        assert_eq!(
            redact_url("https://user:pw@hooks.example.org:8443/T0/B1/sec?k=v#f"),
            "https://hooks.example.org:8443/…"
        );
        assert_eq!(redact_url("nonsense"), "(hidden)");
    }
}
