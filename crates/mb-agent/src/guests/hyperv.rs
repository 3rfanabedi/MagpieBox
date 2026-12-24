//! Hyper-V (ADR-007 §1): by the Windows agent on the host, or agentless
//! over SSH with a key MagpieBox made for the host ([`Remote`]). Both run
//! the same PowerShell scripts; only how they reach the host differs.
//!
//! A backup is the VM's configuration, exported without its disks (WMI
//! `ExportSystemDefinition`, the way backup software does it), plus its
//! disk files, streamed by Windows' own `tar.exe` into restic. PowerShell
//! never carries the data: piping binary data through it over SSH stalls.
//! - snapshot: a checkpoint (production where the guest supports it) keeps
//!   the disks still; it is merged back afterwards.
//! - suspend: the VM is saved; the export includes its memory.
//! - stop: a clean shutdown request (never forced), started again after.
//!
//! A restore imports a copy with new IDs under a new name; static MAC
//! addresses become dynamic and adapters whose switch is missing are
//! disconnected.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::Engine;
use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform, Remote};
use mb_restic::StdinSource;
use serde::{Deserialize, de::DeserializeOwned};

use super::{GuestRef, Prepared, RestoreCtx, Undo, ssh::Ssh};
use crate::Agent;

pub(super) const LIMIT: Duration = Duration::from_secs(120);
/// Shutdown, checkpoint merge, import: slow on a busy host.
const SLOW_LIMIT: Duration = Duration::from_secs(1800);
/// How long a VM gets to shut down in stop mode.
const SHUTDOWN_SECONDS: u32 = 300;
/// Windows' own tar (bsdtar, Windows 10 1803 / Server 2019 and later).
const TAR: &str = r"C:\Windows\System32\tar.exe";
/// Marks the PowerShell error line on standard error.
const ERR: &str = "MBERR: ";

/// Where the scripts run: this machine, or a host over SSH.
pub struct Host {
    ssh: Option<Ssh>,
}

impl Host {
    /// `remote` None: Hyper-V on this machine (Windows only).
    pub fn open(remote: Option<&Remote>, tmp: &Path) -> Result<Host, String> {
        let Some(r) = remote else {
            if cfg!(windows) {
                return Ok(Host { ssh: None });
            }
            return Err(
                "Hyper-V runs on Windows: install the agent there, or add the host as a connection"
                    .into(),
            );
        };
        Ok(Host {
            ssh: Some(Ssh::open(r, tmp, "hyperv")?),
        })
    }

    /// The program and arguments that run `cmd` (a cmd.exe command line)
    /// on the host.
    fn command(&self, cmd: &str) -> Result<(PathBuf, Vec<String>), String> {
        match &self.ssh {
            Some(s) => s.command(cmd),
            None => Ok((
                PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                vec!["/d".into(), "/c".into(), cmd.into()],
            )),
        }
    }

