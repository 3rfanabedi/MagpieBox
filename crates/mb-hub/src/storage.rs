//! Storage connections (ADR-005, Phase 4b): network and cloud storage that
//! holds backups (a destination) or is backed up (a source).
//!
//! A connection is a `destinations` row of class `online`. Its non-secret
//! settings are a [`Spec`] (JSON in `destinations.settings`); its one secret
//! (password, key, token or rclone config) is a vault secret.
//!
//! MagpieBox does not speak storage protocols itself (plan rule 8): a
//! [`Session`] turns a connection into what restic needs for one job:
//!
//! * a directory: a local path, or an NFS/SMB share the hub mounts for the
//!   job (soft mounts, so a dead server gives I/O errors, not a hang);
//! * a restic backend URL with credentials in the environment (`sftp:`,
//!   `rest:`, `s3:`, `b2:`, `azure:`, `gs:`, `rclone:`).
//!
//! As a source, every kind except rest-server becomes a read-only
//! directory: kernel mounts for NFS/SMB, `rclone mount --read-only`
//! otherwise. Credential files (SSH key, rclone config, GCS key) live in a
//! 0700 directory under `connections.run_dir` (tmpfs) for the job only.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{io::AsyncWriteExt, process::Command};
use zeroize::Zeroizing;

use crate::{
    error::{HubError, HubResult},
    state::AppState,
    util,
    vault::Tier,
};

/// How long mount, ssh-keyscan and similar helpers may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// Name of the rclone remote MagpieBox writes into its per-job config.
const REMOTE: &str = "mb";

pub fn secret_name(destination_id: &str) -> String {
    format!("storage/{destination_id}/secret")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vendor {
    Nextcloud,
    Owncloud,
    #[default]
    Other,
}

/// Non-secret settings of a connection, by kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Spec {
    /// A directory on this machine (internal disk or a share the operating
    /// system mounts).
    LocalPath { path: String },
    /// NFS export, mounted by the hub while a job runs.
    Nfs {
        server: String,
        export: String,
        /// Extra mount options, e.g. `vers=4.2`.
        #[serde(default)]
        options: String,
        /// A folder inside the export (empty: its top; not written, so older hubs read it), chosen with the
        /// folder picker.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        path: String,
    },
    /// SMB/CIFS share, mounted by the hub while a job runs. The password is
    /// the secret (empty: guest).
    Smb {
        server: String,
        share: String,
        #[serde(default)]
        username: String,
        #[serde(default)]
        domain: String,
        #[serde(default)]
        options: String,
        /// A folder inside the share (empty: its top; not written, so older hubs read it).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        path: String,
    },
    /// SFTP with an SSH key the hub generates (or one pasted as the secret).
    /// The server's host key is pinned and must be confirmed by an admin.
    Sftp {
        host: String,
        #[serde(default = "default_ssh_port")]
        port: u16,
        user: String,
        /// Directory on the server; relative paths are below the user's home.
        #[serde(default)]
        path: String,
        /// `type base64` of the pinned host key.
        #[serde(default)]
        host_key: String,
        #[serde(default)]
        host_key_confirmed: bool,
        /// SHA256 fingerprint of `host_key`, for display (confirmation
        /// recomputes it).
        #[serde(default)]
        host_key_fingerprint: String,
        /// The hub's public key, to put in the server's authorized_keys.
        #[serde(default)]
        public_key: String,
    },
    /// restic's rest-server. Password (if `username` is set) is the secret.
    Rest {
        url: String,
        #[serde(default)]
        username: String,
        /// PEM of a private CA, if the server's certificate is not public.
        #[serde(default)]
        ca_pem: String,
        /// The server runs with `--append-only`: the hub never forgets or
        /// prunes there; the server's admin does.
        #[serde(default)]
        append_only: bool,
    },
    /// S3 or S3-compatible. The secret access key is the secret.
    S3 {
        /// `s3.amazonaws.com`, `https://minio.example:9000`, …
        endpoint: String,
        bucket: String,
        #[serde(default)]
        prefix: String,
        #[serde(default)]
        region: String,
        access_key_id: String,
    },
    /// Backblaze B2. The application key is the secret.
    B2 {
        bucket: String,
        #[serde(default)]
        prefix: String,
        account_id: String,
    },
    /// Azure Blob Storage. The account key is the secret.
    Azure {
        account_name: String,
        container: String,
        #[serde(default)]
        prefix: String,
    },
    /// Google Cloud Storage. The service-account JSON key is the secret.
    Gcs {
        project_id: String,
        bucket: String,
        #[serde(default)]
        prefix: String,
    },
    /// WebDAV via rclone: Nextcloud, ownCloud or another server. The
    /// (app) password is the secret.
    Webdav {
        /// Nextcloud: `https://cloud.example/remote.php/dav/files/USER/`.
        url: String,
        #[serde(default)]
        vendor: Vendor,
        user: String,
        #[serde(default)]
        path: String,
    },
    /// Google Drive via rclone; the secret is the token printed by
    /// `rclone authorize "drive"` (decision 2026-10-25).
    Gdrive {
        #[serde(default)]
        root_folder_id: String,
        #[serde(default)]
        path: String,
    },
    /// OneDrive via rclone; the secret is the token printed by
    /// `rclone authorize "onedrive"`.
    Onedrive {
        drive_id: String,
        /// `personal`, `business` or `documentLibrary`.
        drive_type: String,
        #[serde(default)]
        path: String,
    },
    /// Any other rclone remote: the secret is one pasted rclone config
    /// section (`[name]` and its `key = value` lines).
    Rclone {
        #[serde(default)]
        path: String,
    },
    /// A destination of a linked hub (ADR-010), reached through this hub:
    /// made and updated by the peer sync, never by hand.
    Peer {
        peer_id: String,
        destination_id: String,
        /// The other hub's site name.
        site: String,
        /// A USB disk there (it must be plugged in at that site).
        #[serde(default)]
        removable: bool,
    },
}

fn default_ssh_port() -> u16 {
    22
}

fn bad(msg: impl Into<String>) -> HubError {
    HubError::BadRequest(msg.into())
}

/// No control characters (values end up in config files and mount options).
fn plain(field: &str, v: &str, max: usize) -> HubResult<String> {
    let v = v.trim();
    if v.chars().count() > max || v.chars().any(char::is_control) {
        return Err(bad(format!("{field}: at most {max} printable characters")));
    }
    Ok(v.to_string())
}

fn required(field: &str, v: &str, max: usize) -> HubResult<String> {
    let v = plain(field, v, max)?;
    if v.is_empty() {
        return Err(bad(format!("{field} is required")));
    }
    Ok(v)
}

/// Host name, IPv4 or IPv6 address.
fn host(field: &str, v: &str) -> HubResult<String> {
    let v = required(field, v, 253)?;
    let ok = v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        && !v.starts_with('-');
    if !ok {
        return Err(bad(format!("{field}: not a host name or address")));
    }
    Ok(v)
}

/// A user or account name: no separators that would change its meaning.
fn ident(field: &str, v: &str, allow_empty: bool) -> HubResult<String> {
    let v = plain(field, v, 128)?;
    if v.is_empty() && !allow_empty {
        return Err(bad(format!("{field} is required")));
    }
    if v.chars()
        .any(|c| c.is_whitespace() || matches!(c, '@' | ':' | ',' | '/' | '\\' | '=' | '"' | '\''))
        || v.starts_with('-')
    {
        return Err(bad(format!(
            "{field}: letters, digits, '.', '_' and '-' only"
        )));
    }
    Ok(v)
}

/// A path inside the storage: relative, no `..`, no leading or trailing `/`
/// (a leading `/` is kept when `absolute_ok` and given).
/// `/folder` for a folder inside a share, nothing for its top.
fn sub_suffix(path: &str) -> String {
    if path.is_empty() {
        String::new()
    } else {
        format!("/{path}")
    }
}

fn sub_path(field: &str, v: &str, absolute_ok: bool) -> HubResult<String> {
    let v = plain(field, v, 1024)?;
    let abs = absolute_ok && v.starts_with('/');
    let parts: Vec<&str> = v.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == ".." || *p == ".") {
        return Err(bad(format!("{field}: '..' and '.' are not allowed")));
    }
    if parts.iter().any(|p| p.contains(['"', '\''])) || v.starts_with('-') {
        return Err(bad(format!("{field}: quotes are not allowed")));
    }
    let joined = parts.join("/");
    Ok(if abs { format!("/{joined}") } else { joined })
}

fn name_chars(
    field: &str,
    v: &str,
    ok: impl Fn(char) -> bool,
    len: std::ops::RangeInclusive<usize>,
) -> HubResult<String> {
    let v = v.trim().to_string();
    if !len.contains(&v.len()) || !v.chars().all(ok) {
        return Err(bad(format!("{field}: not a valid name")));
    }
    Ok(v)
}

fn mount_options(v: &str) -> HubResult<String> {
    let v = plain("options", v, 512)?;
    if !v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '=' | ',' | '.' | '_' | '-'))
    {
        return Err(bad("options: comma-separated mount options only"));
    }
    for o in v.split(',').filter(|o| !o.is_empty()) {
        let key = o.split('=').next().unwrap_or_default();
        // The hub decides these.
        if matches!(
            key,
            "ro" | "rw" | "credentials" | "username" | "user" | "password" | "pass" | "domain"
        ) {
            return Err(bad(format!("options: {key} is set by MagpieBox")));
        }
    }
    Ok(v)
}

