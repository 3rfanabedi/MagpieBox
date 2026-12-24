//! "Find hubs" (owner's decision 2026-11-02): on demand, try the hub port on
//! every address of this hub's own IPv4 subnets — at most the /24 around
//! this hub's address on each — and list the MagpieBox hubs that answer.
//! It only suggests; pairing is still the admin's step with its code. No
//! background scanning, no extra dependency.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use futures_util::{StreamExt, stream};
use mb_core::auth::Permission;
use serde::{Deserialize, Serialize};

use crate::{
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
};

const CONNECT: Duration = Duration::from_millis(500);
const PARALLEL: usize = 64;

/// What any hub says about itself without credentials (for the scan).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhoAmI {
    pub product: String,
    pub site_id: String,
    pub name: String,
    pub version: String,
}

pub fn whoami(state: &AppState) -> WhoAmI {
    WhoAmI {
        product: "magpiebox".into(),
        site_id: state.site_id.clone(),
        name: state.cfg.site.name.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ScanInput {
    /// The port to try (default: this hub's own).
    pub port: Option<u16>,
    /// Instead of this hub's subnets: one network, at most a /24
    /// (e.g. `192.168.50.0/24` behind a site-to-site tunnel).
    pub network: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub url: String,
    pub site_id: String,
    pub name: String,
    pub version: String,
    /// Already linked (or being paired) with this hub.
    pub known: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResult {
    pub networks: Vec<String>,
    pub tried: usize,
    pub found: Vec<Found>,
}

/// The /24 (or smaller) networks to try: `network` if given, else the one
/// around each of this host's private IPv4 addresses.
pub fn networks(network: Option<&str>) -> HubResult<Vec<(Ipv4Addr, u8)>> {
    if let Some(n) = network {
        let (ip, len) = n
            .trim()
            .split_once('/')
            .ok_or_else(|| HubError::BadRequest("write the network as a.b.c.d/len".into()))?;
        let ip: Ipv4Addr = ip
            .parse()
            .map_err(|_| HubError::BadRequest(format!("{ip:?} is not an IPv4 address")))?;
        let len: u8 = len
            .parse()
            .ok()
            .filter(|l| (24..=32).contains(l))
            .ok_or_else(|| HubError::BadRequest("scan at most a /24 (24 to 32)".into()))?;
        return Ok(vec![(mask(ip, len), len)]);
    }
    let mut out = Vec::new();
    if let Ok(addrs) = nix::ifaddrs::getifaddrs() {
        for a in addrs {
            let (Some(ip), Some(nm)) = (
                a.address.and_then(|s| s.as_sockaddr_in().map(|v| v.ip())),
                a.netmask.and_then(|s| s.as_sockaddr_in().map(|v| v.ip())),
            ) else {
                continue;
            };
            if ip.is_loopback() || !ip.is_private() {
                continue;
            }
            let len = u8::try_from(u32::from(nm).count_ones())
                .unwrap_or(24)
                .max(24);
            let n = (mask(ip, len), len);
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    Ok(out)
}

fn mask(ip: Ipv4Addr, len: u8) -> Ipv4Addr {
    let m = if len == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(len))
    };
    Ipv4Addr::from(u32::from(ip) & m)
}

/// The host addresses of a network (all of a /31 or /32).
fn hosts(net: Ipv4Addr, len: u8) -> Vec<Ipv4Addr> {
    let size = 1u32 << (32 - u32::from(len));
    let base = u32::from(net);
    if size <= 2 {
        return (0..size).map(|i| Ipv4Addr::from(base + i)).collect();
    }
    (1..size - 1).map(|i| Ipv4Addr::from(base + i)).collect()
}

/// Ask `addr` who it is, over HTTPS (any certificate: it is only a
/// suggestion), or HTTP when the configuration allows plain links.
async fn ask(state: &AppState, addr: SocketAddr) -> Option<(String, WhoAmI)> {
    let (client, _) = super::pin::client(None, Duration::from_secs(3)).ok()?;
    let mut schemes = vec!["https"];
    if state.cfg.peers.allow_http {
        schemes.push("http");
    }
    for scheme in schemes {
        let url = format!("{scheme}://{addr}");
        let Ok(r) = client.get(format!("{url}/api/v1/peer/whoami")).send().await else {
            continue;
        };
        if !r.status().is_success() {
            continue;
        }
        if let Ok(w) = serde_json::from_slice::<WhoAmI>(&r.bytes().await.ok()?)
            && w.product == "magpiebox"
        {
            return Some((url, w));
        }
    }
    None
}

pub async fn scan(
    state: &Arc<AppState>,
    caller: &Caller,
    input: ScanInput,
) -> HubResult<ScanResult> {
    caller.require(Permission::ManagePeers)?;
    let nets = networks(input.network.as_deref())?;
    let port = input.port.unwrap_or_else(|| state.cfg.server.listen.port());
    let mine: Vec<IpAddr> = nix::ifaddrs::getifaddrs()
        .map(|a| {
            a.filter_map(|x| {
                x.address
                    .and_then(|s| s.as_sockaddr_in().map(|v| IpAddr::V4(v.ip())))
            })
            .collect()
        })
        .unwrap_or_default();
    let targets: Vec<SocketAddr> = nets
        .iter()
        .flat_map(|(n, l)| hosts(*n, *l))
        .map(|ip| SocketAddr::new(IpAddr::V4(ip), port))
        // Not this hub itself (unless asked for one exact network).
        .filter(|a| input.network.is_some() || !mine.contains(&a.ip()))
        .collect();
    let tried = targets.len();
    let st = state.clone();
    let found: Vec<(String, WhoAmI)> = stream::iter(targets)
        .map(|a| {
            let st = st.clone();
            async move {
                let open = tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(a))
                    .await
                    .is_ok_and(|r| r.is_ok());
                if open { ask(&st, a).await } else { None }
            }
        })
        .buffer_unordered(PARALLEL)
        .filter_map(|x| async move { x })
        .collect()
        .await;
    let known: Vec<String> = state
        .db
        .call(|c| Ok(super::list(c)?.into_iter().map(|p| p.site_id).collect()))
        .await?;
    let mut found: Vec<Found> = found
        .into_iter()
        .filter(|(_, w)| w.site_id != state.site_id)
        .map(|(url, w)| Found {
            known: known.contains(&w.site_id),
            url,
            site_id: w.site_id,
            name: w.name,
            version: w.version,
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(ScanResult {
        networks: nets.iter().map(|(n, l)| format!("{n}/{l}")).collect(),
        tried,
        found,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_are_at_most_a_24() {
        assert_eq!(
            networks(Some("10.0.3.77/24")).unwrap(),
            vec![(Ipv4Addr::new(10, 0, 3, 0), 24)]
        );
        assert!(networks(Some("10.0.0.0/16")).is_err());
        assert!(networks(Some("nonsense")).is_err());
        assert_eq!(hosts(Ipv4Addr::new(10, 0, 0, 0), 24).len(), 254);
        assert_eq!(
            hosts(Ipv4Addr::new(127, 0, 0, 1), 32),
            vec![Ipv4Addr::new(127, 0, 0, 1)]
        );
        assert_eq!(
            mask(Ipv4Addr::new(192, 168, 1, 20), 24),
            Ipv4Addr::new(192, 168, 1, 0)
        );
    }
}