    /// Run a PowerShell script on the host; its last output line is JSON.
    async fn ps<T: DeserializeOwned>(&self, body: &str, limit: Duration) -> Result<T, String> {
        let script = format!(
            "$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
             try{{{body}}}catch{{[Console]::Error.WriteLine('{ERR}'+$_.Exception.Message);exit 1}}"
        );
        const PS: &str = "-NoProfile -NonInteractive -ExecutionPolicy Bypass";
        // Locally the script is an argument of powershell.exe itself (no
        // cmd.exe and its 8191-character limit); over SSH it goes on
        // standard input, as one line, so its length does not matter.
        let (prog, args, stdin) = if self.ssh.is_some() {
            let (p, a) = self.command(&format!("powershell.exe {PS} -Command -"))?;
            (p, a, Some(format!("{script}\n")))
        } else {
            let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let b64 = base64::engine::general_purpose::STANDARD.encode(utf16);
            let mut a: Vec<String> = PS.split(' ').map(str::to_string).collect();
            a.extend(["-EncodedCommand".into(), b64]);
            (
                PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
                a,
                None,
            )
        };
        let mut cmd = tokio::process::Command::new(&prog);
        cmd.args(&args)
            .stdin(if stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        crate::os::own_group(&mut cmd);
        let run = async {
            let mut child = cmd.spawn()?;
            if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
                use tokio::io::AsyncWriteExt;
                w.write_all(text.as_bytes()).await?;
                // Closing standard input ends `-Command -`.
                drop(w);
            }
            child.wait_with_output().await
        };
        let o = match tokio::time::timeout(limit, run).await {
            Err(_) => {
                return Err(format!(
                    "Hyper-V did not answer within {} s",
                    limit.as_secs()
                ));
            }
            Ok(Err(e)) => return Err(format!("could not run {}: {e}", prog.display())),
            Ok(Ok(o)) => o,
        };
        let out = String::from_utf8_lossy(&o.stdout);
        let err = String::from_utf8_lossy(&o.stderr);
        if !o.status.success() {
            if let Some(m) = err.lines().find_map(|l| l.trim().strip_prefix(ERR)) {
                let m = m.trim();
                return Err(match &self.ssh {
                    Some(s) if m.contains("ccess") && m.contains("denied") => format!(
                        "{m} ({} may not use this VM's folder: run the host's setup script from MagpieBox again)",
                        s.user
                    ),
                    _ => m.to_string(),
                });
            }
            let last = err
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('<') && !l.starts_with('#'))
                .unwrap_or("");
            return Err(match (&self.ssh, o.status.code()) {
                (Some(s), Some(255)) => format!("SSH to {}@{}: {last}", s.user, s.host),
                _ => format!("PowerShell failed ({}): {last}", o.status),
            });
        }
        let json = out
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with('{') || l.starts_with('['))
            .ok_or("Hyper-V gave no answer")?;
        serde_json::from_str(json).map_err(|e| format!("unexpected answer from Hyper-V: {e}"))
    }

    /// `tar.exe` writing `dir/.` and the disk files to standard output.
    /// Locally it runs directly by its full path (restic starts it with an
    /// empty environment, so there is no PATH); over SSH as a command line.
    fn tar_out(&self, dir: &str, disks: &[String]) -> Result<Vec<String>, String> {
        let mut parts = vec![("-C".to_string(), dir.to_string(), ".".to_string())];
        for d in disks {
            let (parent, file) = d
                .rsplit_once('\\')
                .ok_or_else(|| format!("unexpected disk path {d}"))?;
            parts.push(("-C".into(), parent.into(), file.into()));
        }
        if self.ssh.is_none() {
            let mut a = vec![TAR.to_string(), "-cf".into(), "-".into()];
            for (c, d, f) in parts {
                a.extend([c, d, f]);
            }
            return Ok(a);
        }
        let mut line = "tar.exe -cf -".to_string();
        for (c, d, f) in &parts {
            let _ = write!(line, " {c} {} {}", cmd_quote(d)?, cmd_quote(f)?);
        }
        let (prog, mut args) = self.command(&line)?;
        args.insert(0, prog.display().to_string());
        Ok(args)
    }

    /// `tar.exe` unpacking standard input into `dir`.
    fn tar_in(&self, dir: &str) -> Result<(PathBuf, Vec<String>), String> {
        if self.ssh.is_none() {
            return Ok((
                PathBuf::from(TAR),
                vec!["-xf".into(), "-".into(), "-C".into(), dir.into()],
            ));
        }
        self.command(&format!("tar.exe -xf - -C {}", cmd_quote(dir)?))
    }
}

/// A path for a cmd.exe command line: quoted; `"` and `%` (which cmd
/// expands even inside quotes) are refused.
fn cmd_quote(s: &str) -> Result<String, String> {
    if s.contains(['"', '%']) || s.chars().any(char::is_control) {
        return Err(format!("{s}: paths with \" or % are not supported"));
    }
    Ok(format!("\"{s}\""))
}

/// A PowerShell single-quoted string.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn is_guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[derive(Deserialize)]
struct Listed {
    id: String,
    name: String,
    state: String,
    mem: i64,
    disk: i64,
    ckpt: String,
    /// The shutdown integration service answers.
    shutdown: bool,
}

const LIST: &str = "$o=foreach($v in Get-VM){$d=0;foreach($x in Get-VMHardDiskDrive -VM $v){if($x.Path){try{$d+=(Get-VHD -Path $x.Path).FileSize}catch{}}};\
$s=Get-VMIntegrationService -VM $v|?{$_.Id -match '9F8233AC-BE49-4C79-8EE3-E7E1985B2077'};\
[pscustomobject]@{id=$v.Id.Guid;name=$v.Name;state=[string]$v.State;mem=[int64]$v.MemoryStartup;disk=[int64]$d;ckpt=[string]$v.CheckpointType;shutdown=[bool]($s -and $s.Enabled -and [string]$s.PrimaryStatusDescription -eq 'OK')}};\
ConvertTo-Json -Compress -InputObject @($o)";

