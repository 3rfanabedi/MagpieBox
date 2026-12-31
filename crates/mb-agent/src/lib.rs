//! MagpieBox agent (ADR-007): enrols with a hub, polls it for jobs over
//! mutual TLS, and runs restic on this machine. Backup data goes through the
//! hub's agent port into a repository the hub prepared; the agent cannot
//! delete anything there.

mod db;
mod guests;
pub mod os;
mod pin;

/// `mb-agent xapi-export` (run by restic during an XCP-ng backup).
pub async fn xapi_export() -> std::result::Result<(), String> {
    guests::xapi_export().await
}

/// `mb-agent vmware-export` (run by restic during a VMware backup).
pub async fn vmware_export() -> std::result::Result<(), String> {
    guests::vmware_export().await
}
pub mod host;
pub mod job;
pub mod probe;
#[cfg(windows)]
pub mod service;
pub mod upgrade;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use mb_proto::agent::{
    Assignment, EnrollRequest, EnrollResponse, Poll, RENEW_HEADER, RenewRequest, RenewResponse,
};
use serde::{Deserialize, Serialize};

/// Files in the agent's directory (default `/etc/magpiebox-agent`).
pub const CA_FILE: &str = "ca.pem";
pub const KEY_FILE: &str = "agent.key";
pub const CERT_FILE: &str = "agent.crt";
/// Certificate and key in one file, for restic's `--tls-client-cert`.
pub const CLIENT_PEM: &str = "client.pem";
pub const STATE_FILE: &str = "agent.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Enrolled {
    pub url: String,
    pub agent_id: String,
    pub name: String,
}

/// Everything the agent needs at run time.
#[derive(Debug, Clone)]
pub struct Agent {
    pub dir: PathBuf,
    pub state: Enrolled,
    /// The restic binary; scratch and cache space for it.
    pub restic: PathBuf,
    pub work_dir: PathBuf,
    /// Rebuilt when the certificate is renewed.
    client: Arc<RwLock<reqwest::Client>>,
    /// The hub asked for a certificate renewal on the last poll.
    renew_wanted: Arc<AtomicBool>,
    /// The last failed renewal: retried at most hourly.
    renew_failed_at: Arc<RwLock<Option<std::time::Instant>>>,
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut f = os::create_private(path).with_context(|| format!("create {}", path.display()))?;
    f.write_all(data)?;
    Ok(())
}

/// Replace `path` atomically (write a private temporary file, then rename),
/// so a crash never leaves a half-written certificate or key.
fn replace_private(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("new");
    write_private(&tmp, data)?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

fn new_csr() -> Result<(rcgen::KeyPair, String)> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "mb-agent");
    let csr = params.serialize_request(&key)?.pem()?;
    Ok((key, csr))
}

fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn base_client(ca_pem: &[u8]) -> Result<reqwest::ClientBuilder> {
    install_crypto();
    let ca = reqwest::Certificate::from_pem(ca_pem).context("the hub CA file")?;
    Ok(reqwest::Client::builder()
        .tls_certs_only([ca])
        .connect_timeout(Duration::from_secs(20))
        .user_agent(concat!("mb-agent/", env!("CARGO_PKG_VERSION"))))
}

