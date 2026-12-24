//! `mbctl upgrade` (ADR-013 B): upgrade this hub from the command line.
//!
//! It finds the release (the newest, or `--version`), downloads its
//! `SHA256SUMS` and `SHA256SUMS.sig`, checks the signature with the release
//! key built into mbctl, downloads the tarball for this machine and checks
//! it against those checksums. Only then does it unpack the release and run
//! the installer inside it, which does the upgrade with its own checks
//! (running work, space, health, automatic way back). Nothing downloaded
//! runs before its signature was checked.

// A terminal command: it tells the admin what it found.
#![allow(clippy::print_stdout)]

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use mb_proto::release::{self, GhRelease};
use sha2::{Digest, Sha256};

/// The installer kept with each installed release (for --rollback).
const INSTALLED_SCRIPT: &str = "/usr/local/share/magpiebox/install.sh";

pub struct Opts {
    /// Another release list (a mirror); releases must still be signed.
    pub releases_url: Option<String>,
    pub version: Option<String>,
    pub tarball: Option<PathBuf>,
    pub rollback: bool,
    pub check: bool,
    pub yes: bool,
    /// Passed on to install.sh (e.g. --wait 30, --force).
    pub installer_args: Vec<String>,
}

fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

fn installed() -> Option<String> {
    let out = Command::new("/usr/local/bin/mb-hub")
        .arg("--version")
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .map(str::to_string)
}

fn arch() -> Result<&'static str> {
    Ok(match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        a => bail!("no MagpieBox release for {a}"),
    })
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent("MagpieBox")
        .timeout(std::time::Duration::from_secs(600))
        .build()?)
}

async fn get(c: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let r = c
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("download {url}"))?;
    if !r.status().is_success() {
        bail!("{url}: {}", r.status());
    }
    Ok(r.bytes().await?.to_vec())
}

fn confirm(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut a = String::new();
    std::io::stdin().read_line(&mut a)?;
    Ok(matches!(a.trim(), "y" | "Y" | "yes"))
}

/// A private work folder for the download.
fn work_dir() -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let d = std::env::temp_dir().join(format!("mbctl-upgrade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::DirBuilder::new().mode(0o700).create(&d)?;
    Ok(d)
}

fn verify_sums(sums: &[u8], sig: &[u8]) -> Result<()> {
    release::verify(
        release::release_key(),
        release::NAMESPACE,
        sums,
        &String::from_utf8_lossy(sig),
    )
    .map_err(|e| {
        anyhow::anyhow!("the release's checksums are not signed by the MagpieBox release key: {e}")
    })
}

fn verify_file(sums: &str, name: &str, data: &[u8]) -> Result<()> {
    let want =
        release::checksum_of(sums, name).with_context(|| format!("{name} is not in SHA256SUMS"))?;
    if !hex::encode(Sha256::digest(data)).eq_ignore_ascii_case(want) {
        bail!("{name} does not match its signed checksum: not installing");
    }
    Ok(())
}

/// Unpack and run the release's own installer.
fn install(work: &Path, tarball: &Path, args: &[String], yes: bool) -> Result<()> {
    let dir = work.join("release");
    std::fs::create_dir_all(&dir)?;
    let st = Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&dir)
        .arg("--strip-components=1")
        .status()?;
    if !st.success() {
        bail!("could not unpack {}", tarball.display());
    }
    let mut cmd = Command::new("bash");
    cmd.arg(dir.join("install.sh"));
    if yes {
        cmd.arg("-y");
    }
    cmd.args(args);
    let st = cmd.status().context("run the release's install.sh")?;
    if !st.success() {
        bail!("the installer stopped ({st}); its messages above say why");
    }
    Ok(())
}

