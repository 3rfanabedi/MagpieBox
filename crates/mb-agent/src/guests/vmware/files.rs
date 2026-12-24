//! A VM's files on its datastores, without I/O: the `.vmx` and the disk
//! descriptors are small text files; what they name is read elsewhere.
//!
//! A backup holds every file in one folder, so the descriptors' parent
//! names and the `.vmx`'s disk names are rewritten to bare file names. A
//! snapshot taken for the backup leaves the VM writing to new delta disks;
//! the `.vmx` in the backup names the files the snapshot froze instead.

use std::collections::HashMap;

/// `[datastore] folder/file`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DsPath {
    pub ds: String,
    pub path: String,
}

impl DsPath {
    pub fn parse(s: &str) -> Result<DsPath, String> {
        let bad = || format!("{s:?} is not a datastore path ([datastore] folder/file)");
        let rest = s.trim().strip_prefix('[').ok_or_else(bad)?;
        let (ds, path) = rest.split_once(']').ok_or_else(bad)?;
        let path = path.trim_start();
        if ds.is_empty() || path.is_empty() {
            return Err(bad());
        }
        check_path(path)?;
        Ok(DsPath {
            ds: ds.to_string(),
            path: path.to_string(),
        })
    }

    pub fn dir(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(d, _)| d)
    }

    pub fn file(&self) -> &str {
        self.path.rsplit_once('/').map_or(&self.path, |(_, f)| f)
    }

    /// A file next to this one.
    pub fn sibling(&self, name: &str) -> DsPath {
        DsPath {
            ds: self.ds.clone(),
            path: if self.dir().is_empty() {
                name.to_string()
            } else {
                format!("{}/{name}", self.dir())
            },
        }
    }
}

impl std::fmt::Display for DsPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.ds, self.path)
    }
}

/// No `..`, no control characters, nothing a shell or URL could misread
/// once quoted.
fn check_path(p: &str) -> Result<(), String> {
    if p.starts_with('/')
        || p.split('/').any(|c| c.is_empty() || c == "." || c == "..")
        || p.chars().any(|c| c.is_control() || c == '\\')
    {
        return Err(format!("{p:?}: unusual datastore path"));
    }
    Ok(())
}

/// A datastore's name and how the host's shell reaches it
/// (`/vmfs/volumes/<uuid>`), to read absolute paths in `.vmx` files.
#[derive(Debug, Clone, Default)]
pub struct Datastores {
    /// Volume UUID (or name) → name.
    by_volume: HashMap<String, String>,
}

impl Datastores {
    pub fn add(&mut self, name: &str, volume: &str) {
        self.by_volume.insert(volume.to_string(), name.to_string());
        self.by_volume.insert(name.to_string(), name.to_string());
    }

    /// A file name from a `.vmx` or descriptor: relative to `base`'s
    /// folder, or `/vmfs/volumes/<uuid or name>/…`.
    pub fn resolve(&self, base: &DsPath, name: &str) -> Result<DsPath, String> {
        if let Some(rest) = name.strip_prefix("/vmfs/volumes/") {
            let (vol, path) = rest
                .split_once('/')
                .ok_or_else(|| format!("{name}: unexpected path"))?;
            let ds = self
                .by_volume
                .get(vol)
                .ok_or_else(|| format!("{name}: on a datastore this host does not show"))?;
            check_path(path)?;
            return Ok(DsPath {
                ds: ds.clone(),
                path: path.to_string(),
            });
        }
        if name.starts_with('/') {
            return Err(format!("{name}: not on a datastore"));
        }
        check_path(name)?;
        Ok(base.sibling(name))
    }
}

/// `key = "value"` lines of a `.vmx` (keys compare without case).
pub fn vmx_get<'a>(vmx: &'a str, key: &str) -> Option<&'a str> {
    vmx.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(key)
            .then(|| v.trim().trim_matches('"'))
    })
}

