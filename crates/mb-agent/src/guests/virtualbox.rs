//! VirtualBox on Linux (ADR-007 §1a). VMs belong to a user, so every
//! `VBoxManage` runs as the VM's owner (`runuser`); the guest id is
//! `<user>/<VM UUID>`.
//!
//! A backup saves the VM's folder (disk images, saved states, `.vbox`).
//! Live: the `.vbox` is copied first (as `.magpiebox-<name>.vbox`), then a
//! live snapshot moves writes to a new differencing image, the folder's
//! files from before it are saved, and the snapshot is merged back.
//! Suspend saves the VM's state and resumes it; stop shuts it down through
//! ACPI (never forced) and starts it again. A restore writes the files to a
//! new folder with new machine, disk and MAC ids and registers the copy.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform};

use super::{GuestRef, Prepared, RestoreCtx, Undo, run, which};
use crate::Agent;

const LIMIT: Duration = Duration::from_secs(120);
const STOP_LIMIT: Duration = Duration::from_secs(300);
/// The copy of the `.vbox` from before a live snapshot.
const CONFIG_COPY: &str = ".magpiebox-";
const IMAGE_EXT: &[&str] = &["vdi", "vmdk", "vhd", "vhdx", "hdd", "qed"];

#[derive(Debug, Clone)]
struct User {
    name: String,
    home: PathBuf,
    uid: u32,
    gid: u32,
}

/// Users with a VirtualBox configuration.
fn users() -> Vec<User> {
    let Ok(text) = std::fs::read_to_string("/etc/passwd") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let (name, uid, gid, home) = (f.first()?, f.get(2)?, f.get(3)?, f.get(5)?);
            let home = PathBuf::from(home);
            home.join(".config/VirtualBox/VirtualBox.xml")
                .is_file()
                .then(|| User {
                    name: (*name).to_string(),
                    home,
                    uid: uid.parse().unwrap_or(u32::MAX),
                    gid: gid.parse().unwrap_or(u32::MAX),
                })
        })
        .filter(|u| u.uid != u32::MAX)
        .collect()
}

fn user(name: &str) -> Result<User, String> {
    users()
        .into_iter()
        .find(|u| u.name == name)
        .ok_or_else(|| format!("user {name} has no VirtualBox VMs here"))
}

/// `VBoxManage args…` as `u`.
async fn vbm(u: &User, args: &[&str], limit: Duration) -> Result<String, String> {
    let runuser = which("runuser").ok_or("runuser is not installed")?;
    let vb = which("VBoxManage").ok_or("VBoxManage is not installed")?;
    let env = which("env").ok_or("env is missing")?;
    let home = format!("HOME={}", u.home.display());
    let (env, vb) = (env.display().to_string(), vb.display().to_string());
    let mut a = vec![
        "-u",
        u.name.as_str(),
        "--",
        env.as_str(),
        home.as_str(),
        vb.as_str(),
    ];
    a.extend_from_slice(args);
    run(&runuser, &a, limit).await.map_err(|e| {
        e.replacen(
            "runuser -u",
            &format!("VBoxManage {}", args.first().unwrap_or(&"")),
            1,
        )
    })
}

/// `--machinereadable` output: `key="value"` lines (keys may be quoted).
fn machine_readable(text: &str) -> Vec<(String, String)> {
    let unq = |s: &str| {
        let s = s.trim();
        s.strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .unwrap_or(s)
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    };
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (unq(k), unq(v)))
        .collect()
}

fn get<'a>(info: &'a [(String, String)], key: &str) -> Option<&'a str> {
    info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Disk images attached to the VM (`"<controller>-<port>-<device>"`).
fn attached(info: &[(String, String)]) -> Vec<PathBuf> {
    info.iter()
        .filter(|(k, v)| {
            let mut parts = k.rsplitn(3, '-');
            let ok = matches!((parts.next(), parts.next()), (Some(d), Some(p)) if d.parse::<u8>().is_ok() && p.parse::<u8>().is_ok());
            ok && v.starts_with('/') && is_image(Path::new(v))
        })
        .map(|(_, v)| PathBuf::from(v))
        .collect()
}