fn http_url(field: &str, v: &str) -> HubResult<String> {
    let v = required(field, v, 2048)?;
    if !(v.starts_with("https://") || v.starts_with("http://"))
        || v.contains(char::is_whitespace)
        || v.contains('@')
    {
        return Err(bad(format!(
            "{field}: an http(s):// URL without user name or password"
        )));
    }
    Ok(v)
}

impl Spec {
    /// restic reaches it as a directory (mounted while a job runs).
    pub fn is_dir(&self) -> bool {
        matches!(
            self,
            Spec::LocalPath { .. } | Spec::Nfs { .. } | Spec::Smb { .. }
        )
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Spec::LocalPath { .. } => "local_path",
            Spec::Nfs { .. } => "nfs",
            Spec::Smb { .. } => "smb",
            Spec::Sftp { .. } => "sftp",
            Spec::Rest { .. } => "rest",
            Spec::S3 { .. } => "s3",
            Spec::B2 { .. } => "b2",
            Spec::Azure { .. } => "azure",
            Spec::Gcs { .. } => "gcs",
            Spec::Webdav { .. } => "webdav",
            Spec::Gdrive { .. } => "gdrive",
            Spec::Onedrive { .. } => "onedrive",
            Spec::Rclone { .. } => "rclone",
            Spec::Peer { .. } => "peer",
        }
    }

    /// Checked and normalised copy; errors are meant for the admin.
    pub fn validated(&self) -> HubResult<Spec> {
        Ok(match self {
            Spec::LocalPath { path } => Spec::LocalPath {
                path: crate::backup::store::check_abs_path(path.trim())?,
            },
            Spec::Nfs {
                server,
                export,
                options,
                path,
            } => {
                let export = sub_path("export", export, true)?;
                if !export.starts_with('/') {
                    return Err(bad("export: an absolute path such as /srv/backup"));
                }
                Spec::Nfs {
                    server: host("server", server)?,
                    export,
                    options: mount_options(options)?,
                    path: sub_path("path", path, false)?,
                }
            }
            Spec::Smb {
                server,
                share,
                username,
                domain,
                options,
                path,
            } => {
                let share = sub_path("share", share, false)?;
                if share.is_empty() {
                    return Err(bad("share is required"));
                }
                Spec::Smb {
                    server: host("server", server)?,
                    share,
                    username: ident("username", username, true)?,
                    domain: ident("domain", domain, true)?,
                    options: mount_options(options)?,
                    path: sub_path("path", path, false)?,
                }
            }
            Spec::Sftp {
                host: h,
                port,
                user,
                path,
                host_key,
                host_key_confirmed,
                host_key_fingerprint,
                public_key,
            } => {
                if *port == 0 {
                    return Err(bad("port must be 1-65535"));
                }
                Spec::Sftp {
                    host: host("host", h)?,
                    port: *port,
                    user: ident("user", user, false)?,
                    path: sub_path("path", path, true)?,
                    host_key: plain("host_key", host_key, 4096)?,
                    host_key_confirmed: *host_key_confirmed,
                    host_key_fingerprint: plain("host_key_fingerprint", host_key_fingerprint, 128)?,
                    public_key: plain("public_key", public_key, 4096)?,
                }
            }
            Spec::Rest {
                url,
                username,
                ca_pem,
                append_only,
            } => {
                let ca = ca_pem.trim();
                if !ca.is_empty() && !ca.starts_with("-----BEGIN CERTIFICATE-----") {
                    return Err(bad("ca_pem: a PEM certificate"));
                }
                if ca.len() > 64 * 1024 {
                    return Err(bad("ca_pem is too large"));
                }
                Spec::Rest {
                    url: http_url("url", url)?.trim_end_matches('/').to_string(),
                    username: ident("username", username, true)?,
                    ca_pem: ca.to_string(),
                    append_only: *append_only,
                }
            }
            Spec::S3 {
                endpoint,
                bucket,
                prefix,
                region,
                access_key_id,
            } => {
                let ep = required("endpoint", endpoint, 512)?;
                let bare = ep
                    .trim_start_matches("https://")
                    .trim_start_matches("http://");
                host("endpoint", bare.trim_end_matches('/'))?;
                Spec::S3 {
                    endpoint: ep.trim_end_matches('/').to_string(),
                    bucket: name_chars(
                        "bucket",
                        bucket,
                        |c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'),
                        3..=63,
                    )?,
                    prefix: sub_path("prefix", prefix, false)?,
                    region: ident("region", region, true)?,
                    access_key_id: ident("access_key_id", access_key_id, false)?,
                }
            }
            Spec::B2 {
                bucket,
                prefix,
                account_id,
            } => Spec::B2 {
                bucket: name_chars(
                    "bucket",
                    bucket,
                    |c| c.is_ascii_alphanumeric() || c == '-',
                    6..=50,
                )?,
                prefix: sub_path("prefix", prefix, false)?,
                account_id: ident("account_id", account_id, false)?,
            },
            Spec::Azure {
                account_name,
                container,
                prefix,
            } => Spec::Azure {
                account_name: name_chars(
                    "account_name",
                    account_name,
                    |c| c.is_ascii_lowercase() || c.is_ascii_digit(),
                    3..=24,
                )?,
                container: name_chars(
                    "container",
                    container,
                    |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-',
                    3..=63,
                )?,
                prefix: sub_path("prefix", prefix, false)?,
            },
            Spec::Gcs {
                project_id,
                bucket,
                prefix,
            } => Spec::Gcs {
                project_id: ident("project_id", project_id, false)?,
                bucket: name_chars(
                    "bucket",
                    bucket,
                    |c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | '_')
                    },
                    3..=222,
                )?,
                prefix: sub_path("prefix", prefix, false)?,
            },
            Spec::Webdav {
                url,
                vendor,
                user,
                path,
            } => Spec::Webdav {
                url: http_url("url", url)?,
                vendor: *vendor,
                user: plain("user", user, 256).and_then(|u| {
                    if u.is_empty() {
                        Err(bad("user is required"))
                    } else {
                        Ok(u)
                    }
                })?,
                path: sub_path("path", path, false)?,
            },
            Spec::Gdrive {
                root_folder_id,
                path,
            } => Spec::Gdrive {
                root_folder_id: ident("root_folder_id", root_folder_id, true)?,
                path: sub_path("path", path, false)?,
            },
            Spec::Onedrive {
                drive_id,
                drive_type,
                path,
            } => {
                if !matches!(
                    drive_type.trim(),
                    "personal" | "business" | "documentLibrary"
                ) {
                    return Err(bad("drive_type: personal, business or documentLibrary"));
                }
                Spec::Onedrive {
                    drive_id: ident("drive_id", drive_id, false)?,
                    drive_type: drive_type.trim().to_string(),
                    path: sub_path("path", path, false)?,
                }
            }
            Spec::Rclone { path } => Spec::Rclone {
                path: sub_path("path", path, false)?,
            },
            Spec::Peer { .. } => {
                return Err(bad(
                    "destinations of linked hubs appear by themselves once they are shared with this hub",
                ));
            }
        })
    }

    /// Shown in lists and used to refuse duplicates (with the kind).
    /// `id` disambiguates kinds whose settings do not identify an account.
    pub fn location(&self, id: &str) -> String {
        match self {
            Spec::LocalPath { path } => path.clone(),
            Spec::Nfs {
                server,
                export,
                path,
                ..
            } => format!("{server}:{export}{}", sub_suffix(path)),
            Spec::Smb {
                server,
                share,
                path,
                ..
            } => format!("//{server}/{share}{}", sub_suffix(path)),
            Spec::Sftp {
                host,
                port,
                user,
                path,
                ..
            } => format!("sftp://{user}@{host}:{port}/{path}"),
            Spec::Rest { url, .. } => url.clone(),
            Spec::S3 {
                endpoint,
                bucket,
                prefix,
                ..
            } => format!("s3:{endpoint}/{bucket}/{prefix}"),
            Spec::B2 { bucket, prefix, .. } => format!("b2:{bucket}:{prefix}"),
            Spec::Azure {
                account_name,
                container,
                prefix,
            } => format!("azure:{account_name}/{container}/{prefix}"),
            Spec::Gcs { bucket, prefix, .. } => format!("gs:{bucket}/{prefix}"),
            Spec::Webdav { url, path, .. } => format!("{}/{path}", url.trim_end_matches('/')),
            Spec::Gdrive { path, .. } => format!("Google Drive /{path} ({})", short(id)),
            Spec::Onedrive { path, .. } => format!("OneDrive /{path} ({})", short(id)),
            Spec::Rclone { path } => format!("rclone /{path} ({})", short(id)),
            Spec::Peer {
                site,
                destination_id,
                ..
            } => format!("{site} (hub) / {}", short(destination_id)),
        }
    }

    /// Whether the kind needs a secret to work at all.
    pub fn secret_required(&self) -> bool {
        matches!(
            self,
            Spec::S3 { .. }
                | Spec::B2 { .. }
                | Spec::Azure { .. }
                | Spec::Gcs { .. }
                | Spec::Webdav { .. }
                | Spec::Gdrive { .. }
                | Spec::Onedrive { .. }
                | Spec::Rclone { .. }
        ) || matches!(self, Spec::Rest { username, .. } if !username.is_empty())
    }

    pub fn can_be_source(&self) -> bool {
        !matches!(self, Spec::Rest { .. } | Spec::Peer { .. })
    }

    pub fn append_only(&self) -> bool {
        matches!(
            self,
            Spec::Rest {
                append_only: true,
                ..
            }
        )
    }

    /// Reached over the network (everything but a folder on the hub).
    pub fn over_network(&self) -> bool {
        !matches!(self, Spec::LocalPath { .. })
    }

    /// Storage whose folders can be chosen (not a rest-server or a linked
    /// hub, which keep their own layout).
    pub fn has_folders(&self) -> bool {
        !matches!(self, Spec::Rest { .. } | Spec::Peer { .. })
    }

    /// rest-server accepts repositories at most two levels deep (spike
    /// 2026-10-25), so repositories there are `magpiebox-<source>`.
    pub fn repo_rel_path(&self, source_id: &str) -> String {
        match self {
            Spec::Rest { .. } => format!("magpiebox-{source_id}"),
            // Below this hub's own folder at the other site.
            Spec::Peer { .. } => source_id.to_string(),
            _ => crate::backup::store::repo_rel_path(source_id),
        }
    }

    /// Check a secret for this kind and return it normalised.
    pub fn check_secret(&self, secret: &str) -> HubResult<String> {
        let s = secret.trim();
        if s.is_empty() {
            return if self.secret_required() {
                Err(bad("this kind of storage needs its password, key or token"))
            } else {
                Ok(String::new())
            };
        }
        if s.len() > 256 * 1024 {
            return Err(bad("secret is too large"));
        }
        match self {
            Spec::Gdrive { .. } | Spec::Onedrive { .. } => token_json(s),
            Spec::Gcs { .. } => {
                let v: serde_json::Value = serde_json::from_str(s)
                    .map_err(|_| bad("paste the service-account JSON key file"))?;
                if v.get("type").and_then(|t| t.as_str()) != Some("service_account") {
                    return Err(bad("the JSON key must be of type service_account"));
                }
                Ok(s.to_string())
            }
            Spec::Rclone { .. } => {
                parse_rclone_section(s)?;
                Ok(s.to_string())
            }
            Spec::Sftp { .. } => {
                if !s.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
                    return Err(bad(
                        "paste an OpenSSH private key without a passphrase, or leave it empty and MagpieBox creates one",
                    ));
                }
                Ok(format!("{s}\n"))
            }
            _ => {
                if secret.contains(['\n', '\r', '\0']) {
                    return Err(bad("the password must be one line"));
                }
                Ok(secret.to_string())
            }
        }
    }
}