fn state_word(s: &str) -> String {
    match s {
        "Running" => "running".into(),
        "Off" => "stopped".into(),
        other => other.to_ascii_lowercase(),
    }
}

pub async fn list(host: &Host) -> Result<Vec<Guest>, String> {
    let vms: Vec<Listed> = host.ps(LIST, LIMIT).await?;
    Ok(vms
        .into_iter()
        .map(|v| {
            let mut modes = Vec::new();
            if v.ckpt != "Disabled" {
                modes.push(GuestMode::Snapshot);
            }
            modes.push(GuestMode::Suspend);
            if v.shutdown {
                modes.push(GuestMode::Stop);
            }
            let note = match (v.ckpt.as_str(), v.shutdown) {
                ("Disabled", _) => Some("checkpoints are turned off for this VM: suspend or stop".into()),
                ("Standard", _) => Some("standard checkpoints: crash-consistent (production checkpoints use VSS in the guest)".into()),
                (_, false) if v.state == "Running" => Some("no shutdown integration service: stop mode will not work".into()),
                _ => None,
            };
            Guest {
                platform: Platform::Hyperv,
                kind: GuestKind::Vm,
                id: v.id.to_ascii_lowercase(),
                name: v.name,
                state: state_word(&v.state),
                disk_bytes: u64::try_from(v.disk).ok(),
                memory_bytes: u64::try_from(v.mem).ok(),
                modes,
                note,
            }
        })
        .collect())
}

/// What a backup changed on the host, undone by [`finish`].
pub struct Pending {
    host: Host,
    vm: String,
    snapshot: Option<String>,
    restart: bool,
    dir: Option<String>,
}

#[derive(Deserialize)]
struct Exported {
    dir: String,
    disks: Vec<String>,
    snapshot: Option<String>,
    restart: bool,
    state: String,
    /// `application` (VSS in the guest) or `crash` for a checkpoint.
    #[serde(default)]
    consistency: String,
}

/// Waits for a WMI method's job; defined in the scripts that call WMI.
const WAIT_JOB: &str = "function W($r,$w){if($r.ReturnValue -eq 4096){do{Start-Sleep -Milliseconds 300;$j=[wmi]$r.Job}while($j.JobState -in 3,4);if($j.JobState -ne 7){throw \"${w}: $($j.ErrorDescription)\"};$j}elseif($r.ReturnValue -ne 0){throw \"$w failed ($($r.ReturnValue))\"}};$ns='root\\virtualization\\v2';$sss=Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSnapshotService;";

