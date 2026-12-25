//! Release signatures (ADR-013): `SHA256SUMS.sig` is an SSH signature
//! (`ssh-keygen -Y sign`, namespace [`NAMESPACE`]) by the release key. The
//! agent checks the hub's agent files with it before it upgrades itself, so
//! a hub can only hand it a real release.
//!
//! Only what the release key uses is supported: an ed25519 key, the SSHSIG
//! format version 1, SHA-512 or SHA-256 as the message hash.

use base64::Engine as _;
use sha2::{Digest, Sha256, Sha512};

pub const NAMESPACE: &str = "magpiebox-release";

/// The published release key (`packaging/release-signing-key.pub`). A build
/// can name another with `MB_RELEASE_KEY` (a test key, for tests of the
/// upgrade path).
pub fn release_key() -> &'static str {
    match option_env!("MB_RELEASE_KEY") {
        Some(k) if !k.trim().is_empty() => k,
        _ => include_str!("../../../packaging/release-signing-key.pub"),
    }
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    if b.len() < n {
        return Err("the signature is cut short".into());
    }
    let (h, t) = b.split_at(n);
    *b = t;
    Ok(h)
}

fn string<'a>(b: &mut &'a [u8]) -> Result<&'a [u8], String> {
    let n = u32::from_be_bytes(take(b, 4)?.try_into().unwrap_or_default()) as usize;
    take(b, n)
}

fn put(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s);
}

/// The key blob of an `ssh-ed25519 AAAA… [comment]` line.
fn key_blob(line: &str) -> Result<Vec<u8>, String> {
    let mut it = line.split_whitespace();
    if it.next() != Some("ssh-ed25519") {
        return Err("the release key is not an ssh-ed25519 key".into());
    }
    base64::engine::general_purpose::STANDARD
        .decode(it.next().unwrap_or_default())
        .map_err(|_| "the release key is not valid".to_string())
}

/// Check `armored` (the `-----BEGIN SSH SIGNATURE-----` file) over `message`
/// with the public key `key` (`ssh-ed25519 AAAA…`) and `namespace`.
pub fn verify(key: &str, namespace: &str, message: &[u8], armored: &str) -> Result<(), String> {
    let b64: String = armored
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| "the signature is not valid base64".to_string())?;
    let mut b = blob.as_slice();
    if take(&mut b, 6)? != b"SSHSIG" {
        return Err("not an SSH signature".into());
    }
    if take(&mut b, 4)? != 1u32.to_be_bytes() {
        return Err("unknown SSH signature version".into());
    }
    let signer = string(&mut b)?;
    let want = key_blob(key)?;
    if signer != want.as_slice() {
        return Err("signed by another key than the MagpieBox release key".into());
    }
    let ns = string(&mut b)?;
    if ns != namespace.as_bytes() {
        return Err("the signature is for another purpose (namespace)".into());
    }
    let reserved = string(&mut b)?;
    let hash_alg = string(&mut b)?;
    let digest = match hash_alg {
        b"sha512" => Sha512::digest(message).to_vec(),
        b"sha256" => Sha256::digest(message).to_vec(),
        _ => return Err("unsupported hash in the signature".into()),
    };
    let mut sig = string(&mut b)?;
    if string(&mut sig)? != b"ssh-ed25519" {
        return Err("not an ed25519 signature".into());
    }
    let raw = string(&mut sig)?;
    // The public key inside the key blob.
    let mut k = want.as_slice();
    if string(&mut k)? != b"ssh-ed25519" {
        return Err("the release key is not an ssh-ed25519 key".into());
    }
    let public = string(&mut k)?;
    let mut signed = b"SSHSIG".to_vec();
    put(&mut signed, namespace.as_bytes());
    put(&mut signed, reserved);
    put(&mut signed, hash_alg);
    put(&mut signed, &digest);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(&signed, raw)
        .map_err(|_| "the signature does not match".to_string())
}

/// The SHA-256 of `name` in a `SHA256SUMS` file (`<hex>  <name>`).
pub fn checksum_of<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|l| {
        let (h, n) = l.split_once(char::is_whitespace)?;
        (n.trim_start().trim_start_matches('*') == name).then_some(h)
    })
}

/// Compare two MagpieBox versions (`0.9.1`, `0.10.0`, `1.0.0-rc1`): by
/// number, part by part; a pre-release (`-…`) comes before its release.
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |v: &str| {
        let (core, pre) = v
            .trim()
            .trim_start_matches('v')
            .split_once('-')
            .map_or((v.trim().trim_start_matches('v'), None), |(c, p)| {
                (c, Some(p.to_string()))
            });
        let nums: Vec<u64> = core.split('.').map(|x| x.parse().unwrap_or(0)).collect();
        (nums, pre)
    };
    let ((na, pa), (nb, pb)) = (split(a), split(b));
    let len = na.len().max(nb.len());
    for i in 0..len {
        let (x, y) = (
            na.get(i).copied().unwrap_or(0),
            nb.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x.cmp(&y);
        }
    }
    match (pa, pb) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

// ---------------------------------------------------------------- updates

/// The repository releases come from (`owner/name` on GitHub).
pub const REPO: &str = "3rfanabedi/MagpieBox";

