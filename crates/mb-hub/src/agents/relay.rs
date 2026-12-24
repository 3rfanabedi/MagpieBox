//! A job's repository endpoint for an agent (ADR-007 §3). The agent port
//! forwards `/agent/v1/repo/<token>/…` ([`super::http`]) either to
//! `rclone serve restic --append-only` on a Unix socket in a 0700 directory
//! (folders, USB disks, NFS/SMB, rclone remotes, S3, B2, Azure, GCS, SFTP),
//! or, for a rest-server, straight to the server with the hub's credentials
//! and the same append-only rules enforced by the hub. The agent can add
//! data and snapshots but never delete or overwrite; the hub prunes on its
//! own. Storage credentials stay on the hub (rclone gets them through its
//! environment, never its command line).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use tokio::process::{Child, Command};
use zeroize::Zeroizing;

use crate::{
    error::{HubError, HubResult},
    state::AppState,
    util,
};

type Env = Vec<(String, Zeroizing<String>)>;

/// Where an agent's repository requests go.
#[derive(Debug, Clone)]
pub struct Route {
    pub agent_id: String,
    pub upstream: Upstream,
}

#[derive(Debug, Clone)]
pub enum Upstream {
    /// A restic REST server on this socket (`rclone serve restic`, or the
    /// forwarder to a linked hub), with the repository below this path.
    Socket(PathBuf, String),
    /// A rest-server repository, reached by the hub.
    Rest(Arc<RestUpstream>),
}

/// A rest-server repository: its URL (ending in `/`) and the hub's login.
pub struct RestUpstream {
    pub base: String,
    pub client: reqwest::Client,
    pub login: Option<(String, Zeroizing<String>)>,
}

impl std::fmt::Debug for RestUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestUpstream")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// The running endpoint; dropping it stops rclone and removes the route.
#[derive(Debug)]
pub struct Relay {
    state: Arc<AppState>,
    pub token: String,
    dir: Option<PathBuf>,
    child: Option<Child>,
}

/// How a repository location is served to an agent.
#[derive(Debug, PartialEq)]
enum Plan {
    /// `rclone serve restic <remote>` with this environment.
    Rclone { remote: OsString, env: Env },
    /// Already a REST server on a socket (a linked hub's destination).
    Unix { socket: PathBuf, prefix: String },
    Rest {
        url: String,
        login: Option<(String, Zeroizing<String>)>,
        cacert: Option<PathBuf>,
    },
}

fn env_get<'a>(env: &'a [(String, Zeroizing<String>)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The value after `flag` in restic's backend arguments, e.g. `-o
/// sftp.command=…` or `--cacert <file>`.
fn arg_after<'a>(args: &'a [OsString], flag: &str, prefix: &str) -> Option<&'a str> {
    args.windows(2)
        .filter(|w| w[0] == flag)
        .find_map(|w| w[1].to_str()?.strip_prefix(prefix))
}

/// An rclone remote named `mb`, configured through its environment.
fn mb_remote(path: &str, settings: &[(&str, Option<&str>)]) -> Plan {
    let env = settings
        .iter()
        .filter_map(|(k, v)| {
            v.map(|v| {
                (
                    format!("RCLONE_CONFIG_MB_{}", k.to_ascii_uppercase()),
                    Zeroizing::new(v.to_string()),
                )
            })
        })
        .collect();
    Plan::Rclone {
        remote: format!("mb:{}", path.trim_start_matches('/')).into(),
        env,
    }
}

/// `bucket:/prefix` or `bucket:prefix` → `bucket/prefix`.
fn colon_path(s: &str) -> String {
    match s.split_once(':') {
        Some((b, p)) => format!("{b}/{}", p.trim_start_matches('/')),
        None => s.to_string(),
    }
}