pub async fn run(o: Opts) -> Result<()> {
    if o.rollback {
        if !is_root() {
            bail!("run as root: sudo mbctl upgrade --rollback");
        }
        if !Path::new(INSTALLED_SCRIPT).exists() {
            bail!(
                "{INSTALLED_SCRIPT} is missing (installed by an older release): run that release's install.sh --rollback"
            );
        }
        let st = Command::new("bash")
            .arg(INSTALLED_SCRIPT)
            .arg("--rollback")
            .args(&o.installer_args)
            .status()?;
        if !st.success() {
            bail!("the rollback stopped ({st})");
        }
        return Ok(());
    }
    let ours = installed().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    let arch = arch()?;
    let c = client()?;

    if let Some(tb) = &o.tarball {
        if !is_root() {
            bail!("run as root: sudo mbctl upgrade --tarball …");
        }
        let dir = tb.parent().unwrap_or(Path::new("."));
        let sums = std::fs::read(dir.join("SHA256SUMS")).with_context(|| {
            format!(
                "no SHA256SUMS in {} (download it with the tarball): not installing",
                dir.display()
            )
        })?;
        let sig = std::fs::read(dir.join("SHA256SUMS.sig")).with_context(|| {
            format!("no SHA256SUMS.sig in {} (the release's signature; download it with the tarball): not installing", dir.display())
        })?;
        verify_sums(&sums, &sig)?;
        let name = tb
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        verify_file(&String::from_utf8_lossy(&sums), &name, &std::fs::read(tb)?)?;
        eprintln!("Release signature verified ({name})");
        let work = work_dir()?;
        let r = install(&work, tb, &o.installer_args, o.yes);
        let _ = std::fs::remove_dir_all(&work);
        return r;
    }

    let list_url = o
        .releases_url
        .clone()
        .unwrap_or_else(|| release::list_url(30));
    let list: Vec<GhRelease> =
        serde_json::from_slice(&get(&c, &list_url).await?).context("the release list")?;
    let a = release::assess(&list, &ours);
    if let Some(w) = &a.ours_withdrawn {
        eprintln!("warning: MagpieBox {ours}, installed here, was withdrawn: {w}");
    }
    let rel = match &o.version {
        Some(v) => {
            let v = v.trim_start_matches('v');
            let r = list
                .iter()
                .find(|r| r.tag_name.trim_start_matches('v') == v && !r.draft)
                .with_context(|| format!("there is no release {v}"))?;
            if let Some(w) = release::marks(r.body.as_deref().unwrap_or("")).withdrawn {
                bail!("{v} was withdrawn: {w}");
            }
            r.clone()
        }
        None => match a.offers.first() {
            None => {
                eprintln!("MagpieBox {ours} is installed; there is no newer release.");
                return Ok(());
            }
            Some(off) => list
                .iter()
                .find(|r| r.tag_name.trim_start_matches('v') == off.version)
                .cloned()
                .context("the release list changed")?,
        },
    };
    let version = rel.tag_name.trim_start_matches('v').to_string();
    let m = release::marks(rel.body.as_deref().unwrap_or(""));
    let asset = |n: &str| {
        rel.assets
            .iter()
            .find(|x| x.name == n)
            .map(|x| x.browser_download_url.clone())
    };
    let name = format!("magpiebox-{version}-linux-{arch}.tar.gz");
    let (Some(sums_url), Some(sig_url), Some(tar_url)) =
        (asset("SHA256SUMS"), asset("SHA256SUMS.sig"), asset(&name))
    else {
        bail!("release {version} has no signed {name}");
    };
    println!("Installed: {ours}");
    println!(
        "Release:   {version}{}",
        m.security
            .as_ref()
            .map_or(String::new(), |s| format!(" (security fix: {s})"))
    );
    println!("Notes:     {}", rel.html_url);
    if o.check {
        return Ok(());
    }
    if !is_root() {
        bail!("run as root: sudo mbctl upgrade");
    }
    if !o.yes && !confirm(&format!("Upgrade this hub to {version}?"))? {
        bail!("not upgraded");
    }
    let sums = get(&c, &sums_url).await?;
    let sig = get(&c, &sig_url).await?;
    verify_sums(&sums, &sig)?;
    eprintln!("Downloading {name}");
    let data = get(&c, &tar_url).await?;
    verify_file(&String::from_utf8_lossy(&sums), &name, &data)?;
    eprintln!("Release signature verified");
    let work = work_dir()?;
    let tb = work.join(&name);
    std::fs::write(&tb, &data)?;
    let r = install(&work, &tb, &o.installer_args, o.yes);
    let _ = std::fs::remove_dir_all(&work);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_must_match_its_checksum() {
        let data = b"hello";
        let sum = hex::encode(Sha256::digest(data));
        let sums = format!("{sum}  magpiebox-1.0.0-linux-amd64.tar.gz\n");
        verify_file(&sums, "magpiebox-1.0.0-linux-amd64.tar.gz", data).unwrap();
        assert!(verify_file(&sums, "magpiebox-1.0.0-linux-amd64.tar.gz", b"other").is_err());
        assert!(verify_file(&sums, "magpiebox-1.0.0-linux-arm64.tar.gz", data).is_err());
    }

    #[test]
    fn unsigned_checksums_are_refused() {
        assert!(verify_sums(b"x", b"-----BEGIN SSH SIGNATURE-----\nAAAA\n").is_err());
    }
}