/// Where the list of releases is read: GitHub's API for [`REPO`], and
/// nowhere else. Release files come only from this repository's GitHub
/// releases too ([`is_release_download`]).
pub fn list_url(per_page: u32) -> String {
    format!("https://api.github.com/repos/{REPO}/releases?per_page={per_page}")
}

/// The start of every download link MagpieBox accepts: a file of a release
/// of [`REPO`] on GitHub.
pub fn download_prefix() -> String {
    format!("https://github.com/{REPO}/releases/download/")
}

/// True when `url` is a file of one of [`REPO`]'s GitHub releases. A
/// release list that points anywhere else is not trusted for downloads,
/// signed or not.
pub fn is_release_download(url: &str) -> bool {
    let prefix = download_prefix();
    url.strip_prefix(&prefix)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains("..") && !rest.contains('\\'))
}

/// One entry of GitHub's release list (`GET /repos/{repo}/releases`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct GhRelease {
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct GhAsset {
    pub name: String,
    pub browser_download_url: String,
}

/// Marks in a release's notes, one per line (ADR-013 E):
/// `Security: <what>` (the release fixes a security problem) and
/// `Withdrawn: <why>` (do not install it; the banner stops offering it and
/// hubs that run it are told).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    pub security: Option<String>,
    pub withdrawn: Option<String>,
}

pub fn marks(body: &str) -> Marks {
    let mut m = Marks::default();
    for line in body.lines() {
        let l = line.trim().trim_start_matches(['-', '*', '#', '>', ' ']);
        let l = l.replace("**", "");
        let low = l.to_ascii_lowercase();
        let rest = |p: &str| {
            l[p.len()..]
                .trim()
                .trim_start_matches(':')
                .trim()
                .to_string()
        };
        if low.starts_with("security:") && m.security.is_none() {
            m.security = Some(rest("security"));
        } else if low.starts_with("withdrawn:") && m.withdrawn.is_none() {
            m.withdrawn = Some(rest("withdrawn"));
        }
    }
    m
}

/// A release newer than the running version, worth offering.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Offer {
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub published_at: Option<String>,
    /// What the `Security:` line says.
    #[serde(default)]
    pub security: Option<String>,
    /// The release notes (cut).
    #[serde(default)]
    pub notes: String,
    pub sums_url: String,
    pub sig_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assessment {
    /// Newest first; each has signed checksums to check.
    pub offers: Vec<Offer>,
    /// The running version was withdrawn: why.
    pub ours_withdrawn: Option<String>,
}

/// Longest release notes kept for the banner.
pub const NOTES_MAX: usize = 4000;

pub fn assess(releases: &[GhRelease], ours: &str) -> Assessment {
    let mut a = Assessment::default();
    for r in releases.iter().filter(|r| !r.draft && !r.prerelease) {
        let v = r.tag_name.trim_start_matches('v').to_string();
        let m = marks(r.body.as_deref().unwrap_or(""));
        let ord = version_cmp(&v, ours);
        if ord == std::cmp::Ordering::Equal {
            a.ours_withdrawn = m.withdrawn.clone();
        }
        if ord != std::cmp::Ordering::Greater || m.withdrawn.is_some() {
            continue;
        }
        let url_of = |n: &str| {
            r.assets
                .iter()
                .find(|x| x.name == n)
                .map(|x| x.browser_download_url.clone())
        };
        let (Some(sums_url), Some(sig_url)) = (url_of("SHA256SUMS"), url_of("SHA256SUMS.sig"))
        else {
            continue; // never offer an unsigned release
        };
        let mut notes = r.body.clone().unwrap_or_default();
        if notes.len() > NOTES_MAX {
            let mut end = NOTES_MAX;
            while !notes.is_char_boundary(end) {
                end -= 1;
            }
            notes.truncate(end);
            notes.push_str(" …");
        }
        a.offers.push(Offer {
            version: v,
            url: r.html_url.clone(),
            published_at: r.published_at.clone(),
            security: m.security,
            notes,
            sums_url,
            sig_url,
        });
    }
    a.offers.sort_by(|x, y| version_cmp(&y.version, &x.version));
    a
}

#[cfg(test)]
mod tests {
    #[test]
    fn releases_come_from_github_only() {
        assert_eq!(
            super::list_url(20),
            format!(
                "https://api.github.com/repos/{}/releases?per_page=20",
                super::REPO
            )
        );
        let ok = format!(
            "https://github.com/{}/releases/download/v1.2.3/SHA256SUMS",
            super::REPO
        );
        assert!(super::is_release_download(&ok));
        for bad in [
            "http://192.0.2.1:8480/v1.2.3/SHA256SUMS".to_string(),
            "https://github.com/someone-else/MagpieBox/releases/download/v1/SHA256SUMS".into(),
            format!("https://github.com/{}/releases/download/", super::REPO),
            format!(
                "https://github.com/{}/releases/download/../../x",
                super::REPO
            ),
            format!(
                "https://github.com.evil.example/{}/releases/download/v1/x",
                super::REPO
            ),
            format!("http://github.com/{}/releases/download/v1/x", super::REPO),
        ] {
            assert!(!super::is_release_download(&bad), "{bad}");
        }
    }