fn plan(
    location: &Path,
    env: &[(String, Zeroizing<String>)],
    args: &[OsString],
) -> HubResult<Plan> {
    if location.is_absolute() {
        return Ok(Plan::Rclone {
            remote: location.as_os_str().to_owned(),
            env: env.to_vec(),
        });
    }
    let l = location
        .to_str()
        .ok_or_else(|| HubError::BadRequest("repository location is not UTF-8".into()))?;
    let (kind, rest) = l.split_once(':').unwrap_or((l, ""));
    let missing = |what: &str| HubError::Conflict(format!("the {kind} storage has no {what}"));
    Ok(match kind {
        "rclone" => Plan::Rclone {
            remote: rest.into(),
            env: env.to_vec(),
        },
        "s3" => {
            // s3:https://host:port/bucket/prefix or s3:host/bucket/prefix
            let (scheme, after) = match rest.split_once("://") {
                Some((s, a)) => (s, a),
                None => ("https", rest),
            };
            let (host, path) = after.split_once('/').unwrap_or((after, ""));
            let endpoint = format!("{scheme}://{host}");
            let provider = if host.ends_with("amazonaws.com") {
                "AWS"
            } else {
                "Other"
            };
            mb_remote(
                path,
                &[
                    ("type", Some("s3")),
                    ("provider", Some(provider)),
                    ("endpoint", Some(&endpoint)),
                    ("env_auth", Some("false")),
                    ("access_key_id", env_get(env, "AWS_ACCESS_KEY_ID")),
                    ("secret_access_key", env_get(env, "AWS_SECRET_ACCESS_KEY")),
                    ("region", env_get(env, "AWS_DEFAULT_REGION")),
                    ("no_check_bucket", Some("true")),
                ],
            )
        }
        "b2" => mb_remote(
            &colon_path(rest),
            &[
                ("type", Some("b2")),
                ("account", env_get(env, "B2_ACCOUNT_ID")),
                ("key", env_get(env, "B2_ACCOUNT_KEY")),
            ],
        ),
        "azure" => mb_remote(
            &colon_path(rest),
            &[
                ("type", Some("azureblob")),
                ("account", env_get(env, "AZURE_ACCOUNT_NAME")),
                ("key", env_get(env, "AZURE_ACCOUNT_KEY")),
            ],
        ),
        "gs" => mb_remote(
            &colon_path(rest),
            &[
                ("type", Some("google cloud storage")),
                ("project_number", env_get(env, "GOOGLE_PROJECT_ID")),
                (
                    "service_account_file",
                    env_get(env, "GOOGLE_APPLICATION_CREDENTIALS"),
                ),
                ("bucket_policy_only", Some("true")),
            ],
        ),
        "sftp" => {
            // The hub's own ssh command (key, pinned host key), which
            // ends in `user@host -s sftp`; rclone adds `-s sftp` itself.
            let cmd =
                arg_after(args, "-o", "sftp.command=").ok_or_else(|| missing("ssh command"))?;
            let ssh = cmd.strip_suffix(" -s sftp").unwrap_or(cmd);
            let path = rest.split_once(':').map_or("", |(_, p)| p);
            Plan::Rclone {
                remote: format!("mb:{path}").into(),
                env: [
                    ("TYPE", "sftp"),
                    ("SSH", ssh),
                    ("SHELL_TYPE", "none"),
                    ("DISABLE_HASHCHECK", "true"),
                ]
                .iter()
                .map(|(k, v)| {
                    (
                        format!("RCLONE_CONFIG_MB_{k}"),
                        Zeroizing::new(v.to_string()),
                    )
                })
                .collect(),
            }
        }
        "rest" if rest.starts_with("http+unix://") => {
            // rest:http+unix:///path/to.sock:/repo/
            let (socket, repo) = rest["http+unix://".len()..]
                .split_once(":/")
                .ok_or_else(|| missing("socket"))?;
            Plan::Unix {
                socket: PathBuf::from(socket),
                prefix: repo.trim_end_matches('/').to_string(),
            }
        }
        "rest" => {
            let url = if rest.ends_with('/') {
                rest.to_string()
            } else {
                format!("{rest}/")
            };
            Plan::Rest {
                url,
                login: env_get(env, "RESTIC_REST_USERNAME").map(|u| {
                    (
                        u.to_string(),
                        Zeroizing::new(
                            env_get(env, "RESTIC_REST_PASSWORD")
                                .unwrap_or("")
                                .to_string(),
                        ),
                    )
                }),
                cacert: arg_after(args, "--cacert", "").map(PathBuf::from),
            }
        }
        other => {
            return Err(HubError::Conflict(format!(
                "agent backups to {other} storage are not supported"
            )));
        }
    })
}

