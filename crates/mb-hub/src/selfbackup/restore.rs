//! Rebuild a hub from its own backup (ADR-011): `mb-hub restore`.
//!
//! Runs while the hub service is stopped, as root. Takes the copy from a
//! USB disk (its device, mounted read-only here), a restic location (a
//! folder or a backend URL; credentials from the usual restic environment
//! variables) or an `.mbhub` file, checks it, installs it as the data
//! folder, and unlocks the vault with the recovery code to make new key
//! slots. The hub then starts as the same site with everything it knew.

use std::{
    io::{IsTerminal, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mb_restic::{Lock, Repo, Restic};
use zeroize::Zeroizing;

use super::{FORMAT, Manifest, RecoverySlot, TAG, bundle, code};
use crate::{config::Config, crypto::KdfParams, db, util, vault};

#[derive(Clone, Default)]
pub struct Options {
    /// The recovery code; `None`: `MB_RECOVERY_CODE`, else asked for.
    pub code: Option<Zeroizing<String>>,
    /// A block device, a folder, a restic repository location or an
    /// `.mbhub` file.
    pub from: String,
    /// Which hub, when the place holds the backups of several.
    pub site: Option<String>,
    /// A restic snapshot id (default: the newest).
    pub snapshot: Option<String>,
    /// Only show what is there.
    pub list: bool,
    /// Replace an existing hub's data folder (kept aside).
    pub replace: bool,
    /// Ask for a new vault passphrase.
    pub new_passphrase: bool,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("from", &self.from)
            .field("site", &self.site)
            .field("snapshot", &self.snapshot)
            .field("list", &self.list)
            .field("replace", &self.replace)
            .finish_non_exhaustive()
    }
}

/// Restic backend variables passed through from the environment (S3, B2,
/// Azure, GCS, rclone, rest-server, SFTP options).
const PASS_ENV: &[&str] = &[
    "AWS_",
    "B2_",
    "AZURE_",
    "GOOGLE_",
    "RCLONE_",
    "RESTIC_REST_",
    "OS_",
    "ST_",
    "HOME",
    "PATH",
];

fn passed_env() -> Vec<(String, Zeroizing<String>)> {
    std::env::vars()
        .filter(|(k, _)| PASS_ENV.iter().any(|p| k.starts_with(p)))
        .map(|(k, v)| (k, Zeroizing::new(v)))
        .collect()
}

fn ask(prompt: &str, hidden: bool) -> Result<Zeroizing<String>> {
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("no terminal to ask on (set MB_RECOVERY_CODE)")?;
    let stty = |arg: &str| {
        let _ = std::process::Command::new("stty")
            .arg(arg)
            .stdin(
                tty.try_clone()
                    .map(std::process::Stdio::from)
                    .unwrap_or(std::process::Stdio::null()),
            )
            .status();
    };
    let mut out = tty.try_clone()?;
    write!(out, "{prompt}")?;
    out.flush()?;
    if hidden {
        stty("-echo");
    }
    let mut line = String::new();
    let r = std::io::BufRead::read_line(&mut std::io::BufReader::new(tty.try_clone()?), &mut line);
    if hidden {
        stty("echo");
        writeln!(out)?;
    }
    r?;
    Ok(Zeroizing::new(
        line.trim_end_matches(['\r', '\n']).to_string(),
    ))
}

fn the_code(given: Option<&Zeroizing<String>>) -> Result<Zeroizing<String>> {
    let typed = match (given, std::env::var("MB_RECOVERY_CODE")) {
        (Some(c), _) => c.clone(),
        (None, Ok(c)) => Zeroizing::new(c),
        (None, Err(_)) => ask("Recovery code (from the Recovery Kit): ", true)?,
    };
    code::normalize(&typed).ok_or_else(|| {
        anyhow!("that is not a recovery code: it has 13 groups of 4 letters and digits (on the Recovery Kit)")
    })
}

fn say(s: impl AsRef<str>) {
    eprintln!("{}", s.as_ref());
}

/// Mounted read-only for the restore, unmounted when dropped.
struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/usr/bin/umount")
            .arg(&self.0)
            .status();
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn mount_ro(dev: &str, at: &Path) -> Result<Mounted> {
    util::create_private_dir(at)?;
    let ok = std::process::Command::new("/usr/bin/mount")
        .args(["-o", "ro", dev])
        .arg(at)
        .status()
        .context("run mount")?
        .success();
    if !ok {
        let _ = std::fs::remove_dir(at);
        bail!("could not mount {dev} read-only (is it the disk's partition, e.g. /dev/sdb1?)");
    }
    Ok(Mounted(at.to_path_buf()))
}

/// The hub repositories below `root/magpiebox-hub/` (site id, path).
fn hub_repos(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(root.join("magpiebox-hub"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("config").is_file())
        .filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.path())))
        .collect();
    out.sort();
    out
}

