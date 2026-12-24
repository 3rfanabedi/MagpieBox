//! MagpieBox admin CLI over the hub API.
//!
//! `mbctl login` stores the hub URL, an API token and the pinned CA in
//! `~/.config/magpiebox/mbctl.json` (mode 0600). Other commands use it.
//! Output is JSON on stdout so it can be piped into `jq`.

use std::{
    io::{BufRead, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
mod snmp;
mod upgrade;

use mb_proto::{
    ApiError, StatusResponse, TestEventRequest, TestEventResponse, TokenRequest, TokenResponse,
    VaultUnlockRequest,
};
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(name = "mbctl", version, about = "MagpieBox admin CLI")]
struct Cli {
    /// Session file (default: ~/.config/magpiebox/mbctl.json).
    #[arg(long, env = "MBCTL_CONFIG", global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Log in and store an API token for later commands.
    Login {
        /// Hub URL, e.g. https://backup.lan:8443
        #[arg(long)]
        hub: String,
        #[arg(long, short)]
        username: String,
        /// CA certificate to trust (the hub's `<data_dir>/tls/ca.crt`).
        #[arg(long)]
        cacert: Option<PathBuf>,
        /// Read the password from stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
        /// TOTP code, if two-factor login is enabled (prompted if needed).
        #[arg(long)]
        totp: Option<String>,
        /// Token name shown in the hub UI.
        #[arg(long, default_value = "mbctl")]
        name: String,
    },
    /// Hub status.
    Status,
    /// Serve the hub's figures to snmpd (`pass_persist` in snmpd.conf):
    /// see docs/guide/monitoring.md. Use a session of a read-only user.
    SnmpPass {
        /// The MIB's root, as in snmpd.conf.
        #[arg(long, default_value = snmp::DEFAULT_BASE)]
        base: String,
    },
    /// Recent events, oldest first.
    Events {
        /// Only events after this sequence number.
        #[arg(long)]
        since: Option<i64>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Emit a `system.test` event (exercises notification routes).
    TestEvent {
        #[arg(long, default_value = "")]
        message: String,
    },
    /// Upgrade this hub to the newest release (or --version), as root.
    /// Checks the release signature, then runs the release's installer.
    /// Needs no login.
    Upgrade {
        /// A release, e.g. 0.9.2 (default: the newest).
        #[arg(long, conflicts_with = "tarball")]
        version: Option<String>,
        /// A downloaded release tarball (SHA256SUMS and SHA256SUMS.sig next
        /// to it), for a machine without internet.
        #[arg(long)]
        tarball: Option<PathBuf>,
        /// Go back to the previous version.
        #[arg(long, conflicts_with_all = ["version", "tarball", "check"])]
        rollback: bool,
        /// Only say what would be installed.
        #[arg(long)]
        check: bool,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
        /// Another release list in GitHub's format (an internal mirror).
        /// Releases from it must carry the release signature too.
        #[arg(long, env = "MB_RELEASES_URL")]
        releases_url: Option<String>,
        /// Options for install.sh, after `--` (e.g. -- --wait 30).
        #[arg(last = true)]
        installer_args: Vec<String>,
    },
    /// Vault operations.
    Vault {
        #[command(subcommand)]
        action: VaultCmd,
    },
}

#[derive(Subcommand)]
enum VaultCmd {
    /// Unlock with the vault passphrase (prompted, or --passphrase-stdin).
    Unlock {
        #[arg(long)]
        passphrase_stdin: bool,
    },
    /// Lock the vault.
    Lock,
}

#[derive(Debug, Serialize, Deserialize)]
struct Session {
    hub: String,
    token: String,
    cacert: Option<PathBuf>,
}

fn session_path(cli: &Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = cli {
        return Ok(p.clone());
    }
    let home = std::env::var_os("HOME").context("HOME is not set; use --config")?;
    Ok(PathBuf::from(home).join(".config/magpiebox/mbctl.json"))
}

fn save_session(path: &PathBuf, s: &Session) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("write {}", tmp.display()))?;
    f.write_all(serde_json::to_string_pretty(s)?.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn load_session(path: &PathBuf) -> Result<Session> {
    let text = std::fs::read_to_string(path).with_context(|| {
        format!(
            "not logged in ({} missing); run `mbctl login`",
            path.display()
        )
    })?;
    Ok(serde_json::from_str(&text)?)
}

fn client(cacert: Option<&PathBuf>) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .user_agent(concat!("mbctl/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(60));
    if let Some(ca) = cacert {
        let pem = std::fs::read(ca).with_context(|| format!("read {}", ca.display()))?;
        b = b.add_root_certificate(reqwest::Certificate::from_pem(&pem)?);
    }
    Ok(b.build()?)
}

fn read_secret(prompt: &str, from_stdin: bool) -> Result<String> {
    if from_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\n', '\r']).to_string());
    }
    Ok(rpassword::prompt_password(prompt)?)
}

async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    match serde_json::from_str::<ApiError>(&text) {
        Ok(e) => bail!("hub returned {status}: {}", e.message),
        Err(_) => bail!("hub returned {status}: {text}"),
    }
}

fn print_json(v: &impl Serialize) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, v)?;
    writeln!(out)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    let path = session_path(&cli.config)?;

    if let Cmd::Login {
        hub,
        username,
        cacert,
        password_stdin,
        totp,
        name,
    } = &cli.command
    {
        let hub = hub.trim_end_matches('/').to_string();
        let password = read_secret("Password: ", *password_stdin)?;
        let c = client(cacert.as_ref())?;
        let mut req = TokenRequest {
            username: username.clone(),
            password,
            totp: totp.clone(),
            name: name.clone(),
        };
        let mut resp = c
            .post(format!("{hub}/api/v1/auth/token"))
            .json(&req)
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && req.totp.is_none()
            && !*password_stdin
        {
            // Maybe two-factor login is enabled: ask once for a code.
            eprint!("Two-factor code (empty if not enabled): ");
            let mut code = String::new();
            std::io::stdin().lock().read_line(&mut code)?;
            if !code.trim().is_empty() {
                req.totp = Some(code.trim().to_string());
                resp = c
                    .post(format!("{hub}/api/v1/auth/token"))
                    .json(&req)
                    .send()
                    .await?;
            }
        }
        let t: TokenResponse = check(resp).await?.json().await?;
        let cacert = cacert
            .as_ref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
        save_session(
            &path,
            &Session {
                hub,
                token: t.token,
                cacert,
            },
        )?;
        eprintln!(
            "Logged in as {username} (role {}); token {:?} expires {}. Saved to {}",
            t.role,
            t.name,
            t.expires_at.as_deref().unwrap_or("never"),
            path.display()
        );
        return Ok(());
    }

    if let Cmd::Upgrade {
        version,
        tarball,
        rollback,
        check,
        yes,
        releases_url,
        installer_args,
    } = cli.command
    {
        return upgrade::run(upgrade::Opts {
            releases_url,
            version,
            tarball,
            rollback,
            check,
            yes,
            installer_args,
        })
        .await;
    }

    let s = load_session(&path)?;
    let c = client(s.cacert.as_ref())?;
    let url = |p: &str| format!("{}/api/v1{p}", s.hub);
    match cli.command {
        Cmd::Login { .. } | Cmd::Upgrade { .. } => unreachable!("handled above"),
        Cmd::SnmpPass { base } => {
            snmp::run(
                c.clone(),
                url("/monitoring/snapshot"),
                s.token.clone(),
                &base,
            )
            .await?;
        }
        Cmd::Status => {
            let st: StatusResponse =
                check(c.get(url("/status")).bearer_auth(&s.token).send().await?)
                    .await?
                    .json()
                    .await?;
            print_json(&st)?;
        }
        Cmd::Events { since, limit } => {
            let mut q = vec![("limit", limit.to_string())];
            if let Some(s) = since {
                q.push(("since", s.to_string()));
            }
            let v: serde_json::Value = check(
                c.get(url("/events"))
                    .query(&q)
                    .bearer_auth(&s.token)
                    .send()
                    .await?,
            )
            .await?
            .json()
            .await?;
            print_json(&v)?;
        }
        Cmd::TestEvent { message } => {
            let r: TestEventResponse = check(
                c.post(url("/events/test"))
                    .bearer_auth(&s.token)
                    .json(&TestEventRequest { message })
                    .send()
                    .await?,
            )
            .await?
            .json()
            .await?;
            print_json(&r)?;
        }
        Cmd::Vault { action } => match action {
            VaultCmd::Unlock { passphrase_stdin } => {
                let passphrase = read_secret("Vault passphrase: ", passphrase_stdin)?;
                check(
                    c.post(url("/vault/unlock"))
                        .bearer_auth(&s.token)
                        .json(&VaultUnlockRequest { passphrase })
                        .send()
                        .await?,
                )
                .await?;
                eprintln!("Vault unlocked.");
            }
            VaultCmd::Lock => {
                check(
                    c.post(url("/vault/lock"))
                        .bearer_auth(&s.token)
                        .send()
                        .await?,
                )
                .await?;
                eprintln!("Vault locked.");
            }
        },
    }
    Ok(())
}