/// Leftovers of an interrupted backup, the state change for `mode`, and
/// the configuration export. Snapshot mode takes a *recovery* checkpoint
/// (Hyper-V's backup checkpoint, 2016+): application-consistent through VSS
/// in the guest where it can, else crash-consistent; its configuration is
/// exported without disks (`CopySnapshotConfiguration` 3), and its disks
/// stay frozen for reading. Prints what [`Exported`] reads.
fn prepare_script(id: &str, mode: GuestMode, tag: &str, prefix: &str) -> String {
    let mode = mode.as_str();
    format!(
        "{WAIT_JOB}$v=Get-VM -Id {id};\
$cs=Get-WmiObject -Namespace $ns -Class Msvm_ComputerSystem -Filter \"Name='$($v.Id)'\";\
foreach($o in @(Get-VMSnapshot -VM $v|?{{$_.Name -like {pre}}})){{$x=Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter \"InstanceID='Microsoft:$($o.Id)'\";W ($sss.DestroySnapshot($x.__PATH)) 'old checkpoint'|Out-Null}};\
Get-ChildItem -LiteralPath $v.Path -Directory -Filter {pre}|Remove-Item -Recurse -Force;\
$was=[string]$v.State;$snap=$null;$rt=$false;$re=$false;$lvl='';\
if($was -eq 'Running'){{switch({mode}){{\
'snapshot'{{foreach($c in 1,2){{if($snap){{continue}};$set=([wmiclass]\"\\\\.\\${{ns}}:Msvm_VirtualSystemSnapshotSettingData\").CreateInstance();$set.ConsistencyLevel=$c;$set.IgnoreNonSnapshottableDisks=$true;\
try{{$r=$sss.CreateSnapshot($cs.__PATH,$set.GetText(1),32768);$j=W $r 'checkpoint';$snap=if($r.ResultingSnapshot){{[wmi]$r.ResultingSnapshot}}else{{$j.GetRelated('Msvm_VirtualSystemSettingData')|Select-Object -First 1}};$lvl=@('','application','crash')[$c]}}catch{{if($c -eq 2){{throw}}}}}}}}\
'suspend'{{Save-VM -VM $v;$rt=$true;$re=$true}}\
'stop'{{$j=Stop-VM -VM $v -Confirm:$false -AsJob;if(-not(Wait-Job $j -Timeout {SHUTDOWN_SECONDS})){{Stop-Job $j;throw 'the VM did not shut down within {SHUTDOWN_SECONDS} s (it needs the shutdown integration service)'}};Receive-Job $j;$re=$true}}}}}}\
elseif($was -eq 'Saved'){{$rt=$true}}elseif($was -ne 'Off'){{throw \"the VM is $was; back it up running, saved or off\"}};\
$svc=Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemManagementService;\
if($snap){{$snap=[wmi]$snap.__PATH;$snap.ElementName={tag};W ($svc.ModifySystemSettings($snap.GetText(1))) 'naming the checkpoint'|Out-Null}};\
$dir=Join-Path $v.Path {tag};\
$e=([wmiclass]\"\\\\.\\${{ns}}:Msvm_VirtualSystemExportSettingData\").CreateInstance();\
$e.CopyVmStorage=$false;$e.CopyVmRuntimeInformation=$rt;$e.CreateVmExportSubdirectory=$false;$e.CopySnapshotConfiguration=1;\
if($snap){{$e.SnapshotVirtualSystem=$snap.__PATH;$e.CopySnapshotConfiguration=3}};\
W ($svc.ExportSystemDefinition($cs.__PATH,$dir,$e.GetText(1))) 'export'|Out-Null;\
$h=if($snap){{$snap.GetRelated('Msvm_StorageAllocationSettingData')|?{{$_.ResourceType -eq 31}}|%{{$_.HostResource[0]}}}}else{{(Get-VMHardDiskDrive -VM $v).Path}};\
$d=@();foreach($p in $h){{while($p){{$d+=$p;$p=(Get-VHD -Path $p).ParentPath}}}};\
@{{name=$v.Name;id=$v.Id.Guid;generation=$v.Generation;mode={mode};state=$was;consistency=$lvl;disks=$d}}|ConvertTo-Json|Set-Content -LiteralPath (Join-Path $dir 'magpiebox.json') -Encoding UTF8;\
ConvertTo-Json -Compress -InputObject @{{dir=$dir;disks=@($d);snapshot=if($snap){{$snap.InstanceID}}else{{$null}};restart=$re;state=$was;consistency=$lvl}}",
        id = ps_quote(id),
        pre = ps_quote(&format!("{prefix}*")),
        tag = ps_quote(tag),
        mode = ps_quote(mode),
    )
}

fn finish_script(p: &Pending) -> String {
    let mut s = format!("{WAIT_JOB}$v=Get-VM -Id {};$err=@();", ps_quote(&p.vm));
    if let Some(snap) = &p.snapshot {
        let _ = write!(
            s,
            "try{{$x=Get-WmiObject -Namespace $ns -Class Msvm_VirtualSystemSettingData -Filter \"InstanceID='$({})'\";if($x){{W ($sss.DestroySnapshot($x.__PATH)) 'checkpoint'|Out-Null}}}}catch{{$err+='checkpoint: '+$_.Exception.Message}};",
            ps_quote(snap)
        );
    }
    if p.restart {
        s.push_str("try{Start-VM -VM $v}catch{$err+='start: '+$_.Exception.Message};");
    }
    if let Some(d) = &p.dir {
        let _ = write!(
            s,
            "try{{Remove-Item -LiteralPath {} -Recurse -Force}}catch{{$err+='export folder: '+$_.Exception.Message}};",
            ps_quote(d)
        );
    }
    s.push_str(
        "if($err){throw ($err -join '; ')};ConvertTo-Json -Compress -InputObject @{ok=$true}",
    );
    s
}

fn tag_prefix(agent: &Agent) -> String {
    format!("magpiebox-{}-", agent.state.name)
}

pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    if !is_guid(g.id) {
        return Err(format!("{} is not a Hyper-V VM ID", g.id));
    }
    let host = Host::open(g.remote, &agent.work_dir.join("tmp"))?;
    let prefix = tag_prefix(agent);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let tag = format!("{prefix}{now}");
    say(format!("preparing {} ({} mode)", g.id, g.mode.as_str()));
    let e: Exported = host
        .ps(&prepare_script(g.id, g.mode, &tag, &prefix), SLOW_LIMIT)
        .await?;
    say(match (e.state.as_str(), g.mode) {
        ("Running", GuestMode::Snapshot) if e.consistency == "crash" => format!(
            "checkpoint of {} taken, crash-consistent (no VSS in the guest: install its integration services)",
            g.id
        ),
        ("Running", GuestMode::Snapshot) => {
            format!("application-consistent checkpoint of {} taken", g.id)
        }
        ("Running", GuestMode::Suspend) => format!("{} saved (memory included)", g.id),
        ("Running", GuestMode::Stop) => format!("{} shut down", g.id),
        (s, _) => format!("{} is {}: backed up as it is", g.id, state_word(s)),
    });
    let pending = Pending {
        host,
        vm: g.id.to_string(),
        snapshot: e.snapshot,
        restart: e.restart,
        dir: Some(e.dir.clone()),
    };
    let mut names: Vec<&str> = e
        .disks
        .iter()
        .filter_map(|d| d.rsplit('\\').next())
        .collect();
    names.sort_unstable();
    if let Some(w) = names.windows(2).find(|w| w[0].eq_ignore_ascii_case(w[1])) {
        let msg = format!("two of the VM's disks are both called {}; rename one", w[0]);
        let _ = finish(pending, say).await;
        return Err(msg);
    }
    let command = match pending.host.tar_out(&e.dir, &e.disks) {
        Ok(c) => c,
        Err(err) => {
            let _ = finish(pending, say).await;
            return Err(err);
        }
    };
    say(format!(
        "backing up the configuration and {} disk file(s) of {}",
        e.disks.len(),
        g.id
    ));
    Ok(Prepared {
        paths: Vec::new(),
        stdin: Some(StdinSource {
            filename: format!("hyperv-{}.tar", g.id),
            command,
            env: Vec::new(),
        }),
        undo: Undo::Hyperv(pending),
    })
}

pub async fn finish(p: Pending, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    if p.snapshot.is_some() {
        say(format!("merging the checkpoint of {} back", p.vm));
    }
    if p.restart {
        say(format!("starting {} again", p.vm));
    }
    p.host
        .ps::<serde_json::Value>(&finish_script(&p), SLOW_LIMIT)
        .await
        .map(drop)
}

#[derive(Deserialize)]
struct Staged {
    stage: String,
}

#[derive(Deserialize)]
struct Imported {
    id: String,
    #[serde(default)]
    notes: Vec<String>,
}

fn check_name(n: &str) -> Result<(), String> {
    if n.is_empty()
        || n.len() > 100
        || n.chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|%".contains(c))
    {
        return Err(format!("{n:?} is not a usable VM name"));
    }
    Ok(())
}

fn stage_script(name: &str) -> String {
    format!(
        "$n={n};if(Get-VM -Name $n -ErrorAction SilentlyContinue){{throw \"a VM is already called $n\"}};\
$s=Join-Path (Get-VMHost).VirtualHardDiskPath ('.magpiebox-restore-'+$n);\
if(Test-Path -LiteralPath $s){{Remove-Item -LiteralPath $s -Recurse -Force}};\
New-Item -ItemType Directory -Path $s|Out-Null;ConvertTo-Json -Compress -InputObject @{{stage=$s}}",
        n = ps_quote(name)
    )
}