/// A virtual disk of the `.vmx`: its device (`scsi0:0`) and file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmxDisk {
    pub device: String,
    pub file: String,
    /// `independent-persistent` / `-nonpersistent`: snapshots skip it.
    pub independent: bool,
}

pub fn vmx_disks(vmx: &str) -> Vec<VmxDisk> {
    let mut out = Vec::new();
    for l in vmx.lines() {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let Some(dev) = k
            .len()
            .checked_sub(".fileName".len())
            .filter(|n| k[*n..].eq_ignore_ascii_case(".fileName"))
            .map(|n| &k[..n])
        else {
            continue;
        };
        if !["scsi", "sata", "nvme", "ide"]
            .iter()
            .any(|b| dev.to_ascii_lowercase().starts_with(b))
            || !dev.contains(':')
        {
            continue;
        }
        let file = v.trim().trim_matches('"');
        let kind = vmx_get(vmx, &format!("{dev}.deviceType")).unwrap_or("");
        let present = vmx_get(vmx, &format!("{dev}.present")).unwrap_or("TRUE");
        if !file.to_ascii_lowercase().ends_with(".vmdk")
            || kind.contains("cdrom")
            || present.eq_ignore_ascii_case("false")
        {
            continue;
        }
        let mode = vmx_get(vmx, &format!("{dev}.mode")).unwrap_or("");
        out.push(VmxDisk {
            device: dev.to_string(),
            file: file.to_string(),
            independent: mode.starts_with("independent"),
        });
    }
    out
}

/// What a disk descriptor says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub create_type: String,
    pub parent: Option<String>,
    /// The data files, as written.
    pub extents: Vec<String>,
}

pub fn descriptor(text: &str) -> Result<Descriptor, String> {
    if !text.contains("# Disk DescriptorFile") && !text.contains("createType") {
        return Err("not a VMware disk descriptor".into());
    }
    let value = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
        })
    };
    let create_type = value("createType").unwrap_or_default();
    let parent = value("parentFileNameHint").filter(|p| !p.is_empty());
    let mut extents = Vec::new();
    for l in text.lines() {
        let l = l.trim();
        if !["RW ", "RDONLY ", "NOACCESS "]
            .iter()
            .any(|p| l.starts_with(p))
        {
            continue;
        }
        let (Some(a), Some(b)) = (l.find('"'), l.rfind('"')) else {
            continue;
        };
        if b > a + 1 {
            extents.push(l[a + 1..b].to_string());
        }
    }
    if create_type.to_ascii_lowercase().contains("rawdevicemap") {
        return Err("raw device mappings cannot be backed up this way".into());
    }
    if extents.is_empty() {
        return Err("the descriptor names no data file".into());
    }
    Ok(Descriptor {
        create_type,
        parent,
        extents,
    })
}

/// The descriptor with its parent and extents named by bare file names.
pub fn flatten_descriptor(text: &str) -> String {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let mut out = String::with_capacity(text.len());
    for l in text.lines() {
        let t = l.trim();
        if let Some((k, v)) = t.split_once('=')
            && k.trim() == "parentFileNameHint"
        {
            out.push_str(&format!(
                "parentFileNameHint=\"{}\"",
                base(v.trim().trim_matches('"'))
            ));
        } else if ["RW ", "RDONLY ", "NOACCESS "]
            .iter()
            .any(|p| t.starts_with(p))
            && let (Some(a), Some(b)) = (l.find('"'), l.rfind('"'))
            && b > a
        {
            out.push_str(&l[..=a]);
            out.push_str(&base(&l[a + 1..b]));
            out.push_str(&l[b..]);
        } else {
            out.push_str(l);
        }
        out.push('\n');
    }
    out
}

/// Replace `key`'s value (or add the line).
pub fn vmx_set(vmx: &str, key: &str, value: &str) -> String {
    let mut found = false;
    let mut out = String::with_capacity(vmx.len() + 64);
    for l in vmx.lines() {
        match l.split_once('=') {
            Some((k, _)) if k.trim().eq_ignore_ascii_case(key) => {
                if !found {
                    out.push_str(&format!("{key} = \"{value}\"\n"));
                }
                found = true;
            }
            _ => {
                out.push_str(l);
                out.push('\n');
            }
        }
    }
    if !found {
        out.push_str(&format!("{key} = \"{value}\"\n"));
    }
    out
}

