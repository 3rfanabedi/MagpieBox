//! The hub-to-hub protocol (ADR-010): pairing, and what one hub tells a
//! peer about itself. JSON over HTTPS, the peer's TLS key pinned.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The hub-to-hub protocol this build speaks (ADR-013 part D). It goes up
/// only when a change would break a linked hub that does not know it.
pub const LINK_PROTOCOL: u32 = 1;
/// The oldest protocol this build still serves and calls. Kept at most
/// one behind [`LINK_PROTOCOL`], so linked hubs can upgrade one at a time.
pub const MIN_LINK_PROTOCOL: u32 = 1;
/// The header every hub-to-hub request carries with [`LINK_PROTOCOL`];
/// hubs before 0.9.1 send none, which counts as protocol 1.
pub const LINK_HEADER: &str = "magpiebox-link";

/// Whether this build can work with a hub that speaks `theirs` and still
/// accepts `their_min` (0 = not sent, i.e. 1). `Err` says why not, in words
/// for an admin, with `name` and `version` naming the other hub.
pub fn link_fits(theirs: u32, their_min: u32, name: &str, version: &str) -> Result<(), String> {
    let (theirs, their_min) = (theirs.max(1), their_min.max(1));
    if theirs < MIN_LINK_PROTOCOL {
        return Err(format!(
            "{name} runs MagpieBox {version}, too old for this hub; upgrade {name}"
        ));
    }
    if LINK_PROTOCOL < their_min {
        return Err(format!(
            "{name} runs MagpieBox {version}, too new for this hub; upgrade this hub"
        ));
    }
    Ok(())
}

/// The kind of link, chosen when pairing and the same on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// Sites of one backup system: everything visible read-only, all
    /// destinations usable but those excluded.
    Organisation,
    /// Separate organisations: only shared destinations, own backups.
    Partner,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Organisation => "organisation",
            LinkKind::Partner => "partner",
        }
    }
    pub fn parse(s: &str) -> Option<LinkKind> {
        match s {
            "organisation" => Some(LinkKind::Organisation),
            "partner" => Some(LinkKind::Partner),
            _ => None,
        }
    }
}

/// First contact: the hub that pairs introduces itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub site_id: String,
    pub name: String,
    /// How the called hub reaches the caller.
    pub url: String,
    pub kind: LinkKind,
    pub nonce: String,
    /// The caller's own TLS key (`sha256//…`); `None` over plain HTTP.
    pub pin: Option<String>,
    pub time: String,
    pub version: String,
    /// [`LINK_PROTOCOL`] and [`MIN_LINK_PROTOCOL`] of the caller (0: before 0.9.1).
    #[serde(default)]
    pub protocol: u32,
    #[serde(default)]
    pub min_protocol: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloReply {
    pub site_id: String,
    pub name: String,
    pub nonce: String,
    pub time: String,
    pub version: String,
    #[serde(default)]
    pub protocol: u32,
    #[serde(default)]
    pub min_protocol: u32,
}

/// After both admins confirmed the code: the caller hands over the secret
/// the called hub will use to call it, and gets the reverse one back.
#[derive(Clone, Serialize, Deserialize)]
pub struct Claim {
    pub site_id: String,
    /// The caller's nonce from its hello, and the called hub's from the
    /// reply: only the two ends of that exchange know both.
    pub nonce: String,
    pub their_nonce: String,
    pub token: String,
}

impl std::fmt::Debug for Claim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Claim")
            .field("site_id", &self.site_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ClaimReply {
    pub token: String,
}

impl std::fmt::Debug for ClaimReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaimReply { .. }")
    }
}