fn short(id: &str) -> &str {
    id.get(id.len().saturating_sub(8)..).unwrap_or(id)
}

/// `rclone authorize` prints instructions around the token: keep the JSON.
fn token_json(s: &str) -> HubResult<String> {
    let (Some(a), Some(b)) = (s.find('{'), s.rfind('}')) else {
        return Err(bad(
            "paste the token printed by rclone authorize (a {…} JSON object)",
        ));
    };
    let v: serde_json::Value =
        serde_json::from_str(&s[a..=b]).map_err(|_| bad("the token is not valid JSON"))?;
    if v.get("access_token").is_none() && v.get("refresh_token").is_none() {
        return Err(bad("the token has no access_token or refresh_token"));
    }
    Ok(v.to_string())
}

/// One `[name]` section of `key = value` lines; returns the name.
pub fn parse_rclone_section(s: &str) -> HubResult<String> {
    let mut name = None;
    for line in s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
    {
        if let Some(n) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if name.is_some() {
                return Err(bad("paste exactly one rclone remote section"));
            }
            if n.is_empty()
                || !n
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                return Err(bad(
                    "the remote name may only contain letters, digits, '_' and '-'",
                ));
            }
            name = Some(n.to_string());
        } else if name.is_none() || !line.contains('=') {
            return Err(bad(
                "expected an rclone config section: [name] and key = value lines",
            ));
        }
    }
    name.ok_or_else(|| bad("no [name] line found"))
}

// ------------------------------------------------------------- sessions

/// Backend credentials, passed to restic in its environment only.
pub type Env = Vec<(String, Zeroizing<String>)>;

/// How restic reaches the storage during one job.
#[derive(Debug, Clone)]
pub enum Access {
    Dir(PathBuf),
    Backend {
        /// Base URL; repositories are below it.
        url: String,
        env: Env,
        args: Vec<OsString>,
    },
}