/// Where the enrolling agent gets the hub's agent CA.
#[derive(Debug)]
pub enum CaSource<'a> {
    /// A file the installer fetched with a pinned key.
    File(&'a Path),
    /// Fetch it from the hub, trusting only this key pin (`sha256//…`).
    Pin(&'a str),
}

/// Enrol with `token`: create a key, send a certificate request, store
/// the certificate.
pub async fn enroll(
    dir: &Path,
    url: &str,
    ca: CaSource<'_>,
    token: &str,
    restic: &Path,
) -> Result<Enrolled> {
    let url = url.trim_end_matches('/').to_string();
    if !url.starts_with("https://") {
        bail!("the hub URL must start with https://");
    }
    os::private_dir(dir).with_context(|| format!("create {}", dir.display()))?;
    let ca_pem = match ca {
        CaSource::File(f) => std::fs::read(f).with_context(|| format!("read {}", f.display()))?,
        CaSource::Pin(p) => pin::fetch_ca(&url, p).await?,
    };
    if !matches!(ca, CaSource::File(f) if f == dir.join(CA_FILE)) {
        std::fs::write(dir.join(CA_FILE), &ca_pem)?;
    }
    let (key, csr) = new_csr()?;
    let client = base_client(&ca_pem)?.build()?;
    let host = host::info(restic).await;
    let resp = client
        .post(format!("{url}{}/enroll", mb_proto::agent::PREFIX))
        .json(&EnrollRequest {
            token: token.trim().to_string(),
            csr_pem: csr,
            host,
        })
        .send()
        .await
        .with_context(|| format!("connect to {url}"))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("the hub refused the token (unknown, already used or expired); create a new one");
    }
    if !resp.status().is_success() {
        bail!(
            "enrolment failed: {} {}",
            resp.status(),
            resp.text().await.unwrap_or_default()
        );
    }
    let r: EnrollResponse = resp.json().await?;
    write_private(&dir.join(KEY_FILE), key.serialize_pem().as_bytes())?;
    std::fs::write(dir.join(CERT_FILE), &r.cert_pem)?;
    write_private(
        &dir.join(CLIENT_PEM),
        format!("{}{}", r.cert_pem, key.serialize_pem()).as_bytes(),
    )?;
    std::fs::write(dir.join(CA_FILE), &r.ca_pem)?;
    let state = Enrolled {
        url,
        agent_id: r.agent_id,
        name: r.name,
    };
    std::fs::write(dir.join(STATE_FILE), serde_json::to_vec_pretty(&state)?)?;
    Ok(state)
}

impl Agent {
    pub fn load(dir: &Path, restic: PathBuf, work_dir: PathBuf) -> Result<Agent> {
        let state: Enrolled =
            serde_json::from_slice(&std::fs::read(dir.join(STATE_FILE)).with_context(|| {
                format!("not enrolled ({} missing)", dir.join(STATE_FILE).display())
            })?)?;
        let client = Self::client_from(dir)?;
        for d in [
            work_dir.clone(),
            work_dir.join("tmp"),
            work_dir.join("cache"),
        ] {
            os::private_dir(&d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(Agent {
            dir: dir.to_path_buf(),
            state,
            restic,
            work_dir,
            client: Arc::new(RwLock::new(client)),
            renew_wanted: Arc::default(),
            renew_failed_at: Arc::default(),
        })
    }

    fn client_from(dir: &Path) -> Result<reqwest::Client> {
        let ca = std::fs::read(dir.join(CA_FILE))?;
        let identity = reqwest::Identity::from_pem(&std::fs::read(dir.join(CLIENT_PEM))?)
            .context("the agent's certificate and key")?;
        Ok(base_client(&ca)?
            .identity(identity)
            // Long-polls wait up to 25 s on the hub.
            .timeout(Duration::from_secs(120))
            .build()?)
    }

    pub(crate) fn client(&self) -> reqwest::Client {
        self.client
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn try_renew(&self) {
        let recent = self
            .renew_failed_at
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(3600));
        if recent {
            return;
        }
        if let Err(e) = self.renew().await {
            tracing::warn!(
                error = format!("{e:#}"),
                "certificate renewal failed; retrying in an hour"
            );
            *self
                .renew_failed_at
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(std::time::Instant::now());
        }
    }

    /// Get a certificate for a new key from the hub and switch to it. The
    /// hub keeps accepting the old one until the new one is first used, so
    /// a failure anywhere here leaves the agent working.
    pub async fn renew(&self) -> Result<String> {
        let (key, csr) = new_csr()?;
        let resp = self
            .client()
            .post(self.url("/renew"))
            .json(&RenewRequest { csr_pem: csr })
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("renewal refused: {}", resp.status());
        }
        let r: RenewResponse = resp.json().await?;
        let key_pem = key.serialize_pem();
        // client.pem is what restic and this agent use: replace it last.
        replace_private(&self.dir.join(KEY_FILE), key_pem.as_bytes())?;
        replace_private(&self.dir.join(CERT_FILE), r.cert_pem.as_bytes())?;
        replace_private(&self.dir.join(CA_FILE), r.ca_pem.as_bytes())?;
        replace_private(
            &self.dir.join(CLIENT_PEM),
            format!("{}{key_pem}", r.cert_pem).as_bytes(),
        )?;
        let client = Self::client_from(&self.dir)?;
        *self
            .client
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = client;
        tracing::info!(valid_until = %r.not_after, "certificate renewed");
        Ok(r.not_after)
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}{}{}", self.state.url, mb_proto::agent::PREFIX, path)
    }