/// The code both admins compare: it covers both sites, both nonces and
/// both TLS keys, so a hub in the middle would show a different one.
pub fn pairing_code(
    initiator_site: &str,
    responder_site: &str,
    initiator_nonce: &str,
    responder_nonce: &str,
    initiator_pin: Option<&str>,
    responder_pin: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    for part in [
        "magpiebox-pairing-v1",
        initiator_site,
        responder_site,
        initiator_nonce,
        responder_nonce,
        initiator_pin.unwrap_or("-"),
        responder_pin.unwrap_or("-"),
    ] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    let d = h.finalize();
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000;
    format!("{:03}-{:03}", n / 1000, n % 1000)
}

/// A destination as a peer sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDestination {
    pub id: String,
    pub name: String,
    /// `removable` or `online`.
    pub class: String,
    pub kind: String,
    pub state: String,
    pub health: String,
    pub size_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub last_plugged_at: Option<String>,
    /// The peer may send backups here.
    pub usable: bool,
    /// Space the peer may use here, if limited.
    pub quota_bytes: Option<u64>,
    /// When the peer may use it ("HH:MM-HH:MM", the owner's time zone).
    pub hours: Option<String>,
}

/// What a hub tells a peer about itself, according to the link.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Inventory {
    pub site_id: String,
    pub name: String,
    pub version: String,
    /// The sender's [`LINK_PROTOCOL`] and [`MIN_LINK_PROTOCOL`] (0: before
    /// 0.9.1). These and the three fields above must keep their names and
    /// meaning in every later protocol: a hub reads them first to decide
    /// whether it understands the rest.
    #[serde(default)]
    pub protocol: u32,
    #[serde(default)]
    pub min_protocol: u32,
    pub time: String,
    /// The link as the owner sees it: `organisation` or `partner`, and
    /// what the peer may do there.
    pub kind: String,
    pub level: String,
    pub allow_destructive: bool,
    pub vault: String,
    pub backups_available: bool,
    pub destinations: Vec<RemoteDestination>,
    /// Organisation links only (empty on partner links): the owner's
    /// backup jobs, schedules, recent runs and snapshots, as its own API
    /// returns them.
    #[serde(default)]
    pub jobs: Vec<serde_json::Value>,
    #[serde(default)]
    pub schedules: Vec<serde_json::Value>,
    #[serde(default)]
    pub runs: Vec<serde_json::Value>,
    #[serde(default)]
    pub snapshots: Vec<serde_json::Value>,
    /// The owner's newest event `seq` (for catch-up).
    pub last_event_seq: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_fit() {
        // A hub before 0.9.1 sends nothing: protocol 1.
        assert!(link_fits(0, 0, "B", "0.9.0").is_ok());
        assert!(link_fits(LINK_PROTOCOL, MIN_LINK_PROTOCOL, "B", "x").is_ok());
        // One newer that still accepts ours.
        assert!(link_fits(LINK_PROTOCOL + 1, LINK_PROTOCOL, "B", "x").is_ok());
        let new = link_fits(LINK_PROTOCOL + 2, LINK_PROTOCOL + 1, "B", "2.0").unwrap_err();
        assert!(new.contains("upgrade this hub"), "{new}");
        if MIN_LINK_PROTOCOL > 1 {
            let old = link_fits(MIN_LINK_PROTOCOL - 1, 0, "B", "0.1").unwrap_err();
            assert!(old.contains("upgrade B"), "{old}");
        }
    }

    #[test]
    fn the_code_depends_on_every_part() {
        let c = pairing_code("a", "b", "n1", "n2", Some("p1"), Some("p2"));
        assert_eq!(c.len(), 7);
        assert_eq!(
            c,
            pairing_code("a", "b", "n1", "n2", Some("p1"), Some("p2"))
        );
        assert_ne!(
            c,
            pairing_code("a", "b", "n1", "n2", Some("p1"), Some("px"))
        );
        assert_ne!(
            c,
            pairing_code("b", "a", "n1", "n2", Some("p1"), Some("p2"))
        );
        assert_ne!(c, pairing_code("a", "b", "n1", "n2", None, Some("p2")));
    }
}