fn rest_client(cacert: Option<&Path>) -> HubResult<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut b = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent(concat!("mb-hub/", env!("CARGO_PKG_VERSION")));
    if let Some(f) = cacert {
        let pem = std::fs::read(f).map_err(|e| HubError::Internal(e.into()))?;
        let ca = reqwest::Certificate::from_pem(&pem).map_err(|e| HubError::Internal(e.into()))?;
        b = b.tls_certs_only([ca]);
    }
    b.build().map_err(|e| HubError::Internal(e.into()))
}

impl Relay {
    /// Serve `repo` (the job's repository) for `agent_id`.
    pub async fn start(
        state: &Arc<AppState>,
        agent_id: &str,
        repo: &mb_restic::Repo,
    ) -> HubResult<Relay> {
        let token = util::random_token::<24>();
        let route = |upstream| Route {
            agent_id: agent_id.to_string(),
            upstream,
        };
        let (remote, env) = match plan(&repo.location, repo.env(), repo.args())? {
            Plan::Rest { url, login, cacert } => {
                let up = RestUpstream {
                    base: url,
                    client: rest_client(cacert.as_deref())?,
                    login,
                };
                state
                    .agents
                    .add_route(token.clone(), route(Upstream::Rest(Arc::new(up))));
                return Ok(Relay {
                    state: state.clone(),
                    token,
                    dir: None,
                    child: None,
                });
            }
            Plan::Unix { socket, prefix } => {
                state
                    .agents
                    .add_route(token.clone(), route(Upstream::Socket(socket, prefix)));
                return Ok(Relay {
                    state: state.clone(),
                    token,
                    dir: None,
                    child: None,
                });
            }
            Plan::Rclone { remote, env } => (remote, env),
        };
        let (dir, socket, child) = serve_rclone(state, &remote, &env, true).await?;
        state.agents.add_route(
            token.clone(),
            route(Upstream::Socket(socket, String::new())),
        );
        Ok(Relay {
            state: state.clone(),
            token,
            dir: Some(dir),
            child: Some(child),
        })
    }
    /// `/agent/v1/repo/<token>/`: what the agent puts after the hub URL.
    pub fn path(&self) -> String {
        format!("{}/repo/{}/", mb_proto::agent::PREFIX, self.token)
    }