impl Access {
    /// Repository location `rel` below this access.
    pub fn join(&self, rel: &str) -> (PathBuf, Env, Vec<OsString>) {
        match self {
            Access::Dir(d) => (d.join(rel), Vec::new(), Vec::new()),
            Access::Backend { url, env, args } => {
                let sep = if url.ends_with(':') || url.ends_with('/') {
                    ""
                } else {
                    "/"
                };
                (
                    PathBuf::from(format!("{url}{sep}{rel}")),
                    env.clone(),
                    args.clone(),
                )
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Repositories live here; `writable` for backup and prune.
    Destination { writable: bool },
    /// Read-only, for backing it up.
    Source,
}

#[derive(Debug)]
enum Mounted {
    Kernel(PathBuf),
    Rclone(PathBuf, tokio::process::Child),
    /// Mounted by the disk helper (ADR-012); for rclone, the session's copy
    /// of the config that a refreshed token is written back to.
    Helper {
        at: PathBuf,
        helper: mb_disk::helper::Client,
        rclone_conf: Option<PathBuf>,
    },
}

/// What one job needs to reach a connection. Call [`Session::close`];
/// dropping it unmounts lazily and removes the credential files.
#[derive(Debug)]
pub struct Session {
    pub access: Access,
    dir: PathBuf,
    mounted: Option<Mounted>,
    /// OAuth kinds: rclone may refresh the token in its config file; the new
    /// token is stored back on close.
    token_refresh: Option<(String, PathBuf, String)>,
    closed: bool,
    /// Linked hubs: the forwarder serving restic on a socket in `dir`.
    forward: Option<tokio::task::JoinHandle<()>>,
    /// …and what the other hub refused, once it did.
    refused: Option<tokio::sync::watch::Receiver<Option<String>>>,
}

struct Tools {
    rclone: PathBuf,
    ssh: PathBuf,
    /// The disk helper: mounts go through it when the hub has none of its
    /// own rights (ADR-012).
    helper: Option<mb_disk::helper::Client>,
}

impl Tools {
    fn of(state: &AppState) -> Tools {
        Tools {
            rclone: state.cfg.connections.rclone.clone(),
            ssh: state.cfg.connections.ssh.clone(),
            helper: state.disks.helper().cloned(),
        }
    }

    fn sibling(&self, name: &str) -> PathBuf {
        self.ssh.with_file_name(name)
    }
}

/// Run a helper with a timeout; its stdout, or an error with stderr's last
/// line (helpers here never print secrets: they get them via files/stdin).
async fn run_tool(mut cmd: Command, stdin: Option<&[u8]>, what: &str) -> HubResult<String> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| HubError::Unreachable(format!("could not run {what}: {e}")))?;
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        si.write_all(data)
            .await
            .map_err(|e| HubError::Unreachable(format!("{what}: {e}")))?;
        drop(si);
    }
    let out = tokio::time::timeout(TOOL_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            HubError::Unreachable(format!(
                "{what} did not finish within {}s",
                TOOL_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| HubError::Unreachable(format!("{what}: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("failed")
            .trim();
        Err(HubError::Unreachable(format!("{what}: {line}")))
    }
}

fn write_secret_file(dir: &Path, name: &str, data: &[u8]) -> HubResult<PathBuf> {
    let p = dir.join(name);
    util::write_private_new(&p, data).map_err(HubError::Internal)?;
    Ok(p)
}

fn is_mounted(dir: &Path) -> bool {
    let want = dir.display().to_string();
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|m| {
            m.lines()
                .any(|l| l.split(' ').nth(4) == Some(want.as_str()))
        })
        .unwrap_or(false)
}

/// rclone's `host_key_algorithms` for a pinned key of this type (RSA keys
/// sign with SHA-2 in current servers).
fn host_key_algorithms(key_type: &str) -> String {
    match key_type {
        "ssh-rsa" => "rsa-sha2-512 rsa-sha2-256 ssh-rsa".into(),
        t => t.to_string(),
    }
}

pub fn known_hosts_line(host: &str, port: u16, key: &str) -> String {
    if port == 22 {
        format!("{host} {key}\n")
    } else {
        format!("[{host}]:{port} {key}\n")
    }
}

/// `rclone obscure -`: the password goes in on stdin, never as an argument.
async fn obscure(tools: &Tools, secret: &str) -> HubResult<String> {
    let mut cmd = Command::new(&tools.rclone);
    cmd.env_clear().arg("obscure").arg("-");
    Ok(run_tool(cmd, Some(secret.as_bytes()), "rclone obscure")
        .await?
        .trim()
        .to_string())
}

impl Session {
    /// Open `spec` (connection `id`) for one job. `source_mount`: where to
    /// mount it as a source (stable per source, so restic recognises the
    /// previous snapshot's paths).
    pub async fn open(
        state: &Arc<AppState>,
        id: &str,
        spec: &Spec,
        mode: Mode,
        source_mount: Option<&Path>,
    ) -> HubResult<Session> {
        let secret = load_secret(state, id).await?;
        Self::open_inner(
            state,
            id,
            spec,
            mode,
            source_mount,
            secret.as_deref().map(String::as_str),
        )
        .await
    }

    /// Open connection details that are not saved yet, with `secret` as
    /// typed, to try them (the Add storage wizard). Nothing is stored: a
    /// refreshed OAuth token is dropped with the session.
    pub async fn open_trial(
        state: &Arc<AppState>,
        spec: &Spec,
        mode: Mode,
        secret: Option<&str>,
    ) -> HubResult<Session> {
        if matches!(spec, Spec::Peer { .. }) {
            return Err(bad("a linked hub's storage is added by pairing"));
        }
        let id = format!("trial-{}", util::new_id());
        let mut s = Self::open_inner(state, &id, spec, mode, None, secret).await?;
        s.token_refresh = None;
        Ok(s)
    }

    async fn open_inner(
        state: &Arc<AppState>,
        id: &str,
        spec: &Spec,
        mode: Mode,
        source_mount: Option<&Path>,
        secret: Option<&str>,
    ) -> HubResult<Session> {
        let tools = Tools::of(state);
        let dir = state
            .cfg
            .connections
            .run_dir
            .join(format!("job-{}", util::new_id()));
        // A local folder needs no credential files or mount point.
        if !matches!(spec, Spec::LocalPath { .. }) {
            util::create_private_dir(&dir).map_err(HubError::Internal)?;
        }
        let mut s = Session {
            access: Access::Dir(PathBuf::new()),
            dir,
            mounted: None,
            token_refresh: None,
            closed: false,
            forward: None,
            refused: None,
        };
        let r = s
            .setup(state, &tools, id, spec, mode, source_mount, secret)
            .await;
        match r {
            Ok(()) => Ok(s),
            Err(e) => {
                s.close(state).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn setup(
        &mut self,
        state: &Arc<AppState>,
        tools: &Tools,
        id: &str,
        spec: &Spec,
        mode: Mode,
        source_mount: Option<&Path>,
        secret: Option<&str>,
    ) -> HubResult<()> {
        let writable = matches!(mode, Mode::Destination { writable: true });
        let mount_at =
            |s: &Session| source_mount.map_or_else(|| s.dir.join("mnt"), Path::to_path_buf);
        if mode == Mode::Source && !spec.can_be_source() {
            return Err(bad(
                "a rest-server holds restic repositories; it cannot be backed up as a source",
            ));
        }
        match spec {
            Spec::LocalPath { path } => {
                let p = PathBuf::from(path);
                if !p.is_dir() {
                    return Err(HubError::Unreachable(format!(
                        "{path} is not a directory (is the share mounted?)"
                    )));
                }
                self.access = Access::Dir(p);
            }
            Spec::Nfs {
                server,
                export,
                options,
                path,
            } => {
                let at = mount_at(self);
                let mut o = vec![
                    if writable { "rw" } else { "ro" }.to_string(),
                    "soft".into(),
                    "timeo=150".into(),
                    "retrans=3".into(),
                    "nosuid".into(),
                    "nodev".into(),
                ];
                o.extend(nfs_options(options));
                self.kernel_mount(
                    tools,
                    "nfs",
                    &format!("{server}:{export}"),
                    &at,
                    &o.join(","),
                )
                .await?;
                self.access = Access::Dir(inside_share(&at, path, writable)?);
            }
            Spec::Smb {
                server,
                share,
                username,
                domain,
                options,
                path,
            } => {
                let at = mount_at(self);
                let mut cred = String::new();
                if !username.is_empty() {
                    cred.push_str(&format!(
                        "username={username}\npassword={}\n",
                        secret.unwrap_or_default()
                    ));
                    if !domain.is_empty() {
                        cred.push_str(&format!("domain={domain}\n"));
                    }
                }
                let mut o = vec![
                    if writable { "rw" } else { "ro" }.to_string(),
                    "nosuid".into(),
                    "nodev".into(),
                    "soft".into(),
                ];
                if cred.is_empty() {
                    o.push("guest".into());
                } else {
                    let f =
                        write_secret_file(&self.dir, "smb.cred", Zeroizing::new(cred).as_bytes())?;
                    o.push(format!("credentials={}", f.display()));
                }
                o.extend(
                    options
                        .split(',')
                        .filter(|x| !x.is_empty())
                        .map(str::to_string),
                );
                self.kernel_mount(
                    tools,
                    "cifs",
                    &format!("//{server}/{share}"),
                    &at,
                    &o.join(","),
                )
                .await?;
                self.access = Access::Dir(inside_share(&at, path, writable)?);
            }
            Spec::Rest {
                url,
                username,
                ca_pem,
                ..
            } => {
                let mut env = Vec::new();
                if !username.is_empty() {
                    env.push((
                        "RESTIC_REST_USERNAME".to_string(),
                        Zeroizing::new(username.clone()),
                    ));
                    env.push((
                        "RESTIC_REST_PASSWORD".to_string(),
                        Zeroizing::new(secret.unwrap_or_default().to_string()),
                    ));
                }
                let mut args = Vec::new();
                if !ca_pem.is_empty() {
                    let f = write_secret_file(&self.dir, "ca.pem", ca_pem.as_bytes())?;
                    args.push(OsString::from("--cacert"));
                    args.push(f.into_os_string());
                }
                self.access = Access::Backend {
                    url: format!("rest:{url}/"),
                    env,
                    args,
                };
            }
            Spec::Sftp {
                host,
                port,
                user,
                path,
                ..
            } if mode != Mode::Source => {
                let (key, kh) = self.ssh_files(spec, secret)?;
                let cmd = format!(
                    "{} -F none -p {port} -i {} -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes \
                     -o UserKnownHostsFile={} -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 \
                     {user}@{host} -s sftp",
                    tools.ssh.display(),
                    key.display(),
                    kh.display()
                );
                self.access = Access::Backend {
                    url: format!("sftp:{user}@{host}:{path}"),
                    env: Vec::new(),
                    args: vec!["-o".into(), format!("sftp.command={cmd}").into()],
                };
            }
            Spec::S3 {
                endpoint,
                bucket,
                prefix,
                region,
                access_key_id,
            } if mode != Mode::Source => {
                let mut env = vec![
                    (
                        "AWS_ACCESS_KEY_ID".to_string(),
                        Zeroizing::new(access_key_id.clone()),
                    ),
                    (
                        "AWS_SECRET_ACCESS_KEY".to_string(),
                        Zeroizing::new(secret.unwrap_or_default().to_string()),
                    ),
                ];
                if !region.is_empty() {
                    env.push((
                        "AWS_DEFAULT_REGION".to_string(),
                        Zeroizing::new(region.clone()),
                    ));
                }
                self.access = Access::Backend {
                    url: join_prefix(&format!("s3:{endpoint}/{bucket}"), prefix),
                    env,
                    args: Vec::new(),
                };
            }
            Spec::B2 {
                bucket,
                prefix,
                account_id,
            } if mode != Mode::Source => {
                self.access = Access::Backend {
                    url: format!("b2:{bucket}:{prefix}"),
                    env: vec![
                        (
                            "B2_ACCOUNT_ID".to_string(),
                            Zeroizing::new(account_id.clone()),
                        ),
                        (
                            "B2_ACCOUNT_KEY".to_string(),
                            Zeroizing::new(secret.unwrap_or_default().to_string()),
                        ),
                    ],
                    args: Vec::new(),
                };
            }
            Spec::Azure {
                account_name,
                container,
                prefix,
            } if mode != Mode::Source => {
                self.access = Access::Backend {
                    url: format!("azure:{container}:/{prefix}"),
                    env: vec![
                        (
                            "AZURE_ACCOUNT_NAME".to_string(),
                            Zeroizing::new(account_name.clone()),
                        ),
                        (
                            "AZURE_ACCOUNT_KEY".to_string(),
                            Zeroizing::new(secret.unwrap_or_default().to_string()),
                        ),
                    ],
                    args: Vec::new(),
                };
            }
            Spec::Gcs {
                project_id,
                bucket,
                prefix,
            } if mode != Mode::Source => {
                let f = write_secret_file(
                    &self.dir,
                    "gcs.json",
                    secret.unwrap_or_default().as_bytes(),
                )?;
                self.access = Access::Backend {
                    url: format!("gs:{bucket}:/{prefix}"),
                    env: vec![
                        (
                            "GOOGLE_PROJECT_ID".to_string(),
                            Zeroizing::new(project_id.clone()),
                        ),
                        (
                            "GOOGLE_APPLICATION_CREDENTIALS".to_string(),
                            Zeroizing::new(f.display().to_string()),
                        ),
                    ],
                    args: Vec::new(),
                };
            }
            // A linked hub's destination: restic talks to a forwarder on a
            // private socket here, which passes it on over the pinned link.
            Spec::Peer {
                peer_id,
                destination_id,
                ..
            } => {
                let (socket, task, refused) =
                    crate::peers::forward::start(state, peer_id, destination_id, &self.dir).await?;
                self.forward = Some(task);
                self.refused = Some(refused);
                self.access = Access::Backend {
                    url: format!("rest:http+unix://{}:/", socket.display()),
                    env: Vec::new(),
                    args: Vec::new(),
                };
            }
            // Everything else goes through rclone: as a restic backend for a
            // destination, as a read-only mount for a source.
            _ => {
                let (remote, conf) = self.rclone_config(tools, spec, secret).await?;
                let path = remote_path(spec);
                if mode == Mode::Source {
                    let at = mount_at(self);
                    self.rclone_mount(tools, &format!("{remote}:{path}"), &conf, &at)
                        .await?;
                    self.access = Access::Dir(at);
                } else {
                    self.access = Access::Backend {
                        url: format!(
                            "rclone:{remote}:{}",
                            if path.is_empty() {
                                String::new()
                            } else {
                                format!("{path}/")
                            }
                        ),
                        env: vec![
                            (
                                "RCLONE_CONFIG".to_string(),
                                Zeroizing::new(conf.display().to_string()),
                            ),
                            (
                                "RCLONE_CACHE_DIR".to_string(),
                                Zeroizing::new(self.dir.join("cache").display().to_string()),
                            ),
                        ],
                        args: vec![
                            "-o".into(),
                            format!("rclone.program={}", tools.rclone.display()).into(),
                        ],
                    };
                }
                if matches!(spec, Spec::Gdrive { .. } | Spec::Onedrive { .. }) {
                    self.token_refresh =
                        Some((id.to_string(), conf, secret.unwrap_or_default().to_string()));
                }
            }
        }
        let _ = state;
        Ok(())
    }

    fn ssh_files(&self, spec: &Spec, secret: Option<&str>) -> HubResult<(PathBuf, PathBuf)> {
        let Spec::Sftp {
            host,
            port,
            host_key,
            host_key_confirmed,
            ..
        } = spec
        else {
            return Err(bad("not an SFTP connection"));
        };
        if host_key.is_empty() || !host_key_confirmed {
            return Err(HubError::Conflict(
                "the SFTP server's host key has not been confirmed yet (see the destination's page)".into(),
            ));
        }
        let key = write_secret_file(&self.dir, "id", secret.unwrap_or_default().as_bytes())?;
        let kh = write_secret_file(
            &self.dir,
            "known_hosts",
            known_hosts_line(host, *port, host_key).as_bytes(),
        )?;
        Ok((key, kh))
    }

    /// Write `rclone.conf` (0600) for this job; returns (remote name, file).
    async fn rclone_config(
        &self,
        tools: &Tools,
        spec: &Spec,
        secret: Option<&str>,
    ) -> HubResult<(String, PathBuf)> {
        let secret = secret.unwrap_or_default();
        let mut c = Zeroizing::new(format!("[{REMOTE}]\n"));
        let mut kv = |k: &str, v: &str| c.push_str(&format!("{k} = {v}\n"));
        let remote = REMOTE.to_string();
        match spec {
            Spec::Webdav {
                url, vendor, user, ..
            } => {
                kv("type", "webdav");
                kv("url", url);
                kv(
                    "vendor",
                    match vendor {
                        Vendor::Nextcloud => "nextcloud",
                        Vendor::Owncloud => "owncloud",
                        Vendor::Other => "other",
                    },
                );
                kv("user", user);
                let ob = obscure(tools, secret).await?;
                kv("pass", &ob);
            }
            Spec::Gdrive { root_folder_id, .. } => {
                kv("type", "drive");
                kv("scope", "drive");
                kv("token", secret);
                if !root_folder_id.is_empty() {
                    kv("root_folder_id", root_folder_id);
                }
            }
            Spec::Onedrive {
                drive_id,
                drive_type,
                ..
            } => {
                kv("type", "onedrive");
                kv("token", secret);
                kv("drive_id", drive_id);
                kv("drive_type", drive_type);
            }
            Spec::Sftp {
                host,
                port,
                user,
                host_key,
                ..
            } => {
                let (key, kh) = self.ssh_files(spec, Some(secret))?;
                kv("type", "sftp");
                kv("host", host);
                kv("port", &port.to_string());
                kv("user", user);
                kv("key_file", &key.display().to_string());
                kv("known_hosts_file", &kh.display().to_string());
                // Only the pinned key's type: rclone otherwise takes the
                // server's first offer and calls any other key a mismatch.
                if let Some(t) = host_key.split_whitespace().next() {
                    kv("host_key_algorithms", &host_key_algorithms(t));
                }
                kv("md5sum_command", "none");
                kv("sha1sum_command", "none");
            }
            Spec::S3 {
                endpoint,
                region,
                access_key_id,
                ..
            } => {
                kv("type", "s3");
                kv("provider", "Other");
                kv("access_key_id", access_key_id);
                kv("secret_access_key", secret);
                let ep = if endpoint.contains("://") {
                    endpoint.clone()
                } else {
                    format!("https://{endpoint}")
                };
                kv("endpoint", &ep);
                if !region.is_empty() {
                    kv("region", region);
                }
            }
            Spec::B2 { account_id, .. } => {
                kv("type", "b2");
                kv("account", account_id);
                kv("key", secret);
            }
            Spec::Azure { account_name, .. } => {
                kv("type", "azureblob");
                kv("account", account_name);
                kv("key", secret);
            }
            Spec::Gcs { project_id, .. } => {
                let f = write_secret_file(&self.dir, "gcs.json", secret.as_bytes())?;
                kv("type", "google cloud storage");
                kv("project_number", project_id);
                kv("service_account_file", &f.display().to_string());
                kv("bucket_policy_only", "true");
            }
            Spec::Rclone { .. } => {
                let name = parse_rclone_section(secret)?;
                let f =
                    write_secret_file(&self.dir, "rclone.conf", format!("{secret}\n").as_bytes())?;
                return Ok((name, f));
            }
            Spec::LocalPath { .. }
            | Spec::Nfs { .. }
            | Spec::Smb { .. }
            | Spec::Rest { .. }
            | Spec::Peer { .. } => {
                return Err(bad("not an rclone connection"));
            }
        }
        let f = write_secret_file(&self.dir, "rclone.conf", c.as_bytes())?;
        Ok((remote, f))
    }

    async fn kernel_mount(
        &mut self,
        tools: &Tools,
        fstype: &str,
        what: &str,
        at: &Path,
        options: &str,
    ) -> HubResult<()> {
        util::create_private_dir(at).map_err(HubError::Internal)?;
        if is_mounted(at) {
            return Err(HubError::Conflict(format!(
                "{} is already mounted",
                at.display()
            )));
        }
        if let Some(h) = &tools.helper {
            let kind = match fstype {
                "nfs" => mb_disk::helper::ShareKind::Nfs,
                _ => mb_disk::helper::ShareKind::Cifs,
            };
            h.call(&mb_disk::helper::Request::MountShare {
                kind,
                what: what.into(),
                dir: at.to_path_buf(),
                options: options.into(),
            })
            .await
            .map_err(|e| HubError::Unreachable(format!("mounting {what}: {e}")))?;
            self.mounted = Some(Mounted::Helper {
                at: at.to_path_buf(),
                helper: h.clone(),
                rclone_conf: None,
            });
            return Ok(());
        }
        let mut cmd = Command::new("/usr/bin/mount");
        cmd.env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .arg("-t")
            .arg(fstype)
            .arg("-o")
            .arg(options)
            .arg("--")
            .arg(what)
            .arg(at);
        run_tool(cmd, None, &format!("mounting {what}")).await?;
        self.mounted = Some(Mounted::Kernel(at.to_path_buf()));
        Ok(())
    }

    async fn rclone_mount(
        &mut self,
        tools: &Tools,
        remote: &str,
        conf: &Path,
        at: &Path,
    ) -> HubResult<()> {
        util::create_private_dir(at).map_err(HubError::Internal)?;
        if is_mounted(at) {
            return Err(HubError::Conflict(format!(
                "{} is already mounted",
                at.display()
            )));
        }
        if let Some(h) = &tools.helper {
            h.call(&mb_disk::helper::Request::RcloneMount {
                remote: remote.into(),
                config: conf.to_path_buf(),
                dir: at.to_path_buf(),
            })
            .await
            .map_err(|e| HubError::Unreachable(e.to_string()))?;
            self.mounted = Some(Mounted::Helper {
                at: at.to_path_buf(),
                helper: h.clone(),
                rclone_conf: Some(conf.to_path_buf()),
            });
            return Ok(());
        }
        let log = self.dir.join("rclone-mount.log");
        let logf = std::fs::File::create(&log).map_err(|e| HubError::Internal(e.into()))?;
        let mut cmd = Command::new(&tools.rclone);
        cmd.env_clear()
            .env("RCLONE_CONFIG", conf)
            .env("RCLONE_CACHE_DIR", self.dir.join("cache"))
            .args([
                "mount",
                "--read-only",
                "--vfs-cache-mode",
                "off",
                "--dir-cache-time",
                "1m",
            ])
            .args([
                "--contimeout",
                "30s",
                "--timeout",
                "5m",
                "--low-level-retries",
                "3",
                "--retries",
                "1",
            ])
            .arg(remote)
            .arg(at)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(logf)
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| HubError::Unreachable(format!("could not run rclone: {e}")))?;
        let deadline = tokio::time::Instant::now() + TOOL_TIMEOUT;
        loop {
            if is_mounted(at) {
                break;
            }
            if let Ok(Some(_)) = child.try_wait() {
                let why = std::fs::read_to_string(&log).unwrap_or_default();
                let line = why
                    .lines()
                    .rev()
                    .find(|l| l.contains("ERROR") || l.contains("Fatal"))
                    .unwrap_or("rclone mount exited");
                return Err(HubError::Unreachable(line.trim().to_string()));
            }
            if tokio::time::Instant::now() > deadline {
                let _ = child.start_kill();
                return Err(HubError::Unreachable(format!(
                    "{remote} was not mounted within {}s",
                    TOOL_TIMEOUT.as_secs()
                )));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        self.mounted = Some(Mounted::Rclone(at.to_path_buf(), child));
        Ok(())
    }

    /// Unmount, store a refreshed OAuth token, remove credential files.
    /// A linked hub's destination: the other hub's refusal, once it refused.
    pub fn refused(&self) -> Option<tokio::sync::watch::Receiver<Option<String>>> {
        self.refused.clone()
    }

    pub async fn close(&mut self, state: &Arc<AppState>) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(t) = self.forward.take() {
            t.abort();
        }
        match self.mounted.take() {
            Some(Mounted::Kernel(at)) => {
                let mut cmd = Command::new("/usr/bin/umount");
                cmd.env_clear().arg("--").arg(&at);
                if let Err(e) = run_tool(cmd, None, "umount").await {
                    tracing::warn!(error = %e, at = %at.display(), "unmount failed; detaching lazily");
                    lazy_unmount(&at);
                }
            }
            Some(Mounted::Helper {
                at,
                helper,
                rclone_conf,
            }) => {
                let req = mb_disk::helper::Request::Unmount {
                    dir: at.clone(),
                    lazy: false,
                };
                let r = match helper.call(&req).await {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        tracing::warn!(error = %e, at = %at.display(), "unmount failed; detaching lazily");
                        helper
                            .call(&mb_disk::helper::Request::Unmount {
                                dir: at.clone(),
                                lazy: true,
                            })
                            .await
                    }
                };
                // rclone may have refreshed an OAuth token in its copy.
                if let (Ok(Some(v)), Some(conf)) = (r, rclone_conf)
                    && let Some(text) = v.get("rclone_config").and_then(|t| t.as_str())
                {
                    let _ = std::fs::write(&conf, Zeroizing::new(text.to_string()).as_bytes());
                }
            }
            Some(Mounted::Rclone(at, mut child)) => {
                if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGTERM,
                    );
                }
                if tokio::time::timeout(Duration::from_secs(15), child.wait())
                    .await
                    .is_err()
                {
                    let _ = child.start_kill();
                }
                if is_mounted(&at) {
                    lazy_unmount(&at);
                }
            }
            None => {}
        }
        if let Some((id, conf, old)) = self.token_refresh.take() {
            store_refreshed_token(state, &id, &conf, &old).await;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn join_prefix(base: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{prefix}")
    }
}

/// Kinds reached through rclone (cloud drives): their folders can be
/// listed, so the wizard can offer a folder picker.
pub fn is_rclone(spec: &Spec) -> bool {
    matches!(
        spec,
        Spec::Webdav { .. } | Spec::Gdrive { .. } | Spec::Onedrive { .. } | Spec::Rclone { .. }
    )
}

/// Folders directly inside `rel` of a cloud-drive connection, with the
/// secret as typed (not saved): the Add storage wizard's connection test
/// and folder picker. A wrong address or password fails here.
pub async fn list_folders(
    state: &Arc<AppState>,
    spec: &Spec,
    secret: Option<&str>,
    rel: &str,
) -> HubResult<Vec<String>> {
    let rel = rel.trim().trim_matches('/');
    if rel.split('/').any(|c| c == ".." || c == ".")
        || rel.chars().any(char::is_control)
        || rel.contains("//")
    {
        return Err(bad("the folder must be a plain path such as Backups/hub"));
    }
    match spec {
        Spec::Webdav { .. } | Spec::Gdrive { .. } | Spec::Onedrive { .. } | Spec::Rclone { .. } => {
            lsf(state, spec, secret, rel).await
        }
        // The hub's own folders, from the top (`rel` is the path without
        // its leading /).
        Spec::LocalPath { .. } => {
            let dir = Path::new("/").join(rel);
            let top = rel.is_empty();
            tokio::task::spawn_blocking(move || list_dir(&dir, top))
                .await
                .map_err(|e| HubError::Internal(e.into()))?
        }
        // Mounted read-only for the moment it takes to list them.
        Spec::Nfs { .. } | Spec::Smb { .. } => {
            let mut top = spec.clone();
            if let Spec::Nfs { path, .. } | Spec::Smb { path, .. } = &mut top {
                path.clear();
            }
            let mut session = Session::open_trial(state, &top, Mode::Source, secret).await?;
            let r = match &session.access {
                Access::Dir(d) => {
                    let dir = d.join(rel);
                    tokio::task::spawn_blocking(move || list_dir(&dir, false))
                        .await
                        .map_err(|e| HubError::Internal(e.into()))
                        .and_then(|r| r)
                }
                Access::Backend { .. } => Err(bad("not a share")),
            };
            session.close(state).await;
            r
        }
        // Through rclone, below the bucket, container or home folder.
        Spec::Sftp { .. }
        | Spec::S3 { .. }
        | Spec::B2 { .. }
        | Spec::Azure { .. }
        | Spec::Gcs { .. } => {
            let mut at = spec.clone();
            match &mut at {
                Spec::Sftp {
                    host,
                    port,
                    path,
                    host_key,
                    host_key_confirmed,
                    ..
                } => {
                    if secret.is_none() {
                        return Err(bad(
                            "MagpieBox makes this connection's SSH key when you save it: put the key on the server, \
                             then choose the folder with Change on the storage page",
                        ));
                    }
                    // Only for this listing, as for the connection test.
                    if host_key.is_empty() || !*host_key_confirmed {
                        let (key, _) = scan_host_key(state, host, *port).await?;
                        *host_key = key;
                        *host_key_confirmed = true;
                    }
                    // An absolute folder (`/srv/…`) is browsed from the
                    // server's top, a relative one from the user's home.
                    *path = if path.starts_with('/') {
                        format!("/{rel}")
                    } else {
                        rel.to_string()
                    };
                }
                Spec::S3 { prefix, .. }
                | Spec::B2 { prefix, .. }
                | Spec::Azure { prefix, .. }
                | Spec::Gcs { prefix, .. } => *prefix = rel.to_string(),
                _ => {}
            }
            let target = remote_path(&at);
            lsf(state, &at, secret, &target).await
        }
        Spec::Rest { .. } | Spec::Peer { .. } => Err(bad(
            "a rest-server or a linked hub keeps its own folders: there is nothing to choose",
        )),
    }
}

/// A saved storage seen from its top, and the folder it uses there: the
/// folders a backup job can choose inside it are listed as
/// `list_folders(top, folder + "/" + path)`.
pub fn rooted(spec: &Spec) -> (Spec, String) {
    let mut top = spec.clone();
    let base = match &mut top {
        Spec::LocalPath { path } => std::mem::replace(path, "/".into()),
        // An absolute folder stays absolute: listed from the server's top.
        Spec::Sftp { path, .. } if path.starts_with('/') => std::mem::replace(path, "/".into()),
        Spec::Nfs { path, .. }
        | Spec::Smb { path, .. }
        | Spec::Sftp { path, .. }
        | Spec::Webdav { path, .. }
        | Spec::Gdrive { path, .. }
        | Spec::Onedrive { path, .. }
        | Spec::Rclone { path } => std::mem::take(path),
        Spec::S3 { prefix, .. }
        | Spec::B2 { prefix, .. }
        | Spec::Azure { prefix, .. }
        | Spec::Gcs { prefix, .. } => std::mem::take(prefix),
        Spec::Rest { .. } | Spec::Peer { .. } => String::new(),
    };
    (top, base.trim_matches('/').to_string())
}

/// Sub-folders of a directory, for the folder picker: not hidden ones, not
/// links; at the hub's top not its system folders. At most 1000.
fn list_dir(dir: &Path, top: bool) -> HubResult<Vec<String>> {
    const SYSTEM: [&str; 8] = [
        "proc",
        "sys",
        "dev",
        "run",
        "boot",
        "lost+found",
        "bin",
        "sbin",
    ];
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(HubError::NotFound),
        Err(e) => return Err(bad(format!("cannot open {}: {e}", dir.display()))),
    };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && !(top && SYSTEM.contains(&n.as_str())))
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.truncate(1000);
    Ok(v)
}

/// What the connection's own folder holds, read-only: the test of a
/// storage connection added as a source (any kind rclone reaches, so not
/// a local folder, NFS, SMB or rest-server).
pub async fn list_own_folder(
    state: &Arc<AppState>,
    spec: &Spec,
    secret: Option<&str>,
) -> HubResult<Vec<String>> {
    if matches!(
        spec,
        Spec::LocalPath { .. }
            | Spec::Nfs { .. }
            | Spec::Smb { .. }
            | Spec::Rest { .. }
            | Spec::Peer { .. }
    ) {
        return Err(bad("not a connection rclone reaches"));
    }
    lsf(state, spec, secret, &remote_path(spec)).await
}

/// `rclone lsf --dirs-only` of `target` inside the connection's remote;
/// [`HubError::NotFound`] when it does not exist (yet).
async fn lsf(
    state: &Arc<AppState>,
    spec: &Spec,
    secret: Option<&str>,
    target: &str,
) -> HubResult<Vec<String>> {
    let rel = target;
    let tools = Tools::of(state);
    let dir = state
        .cfg
        .connections
        .run_dir
        .join(format!("trial-{}", util::new_id()));
    util::create_private_dir(&dir).map_err(HubError::Internal)?;
    // Dropped at the end: removes the directory with its rclone.conf.
    let s = Session {
        access: Access::Dir(PathBuf::new()),
        dir,
        mounted: None,
        token_refresh: None,
        closed: false,
        forward: None,
        refused: None,
    };
    let (remote, conf) = s.rclone_config(&tools, spec, secret).await?;
    let mut cmd = Command::new(&tools.rclone);
    cmd.env_clear()
        .env("RCLONE_CONFIG", &conf)
        .env("RCLONE_CACHE_DIR", s.dir.join("cache"))
        .args(["lsf", "--dirs-only", "--max-depth", "1"])
        .args(["--contimeout", "15s", "--timeout", "25s"])
        .args(["--low-level-retries", "1", "--retries", "1"])
        .arg(format!("{remote}:{rel}"));
    let out = run_tool(cmd, None, "rclone").await;
    drop(s);
    let out = match out {
        Ok(o) => o,
        Err(HubError::Unreachable(m)) if m.to_lowercase().contains("directory not found") => {
            return Err(HubError::NotFound);
        }
        Err(HubError::Unreachable(m)) => return Err(HubError::Unreachable(explain_rclone(&m))),
        Err(e) => return Err(e),
    };
    let mut v: Vec<String> = out
        .lines()
        .map(|l| l.trim_end_matches('/').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    Ok(v)
}

/// rclone's last error line, with what to change in plain words first.
fn explain_rclone(m: &str) -> String {
    let l = m.to_lowercase();
    let hint = if l.contains("url looks incorrect") || l.contains("/dav/files/") {
        "For Nextcloud the WebDAV URL must end in /remote.php/dav/files/<user>/ (Nextcloud shows it under Files → Settings, bottom left). For another WebDAV server, choose Other WebDAV as the server."
    } else if l.contains("401") || l.contains("unauthorized") {
        "The server refused the user name or password. For Nextcloud or ownCloud, use an app password (Settings → Security) and your login name."
    } else if l.contains("404") || l.contains("not found") {
        "The address or folder was not found. For Nextcloud the WebDAV URL is https://<server>/remote.php/dav/files/<user>/ ."
    } else if l.contains("no such host") || l.contains("server misbehaving") {
        "The server name could not be found. Check the address."
    } else if l.contains("connection refused")
        || l.contains("timeout")
        || l.contains("deadline")
        || l.contains("unreachable")
    {
        "The server did not answer. Check the address and port, and that the hub can reach it."
    } else if l.contains("certificate") || l.contains("x509") || l.contains("tls") {
        "The server's certificate is not trusted. Check the address (https://) and the certificate."
    } else if l.contains("403") || l.contains("forbidden") {
        "The server refused access to this folder."
    } else {
        return m.to_string();
    };
    format!("{hint} ({m})")
}

/// Path inside the rclone remote for this connection's data.
/// The folder inside a mounted share that a connection uses; made when
/// backups will be written there (a new folder chosen in the picker).
fn inside_share(at: &Path, path: &str, writable: bool) -> HubResult<PathBuf> {
    if path.is_empty() {
        return Ok(at.to_path_buf());
    }
    let dir = at.join(path);
    if writable && !dir.is_dir() {
        std::fs::create_dir_all(&dir).map_err(|e| {
            HubError::Unreachable(format!("cannot make the folder {path} on the share: {e}"))
        })?;
    } else if !dir.is_dir() {
        return Err(HubError::Unreachable(format!(
            "the folder {path} is not on the share"
        )));
    }
    Ok(dir)
}

fn remote_path(spec: &Spec) -> String {
    match spec {
        Spec::Webdav { path, .. }
        | Spec::Gdrive { path, .. }
        | Spec::Onedrive { path, .. }
        | Spec::Rclone { path } => path.clone(),
        Spec::Sftp { path, .. } => path.clone(),
        Spec::S3 { bucket, prefix, .. }
        | Spec::B2 { bucket, prefix, .. }
        | Spec::Gcs { bucket, prefix, .. } => join_prefix(bucket, prefix),
        Spec::Azure {
            container, prefix, ..
        } => join_prefix(container, prefix),
        Spec::LocalPath { .. }
        | Spec::Nfs { .. }
        | Spec::Smb { .. }
        | Spec::Rest { .. }
        | Spec::Peer { .. } => String::new(),
    }
}

fn lazy_unmount(at: &Path) {
    let _ = std::process::Command::new("/usr/bin/umount")
        .env_clear()
        .arg("-l")
        .arg("--")
        .arg(at)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        if let Some(t) = self.forward.take() {
            t.abort();
        }
        match self.mounted.take() {
            Some(Mounted::Kernel(at)) => lazy_unmount(&at),
            Some(Mounted::Rclone(at, mut child)) => {
                let _ = child.start_kill();
                lazy_unmount(&at);
            }
            Some(Mounted::Helper { at, helper, .. }) => {
                let _ = helper.call_blocking(&mb_disk::helper::Request::Unmount {
                    dir: at,
                    lazy: true,
                });
            }
            None => {}
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub async fn load_secret(state: &Arc<AppState>, id: &str) -> HubResult<Option<Zeroizing<String>>> {
    let name = secret_name(id);
    let v = state
        .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
        .await?;
    v.map(|b| {
        String::from_utf8(b.to_vec())
            .map(Zeroizing::new)
            .map_err(|_| HubError::Internal(anyhow::anyhow!("stored secret is not UTF-8")))
    })
    .transpose()
}

pub async fn store_secret(state: &Arc<AppState>, id: &str, secret: &str) -> HubResult<()> {
    let (name, v) = (secret_name(id), Zeroizing::new(secret.to_string()));
    state
        .blocking(move |s| s.vault.put_secret(Tier::Data, &name, v.as_bytes()))
        .await
}

/// rclone rewrites `token = …` in its config when it refreshes an OAuth
/// token; keep the new one so the next job does not start from a stale one.
async fn store_refreshed_token(state: &Arc<AppState>, id: &str, conf: &Path, old: &str) {
    let Ok(text) = std::fs::read_to_string(conf).map(Zeroizing::new) else {
        return;
    };
    let Some(new) = text.lines().find_map(|l| {
        l.trim()
            .strip_prefix("token")
            .map(str::trim)
            .and_then(|l| l.strip_prefix('='))
            .map(str::trim)
    }) else {
        return;
    };
    if !new.is_empty() && new != old && token_json(new).is_ok() {
        if let Err(e) = store_secret(state, id, new).await {
            tracing::warn!(error = %e, "could not store the refreshed OAuth token");
        } else {
            tracing::info!(destination = %id, "stored a refreshed OAuth token");
        }
    }
}

// ------------------------------------------------------------- SSH setup

/// A new SSH key pair for an SFTP connection: (private key, public key).
pub async fn generate_ssh_key(
    state: &Arc<AppState>,
    comment: &str,
) -> HubResult<(Zeroizing<String>, String)> {
    let tools = Tools::of(state);
    let dir = state
        .cfg
        .connections
        .run_dir
        .join(format!("keygen-{}", util::new_id()));
    util::create_private_dir(&dir).map_err(HubError::Internal)?;
    let key = dir.join("id");
    let mut cmd = Command::new(tools.sibling("ssh-keygen"));
    cmd.env_clear()
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(&key);
    let r = run_tool(cmd, None, "ssh-keygen").await;
    let out = r.and_then(|_| {
        let private = std::fs::read_to_string(&key).map_err(|e| HubError::Internal(e.into()))?;
        let public = std::fs::read_to_string(key.with_extension("pub"))
            .map_err(|e| HubError::Internal(e.into()))?;
        Ok((Zeroizing::new(private), public.trim().to_string()))
    });
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// The server's host key (`type base64`) and its SHA256 fingerprint, for an
/// admin to compare with the server before trusting it.
pub async fn scan_host_key(
    state: &Arc<AppState>,
    host: &str,
    port: u16,
) -> HubResult<(String, String)> {
    let tools = Tools::of(state);
    let mut cmd = Command::new(tools.sibling("ssh-keyscan"));
    cmd.env_clear().args([
        "-T",
        "10",
        "-t",
        "ed25519,ecdsa,rsa",
        "-p",
        &port.to_string(),
        "--",
        host,
    ]);
    let out = run_tool(cmd, None, "ssh-keyscan").await?;
    let mut keys: Vec<String> = out
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (_, t, k) = (it.next()?, it.next()?, it.next()?);
            Some(format!("{t} {k}"))
        })
        .collect();
    keys.sort_by_key(|k| {
        if k.starts_with("ssh-ed25519") {
            0
        } else if k.starts_with("ecdsa") {
            1
        } else {
            2
        }
    });
    let key = keys
        .into_iter()
        .next()
        .ok_or_else(|| HubError::Unreachable(format!("no SSH host key from {host}:{port}")))?;
    Ok((key.clone(), fingerprint(state, &key).await?))
}

pub async fn fingerprint(state: &Arc<AppState>, key: &str) -> HubResult<String> {
    let tools = Tools::of(state);
    let mut cmd = Command::new(tools.sibling("ssh-keygen"));
    cmd.env_clear().args(["-l", "-E", "sha256", "-f", "-"]);
    let out = run_tool(cmd, Some(format!("{key}\n").as_bytes()), "ssh-keygen -l").await?;
    out.split_whitespace()
        .nth(1)
        .map(str::to_string)
        .ok_or_else(|| HubError::Internal(anyhow::anyhow!("unexpected ssh-keygen output")))
}

/// The admin's NFS options, plus `nolock` for an NFSv3 mount that does not
/// choose its locking: v3 locking needs a local rpcbind, which the installer
/// turns off because it listens on every interface (finding F-001). restic
/// does its own locking with lock files, so it needs no NFS locks. NFSv4
/// locks inside the protocol and needs no rpcbind at all.
fn nfs_options(options: &str) -> Vec<String> {
    let mut o: Vec<String> = options
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect();
    let v3 = o.iter().any(|x| {
        let x = x.to_ascii_lowercase();
        x == "v3" || x == "vers=3" || x == "nfsvers=3"
    });
    let chosen = o.iter().any(|x| {
        let x = x.to_ascii_lowercase();
        x == "lock" || x == "nolock" || x.starts_with("local_lock=")
    });
    if v3 && !chosen {
        o.push("nolock".into());
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_inside_a_share() {
        let nfs = |path: &str| Spec::Nfs {
            server: "nas.lan".into(),
            export: "/srv/backup".into(),
            options: String::new(),
            path: path.into(),
        };
        assert_eq!(
            nfs("").validated().unwrap().location("x"),
            "nas.lan:/srv/backup"
        );
        let v = nfs("/hub/a/").validated().unwrap();
        assert_eq!(v.location("x"), "nas.lan:/srv/backup/hub/a");
        assert!(nfs("../etc").validated().is_err());
        // Old settings without the field still read.
        let old: Spec =
            serde_json::from_str(r#"{"kind":"smb","server":"nas","share":"b"}"#).unwrap();
        assert!(matches!(old, Spec::Smb { ref path, .. } if path.is_empty()));
        assert!(!serde_json::to_string(&nfs("")).unwrap().contains("path"));

        let d = tempfile::tempdir().unwrap();
        assert_eq!(inside_share(d.path(), "", false).unwrap(), d.path());
        assert!(
            inside_share(d.path(), "new/one", false).is_err(),
            "read-only: never made"
        );
        assert_eq!(
            inside_share(d.path(), "new/one", true).unwrap(),
            d.path().join("new/one")
        );
        assert!(d.path().join("new/one").is_dir());
    }

    #[test]
    fn nfs_v3_gets_nolock_unless_locking_is_chosen() {
        assert_eq!(nfs_options("vers=3"), ["vers=3", "nolock"]);
        assert_eq!(
            nfs_options("nfsvers=3, timeo=50"),
            ["nfsvers=3", "timeo=50", "nolock"]
        );
        assert_eq!(nfs_options("vers=3,lock"), ["vers=3", "lock"]);
        assert_eq!(nfs_options("v3,local_lock=all"), ["v3", "local_lock=all"]);
        assert_eq!(nfs_options("vers=4.2"), ["vers=4.2"]);
        assert!(nfs_options("").is_empty());
    }

    fn v(j: serde_json::Value) -> HubResult<Spec> {
        serde_json::from_value::<Spec>(j)
            .map_err(|e| bad(e.to_string()))?
            .validated()
    }

    #[test]
    fn specs_are_validated_and_normalised() {
        let s = v(serde_json::json!({"kind": "s3", "endpoint": "https://minio.lan:9000/", "bucket": "mb-backups", "prefix": "/site1/", "access_key_id": "AK1"})).unwrap();
        assert_eq!(
            s.location("x"),
            "s3:https://minio.lan:9000/mb-backups/site1"
        );
        assert!(v(serde_json::json!({"kind": "s3", "endpoint": "h", "bucket": "UPPER", "access_key_id": "a"})).is_err());
        assert!(v(serde_json::json!({"kind": "s3", "endpoint": "h", "bucket": "b-1", "access_key_id": "a", "extra": 1})).is_err(), "unknown field");
        // Values reach config files and mount options: no injection.
        assert!(
            v(serde_json::json!({"kind": "sftp", "host": "h", "user": "u -oProxyCommand=x"}))
                .is_err()
        );
        assert!(
            v(serde_json::json!({"kind": "sftp", "host": "-oProxyCommand=x", "user": "u"}))
                .is_err()
        );
        assert!(
            v(serde_json::json!({"kind": "webdav", "url": "https://c/x\nfoo = bar", "user": "u"}))
                .is_err()
        );
        assert!(
            v(serde_json::json!({"kind": "nfs", "server": "nas", "export": "/x", "options": "rw"}))
                .is_err()
        );
        assert!(v(serde_json::json!({"kind": "smb", "server": "nas", "share": "b", "options": "credentials=/etc/x"})).is_err());
        assert!(
            v(serde_json::json!({"kind": "rest", "url": "https://user:pw@h/"})).is_err(),
            "credentials go in the vault"
        );
        assert!(v(serde_json::json!({"kind": "webdav", "url": "https://c/", "user": "u", "path": "a/../b"})).is_err());
        let r =
            v(serde_json::json!({"kind": "rest", "url": "https://h:8000/", "append_only": true}))
                .unwrap();
        assert!(r.append_only() && !r.can_be_source());
        assert_eq!(r.repo_rel_path("S"), "magpiebox-S");
        let n = v(serde_json::json!({"kind": "nfs", "server": "10.0.0.5", "export": "/srv/b/"}))
            .unwrap();
        assert_eq!(n.location("x"), "10.0.0.5:/srv/b");
    }

    #[test]
    fn secrets_per_kind() {
        let w = v(serde_json::json!({"kind": "webdav", "url": "https://c/", "user": "u"})).unwrap();
        assert!(w.check_secret("").is_err());
        assert!(w.check_secret("a\nb").is_err());
        let g = v(serde_json::json!({"kind": "gdrive"})).unwrap();
        let printed = "Paste the following into your remote machine --->\n{\"access_token\":\"x\",\"refresh_token\":\"y\"}\n<---End paste";
        assert_eq!(
            g.check_secret(printed).unwrap(),
            r#"{"access_token":"x","refresh_token":"y"}"#
        );
        assert!(g.check_secret("{}").is_err());
        let r = v(serde_json::json!({"kind": "rclone"})).unwrap();
        assert!(
            r.check_secret("[pcloud]\ntype = pcloud\ntoken = {}\n")
                .is_ok()
        );
        assert!(r.check_secret("[a]\ntype = x\n[b]\ntype = y").is_err());
        assert!(r.check_secret("type = x").is_err());
        let rest = v(serde_json::json!({"kind": "rest", "url": "http://h"})).unwrap();
        assert!(rest.check_secret("").is_ok(), "no username: no password");
    }

    #[test]
    fn backend_urls_join_repositories() {
        let j = |url: &str| {
            Access::Backend {
                url: url.into(),
                env: vec![],
                args: vec![],
            }
            .join("magpiebox/repos/S")
            .0
        };
        assert_eq!(
            j("rclone:nc:"),
            PathBuf::from("rclone:nc:magpiebox/repos/S")
        );
        assert_eq!(
            j("rclone:nc:photos/"),
            PathBuf::from("rclone:nc:photos/magpiebox/repos/S")
        );
        assert_eq!(
            j("b2:bucket:"),
            PathBuf::from("b2:bucket:magpiebox/repos/S")
        );
        assert_eq!(j("s3:h/b/p"), PathBuf::from("s3:h/b/p/magpiebox/repos/S"));
        assert_eq!(j("sftp:u@h:"), PathBuf::from("sftp:u@h:magpiebox/repos/S"));
        assert_eq!(
            known_hosts_line("h", 2222, "ssh-ed25519 AAA"),
            "[h]:2222 ssh-ed25519 AAA\n"
        );
        assert_eq!(host_key_algorithms("ssh-ed25519"), "ssh-ed25519");
        assert_eq!(
            host_key_algorithms("ssh-rsa"),
            "rsa-sha2-512 rsa-sha2-256 ssh-rsa"
        );
    }
}