fn is_image(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

async fn vms(u: &User) -> Result<Vec<(String, String)>, String> {
    let text = vbm(u, &["list", "vms"], LIMIT).await?;
    // `"name" {uuid}`
    Ok(text
        .lines()
        .filter_map(|l| {
            let (name, rest) = l.rsplit_once(" {")?;
            let uuid = rest.strip_suffix('}')?;
            Some((name.trim_matches('"').to_string(), uuid.to_string()))
        })
        .filter(|(_, u)| is_uuid(u))
        .collect())
}

async fn info(u: &User, uuid: &str) -> Result<Vec<(String, String)>, String> {
    Ok(machine_readable(
        &vbm(u, &["showvminfo", uuid, "--machinereadable"], LIMIT).await?,
    ))
}

pub async fn list() -> Option<Result<Vec<Guest>, String>> {
    which("VBoxManage")?;
    let mut out = Vec::new();
    for u in users() {
        let list = match vms(&u).await {
            Ok(l) => l,
            Err(e) => return Some(Err(format!("VirtualBox ({}): {e}", u.name))),
        };
        for (name, uuid) in list {
            let Ok(i) = info(&u, &uuid).await else {
                continue;
            };
            let disk: u64 = attached(&i)
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum();
            out.push(Guest {
                platform: Platform::Virtualbox,
                kind: GuestKind::Vm,
                id: format!("{}/{uuid}", u.name),
                name,
                state: get(&i, "VMState").unwrap_or("unknown").to_string(),
                disk_bytes: (disk > 0).then_some(disk),
                memory_bytes: get(&i, "memory")
                    .and_then(|m| m.parse::<u64>().ok())
                    .map(|m| m * 1024 * 1024),
                modes: vec![GuestMode::Snapshot, GuestMode::Suspend, GuestMode::Stop],
                note: Some(format!("user {}", u.name)),
            });
        }
    }
    Some(Ok(out))
}

/// What a backup changed: undone by [`finish`].
pub struct Pending {
    user: User,
    uuid: String,
    snapshot: Option<String>,
    copy: Option<PathBuf>,
    start: bool,
}

fn split_id(id: &str) -> Result<(User, String), String> {
    let (name, uuid) = id
        .split_once('/')
        .ok_or_else(|| format!("{id} is not a VirtualBox guest id"))?;
    if !is_uuid(uuid) {
        return Err(format!("{uuid} is not a VM UUID"));
    }
    Ok((user(name)?, uuid.to_string()))
}

/// Files below `dir` (not `Logs`).
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && e.file_name() != "Logs" => files(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    let (u, uuid) = split_id(g.id)?;
    let i = info(&u, &uuid).await?;
    let cfg = PathBuf::from(get(&i, "CfgFile").ok_or("VirtualBox gave no settings file")?);
    let folder = cfg
        .parent()
        .ok_or("settings file has no folder")?
        .to_path_buf();
    // What a backup that stopped mid-way left behind.
    let prefix = format!("magpiebox-{}-", agent.state.name);
    for (k, v) in &i {
        if k.starts_with("SnapshotName") && v.starts_with(&prefix) {
            let key = k.replacen("SnapshotName", "SnapshotUUID", 1);
            if let Some(s) = get(&i, &key) {
                say(format!(
                    "merging a snapshot left by an earlier backup of {}",
                    g.id
                ));
                vbm(&u, &["snapshot", &uuid, "delete", s], STOP_LIMIT).await?;
            }
        }
    }
    let mut stale = Vec::new();
    files(&folder, &mut stale);
    for f in stale
        .iter()
        .filter(|f| file_name(f).starts_with(CONFIG_COPY))
    {
        let _ = std::fs::remove_file(f);
    }
    let i = info(&u, &uuid).await?;
    let state = get(&i, "VMState").unwrap_or("unknown").to_string();
    let outside: Vec<PathBuf> = attached(&i)
        .into_iter()
        .filter(|p| !p.starts_with(&folder))
        .collect();
    let mut pending = Pending {
        user: u.clone(),
        uuid: uuid.clone(),
        snapshot: None,
        copy: None,
        start: false,
    };
    let live = matches!(state.as_str(), "running" | "paused");
    let r = async {
        let mut skip: Vec<PathBuf> = Vec::new();
        match g.mode {
            GuestMode::Snapshot if live => {
                // The settings from before the snapshot describe the files
                // that are saved; the live `.vbox` gets the snapshot.
                let copy = folder.join(format!("{CONFIG_COPY}{}", file_name(&cfg)));
                std::fs::copy(&cfg, &copy).map_err(|e| format!("copy {}: {e}", cfg.display()))?;
                pending.copy = Some(copy);
                let mut before = Vec::new();
                files(&folder, &mut before);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let name = format!("{prefix}{now}");
                let out = vbm(
                    &u,
                    &["snapshot", &uuid, "take", &name, "--live"],
                    STOP_LIMIT,
                )
                .await?;
                let snap = out
                    .split("UUID:")
                    .nth(1)
                    .map(str::trim)
                    .filter(|s| is_uuid(s))
                    .ok_or_else(|| {
                        format!(
                            "VirtualBox did not say which snapshot it took ({})",
                            out.trim()
                        )
                    })?;
                pending.snapshot = Some(snap.to_string());
                skip.push(cfg.clone());
                skip.push(cfg.with_extension("vbox-prev"));
                return Ok((before, skip));
            }
            GuestMode::Suspend if live => {
                say(format!("saving the state of {}", g.id));
                vbm(&u, &["controlvm", &uuid, "savestate"], STOP_LIMIT).await?;
                pending.start = true;
            }
            GuestMode::Stop if live => {
                say(format!("shutting {} down for the backup (ACPI)", g.id));
                vbm(&u, &["controlvm", &uuid, "acpipowerbutton"], LIMIT).await?;
                // Never forced: a guest that ignores ACPI fails the backup.
                let t = std::time::Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let s = info(&u, &uuid).await?;
                    if get(&s, "VMState") == Some("poweroff") {
                        break;
                    }
                    if t.elapsed() > STOP_LIMIT {
                        return Err(format!(
                            "{} did not shut down within {} s (it keeps running)",
                            g.id,
                            STOP_LIMIT.as_secs()
                        ));
                    }
                }
                pending.start = true;
            }
            _ => {}
        }
        let mut all = Vec::new();
        files(&folder, &mut all);
        skip.push(cfg.with_extension("vbox-prev"));
        Ok((all, skip))
    }
    .await;
    match r {
        Ok((mut paths, skip)) => {
            paths.retain(|p| !skip.contains(p));
            paths.extend(outside);
            paths.sort();
            Ok(Prepared {
                paths,
                stdin: None,
                undo: Undo::Vbox(pending),
            })
        }
        Err(e) => {
            let _ = finish(pending, say).await;
            Err(e)
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub async fn finish(p: Pending, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Some(s) = &p.snapshot
        && let Err(e) = vbm(&p.user, &["snapshot", &p.uuid, "delete", s], STOP_LIMIT).await
    {
        errors.push(format!("could not merge the backup snapshot: {e}"));
    }
    if let Some(c) = &p.copy {
        let _ = std::fs::remove_file(c);
    }
    if p.start {
        say("starting the VM again".into());
        if let Err(e) = vbm(
            &p.user,
            &["startvm", &p.uuid, "--type=headless"],
            STOP_LIMIT,
        )
        .await
        {
            errors.push(format!("could not start the VM again: {e}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    use std::io::Read;
    let mut b = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("random: {e}"))?;
    Ok(b)
}

fn new_uuid() -> Result<String, String> {
    let mut b = random::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// A MAC in VirtualBox's range (08:00:27), as the `.vbox` writes it.
fn new_mac() -> Result<String, String> {
    let b = random::<3>()?;
    Ok(format!("080027{}", hex::encode_upper(b)))
}

/// `Header: uuidCreation={…}` and `uuidParent={…}` of an image.
fn header_uuids(dump: &str) -> (Option<String>, Option<String>) {
    let find = |key: &str| {
        dump.lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .map(|v| {
                v.trim_matches(|c| c == '{' || c == '}')
                    .to_ascii_lowercase()
            })
            .filter(|v| is_uuid(v) && v != "00000000-0000-0000-0000-000000000000")
    };
    (find("Header: uuidCreation="), find("Header: uuidParent="))
}

/// The copy's settings: new machine and disk ids, name and MACs.
fn rewrite(xml: &str, ids: &HashMap<String, String>, name: &str) -> Result<String, String> {
    let mut s = xml.to_string();
    for (old, new) in ids {
        s = s
            .replace(old.as_str(), new)
            .replace(&old.to_ascii_uppercase(), new);
    }
    // `<Machine uuid="{…}" name="…"`: only that element's name.
    let start = s.find("<Machine ").ok_or("no <Machine> in the settings")?;
    let end = start + s[start..].find('>').ok_or("bad <Machine>")?;
    let tag = &s[start..end];
    let n = tag.find(" name=\"").ok_or("the machine has no name")? + 7;
    let n_end = n + tag[n..].find('"').ok_or("bad machine name")?;
    let escaped = name
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    s.replace_range(start + n..start + n_end, &escaped);
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.find("MACAddress=\"") {
        out.push_str(&rest[..i + 12]);
        rest = &rest[i + 12..];
        let j = rest.find('"').ok_or("bad MAC address")?;
        out.push_str(&new_mac()?);
        rest = &rest[j..];
    }
    out.push_str(rest);
    Ok(out)
}

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    let cfg_orig = g
        .paths
        .iter()
        .map(PathBuf::from)
        .find(|p| p.extension().is_some_and(|e| e == "vbox"))
        .ok_or("the backup holds no VirtualBox settings")?;
    let folder = cfg_orig.parent().ok_or("bad settings path")?.to_path_buf();
    if let Some(p) = g.paths.iter().find(|p| !Path::new(p).starts_with(&folder)) {
        return Err(format!(
            "the VM has disks outside its folder ({p}); restore it as files instead"
        ));
    }
    let owner = if g.storage.is_empty() {
        users()
            .into_iter()
            .filter(|u| folder.starts_with(&u.home))
            .max_by_key(|u| u.home.as_os_str().len())
            .ok_or("no VirtualBox user owns the backed-up folder; name one")?
    } else {
        user(&g.storage)?
    };
    if vms(&owner).await?.iter().any(|(n, _)| *n == g.new_id) {
        return Err(format!(
            "a VM named {} already exists; choose another name",
            g.new_id
        ));
    }
    let base = owner.home.join("VirtualBox VMs");
    let target = base.join(&g.new_id);
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }
    let tmp = base.join(format!(".magpiebox-restore-{}", g.new_id));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let r = restore_in(ctx, g, &owner, &folder, &tmp, &target).await;
    let _ = std::fs::remove_dir_all(&tmp);
    r
}

async fn restore_in(
    ctx: &RestoreCtx<'_>,
    g: &GuestRestore,
    owner: &User,
    folder: &Path,
    tmp: &Path,
    target: &Path,
) -> Result<String, String> {
    use std::os::unix::fs::{PermissionsExt, chown};
    let own = |p: &Path| {
        chown(p, Some(owner.uid), Some(owner.gid))
            .map_err(|e| format!("chown {}: {e}", p.display()))
    };
    own(tmp)?;
    std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    (ctx.say)(format!("restoring the VM's files for {}", g.new_id));
    ctx.restore_files(tmp).await?;
    let restored = tmp.join(folder.strip_prefix("/").unwrap_or(folder));
    let mut all = Vec::new();
    files(&restored, &mut all);
    let cfg = all
        .iter()
        .find(|p| file_name(p).starts_with(CONFIG_COPY))
        .or_else(|| {
            all.iter()
                .find(|p| p.extension().is_some_and(|e| e == "vbox"))
        })
        .cloned()
        .ok_or("the restored files hold no settings")?;
    let xml = std::fs::read_to_string(&cfg).map_err(|e| format!("read settings: {e}"))?;
    // New ids for the machine and every image (VirtualBox refuses a
    // second VM or disk with the same id).
    let mut ids: HashMap<String, String> = HashMap::new();
    let machine = xml
        .split("<Machine uuid=\"{")
        .nth(1)
        .and_then(|r| r.get(..36))
        .filter(|u| is_uuid(u))
        .ok_or("the settings have no machine id")?
        .to_ascii_lowercase();
    ids.insert(machine, new_uuid()?);
    let mut images = Vec::new();
    for p in all.iter().filter(|p| is_image(p)) {
        own(p)?;
        let path = p.display().to_string();
        let dump = vbm(owner, &["internalcommands", "dumphdinfo", &path], LIMIT).await?;
        let (id, parent) = header_uuids(&dump);
        let id = id.ok_or_else(|| format!("{path}: no disk id"))?;
        ids.insert(id.clone(), new_uuid()?);
        images.push((p.clone(), id, parent));
    }
    for (p, id, parent) in &images {
        let path = p.display().to_string();
        vbm(
            owner,
            &["internalcommands", "sethduuid", &path, &ids[id]],
            LIMIT,
        )
        .await?;
        if let Some(parent) = parent {
            let new = ids
                .get(parent)
                .ok_or_else(|| format!("{path}: its parent disk is not in the backup"))?;
            vbm(
                owner,
                &["internalcommands", "sethdparentuuid", &path, new],
                LIMIT,
            )
            .await?;
        }
    }
    let new_xml = rewrite(&xml, &ids, &g.new_id)?;
    // Image files named after their id (differencing images) follow it.
    for p in &all {
        let n = file_name(p);
        let lower = n.to_ascii_lowercase();
        if let Some((i, new)) = ids
            .iter()
            .find_map(|(o, new)| lower.find(o.as_str()).map(|i| (i, new)))
        {
            let renamed = format!("{}{new}{}", &n[..i], &n[i + 36..]);
            let _ = std::fs::rename(p, p.with_file_name(renamed));
        }
    }
    for p in &all {
        let n = file_name(p);
        if n.starts_with(CONFIG_COPY) || n.ends_with(".vbox") || n.ends_with(".vbox-prev") {
            let _ = std::fs::remove_file(p);
        }
    }
    let new_cfg = restored.join(format!("{}.vbox", g.new_id));
    std::fs::write(&new_cfg, new_xml).map_err(|e| format!("write settings: {e}"))?;
    std::fs::set_permissions(&new_cfg, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    own(&new_cfg)?;
    std::fs::rename(&restored, target)
        .map_err(|e| format!("move into {}: {e}", target.display()))?;
    let cfg_path = target
        .join(format!("{}.vbox", g.new_id))
        .display()
        .to_string();
    vbm(owner, &["registervm", &cfg_path], LIMIT).await?;
    if g.start {
        vbm(
            owner,
            &["startvm", &g.new_id, "--type=headless"],
            STOP_LIMIT,
        )
        .await?;
    }
    Ok(format!(
        "restored as VM {} in {}{}",
        g.new_id,
        target.display(),
        if g.start { " and started it" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let i = machine_readable(
            "name=\"vm 1\"\nUUID=\"a908a680-534e-47db-a92b-9912eda52d03\"\n\"IDE-0-0\"=\"/h/v/vm.vdi\"\n\"IDE-1-0\"=\"emptydrive\"\nmemory=128\n",
        );
        assert_eq!(get(&i, "name"), Some("vm 1"));
        assert_eq!(get(&i, "memory"), Some("128"));
        assert_eq!(attached(&i), vec![PathBuf::from("/h/v/vm.vdi")]);
        let (a, b) = header_uuids(
            "Header: uuidCreation={D315E405-CE12-4D4D-8D44-68965BE663B2}\nHeader: uuidParent={00000000-0000-0000-0000-000000000000}\n",
        );
        assert_eq!(a.as_deref(), Some("d315e405-ce12-4d4d-8d44-68965be663b2"));
        assert_eq!(b, None);
        assert!(is_uuid(&new_uuid().unwrap()));
    }

    #[test]
    fn rewrites_ids_name_and_macs() {
        let xml = r#"<Machine uuid="{11111111-1111-4111-8111-111111111111}" name="old" OSType="Other_64">
<HardDisk uuid="{22222222-2222-4222-8222-222222222222}" location="old.vdi"/>
<Adapter slot="0" MACAddress="080027A6DABD"/><Image uuid="{22222222-2222-4222-8222-222222222222}"/></Machine>"#;
        let ids = HashMap::from([
            (
                "11111111-1111-4111-8111-111111111111".to_string(),
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
            ),
            (
                "22222222-2222-4222-8222-222222222222".to_string(),
                "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".to_string(),
            ),
        ]);
        let out = rewrite(xml, &ids, "new").unwrap();
        assert!(
            out.contains(r#"<Machine uuid="{aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa}" name="new""#)
        );
        assert_eq!(
            out.matches("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").count(),
            2
        );
        assert!(!out.contains("080027A6DABD"));
        assert!(out.contains("MACAddress=\"080027"));
        assert!(out.contains(r#"location="old.vdi""#));
    }
}
