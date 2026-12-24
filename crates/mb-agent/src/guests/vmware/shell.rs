//! An ESXi host's shell over SSH: `vim-cmd` for VMs and snapshots,
//! `esxcli` for datastores, and plain `cat` for files under
//! `/vmfs/volumes`. Every path is single-quoted for the host's `sh`.

use std::time::Duration;

use mb_proto::guest::Remote;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    EXPORT_ENV, Item, LIMIT, Power, Reach, SHUTDOWN_SECONDS, SLOW_LIMIT, Snap, Store, Vm,
    files::DsPath, tar,
};
use crate::guests::ssh::Ssh;

pub struct Shell {
    ssh: Ssh,
}

/// A word for the host's `sh`.
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn host_path(p: &DsPath) -> String {
    q(&format!("/vmfs/volumes/{}/{}", p.ds, p.path))
}

/// A VMID from `vim-cmd` (a number).
fn vmid(s: &str) -> Result<&str, String> {
    if !s.is_empty() && s.len() < 12 && s.bytes().all(|b| b.is_ascii_digit()) {
        Ok(s)
    } else {
        Err(format!("{s:?} is not a VMID"))
    }
}

/// The last non-empty line of a program's error output.
fn last_line(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

impl Shell {
    pub async fn open(r: &Remote, tmp: &std::path::Path) -> Result<Shell, String> {
        Ok(Shell {
            ssh: Ssh::open(r, tmp, "esxi")?,
        })
    }

    fn cmd(&self, script: &str) -> Result<tokio::process::Command, String> {
        cmd_for(&self.ssh, script)
    }

    /// Run `script` on the host; its standard output.
    async fn run(&self, script: &str, limit: Duration) -> Result<String, String> {
        let mut c = self.cmd(script)?;
        c.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let o = tokio::time::timeout(limit, c.output())
            .await
            .map_err(|_| format!("the ESXi host did not answer within {} s", limit.as_secs()))?
            .map_err(|e| format!("could not run ssh: {e}"))?;
        if o.status.success() {
            return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
        }
        let last = last_line(&o.stderr);
        Err(match o.status.code() {
            Some(255) => format!("SSH to {}@{}: {last}", self.ssh.user, self.ssh.host),
            _ if last.is_empty() => format!("the ESXi host answered {}", o.status),
            _ => last,
        })
    }

    pub async fn list(&self) -> Result<Vec<Vm>, String> {
        let out = self.run(LIST, LIMIT).await?;
        Ok(parse_list(&out))
    }

    pub async fn stores(&self) -> Result<Vec<Store>, String> {
        let out = self
            .run("esxcli --formatter=csv storage filesystem list", LIMIT)
            .await?;
        parse_stores(&out)
    }

    pub async fn snapshots(&self, vm: &Vm) -> Result<Vec<Snap>, String> {
        let out = self
            .run(
                &format!("vim-cmd vmsvc/snapshot.get {}", vmid(&vm.handle)?),
                LIMIT,
            )
            .await?;
        Ok(parse_snapshots(&out))
    }

    pub async fn snapshot(&self, vm: &Vm, name: &str, quiesce: bool) -> Result<Snap, String> {
        let id = vmid(&vm.handle)?;
        self.run(
            &format!(
                "vim-cmd vmsvc/snapshot.create {id} {} {} 0 {}",
                q(name),
                q("MagpieBox backup; removed when it ends"),
                u8::from(quiesce)
            ),
            SLOW_LIMIT,
        )
        .await?;
        self.snapshots(vm)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| "the snapshot was not created".to_string())
    }

    pub async fn remove_snapshot(&self, vm: &Vm, s: &Snap) -> Result<(), String> {
        let sid = vmid(&s.handle)?;
        self.run(
            &format!("vim-cmd vmsvc/snapshot.remove {} {sid}", vmid(&vm.handle)?),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
    }

    /// A clean shutdown through VMware Tools, waited for on the host.
    pub async fn shutdown(&self, vm: &Vm) -> Result<(), String> {
        let id = vmid(&vm.handle)?;
        self.run(
            &format!(
                "vim-cmd vmsvc/power.shutdown {id} >/dev/null || exit 1; i=0; \
                 while [ $i -lt {SHUTDOWN_SECONDS} ]; do \
                 vim-cmd vmsvc/power.getstate {id} | grep -q 'Powered off' && exit 0; \
                 sleep 3; i=$((i+3)); done; \
                 echo 'the VM did not shut down within {SHUTDOWN_SECONDS} s' >&2; exit 1"
            ),
            Duration::from_secs(SHUTDOWN_SECONDS + 60),
        )
        .await
        .map(drop)
    }

    pub async fn power_on(&self, vm: &Vm) -> Result<(), String> {
        self.run(
            &format!("vim-cmd vmsvc/power.on {}", vmid(&vm.handle)?),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
    }

    /// The size of a file, or None if it is missing.
    pub async fn size(&self, p: &DsPath) -> Result<Option<u64>, String> {
        let out = self
            .run(
                &format!(
                    "f={}; [ -e \"$f\" ] || {{ echo none; exit 0; }}; ls -lnd -- \"$f\"",
                    host_path(p)
                ),
                LIMIT,
            )
            .await?;
        if out.trim() == "none" {
            return Ok(None);
        }
        out.split_whitespace()
            .nth(4)
            .and_then(|n| n.parse().ok())
            .map(Some)
            .ok_or_else(|| format!("{p}: unexpected answer from ls"))
    }

    pub async fn read_text(&self, p: &DsPath, max: u64) -> Result<String, String> {
        let size = self
            .size(p)
            .await?
            .ok_or_else(|| format!("{p} is missing"))?;
        if size > max {
            return Err(format!("{p} is larger than expected"));
        }
        self.run(&format!("cat -- {}", host_path(p)), LIMIT).await
    }

    pub async fn clone_disk(&self, from: &DsPath, to: &DsPath) -> Result<(), String> {
        self.run(
            &format!(
                "vmkfstools -i {} -d thin {} >/dev/null",
                host_path(from),
                host_path(to)
            ),
            SLOW_LIMIT,
        )
        .await
        .map(drop)
        .map_err(|e| format!("copying {from}: {e}"))
    }

    /// A new folder (fails if it exists: a restore never writes into one).
    pub async fn mkdir(&self, p: &DsPath) -> Result<(), String> {
        self.run(&format!("mkdir -- {}", host_path(p)), LIMIT)
            .await
            .map(drop)
            .map_err(|e| format!("{p}: {e}"))
    }

    pub async fn remove_dir(&self, p: &DsPath) -> Result<(), String> {
        // Only folders a restore made: one level under the datastore.
        if p.path.contains('/') {
            return Err(format!("{p}: not a restore folder"));
        }
        self.run(&format!("rm -rf -- {}", host_path(p)), SLOW_LIMIT)
            .await
            .map(drop)
    }

    /// `size` bytes of `data` into a new file.
    pub async fn write(
        &self,
        p: &DsPath,
        size: u64,
        data: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<(), String> {
        let f = host_path(p);
        let mut c = self.cmd(&format!(
            "f={f}; [ -e \"$f\" ] && {{ echo \"$f exists\" >&2; exit 1; }}; cat > \"$f\""
        ))?;
        c.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        let mut child = c.spawn().map_err(|e| format!("could not run ssh: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no ssh input")?;
        let copied = tokio::io::copy(&mut data.take(size), &mut stdin).await;
        drop(stdin);
        let o = child
            .wait_with_output()
            .await
            .map_err(|e| format!("ssh: {e}"))?;
        if !o.status.success() {
            return Err(format!("writing {p}: {}", last_line(&o.stderr)));
        }
        match copied {
            Ok(n) if n == size => Ok(()),
            Ok(_) => Err("the backup ends too early".into()),
            Err(e) => Err(format!("writing {p}: {e}")),
        }
    }

    pub async fn register(&self, vmx: &DsPath, name: &str) -> Result<Vm, String> {
        let out = self
            .run(
                &format!("vim-cmd solo/registervm {} {}", host_path(vmx), q(name)),
                SLOW_LIMIT,
            )
            .await?;
        let id = out.trim().to_string();
        vmid(&id).map_err(|_| format!("registering the VM: {}", out.trim()))?;
        self.list()
            .await?
            .into_iter()
            .find(|v| v.handle == id)
            .ok_or_else(|| "the new VM is not listed".to_string())
    }

    pub fn reach(&self) -> Reach {
        Reach::Ssh {
            dir: self.ssh.dir().to_path_buf(),
            host: self.ssh.host.clone(),
            port: self.ssh.port,
            user: self.ssh.user.clone(),
        }
    }
}

fn cmd_for(ssh: &Ssh, script: &str) -> Result<tokio::process::Command, String> {
    let (prog, args) = ssh.command(script)?;
    let mut c = tokio::process::Command::new(prog);
    c.args(args).env_remove(EXPORT_ENV).kill_on_drop(true);
    #[cfg(windows)]
    crate::os::own_group(&mut c);
    Ok(c)
}

/// Every VM's summary, each after a `@@VM <vmid>` line.
const LIST: &str = "vim-cmd vmsvc/getallvms 2>/dev/null | awk 'NR>1 && $1 ~ /^[0-9]+$/ {print $1}' | \
while read id; do echo \"@@VM $id\"; vim-cmd vmsvc/get.summary \"$id\" 2>/dev/null; done";

/// A `key = value,` line's value, unquoted.
fn value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (k, v) = line.trim().split_once(" = ")?;
    if k != key {
        return None;
    }
    let v = v.trim().trim_end_matches(',');
    Some(
        v.strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .unwrap_or(v),
    )
}

fn parse_list(out: &str) -> Vec<Vm> {
    let mut vms = Vec::new();
    for part in out.split("@@VM ").skip(1) {
        let mut lines = part.lines();
        let Some(handle) = lines.next().map(str::trim) else {
            continue;
        };
        let (mut name, mut uuid, mut vmx, mut power, mut tools) = (None, None, None, None, None);
        let mut bios: Option<String> = None;
        let (mut mem, mut committed, mut in_config, mut template) = (0u64, 0u64, false, false);
        for l in lines {
            if l.trim_start()
                .starts_with("config = (vim.vm.Summary.ConfigSummary)")
            {
                in_config = true;
            }
            if in_config && name.is_none() {
                name = value(l, "name").map(str::to_string);
            }
            if in_config && let Some(v) = value(l, "template") {
                template = v == "true";
            }
            uuid = uuid.or_else(|| value(l, "instanceUuid").map(str::to_string));
            if in_config {
                bios = bios.or_else(|| value(l, "uuid").map(str::to_string));
            }
            vmx = vmx.or_else(|| value(l, "vmPathName").map(str::to_string));
            power = power.or_else(|| value(l, "powerState").map(str::to_string));
            tools = tools.or_else(|| value(l, "toolsRunningStatus").map(str::to_string));
            if let Some(v) = value(l, "memorySizeMB") {
                mem = v.parse().unwrap_or(0);
            }
            if let Some(v) = value(l, "committed") {
                committed = committed.max(v.parse().unwrap_or(0));
            }
        }
        let uuid = uuid
            .filter(|u| !u.is_empty())
            .or(bios.filter(|u| !u.is_empty()));
        let (Some(name), Some(uuid), Some(vmx)) = (name, uuid, vmx) else {
            continue;
        };
        let Ok(vmx) = DsPath::parse(&vmx) else {
            continue;
        };
        if template || vmid(handle).is_err() {
            continue;
        }
        vms.push(Vm {
            handle: handle.to_string(),
            id: uuid,
            name,
            power: match power.as_deref() {
                Some("poweredOn") => Power::On,
                Some("suspended") => Power::Suspended,
                _ => Power::Off,
            },
            memory_mb: mem,
            committed,
            vmx,
            tools: tools.as_deref() == Some("guestToolsRunning"),
        });
    }
    vms
}

/// `esxcli --formatter=csv storage filesystem list`: VMFS, NFS and vSAN
/// datastores that are mounted (not ESXi's own `VMFSOS`/`VMFS-L` system
/// volume or its `vfat` boot banks).
fn parse_stores(out: &str) -> Result<Vec<Store>, String> {
    let mut lines = out.lines().filter(|l| !l.trim().is_empty());
    let head: Vec<String> = lines
        .next()
        .ok_or("esxcli listed no file systems")?
        .split(',')
        .map(|h| h.trim().replace(' ', "").to_ascii_lowercase())
        .collect();
    let col = |n: &str| head.iter().position(|h| h == n);
    let (Some(mp), Some(name), Some(free)) = (col("mountpoint"), col("volumename"), col("free"))
    else {
        return Err("unexpected esxcli output".into());
    };
    let mounted = col("mounted");
    let kind = col("type");
    let mut out = Vec::new();
    for l in lines {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        let get = |i: usize| f.get(i).copied().unwrap_or("");
        let vol = get(mp).trim_start_matches("/vmfs/volumes/");
        if get(name).is_empty()
            || vol.is_empty()
            || mounted.is_some_and(|m| get(m).eq_ignore_ascii_case("false"))
            || kind.is_some_and(|t| {
                let t = get(t).to_ascii_uppercase();
                t == "VFAT" || t == "VMFSOS" || t == "VMFS-L"
            })
        {
            continue;
        }
        out.push(Store {
            name: get(name).to_string(),
            volume: vol.to_string(),
            free: get(free).parse().unwrap_or(0),
        });
    }
    Ok(out)
}

/// `vim-cmd vmsvc/snapshot.get`: `--Snapshot Name : x` / `--Snapshot Id : 3`.
fn parse_snapshots(out: &str) -> Vec<Snap> {
    let mut snaps = Vec::new();
    let mut name: Option<String> = None;
    for l in out.lines() {
        let t = l.trim_start_matches(['-', '|', ' ']);
        let Some((k, v)) = t.split_once(':') else {
            continue;
        };
        match k.trim() {
            "Snapshot Name" => name = Some(v.trim().to_string()),
            "Snapshot Id" => {
                if let Some(n) = name.take() {
                    snaps.push(Snap {
                        name: n,
                        handle: v.trim().to_string(),
                    });
                }
            }
            _ => {}
        }
    }
    snaps
}

/// The files, read with `cat` over SSH, into the tar on `out`.
pub async fn export<W: AsyncWrite + Unpin>(
    reach: &Reach,
    items: &[Item],
    out: &mut W,
) -> Result<(), String> {
    let Reach::Ssh {
        dir,
        host,
        port,
        user,
    } = reach
    else {
        return Err("not an SSH export".into());
    };
    let ssh = Ssh::reuse(dir.clone(), host.clone(), *port, user.clone());
    for i in items {
        if let Some(t) = &i.text {
            tar::write_file(out, &i.name, i.size, &mut t.as_bytes()).await?;
            continue;
        }
        let from = i.from.as_ref().ok_or("an item without a source")?;
        let mut c = cmd_for(&ssh, &format!("cat -- {}", host_path(from)))?;
        c.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = c.spawn().map_err(|e| format!("could not run ssh: {e}"))?;
        let mut stdout = child.stdout.take().ok_or("no ssh output")?;
        let wrote = tar::write_file(out, &i.name, i.size, &mut stdout).await;
        drop(stdout);
        let o = child
            .wait_with_output()
            .await
            .map_err(|e| format!("ssh: {e}"))?;
        if !o.status.success() {
            return Err(format!("reading {from}: {}", last_line(&o.stderr)));
        }
        wrote?;
    }
    out.flush().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(q("it's"), r"'it'\''s'");
        let p = DsPath::parse("[datastore 1] web 01/web 01.vmx").unwrap();
        assert_eq!(
            host_path(&p),
            "'/vmfs/volumes/datastore 1/web 01/web 01.vmx'"
        );
        assert!(vmid("12").is_ok());
        assert!(vmid("1;reboot").is_err());
    }

    #[test]
    fn summaries() {
        let out = r#"@@VM 1
Listsummary:
(vim.vm.Summary) {
   vm = 'vim.VirtualMachine:1',
   runtime = (vim.vm.RuntimeInfo) {
      powerState = "poweredOn",
   },
   guest = (vim.vm.Summary.GuestSummary) {
      toolsRunningStatus = "guestToolsRunning",
      hostName = "web",
   },
   config = (vim.vm.Summary.ConfigSummary) {
      name = "web 01",
      template = false,
      vmPathName = "[datastore1] web 01/web 01.vmx",
      memorySizeMB = 2048,
      uuid = "564d1a2b-0000-0000-0000-000000000001",
      instanceUuid = "52aa1a2b-0000-0000-0000-000000000001",
   },
   storage = (vim.vm.Summary.StorageSummary) {
      committed = 4294967296,
      uncommitted = 1024,
   },
}
@@VM 2
garbage
@@VM 3
   config = (vim.vm.Summary.ConfigSummary) {
      name = "registered",
      vmPathName = "[datastore1] r/r.vmx",
      uuid = "564df5f0-d7ff-bc95-357b-ee7bc3a92159",
      instanceUuid = "",
   },
"#;
        let v = parse_list(out);
        assert_eq!(v.len(), 2);
        assert_eq!(
            v[1].id, "564df5f0-d7ff-bc95-357b-ee7bc3a92159",
            "BIOS UUID when there is no instance UUID"
        );
        assert_eq!(v[0].name, "web 01");
        assert_eq!(v[0].id, "52aa1a2b-0000-0000-0000-000000000001");
        assert_eq!(v[0].power, Power::On);
        assert!(v[0].tools);
        assert_eq!(v[0].memory_mb, 2048);
        assert_eq!(v[0].committed, 4294967296);
        assert_eq!(v[0].vmx.file(), "web 01.vmx");
    }

    #[test]
    fn stores_and_snapshots() {
        let csv = "MountPoint,VolumeName,UUID,Mounted,Type,Size,Free,\n/vmfs/volumes/5f1e-aa,datastore1,5f1e-aa,true,VMFS-6,107105746944,90000000000,\n/vmfs/volumes/0b0,OSDATA-x,0b0,true,VMFSOS,1,1,\n,,x,false,vfat,1,1,\n";
        let s = parse_stores(csv).unwrap();
        assert_eq!(
            s.len(),
            1,
            "the OS volume and the boot bank are not datastores"
        );
        assert_eq!(
            (s[0].name.as_str(), s[0].volume.as_str(), s[0].free),
            ("datastore1", "5f1e-aa", 90000000000)
        );
        // ESXi 8.0 U3 as installed (columns in another order).
        let real = "Free,MountPoint,Mounted,Size,Type,UUID,VolumeName,\n117001158656,/vmfs/volumes/6ae48d02-dbc315ab-9828-bc24112dfee8,true,119990648832,VMFSOS,6ae48d02-dbc315ab-9828-bc24112dfee8,OSDATA-6ae48d02-dbc315ab-9828-bc24112dfee8,\n3958177792,/vmfs/volumes/fb926e91-174b5f82-078c-35f7e38ae75b,true,4293591040,vfat,fb926e91-174b5f82-078c-35f7e38ae75b,BOOTBANK1,\n80000000000,/vmfs/volumes/6ae48d09-aa,true,90000000000,VMFS-6,6ae48d09-aa,datastore1,\n";
        let s = parse_stores(real).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].name.as_str(), s[0].free), ("datastore1", 80000000000));
        let snaps = "Get Snapshot:\n|-ROOT\n--Snapshot Name        : before upgrade\n--Snapshot Id        : 1\n--Snapshot Desciption  : \n----|-CHILD\n------Snapshot Name        : magpiebox-a-1\n------Snapshot Id        : 2\n";
        let s = parse_snapshots(snaps);
        assert_eq!(s.len(), 2);
        assert_eq!(
            (s[1].name.as_str(), s[1].handle.as_str()),
            ("magpiebox-a-1", "2")
        );
    }
}