/// Remove every line whose key `drop` accepts.
pub fn vmx_drop(vmx: &str, drop: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(vmx.len());
    for l in vmx.lines() {
        if l.split_once('=')
            .is_some_and(|(k, _)| drop(&k.trim().to_ascii_lowercase()))
        {
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// The `.vmx` of a restored copy: a new name, new UUIDs and generated MAC
/// addresses (static ones are kept and reported), nothing tied to the
/// original's host. `seed` makes its new instance UUID (`vc.uuid`): a
/// standalone ESXi host gives a registered VM none of its own.
pub fn vmx_for_copy(vmx: &str, name: &str, seed: &[u8]) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    for l in vmx.lines() {
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim().to_ascii_lowercase();
            if k.starts_with("ethernet")
                && k.ends_with(".addresstype")
                && v.trim().trim_matches('"').eq_ignore_ascii_case("static")
            {
                let n = &k[..k.len() - ".addresstype".len()];
                let mac = vmx_get(vmx, &format!("{n}.address")).unwrap_or("?");
                notes.push(format!(
                    "static MAC {mac} kept; change it before running the copy next to the original"
                ));
            }
        }
    }
    let mut v = vmx_drop(vmx, |k| {
        matches!(
            k,
            "uuid.bios"
                | "uuid.location"
                | "vc.uuid"
                | "sched.swap.derivedname"
                | "migrate.hostlog"
        ) || (k.starts_with("ethernet")
            && (k.ends_with(".generatedaddress") || k.ends_with(".generatedaddressoffset")))
    });
    v = vmx_set(&v, "displayName", name);
    v = vmx_set(&v, "uuid.action", "create");
    v = vmx_set(&v, "vc.uuid", &new_vc_uuid(seed));
    (v, notes)
}

/// `52 xx xx xx xx xx xx xx-xx xx xx xx xx xx xx xx`, as vCenter writes
/// them, from a hash of `seed`.
fn new_vc_uuid(seed: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h: [u8; 32] = Sha256::digest(seed).into();
    h[0] = 0x52;
    let hex: Vec<String> = h[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}", hex[..8].join(" "), hex[8..].join(" "))
}

/// A VM name that is also a usable folder name.
pub fn check_name(n: &str) -> Result<(), String> {
    if n.is_empty()
        || n.len() > 80
        || n.starts_with('.')
        || n.chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|%[]'$`".contains(c))
    {
        return Err(format!("{n:?} is not a usable VM name"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VMX: &str = r#".encoding = "UTF-8"
displayName = "web 01"
uuid.bios = "56 4d 1a"
vc.uuid = "52 aa"
nvram = "web 01.nvram"
scsi0:0.present = "TRUE"
scsi0:0.fileName = "web 01-000001.vmdk"
scsi0:1.fileName = "/vmfs/volumes/5f1e-aa/data/web 01_1.vmdk"
scsi0:1.mode = "independent-persistent"
sata0:0.deviceType = "cdrom-image"
sata0:0.fileName = "/vmfs/volumes/iso/debian.iso"
nvme0:0.present = "FALSE"
nvme0:0.fileName = "old.vmdk"
ethernet0.addressType = "generated"
ethernet0.generatedAddress = "00:0c:29:aa:bb:cc"
ethernet1.addressType = "static"
ethernet1.address = "00:50:56:01:02:03"
"#;

    #[test]
    fn datastore_paths() {
        let p = DsPath::parse("[datastore1] web 01/web 01.vmx").unwrap();
        assert_eq!(
            (p.ds.as_str(), p.dir(), p.file()),
            ("datastore1", "web 01", "web 01.vmx")
        );
        assert_eq!(p.to_string(), "[datastore1] web 01/web 01.vmx");
        assert_eq!(p.sibling("a.vmdk").path, "web 01/a.vmdk");
        for bad in ["datastore1/x", "[ds]", "[ds] ../x", "[ds] /abs", "[] x"] {
            assert!(DsPath::parse(bad).is_err(), "{bad}");
        }
        let mut d = Datastores::default();
        d.add("fast", "5f1e-aa");
        assert_eq!(
            d.resolve(&p, "/vmfs/volumes/5f1e-aa/data/x.vmdk").unwrap(),
            DsPath {
                ds: "fast".into(),
                path: "data/x.vmdk".into()
            }
        );
        assert_eq!(d.resolve(&p, "x.vmdk").unwrap().path, "web 01/x.vmdk");
        assert!(d.resolve(&p, "/vmfs/volumes/other/x.vmdk").is_err());
        assert!(d.resolve(&p, "/etc/passwd").is_err());
        assert!(d.resolve(&p, "../x.vmdk").is_err());
    }

    #[test]
    fn disks_of_a_vmx() {
        let d = vmx_disks(VMX);
        assert_eq!(d.len(), 2, "{d:?}");
        assert_eq!(d[0].device, "scsi0:0");
        assert!(!d[0].independent && d[1].independent);
        assert_eq!(vmx_get(VMX, "DISPLAYNAME"), Some("web 01"));
    }

    #[test]
    fn descriptors() {
        let text = "# Disk DescriptorFile\nversion=1\nCID=1\nparentCID=2\ncreateType=\"seSparse\"\nparentFileNameHint=\"/vmfs/volumes/5f1e/web/web.vmdk\"\n\n# Extent description\nRW 41943040 SESPARSE \"web-000001-sesparse.vmdk\"\n";
        let d = descriptor(text).unwrap();
        assert_eq!(d.parent.as_deref(), Some("/vmfs/volumes/5f1e/web/web.vmdk"));
        assert_eq!(d.extents, ["web-000001-sesparse.vmdk"]);
        let flat = flatten_descriptor(text);
        assert!(flat.contains("parentFileNameHint=\"web.vmdk\""), "{flat}");
        assert!(flat.contains("RW 41943040 SESPARSE \"web-000001-sesparse.vmdk\""));
        let base = "# Disk DescriptorFile\ncreateType=\"vmfs\"\nRW 8 VMFS \"/vmfs/volumes/x/web-flat.vmdk\"\n";
        assert_eq!(descriptor(base).unwrap().parent, None);
        assert!(flatten_descriptor(base).contains("VMFS \"web-flat.vmdk\""));
        assert!(
            descriptor("createType=\"vmfsRawDeviceMap\"\nRW 8 VMFSRDM \"x-rdm.vmdk\"\n").is_err()
        );
        assert!(descriptor("hello").is_err());
    }

    #[test]
    fn copies_get_new_identities() {
        let (v, notes) = vmx_for_copy(VMX, "web 01 restored", b"seed");
        assert_eq!(vmx_get(&v, "displayName"), Some("web 01 restored"));
        assert_eq!(vmx_get(&v, "uuid.bios"), None);
        let vc = vmx_get(&v, "vc.uuid").unwrap();
        assert_ne!(vc, "52 aa");
        assert!(vc.starts_with("52 ") && vc.len() == 47, "{vc}");
        assert_ne!(
            vmx_for_copy(VMX, "x", b"other").0,
            vmx_for_copy(VMX, "x", b"seed").0
        );
        assert_eq!(vmx_get(&v, "ethernet0.generatedAddress"), None);
        assert_eq!(vmx_get(&v, "ethernet1.address"), Some("00:50:56:01:02:03"));
        assert_eq!(vmx_get(&v, "uuid.action"), Some("create"));
        assert_eq!(notes.len(), 1);
        assert!(check_name("web 01 restored").is_ok());
        for bad in ["", "a/b", ".hidden", "x'y", "a[1]"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