fn pick(repos: Vec<(String, PathBuf)>, site: Option<&str>, place: &str) -> Result<PathBuf> {
    match (repos.len(), site) {
        (0, _) => bail!("no hub backup on {place} (no magpiebox-hub folder)"),
        (_, Some(s)) => repos
            .into_iter()
            .find(|(id, _)| id == s)
            .map(|r| r.1)
            .ok_or_else(|| anyhow!("{place} has no backup of hub {s}")),
        (1, None) => Ok(repos.into_iter().next().map(|r| r.1).unwrap_or_default()),
        (_, None) => bail!(
            "{place} holds the backups of several hubs: {}; choose one with --site",
            repos
                .iter()
                .map(|r| r.0.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The folder holding `manifest.json` below `dir` (restic restores the
/// full original path).
fn find_stage(dir: &Path) -> Result<PathBuf> {
    let mut todo = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = todo.pop() {
        if d.join("manifest.json").is_file() && d.join("catalog.db").is_file() {
            return Ok(d);
        }
        if depth < 12 {
            for e in std::fs::read_dir(&d)?.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    todo.push((e.path(), depth + 1));
                }
            }
        }
    }
    bail!("the copy does not contain a hub backup (no manifest.json)")
}

/// The restic to use. A machine being rebuilt may have no configuration
/// yet, and the installer keeps its own restic outside `/usr/bin` where the
/// distribution's is too old: `MB_RESTIC` (set by the installer), the
/// configured one, then the installer's.
fn restic_program(cfg: &Config) -> PathBuf {
    if let Some(p) = std::env::var_os("MB_RESTIC").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let own = Path::new("/usr/local/lib/magpiebox/bin/restic");
    if !cfg.backup.restic.exists() && own.exists() {
        return own.to_path_buf();
    }
    cfg.backup.restic.clone()
}

async fn from_restic(
    cfg: &Config,
    location: String,
    opts: &Options,
    code: &str,
    work: &Path,
) -> Result<Option<PathBuf>> {
    let tmp = work.join("restic-tmp");
    let cache = work.join("restic-cache");
    for d in [&tmp, &cache] {
        util::create_private_dir(d)?;
    }
    let program = restic_program(cfg);
    let restic = Restic::detect(&program, &tmp, &cache)
        .await
        .map_err(|e| anyhow!("restic ({}): {e}", program.display()))?;
    let repo = Repo::new(PathBuf::new(), Zeroizing::new(code.to_string())).with_backend(
        PathBuf::from(&location),
        passed_env(),
        Vec::new(),
    );
    let mut snaps: Vec<_> = restic
        .snapshots(&repo, Lock::None)
        .await
        .map_err(|e| anyhow!("{location}: {e} (a wrong recovery code shows as a wrong password)"))?
        .into_iter()
        .filter(|s| s.tags().iter().any(|t| t == TAG))
        .collect();
    snaps.sort_by(|a, b| b.time.cmp(&a.time));
    if opts.list {
        say(format!("Hub backups in {location} (newest first):"));
        for s in &snaps {
            say(format!(
                "  {}  {}  hub {}",
                &s.id[..8.min(s.id.len())],
                s.time,
                s.hostname
            ));
        }
        return Ok(None);
    }
    let snap = match &opts.snapshot {
        Some(id) => snaps
            .iter()
            .find(|s| s.id.starts_with(id.as_str()))
            .ok_or_else(|| anyhow!("no hub backup {id} in {location}"))?,
        None => snaps
            .first()
            .ok_or_else(|| anyhow!("{location} holds no hub backup yet"))?,
    };
    say(format!(
        "Restoring the hub backup of {} ({})…",
        snap.time,
        &snap.id[..8.min(snap.id.len())]
    ));
    let target = work.join("restored");
    util::create_private_dir(&target)?;
    restic
        .restore(&repo, &snap.id, &target, &[], Lock::None, None)
        .await
        .map_err(|e| anyhow!("restore from {location}: {e}"))?;
    Ok(Some(find_stage(&target)?))
}

/// Has this data folder a hub that is in use (an initialised vault)?
fn in_use(data: &Path) -> bool {
    let Ok(c) = rusqlite::Connection::open_with_flags(
        data.join("hub.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return false;
    };
    c.query_row("SELECT COUNT(*) FROM vault_keyslots", [], |r| {
        r.get::<_, i64>(0)
    })
    .is_ok_and(|n| n > 0)
}

fn chown_tree(p: &Path, uid: u32, gid: u32) -> Result<()> {
    std::os::unix::fs::lchown(p, Some(uid), Some(gid))
        .with_context(|| format!("chown {}", p.display()))?;
    if p.is_dir() && !p.is_symlink() {
        for e in std::fs::read_dir(p)? {
            chown_tree(&e?.path(), uid, gid)?;
        }
    }
    Ok(())
}

/// Run the restore. `config_path`: where the hub's configuration is (a
/// missing file is written from the copy).
pub async fn run(cfg: Config, config_path: &Path, kdf: KdfParams, opts: Options) -> Result<()> {
    let data = cfg.storage.data_dir.clone();
    if !opts.list && std::net::TcpListener::bind(cfg.server.listen).is_err() {
        bail!(
            "something is listening on {} — stop the hub first (systemctl stop mb-hub)",
            cfg.server.listen
        );
    }
    let code = the_code(opts.code.as_ref())?;
    let parent = data
        .parent()
        .context("the data folder has no parent")?
        .to_path_buf();
    std::fs::create_dir_all(&parent)?;
    let work = parent.join(format!(".magpiebox-restore-{}", util::new_id()));
    util::create_private_dir(&work)?;
    let r = restore_into(&cfg, config_path, kdf, &opts, &code, &work).await;
    let _ = std::fs::remove_dir_all(&work);
    r
}

async fn restore_into(
    cfg: &Config,
    config_path: &Path,
    kdf: KdfParams,
    opts: &Options,
    code: &str,
    work: &Path,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let data = cfg.storage.data_dir.clone();
    let from = opts.from.trim().to_string();
    let src = Path::new(&from);
    let mut _mounted = None;
    let stage = if src.is_file() {
        let unpacked = work.join("unpacked");
        util::create_private_dir(&unpacked)?;
        let f = std::fs::File::open(src).with_context(|| format!("open {from}"))?;
        let key = code::file_key(code);
        let header = {
            let mut r = std::io::BufReader::new(std::fs::File::open(src)?);
            bundle::read_header(&mut r)?
        };
        let m: Manifest = serde_json::from_slice(&header).context("not a hub backup file")?;
        if opts.list {
            say(format!(
                "{from}: hub {} ({}), made {} by MagpieBox {}",
                m.site_name, m.site_id, m.created_at, m.version
            ));
            return Ok(());
        }
        let u = unpacked.clone();
        tokio::task::spawn_blocking(move || bundle::unpack(std::io::BufReader::new(f), key, &u))
            .await??;
        unpacked
    } else {
        let location = if from.starts_with("/dev/") {
            let m = mount_ro(&from, &work.join("mnt"))?;
            let repo = pick(hub_repos(&m.0), opts.site.as_deref(), &from)?;
            _mounted = Some(m);
            repo.display().to_string()
        } else if src.is_dir() && !src.join("config").is_file() {
            pick(hub_repos(src), opts.site.as_deref(), &from)?
                .display()
                .to_string()
        } else {
            from.clone()
        };
        match from_restic(cfg, location, opts, code, work).await? {
            Some(s) => s,
            None => return Ok(()),
        }
    };
    drop(_mounted);

    // ---- check the copy
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(stage.join("manifest.json"))?)
        .context("the copy's manifest.json is unreadable")?;
    ensure!(
        manifest.format == FORMAT,
        "unknown hub backup format {}",
        manifest.format
    );
    ensure!(
        manifest.schema_version <= db::latest_version(),
        "the copy was made by a newer MagpieBox ({}): install that version or newer first",
        manifest.version
    );
    if let Some(s) = &opts.site {
        ensure!(
            &manifest.site_id == s,
            "the copy is of hub {}, not {s}",
            manifest.site_id
        );
    }
    let catalog = stage.join("catalog.db");
    {
        let c = rusqlite::Connection::open_with_flags(
            &catalog,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(ok == "ok", "the copy's catalog is damaged: {ok}");
    }
    let slot: RecoverySlot = serde_json::from_slice(&std::fs::read(stage.join("recovery.json"))?)?;
    let master = vault::unwrap_recovery(
        &code::slot_key(code),
        &hex::decode(&slot.nonce)?,
        &hex::decode(&slot.wrapped)?,
    )?;
    say(format!(
        "Hub backup of {} ({}), made {} by MagpieBox {}.",
        manifest.site_name, manifest.site_id, manifest.created_at, manifest.version
    ));

    // ---- make room
    let owner = std::fs::metadata(&data)
        .or_else(|_| std::fs::metadata(data.parent().unwrap_or(Path::new("/"))))
        .map(|m| (m.uid(), m.gid()))?;
    if data.exists() {
        if in_use(&data) && !opts.replace {
            bail!(
                "{} already holds a hub that is set up. To replace it (it is kept aside), add --replace",
                data.display()
            );
        }
        let aside = data.with_file_name(format!(
            "{}.before-restore-{}",
            data.file_name().and_then(|f| f.to_str()).unwrap_or("data"),
            util::now_str()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
        ));
        std::fs::rename(&data, &aside).with_context(|| format!("move {} aside", data.display()))?;
        say(format!(
            "The previous data folder is kept as {}.",
            aside.display()
        ));
    }
    let new_pass = if opts.new_passphrase {
        let a = ask("New vault passphrase: ", true)?;
        let b = ask("Again: ", true)?;
        ensure!(a.as_str() == b.as_str(), "the passphrases differ");
        Some(a)
    } else {
        None
    };

    // ---- install
    util::create_private_dir(&data)?;
    let db_path = data.join("hub.db");
    std::fs::copy(&catalog, &db_path)?;
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))?;
    let files = stage.join("files");
    if files.is_dir() {
        super::copy_tree(&files, &data)?;
    }
    let keys = data.join("keys");
    util::create_private_dir(&keys)?;
    {
        let mut c = rusqlite::Connection::open(&db_path)?;
        if vault::master_opens(&c, &master)? == Some(false) {
            bail!("the recovery slot does not match this catalog's vault (the copy is damaged)");
        }
        vault::reslot_restored(
            &mut c,
            &keys,
            &master,
            kdf,
            new_pass.as_ref().map(|p| p.as_str()),
        )
        .map_err(|e| anyhow!("{e}"))?;
        db::set_setting(
            &c,
            "restored_from",
            &format!("{} ({})", from, manifest.created_at),
        )?;
        db::set_setting(&c, "restored_at", &util::now_str())?;
        // Copies of this hub kept elsewhere stay where they are; the rows
        // describing them are the copy's, which is fine.
        let restored = super::counts(&c);
        for (t, n) in &manifest.counts {
            if restored.get(t) != Some(n) {
                bail!("the restored catalog differs from the copy's manifest ({t})");
            }
        }
    }
    let toml = stage.join("hub.toml");
    if toml.is_file() {
        if config_path.exists() {
            let side = config_path.with_extension("toml.restored");
            std::fs::copy(&toml, &side)?;
            std::fs::set_permissions(&side, std::fs::Permissions::from_mode(0o640))?;
            say(format!(
                "The copy's configuration is in {} (yours at {} was kept; compare them).",
                side.display(),
                config_path.display()
            ));
        } else {
            if let Some(p) = config_path.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&toml, config_path)?;
            std::fs::set_permissions(config_path, std::fs::Permissions::from_mode(0o640))?;
            say(format!(
                "Configuration restored to {}.",
                config_path.display()
            ));
        }
    }
    chown_tree(&data, owner.0, owner.1)?;

    say("");
    say("The hub is restored:");
    for (t, n) in &manifest.counts {
        say(format!("  {t:<14} {n}"));
    }
    say("");
    say("Next:");
    say(
        "  1. Keep the old hub switched off: two hubs with one identity confuse agents and linked hubs.",
    );
    say("  2. Start the hub: systemctl start mb-hub");
    say("  3. Sign in as before (sign-ins were not kept). Backups made after this copy appear");
    say("     when each disk is next plugged in, or with Verify now on online storage.");
    if std::io::stderr().is_terminal() && new_pass.is_none() {
        say("  The vault passphrase is the one you had (or run again with --new-passphrase).");
    }
    Ok(())
}