    fn rel(tag: &str, body: &str, signed: bool) -> GhRelease {
        let mut assets = vec![GhAsset {
            name: "SHA256SUMS".into(),
            browser_download_url: format!("https://x/{tag}/SHA256SUMS"),
        }];
        if signed {
            assets.push(GhAsset {
                name: "SHA256SUMS.sig".into(),
                browser_download_url: format!("https://x/{tag}/SHA256SUMS.sig"),
            });
        }
        GhRelease {
            tag_name: tag.into(),
            body: Some(body.into()),
            html_url: format!("https://x/{tag}"),
            assets,
            ..Default::default()
        }
    }

    #[test]
    fn release_notes_marks() {
        let m = marks("Fixes.\n\n**Security:** a login bypass (F-007)\n- Withdrawn: breaks NFS\n");
        assert_eq!(m.security.as_deref(), Some("a login bypass (F-007)"));
        assert_eq!(m.withdrawn.as_deref(), Some("breaks NFS"));
        assert_eq!(marks("Agents need upgrading: no"), Marks::default());
    }

    #[test]
    fn only_newer_signed_published_releases_are_offered() {
        let mut draft = rel("v0.9.5", "", true);
        draft.draft = true;
        let mut pre = rel("v0.9.4", "", true);
        pre.prerelease = true;
        let list = vec![
            draft,
            pre,
            rel("v0.9.3", "Withdrawn: corrupts the catalog", true),
            rel("v0.9.2", "Security: fixes F-007", true),
            rel("v0.9.1", "", false),
            rel("v0.9.0", "Withdrawn: see 0.9.2", true),
            rel("v0.8.0", "", true),
        ];
        let a = assess(&list, "0.9.0");
        let v: Vec<_> = a.offers.iter().map(|o| o.version.as_str()).collect();
        assert_eq!(v, ["0.9.2"]);
        assert_eq!(a.offers[0].security.as_deref(), Some("fixes F-007"));
        assert_eq!(a.ours_withdrawn.as_deref(), Some("see 0.9.2"));
        assert!(assess(&list, "0.9.2").offers.is_empty());
    }

    #[test]
    fn versions_compare_by_number() {
        use std::cmp::Ordering::*;
        assert_eq!(version_cmp("0.9.1", "0.9.0"), Greater);
        assert_eq!(version_cmp("0.10.0", "0.9.9"), Greater);
        assert_eq!(version_cmp("0.9.0", "0.9.0"), Equal);
        assert_eq!(version_cmp("1.0.0-rc1", "1.0.0"), Less);
        assert_eq!(version_cmp("v0.9", "0.9.0"), Equal);
    }

    use super::*;

    // A throwaway key, made for these tests (its private half was deleted).
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIwJE5qeD6Wn8YLJK1xQ/xGfIdb+ZZUkSaY79SJV489o test";
    const MSG: &[u8] = b"abc123  linux-x86_64/mb-agent\n";
    const SIG: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgjAkTmp4PpafxgskrXFD/EZ8h1v
5llSRJpjv1IlXjz2gAAAARbWFncGllYm94LXJlbGVhc2UAAAAAAAAABnNoYTUxMgAAAFMA
AAALc3NoLWVkMjU1MTkAAABA6Ga8TZnrcAe3HWLEhe696BjGxFXBMvShtFhpXJf5kEMb60
IxIBrff07b8AdbvsdYCvsjtXbP4r1aQwqjQYaZDQ==
-----END SSH SIGNATURE-----
";

    #[test]
    fn a_signature_made_by_ssh_keygen_verifies() {
        verify(KEY, NAMESPACE, MSG, SIG).unwrap();
    }

    #[test]
    fn anything_else_is_refused() {
        // Another message.
        assert!(verify(KEY, NAMESPACE, b"abc124  linux-x86_64/mb-agent\n", SIG).is_err());
        // Another namespace.
        assert!(verify(KEY, "other", MSG, SIG).is_err());
        // Another key.
        let other =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEGJbrNQ1rjvf+j2hjrm6m8hWl1wYjb0c8vIGqHHtQBa x";
        assert!(verify(other, NAMESPACE, MSG, SIG).is_err());
        // Garbage.
        assert!(verify(KEY, NAMESPACE, MSG, "-----BEGIN SSH SIGNATURE-----\nAAAA\n").is_err());
        assert!(verify(KEY, NAMESPACE, MSG, "").is_err());
    }

    #[test]
    fn the_release_key_is_an_ed25519_key() {
        assert!(key_blob(release_key()).is_ok());
    }

    #[test]
    fn checksums_are_found_by_name() {
        let sums = "aa  linux-x86_64/mb-agent\nbb *windows-x86_64/mb-agent.exe\n";
        assert_eq!(checksum_of(sums, "linux-x86_64/mb-agent"), Some("aa"));
        assert_eq!(checksum_of(sums, "windows-x86_64/mb-agent.exe"), Some("bb"));
        assert_eq!(checksum_of(sums, "linux-aarch64/mb-agent"), None);
    }
}