    pub async fn stop(mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.start_kill();
            let _ = c.wait().await;
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.state.agents.remove_route(&self.token);
        if let Some(c) = self.child.as_mut() {
            let _ = c.start_kill();
        }
        if let Some(d) = &self.dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// The rclone remote (and its environment) for a repository location, for
/// serving it with [`serve_rclone`]; rest-servers cannot be served so.
pub(crate) fn rclone_remote(
    location: &Path,
    env: &[(String, Zeroizing<String>)],
    args: &[OsString],
) -> HubResult<(OsString, Env)> {
    match plan(location, env, args)? {
        Plan::Rclone { remote, env } => Ok((remote, env)),
        _ => Err(HubError::Conflict(
            "a rest-server destination cannot be shared with another hub".into(),
        )),
    }
}

/// `rclone serve restic <remote>` on a socket in a new 0700 folder (with
/// `--append-only` for agents; a linked hub prunes its own repositories).
pub(crate) async fn serve_rclone(
    state: &Arc<AppState>,
    remote: &std::ffi::OsStr,
    env: &[(String, Zeroizing<String>)],
    append_only: bool,
) -> HubResult<(PathBuf, PathBuf, Child)> {
    let dir = state
        .cfg
        .connections
        .run_dir
        .join(format!("relay-{}", util::new_id()));
    util::create_private_dir(&dir).map_err(HubError::Internal)?;
    let socket = dir.join("restic.sock");
    let mut addr = OsString::from("unix://");
    addr.push(socket.as_os_str());
    let mut cmd = Command::new(&state.cfg.connections.rclone);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("RCLONE_CONFIG", "/dev/null")
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .arg("serve")
        .arg("restic")
        .arg(remote)
        .arg("--addr")
        .arg(addr)
        .args(append_only.then_some("--append-only"))
        .arg("--cache-objects=false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| HubError::Internal(anyhow::anyhow!("start rclone serve restic: {e}")))?;
    for _ in 0..100 {
        if socket.exists() {
            return Ok((dir, socket, child));
        }
        if let Ok(Some(status)) = child.try_wait() {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let _ = e.read_to_string(&mut err).await;
            }
            let _ = std::fs::remove_dir_all(&dir);
            return Err(HubError::Internal(anyhow::anyhow!(
                "rclone serve restic exited ({status}): {}",
                err.lines().last().unwrap_or("")
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    Err(HubError::Internal(anyhow::anyhow!(
        "rclone serve restic did not start within 10 s"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(k: &str, v: &str) -> (String, Zeroizing<String>) {
        (k.to_string(), Zeroizing::new(v.to_string()))
    }

    fn rclone(p: Plan) -> (String, Vec<(String, String)>) {
        match p {
            Plan::Rclone { remote, env } => (
                remote.into_string().unwrap(),
                env.into_iter().map(|(k, v)| (k, v.to_string())).collect(),
            ),
            p => panic!("not rclone: {p:?}"),
        }
    }

    fn has(env: &[(String, String)], k: &str, v: &str) -> bool {
        env.iter().any(|(a, b)| a == k && b == v)
    }

    #[test]
    fn folders_and_rclone_remotes_pass_through() {
        let (r, _) = rclone(plan(Path::new("/mnt/usb/magpiebox/repos/S"), &[], &[]).unwrap());
        assert_eq!(r, "/mnt/usb/magpiebox/repos/S");
        let env = [z("RCLONE_CONFIG", "/run/x/rclone.conf")];
        let (r, e) =
            rclone(plan(Path::new("rclone:dav:Backups/magpiebox/repos/S"), &env, &[]).unwrap());
        assert_eq!(r, "dav:Backups/magpiebox/repos/S");
        assert!(has(&e, "RCLONE_CONFIG", "/run/x/rclone.conf"));
    }

    #[test]
    fn object_stores_become_an_rclone_remote_with_credentials_in_the_environment() {
        let env = [
            z("AWS_ACCESS_KEY_ID", "AKID"),
            z("AWS_SECRET_ACCESS_KEY", "<test-secret>"),
            z("AWS_DEFAULT_REGION", "eu-west-1"),
        ];
        let (r, e) = rclone(
            plan(
                Path::new("s3:https://minio.lan:9000/bkt/site1/magpiebox/repos/S"),
                &env,
                &[],
            )
            .unwrap(),
        );
        assert_eq!(r, "mb:bkt/site1/magpiebox/repos/S");
        assert!(has(&e, "RCLONE_CONFIG_MB_TYPE", "s3"));
        assert!(has(&e, "RCLONE_CONFIG_MB_PROVIDER", "Other"));
        assert!(has(
            &e,
            "RCLONE_CONFIG_MB_ENDPOINT",
            "https://minio.lan:9000"
        ));
        assert!(has(
            &e,
            "RCLONE_CONFIG_MB_SECRET_ACCESS_KEY",
            "<test-secret>"
        ));
        assert!(has(&e, "RCLONE_CONFIG_MB_REGION", "eu-west-1"));
        let (r, e) = rclone(
            plan(
                Path::new("s3:s3.amazonaws.com/bkt/magpiebox/repos/S"),
                &env,
                &[],
            )
            .unwrap(),
        );
        assert_eq!(r, "mb:bkt/magpiebox/repos/S");
        assert!(has(&e, "RCLONE_CONFIG_MB_PROVIDER", "AWS"));
        assert!(has(
            &e,
            "RCLONE_CONFIG_MB_ENDPOINT",
            "https://s3.amazonaws.com"
        ));

        let env = [z("B2_ACCOUNT_ID", "acc"), z("B2_ACCOUNT_KEY", "<k>")];
        let (r, e) = rclone(plan(Path::new("b2:bkt:pre/magpiebox/repos/S"), &env, &[]).unwrap());
        assert_eq!(r, "mb:bkt/pre/magpiebox/repos/S");
        assert!(
            has(&e, "RCLONE_CONFIG_MB_ACCOUNT", "acc") && has(&e, "RCLONE_CONFIG_MB_KEY", "<k>")
        );

        let env = [
            z("AZURE_ACCOUNT_NAME", "acct"),
            z("AZURE_ACCOUNT_KEY", "<k>"),
        ];
        let (r, e) =
            rclone(plan(Path::new("azure:ctr:/pre/magpiebox/repos/S"), &env, &[]).unwrap());
        assert_eq!(r, "mb:ctr/pre/magpiebox/repos/S");
        assert!(has(&e, "RCLONE_CONFIG_MB_TYPE", "azureblob"));

        let env = [
            z("GOOGLE_PROJECT_ID", "proj"),
            z("GOOGLE_APPLICATION_CREDENTIALS", "/run/x/gcs.json"),
        ];
        let (r, e) = rclone(plan(Path::new("gs:bkt:/magpiebox/repos/S"), &env, &[]).unwrap());
        assert_eq!(r, "mb:bkt/magpiebox/repos/S");
        assert!(has(
            &e,
            "RCLONE_CONFIG_MB_SERVICE_ACCOUNT_FILE",
            "/run/x/gcs.json"
        ));
        // Nothing secret on rclone's command line.
        assert!(!r.contains("<k>"));
    }

    #[test]
    fn sftp_reuses_the_hubs_pinned_ssh_command() {
        let args = vec![
            OsString::from("-o"),
            OsString::from(
                "sftp.command=/usr/bin/ssh -p 22 -i /run/x/key -o StrictHostKeyChecking=yes bk@nas -s sftp",
            ),
        ];
        let (r, e) = rclone(
            plan(
                Path::new("sftp:bk@nas:/srv/b/magpiebox/repos/S"),
                &[],
                &args,
            )
            .unwrap(),
        );
        assert_eq!(r, "mb:/srv/b/magpiebox/repos/S");
        assert!(has(
            &e,
            "RCLONE_CONFIG_MB_SSH",
            "/usr/bin/ssh -p 22 -i /run/x/key -o StrictHostKeyChecking=yes bk@nas"
        ));
        assert!(plan(Path::new("sftp:bk@nas:/x"), &[], &[]).is_err());
    }

    #[test]
    fn rest_server_is_reached_by_the_hub() {
        let env = [
            z("RESTIC_REST_USERNAME", "u"),
            z("RESTIC_REST_PASSWORD", "<p>"),
        ];
        let args = vec![OsString::from("--cacert"), OsString::from("/run/x/ca.pem")];
        match plan(
            Path::new("rest:https://rest.lan:8000/magpiebox-S"),
            &env,
            &args,
        )
        .unwrap()
        {
            Plan::Rest { url, login, cacert } => {
                assert_eq!(url, "https://rest.lan:8000/magpiebox-S/");
                assert_eq!(login.unwrap().0, "u");
                assert_eq!(cacert.unwrap(), PathBuf::from("/run/x/ca.pem"));
            }
            p => panic!("{p:?}"),
        }
        assert!(plan(Path::new("swift:x"), &[], &[]).is_err());
        // A linked hub's destination: the forwarder's socket, repo below it.
        assert_eq!(
            plan(
                Path::new("rest:http+unix:///run/mb/job-1/peer.sock:/0123"),
                &[],
                &[]
            )
            .unwrap(),
            Plan::Unix {
                socket: PathBuf::from("/run/mb/job-1/peer.sock"),
                prefix: "0123".into()
            }
        );
    }
}