    /// One poll: `Some` when the hub has a job.
    pub async fn poll(&self) -> Result<Option<Assignment>> {
        let mut host = host::info(&self.restic).await;
        host.upgrade = upgrade::report(&self.dir);
        let resp = self
            .client()
            .post(self.url("/poll"))
            .json(&Poll {
                host,
                running_job: None,
            })
            .send()
            .await?;
        if resp.status().is_success() {
            upgrade::after_poll(&self.dir);
        }
        if resp.headers().contains_key(RENEW_HEADER) {
            self.renew_wanted.store(true, Ordering::Relaxed);
        }
        match resp.status() {
            reqwest::StatusCode::NO_CONTENT => Ok(None),
            reqwest::StatusCode::UNAUTHORIZED => {
                bail!("the hub refused this agent's certificate (revoked?)")
            }
            s if s.is_success() => Ok(Some(resp.json().await?)),
            s => bail!("poll failed: {s}"),
        }
    }

    /// POST a report about a job. `Ok(true)`: the hub wants it stopped.
    pub(crate) async fn report<T: Serialize>(
        &self,
        job_id: &str,
        what: &str,
        body: &T,
    ) -> Result<bool> {
        let resp = self
            .client()
            .post(self.url(&format!("/jobs/{job_id}/{what}")))
            .json(body)
            .send()
            .await?;
        Ok(resp.status() == reqwest::StatusCode::CONFLICT)
    }

    /// Poll and run jobs until `stop` resolves.
    pub async fn run(&self, stop: impl std::future::Future<Output = ()>) -> Result<()> {
        tokio::pin!(stop);
        os::contain_children();
        #[cfg(target_os = "linux")]
        os::limit_memory();
        // restic or hook helpers left over from a run that did not end cleanly.
        mb_restic::orphans::reap(&[self.work_dir.as_path(), self.dir.as_path()]).await;
        // Guests a backup left changed (libvirt overlay disks).
        guests::recover(self).await;
        let mut backoff = Duration::from_secs(2);
        tracing::info!(hub = %self.state.url, agent = %self.state.name, "agent running");
        loop {
            let polled = tokio::select! {
                r = self.poll() => r,
                _ = &mut stop => return Ok(()),
            };
            match polled {
                Ok(Some(a)) => {
                    backoff = Duration::from_secs(2);
                    // A stop (service Stop, Ctrl+C) ends a running job too:
                    // dropping it kills restic and hooks; the hub fails the
                    // job when the agent falls silent.
                    tokio::select! {
                        () = job::run(self, a) => {}
                        _ = &mut stop => {
                            tracing::warn!("stopping: the running job was interrupted");
                            return Ok(());
                        }
                    }
                }
                Ok(None) => {
                    backoff = Duration::from_secs(2);
                    // Between jobs only: restic reads client.pem.
                    if self.renew_wanted.swap(false, Ordering::Relaxed) {
                        self.try_renew().await;
                    }
                }
                Err(e) => {
                    tracing::warn!(error = format!("{e:#}"), retry_in = ?backoff, "cannot reach the hub");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = &mut stop => return Ok(()),
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
        }
    }
}
