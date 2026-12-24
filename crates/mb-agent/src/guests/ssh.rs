//! SSH to agentless hosts (Hyper-V, ESXi): the private key MagpieBox made
//! for the host and the host key the user confirmed, written to a private
//! folder for one task and removed when it ends. The host key is pinned:
//! no other `known_hosts` file is read.

use std::path::{Path, PathBuf};

use mb_proto::guest::Remote;

use super::hyperv::LIMIT;

pub struct Ssh {
    dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Made by this process (and removed with it), not borrowed from the
    /// agent by a helper process ([`Ssh::reuse`]).
    owned: bool,
}

impl Drop for Ssh {
    fn drop(&mut self) {
        if self.owned {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// `ssh://host[:port]` → (host, port).
pub fn parse_url(url: &str) -> Result<(String, u16), String> {
    let rest = url
        .trim()
        .strip_prefix("ssh://")
        .ok_or("a host's SSH address is ssh://host or ssh://host:port")?;
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.starts_with('[') => (
            h.trim_matches(['[', ']']),
            p.parse::<u16>().map_err(|_| format!("bad port in {url}"))?,
        ),
        _ => (rest.trim_matches(['[', ']']), 22),
    };
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c))
    {
        return Err(format!("bad host name in {url}"));
    }
    Ok((host.to_string(), port))
}

pub fn program(name: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let p = PathBuf::from(r"C:\Windows\System32\OpenSSH").join(format!("{name}.exe"));
        if p.is_file() {
            return Ok(p);
        }
        Err(format!(
            "{name}.exe is missing (Windows' OpenSSH Client feature)"
        ))
    }
    #[cfg(not(windows))]
    super::which(name).ok_or_else(|| format!("{name} is not installed (openssh-client)"))
}

#[cfg(windows)]
const NULL_FILE: &str = "NUL";
#[cfg(not(windows))]
const NULL_FILE: &str = "/dev/null";

impl Ssh {
    /// Write the key and the pinned host key under `tmp`; `what` names
    /// the folder.
    pub fn open(r: &Remote, tmp: &Path, what: &str) -> Result<Ssh, String> {
        let (host, port) = parse_url(&r.url)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = tmp.join(format!("{what}-{}-{nanos}", std::process::id()));
        crate::os::private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let ssh = Ssh {
            dir,
            host,
            port,
            user: r.username.clone(),
            owned: true,
        };
        let write = |name: &str, data: &str| -> Result<(), String> {
            use std::io::Write;
            let p = ssh.dir.join(name);
            crate::os::create_private(&p)
                .and_then(|mut f| f.write_all(data.as_bytes()))
                .map_err(|e| format!("{}: {e}", p.display()))
        };
        let known = if ssh.port == 22 {
            ssh.host.clone()
        } else {
            format!("[{}]:{}", ssh.host, ssh.port)
        };
        write("key", &r.password)?;
        write(
            "known_hosts",
            &format!("{known} {}\n", r.fingerprint.trim()),
        )?;
        Ok(ssh)
    }

    /// The folder of another process's login (the agent's, for
    /// `mb-agent vmware-export`); left in place.
    pub fn reuse(dir: PathBuf, host: String, port: u16, user: String) -> Ssh {
        Ssh {
            dir,
            host,
            port,
            user,
            owned: false,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The program and arguments that run `cmd` (a command line for the
    /// host's shell) on the host.
    pub fn command(&self, cmd: &str) -> Result<(PathBuf, Vec<String>), String> {
        let key = self.dir.join("key").display().to_string();
        let known = self.dir.join("known_hosts").display().to_string();
        let mut a: Vec<String> = vec!["-F".into(), NULL_FILE.into(), "-i".into(), key];
        for o in [
            "IdentitiesOnly=yes".to_string(),
            "BatchMode=yes".into(),
            "StrictHostKeyChecking=yes".into(),
            format!("UserKnownHostsFile={known}"),
            format!("GlobalKnownHostsFile={NULL_FILE}"),
            "ConnectTimeout=20".into(),
            "ServerAliveInterval=30".into(),
            "ServerAliveCountMax=4".into(),
            "LogLevel=ERROR".into(),
        ] {
            a.push("-o".into());
            a.push(o);
        }
        a.extend([
            "-p".into(),
            self.port.to_string(),
            "-l".into(),
            self.user.clone(),
            self.host.clone(),
            "--".into(),
            cmd.into(),
        ]);
        Ok((program("ssh")?, a))
    }
}

/// The host's SSH key (`ssh-keyscan`), preferring Ed25519.
pub async fn host_key(url: &str) -> Result<String, String> {
    let (host, port) = parse_url(url)?;
    let prog = program("ssh-keyscan")?;
    let out = tokio::process::Command::new(&prog)
        .args(["-T", "15", "-p", &port.to_string(), "--", &host])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let o = tokio::time::timeout(LIMIT, out)
        .await
        .map_err(|_| "ssh-keyscan did not finish".to_string())?
        .map_err(|e| format!("could not run ssh-keyscan: {e}"))?;
    let text = String::from_utf8_lossy(&o.stdout);
    let keys: Vec<String> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let _host = f.next()?;
            Some(format!("{} {}", f.next()?, f.next()?))
        })
        .collect();
    keys.iter()
        .find(|k| k.starts_with("ssh-ed25519 "))
        .or_else(|| keys.first())
        .cloned()
        .ok_or_else(|| format!("no SSH server answered on {host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_addresses() {
        assert_eq!(parse_url("ssh://hv1").unwrap(), ("hv1".into(), 22));
        assert_eq!(
            parse_url("ssh://10.0.0.5:2222").unwrap(),
            ("10.0.0.5".into(), 2222)
        );
        assert_eq!(
            parse_url("ssh://[fe80::1]:22").unwrap(),
            ("fe80::1".into(), 22)
        );
        for bad in [
            "hv1",
            "ssh://",
            "ssh://-oProxyCommand=x",
            "ssh://a b",
            "ssh://h:99999",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }
}