fn import_script(name: &str, stage: &str, start: bool) -> String {
    format!(
        "$n={n};$s={s};$notes=@();\
$c=Get-ChildItem -LiteralPath (Join-Path $s 'Virtual Machines') -Filter *.vmcx|Select-Object -First 1;\
if(-not $c){{throw 'the backup holds no VM configuration'}};\
$h=Get-VMHost;$vd=Join-Path $h.VirtualMachinePath $n;$hd=Join-Path $h.VirtualHardDiskPath $n;\
$r=Compare-VM -Path $c.FullName -Copy -GenerateNewId -VirtualMachinePath $vd -SnapshotFilePath $vd -SmartPagingFilePath $vd -VhdDestinationPath $hd -VhdSourcePath $s;\
foreach($i in @($r.Incompatibilities)){{if($i.Source -is [Microsoft.HyperV.PowerShell.VMNetworkAdapter]){{$i.Source|Disconnect-VMNetworkAdapter;$notes+=('network adapter disconnected: '+$i.Message)}}}};\
$r=Compare-VM -CompatibilityReport $r;\
if($r.Incompatibilities){{throw (($r.Incompatibilities|%{{$_.Message}}) -join '; ')}};\
$vm=Import-VM -CompatibilityReport $r;Rename-VM -VM $vm -NewName $n;\
$ErrorActionPreference='Continue';\
foreach($a in @(Get-VMNetworkAdapter -VM $vm|?{{-not $_.DynamicMacAddressEnabled}})){{\
if([string]$vm.State -ne 'Off'){{$notes+=('static MAC '+$a.MacAddress+' kept (the VM has saved memory); change it before running it next to the original')}}\
else{{try{{Set-VMNetworkAdapter -VMNetworkAdapter $a -DynamicMacAddress -ErrorAction Stop;$notes+=('static MAC '+$a.MacAddress+' became dynamic')}}\
catch{{$notes+=('static MAC '+$a.MacAddress+' kept ('+($_.Exception.Message -split [char]10)[0].Trim()+'); change it before running it next to the original')}}}}}};\
if({start}){{try{{Start-VM -VM $vm -ErrorAction Stop}}catch{{$notes+=('not started: '+($_.Exception.Message -split [char]10)[0].Trim())}}}};\
Remove-Item -LiteralPath $s -Recurse -Force;\
ConvertTo-Json -Compress -InputObject @{{id=$vm.Id.Guid;notes=@($notes)}}",
        n = ps_quote(name),
        s = ps_quote(stage),
        start = if start { "$true" } else { "$false" },
    )
}

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    check_name(&g.new_id)?;
    let file = &super::stream_file(g)?;
    let host = Host::open(g.remote.as_ref(), &ctx.agent.work_dir.join("tmp"))?;
    let st: Staged = host.ps(&stage_script(&g.new_id), LIMIT).await?;
    (ctx.say)(format!(
        "unpacking the backup on the Hyper-V host for {}",
        g.new_id
    ));
    let unpacked = match host.tar_in(&st.stage) {
        Ok((prog, args)) => {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.pipe_into(file, &prog, &a).await
        }
        Err(e) => Err(e),
    };
    let imported = match unpacked {
        Ok(()) => {
            (ctx.say)(format!("importing {} as a new VM", g.new_id));
            host.ps::<Imported>(&import_script(&g.new_id, &st.stage, g.start), SLOW_LIMIT)
                .await
        }
        Err(e) => Err(e),
    };
    match imported {
        Ok(i) => {
            for n in &i.notes {
                (ctx.say)(format!("{}: {n}", g.new_id));
            }
            Ok(format!(
                "Hyper-V VM {} ({})",
                g.new_id,
                i.id.to_ascii_lowercase()
            ))
        }
        Err(e) => {
            let _ = host
                .ps::<serde_json::Value>(
                    &format!(
                        "Remove-Item -LiteralPath {} -Recurse -Force -ErrorAction SilentlyContinue;ConvertTo-Json -Compress -InputObject @{{ok=$true}}",
                        ps_quote(&st.stage)
                    ),
                    LIMIT,
                )
                .await;
            Err(e)
        }
    }
}

pub use super::ssh::host_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(cmd_quote(r"C:\VMs\a b").unwrap(), r#""C:\VMs\a b""#);
        assert!(cmd_quote("C:\\100%").is_err());
        assert!(cmd_quote("a\"b").is_err());
        assert!(is_guid("e543f2dd-995c-46ce-a8be-6794622297dc"));
        assert!(!is_guid("e543f2dd-995c-46ce-a8be-6794622297d';"));
        assert!(check_name("web-01 copy").is_ok());
        assert!(check_name("a/b").is_err());
    }

    #[test]
    fn scripts_are_one_line() {
        // Over SSH a script goes to `powershell -Command -`, which runs
        // standard input line by line.
        let pending = Pending {
            host: Host { ssh: None },
            vm: "e543f2dd-995c-46ce-a8be-6794622297dc".into(),
            snapshot: Some("Microsoft:30FE4DA1-1C07-4199-83E2-BA076832F174".into()),
            restart: true,
            dir: Some(r"C:\VMs\x\magpiebox-a-1".into()),
        };
        for s in [
            prepare_script(
                "e543f2dd-995c-46ce-a8be-6794622297dc",
                GuestMode::Stop,
                "magpiebox-a-1761800000",
                "magpiebox-a-",
            ),
            finish_script(&pending),
            stage_script("web 01"),
            import_script("web 01", r"C:\stage", true),
            LIST.to_string(),
        ] {
            assert!(!s.contains('\n') && !s.contains('\r'), "{s}");
        }
    }
}
