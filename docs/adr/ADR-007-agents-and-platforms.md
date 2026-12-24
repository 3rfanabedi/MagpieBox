# ADR-007: Agents and virtualization platforms

- Status: Accepted (owner: "go ahead", 2026-10-27)
- Date: 2026-10-27
- Decided by: owner (scope), implementation choices proposed by the developer

## Context

Phase 5 backs up other machines. The owner wants every common platform in
Phase 5, not later (2026-10-27): plain Linux servers and LXCs, Proxmox VE,
Linux KVM/libvirt, LXC/LXD/Incus hosts, XCP-ng/XenServer, VMware ESXi,
Microsoft Hyper-V and VirtualBox. Platforms
without a real test host get throwaway ones (VMs with nested
virtualization).

Fixed by earlier decisions: restic does encryption and deduplication; the
agent connects out to the hub only (B.10); backup data reaches repositories
through the hub over mTLS and never directly (ADR-002); secrets stay in the
hub's vault (Phase 1, 4b).

## Decision

### 1. One agent, several source kinds

`mb-agent` is one static binary per OS/architecture (Linux amd64 and arm64,
Windows amd64). A source belongs to an agent and has a kind; each kind is a
small "producer" that gives restic either files or a stream:

| Kind | Runs on | Produces |
|---|---|---|
| `fs_paths` | any agent | files (restic reads them) |
| `command_stdin` | any agent | a stream from a command (`pg_dumpall`, `mysqldump`, …) |
| `proxmox_vzdump` | Proxmox VE host | `vzdump --stdout` per VM/CT (snapshot mode) |
| `libvirt` | KVM/libvirt host | disk images after an external disk-only snapshot (quiesced when the QEMU guest agent runs), then block-commit; plus the domain XML |
| `incus` / `lxd` / `lxc` | container host | `incus export` / `lxc export` stream, or snapshot + rootfs files for plain LXC |
| `xcpng` | XCP-ng / XenServer dom0 | `xe vm-snapshot` + `xe vm-export` to stdout, then snapshot removed |
| `hyperv` | Windows Hyper-V host: Windows agent on it, or agentless over SSH | recovery checkpoint (VSS) + configuration-only export + disk chain via `tar.exe`, checkpoint destroyed |
| `virtualbox` | VirtualBox host (Linux/Windows/macOS) | `VBoxManage snapshot` + disk files (or `export` when powered off) |
| `vmware` | any agent near the ESXi host or vCenter (nothing on ESXi) | snapshot (quiesced by VMware Tools where they run), `.vmx` + frozen disk chains + NVRAM streamed as a tar by `mb-agent vmware-export`, snapshot removed; over SSH (`vim-cmd`, free licence) or the vSphere API (ESXi or vCenter) — see §1b |

Hooks before/after each job (e.g. stop a service, `fsfreeze`) are
per-source commands on the agent, with time limits.

#### 1a. Guests: inventory, selection, restore (implemented 2026-10-27)

Owner (2026-10-27): the agent finds everything on its host that can be
backed up, and the user chooses in the app what and how; several guests per
source (one repository, so guests built from the same OS share data);
restore as a **new** guest (never over an existing one) or as files.

* **Inventory** (`Task::Inventory`, `GET /api/v1/agents/{id}/inventory`,
  cached on the hub until "Look again"): Proxmox VMs and containers
  (`pvesh get /cluster/resources`, guests of this node only), libvirt
  domains (`virsh list/dominfo/domblklist`), Incus and LXD instances
  (`list --format json`), and the host's real file systems (added as
  folders with one click). Each guest lists the methods that work for it.
* **Source** `producer: {kind: "guests", platform, all | include, exclude,
  mode}`. Each run asks the agent for the current list (so "all" picks up
  new guests), then backs up one guest per task: one snapshot each, tagged
  `mb-guest=<platform>:<id>`, `mb-guest-name=`, `mb-guest-kind=`. A guest
  that fails does not stop the others (the run is then partial); a mode a
  guest cannot do falls back to its best one, logged.
* **How each platform is saved:**

| Platform | Live (snapshot) | Stop | Restore as new guest |
|---|---|---|---|
| Proxmox VE | `vzdump <id> --stdout --mode snapshot --compress 0` (uncompressed, so restic deduplicates); `suspend` too | vzdump `--mode stop` | VM: `restic dump … \| qmrestore - <new VMID> --unique 1`; CT: dump to a file in the agent's work dir, `pct restore <new> <file> --unique 1`; VMID must be free (`pvesh get /cluster/nextid --vmid`). Tested on PVE 9.2 (VM and unprivileged CT, all three modes). The tools run under umask 022: with the agent's 077, tar of an unprivileged CT cannot open vzdump's and pct's folders. A CT restore needs a file because `pct restore <id> -` requires `--rootfs storage:size`, and the size is only in the archive. Retention applies per guest. |
| KVM / libvirt | external disk-only snapshot with `--quiesce` (falls back to crash-consistent when there is no guest agent); images + `dumpxml --inactive` saved; `blockcommit --active --pivot` afterwards; overlays sit next to the images (QEMU must reach them), recorded in the agent's dir and merged at its next start after a crash | clean `virsh shutdown` (never forced), start again after | images restored to `/var/lib/libvirt/images/<new>/`, definition with new name, no UUID or MAC addresses, `virsh define` |
| Incus / LXD | `export <name> /dev/stdout --quiet --instance-only --compression none` | stop, export, start | `import /dev/stdin <new>`, then the copy's `volatile.*.hwaddr` are cleared |
| Hyper-V (agent on the host or agentless over SSH) | the same PowerShell scripts run locally or over SSH. A **recovery checkpoint** (WMI `CreateSnapshot` type 32768; application-consistent through VSS in the guest, else crash-consistent and said in the log) named `magpiebox-<agent>-<time>`; its configuration exported without disks (`ExportSystemDefinition`, `CopySnapshotConfiguration` 3, `CopyVmStorage` false: about 4 MB); the frozen disk chain (`.vhdx` + parents) and the export streamed by Windows' `tar.exe` into restic (never through PowerShell: binary data over SSH stalls in it); the checkpoint destroyed (merge). Leftovers are removed by name at the VM's next backup. Suspend: `Save-VM`, export with the memory (`CopyVmRuntimeInformation`), start again. An off or saved VM is backed up as it is | `Stop-VM` (shutdown integration service; never `-TurnOff`), up to 5 min, back up, `Start-VM` | `restic dump \| tar.exe -x` into a staging folder under the host's disk folder, `Compare-VM -Copy -GenerateNewId` (adapters on a missing switch disconnected), `Import-VM`, `Rename-VM`; static MACs made dynamic and start are best effort (notes in the job log). Needs space for the staging copy plus the import |
| VirtualBox (Linux host) | runs as the VM's owner (`runuser`; id `<user>/<VM UUID>`). The `.vbox` is copied to `.magpiebox-<file>.vbox`, a live snapshot `magpiebox-<agent>-<time>` moves writes to a differencing image, the folder's files from before it are saved, the snapshot is merged back (`snapshot delete`); leftovers are cleaned at the VM's next backup. Suspend: `controlvm savestate`, back up (with the `.sav`), start again | ACPI power button, waits up to 5 min (never forced; a guest that ignores ACPI fails the backup and keeps running), back up, start headless | files restored to a temporary folder next to the owner's `VirtualBox VMs`; every image gets a new id (`internalcommands sethduuid`/`sethdparentuuid`, read with `dumphdinfo`, so nothing is registered next to the original), the `.vbox` gets the new machine and disk ids, name and MACs (08:00:27), files named after an old id are renamed; moved into `VirtualBox VMs/<new>` and `registervm`. Disks outside the VM folder: restore as files |
| XCP-ng (agentless) | XAPI `VM.snapshot` named `magpiebox-<agent>-<time>`, `/export?use_compression=false` of the snapshot (XVA), then the snapshot and its disks destroyed; one left by a crashed run is removed at the VM's next backup. A halted VM is exported directly | `VM.clean_shutdown` (never forced: a VM without guest tools or ACPI fails the backup and keeps running), export, `VM.start` | `PUT /import` streamed from `restic dump`, with a Content-Length (XAPI refuses chunked uploads) from `restic ls`; XAPI gives new UUIDs and MACs; renamed to the new name, which must be free. Storage: SR name or UUID, empty for the pool default |

  XCP-ng runs through a **hypervisor connection** (`/api/v1/hypervisors`):
  the pool master's `https://` address, the SHA-256 of its certificate (read
  by the agent, compared by the user with `openssl x509 -in
  /etc/xensource/xapi-ssl.pem -noout -fingerprint -sha256` on the master),
  a user, and the agent that reaches it. The password is in the vault; the
  hub sends it with each task only. The export runs as `mb-agent
  xapi-export` under restic's `--stdin-from-command`, the XAPI session in
  its environment (never in a process's arguments). Tested on XCP-ng 8.3
  (nested on Proxmox VE 9.2): live and stop backups, restore as a new VM
  (new UUID and MAC, same disk data), a taken name refused.

  VirtualBox on a host that also runs KVM: VirtualBox cannot share VT-x
  with a loaded `kvm_intel`/`kvm_amd` (VERR_VMX_IN_VMX_ROOT_MODE). Tested
  with VirtualBox 7.2.22 on Debian 13 (nested on Proxmox VE 9.2): live,
  suspend and stop backups, a guest ignoring ACPI (fails after 5 min, keeps
  running), restore of stop and live backups as new running VMs next to the
  original (new machine, disk and MAC ids; same disk data).

  Hyper-V without an agent on the host runs through a hypervisor
  connection of kind `hyperv`: `ssh://host[:port]`, the host key the user
  confirmed (read with `ssh-keyscan` by the agent, shown as `SHA256:…`), a
  local account, and an Ed25519 key the hub makes for that host (OpenSSH
  format, kept in memory until the connection is saved, then in the
  vault; sent to the agent per task, written to a private temporary
  folder and removed after). MagpieBox shows a setup script: OpenSSH
  Server on, the firewall rule for every network profile (Windows' own is
  private-only), a local account in Hyper-V Administrators and OpenSSH
  Users (Server 2025 admits only those groups), modify rights on the VM
  folders and their parents, and the key in
  `ProgramData\ssh\magpiebox_authorized_keys` via a `Match User` block.
  Not an administrator. Run it again after adding VMs in new folders.

  The Windows agent: `mb-agent.exe` cross-built with mingw-w64, a Windows
  service (`mb-agent service`, restart-on-failure, below-normal priority)
  that puts itself in a kill-on-close job object, so no child outlives
  it. Installed by `install.ps1` (curl.exe with the hub's key pin) or the
  MSI (built with wixl; `msiexec /i … HUBURL= PIN= TOKEN=`; the enrol
  action hides its command line so the token is not logged). restic gets
  `SystemRoot` (without it, it hangs on networking) and backs up paths
  through a VSS snapshot (`--use-fs-snapshot`). VirtualBox on Windows is
  not supported: VMs live in each user's VBoxSVC, the agent is SYSTEM.

  Tested on Windows Server 2025 Standard (evaluation), nested on Proxmox
  VE 9.2: MSI and PowerShell install, upgrade, VSS file backup and
  restore, Hyper-V agentless (least-privileged account) and local:
  inventory, backup of an off VM including a disk chain, recovery
  checkpoint and configuration-only export, leftover cleanup, restore as a
  new VM with the disks' contents verified. Not yet tested: running VMs
  (Windows' hypervisor would not start nested on that host's Skylake CPU
  under KVM), i.e. VSS inside a guest, `Save-VM` and shutdown.

#### 1b. VMware ESXi and vCenter (implemented 2026-10-30, owner's choice: both ways in, vCenter now)

  A hypervisor connection of kind `vmware`, reached one of two ways the
  user picks when adding it (the address says which; switching means
  adding it again, the logins differ):
  - **SSH to an ESXi host** (`ssh://host[:port]`): a key the hub makes,
    the host key pinned, as for Hyper-V, but ECDSA P-256: ESXi 8's SSH
    server runs in FIPS mode and refuses Ed25519 keys (found on a real
    host). The setup is a few shell lines
    for the host (as root): the key in `/etc/ssh/keys-<user>/
    authorized_keys` with `no-pty,no-port-forwarding,…` (ESXi keeps that
    folder across reboots). The account needs the Administrator role:
    ESXi admits no less to its shell. Works with the free licence.
  - **vSphere API** (`https://host`), of an ESXi host or vCenter: user and
    password, certificate pinned as for XCP-ng. Hand-written SOAP calls
    (`/sdk`; parsed with `roxmltree`, MIT/Apache-2.0) and the datastores'
    HTTP interface (`/folder`) in the same session. Snapshots need a
    licence that allows API changes (paid, or the 60-day evaluation); the
    free licence's refusal is turned into "connect over SSH instead".
    Least privileges: Datastore › Browse, Low level file operations;
    Virtual machine › Snapshot management, Interaction › Power on/off,
    Inventory › Register; Resource › Assign VM to resource pool.

  Datastores over SSH come from `esxcli storage filesystem list`, without
  ESXi's own system volume (`VMFSOS`, `VMFS-L`) and boot banks (`vfat`).

  A running VM holds its disks, the ones its snapshot froze included, so
  that nothing else opens them: `cat` gets "Device or resource busy" and
  `/folder` a 500 (found on a real ESXi 8.0 U3 host; HEAD still gives the
  size). So for a running VM (snapshot or stop mode) each frozen disk is
  first copied on the datastore into `magpiebox-<agent>-<uuid>/` as one
  thin file (`vmkfstools -i … -d thin`, or `CopyVirtualDisk_Task`; chains
  merged), the snapshot is removed (or the VM started) right after, and
  the copies are streamed, then deleted. The VM's datastore needs room for
  a thin copy (checked first); a leftover copy is removed at the next
  backup. An off VM's files are read where they are.

  The VM's id is its instance UUID (`vc.uuid`), the same through SSH, the
  API and vCenter; a VM registered on a standalone host has none (ESXi
  only sets it when a VM is created through the API), so its BIOS UUID
  stands in, and a restored copy gets a new `vc.uuid`. Backup: leftover snapshots named
  `magpiebox-<agent>-…` removed; a running VM gets a snapshot without
  memory, quiesced when VMware Tools run (else crash-consistent, said in
  the log); stop mode asks the guest to shut down (needs Tools; never
  forced; 5 minutes). The `.vmx` the VM now runs on names the snapshot's
  new deltas; each delta's descriptor names the frozen parent, and the
  chain is followed from there to the base disk. The backup is one tar
  (`vmware-<uuid>.tar`, written by `mb-agent vmware-export`, which restic
  runs; GNU base-256 sizes for files of 8 GiB and more) in one folder:
  `magpiebox.json` (name, UUID, datastore, total size), the `.vmx`
  rewritten to name the frozen files by bare name, every descriptor with
  bare parent and extent names, the data files, the NVRAM. Independent
  disks are not covered by snapshots: left out in snapshot mode (marked
  not present in the copy's `.vmx`, said in the log), included when the
  VM is off or stopped. Raw device mappings are refused. VMware's disk
  library (VDDK) is not used — its licence does not allow shipping it —
  so each backup reads whole disks (thin ones too); restic stores only
  what changed.

  Restore streams the tar from `restic dump` straight to a new folder
  `[datastore] <name>/` (nothing staged on the agent; the datastore is
  the original one unless the user names another; the free space is
  checked first, disks are written in full), renames the `.vmx` and NVRAM
  after the new VM, drops `uuid.bios`, `uuid.location`, `vc.uuid` and
  generated MAC addresses, sets `uuid.action = "create"`, registers it
  (`vim-cmd solo/registervm`, or `RegisterVM_Task` in the datastore's
  datacenter with a host that mounts it and its resource pool) and starts
  it if asked. Static MACs are kept and reported. A failed restore removes
  the folder it made (only a top-level folder it created).

  Tested against VMware's simulator vcsim (govmomi v0.52.0, Apache-2.0,
  test-only; `docs/dev/vmware-testing.md`) as a standalone ESXi host and
  as vCenter (a VM in a cluster and one on a standalone host): login,
  inventory, snapshot create/list/remove, the export tar, a new folder
  (a second create fails), streamed upload, registration with new UUIDs.
  vcsim keeps empty VM files and makes no delta disks, so the snapshot
  chain, `vim-cmd` and the shell path are tested on a nested ESXi 8 host.

  The agent sends a heartbeat while it prepares a guest and undoes the
  changes (a shutdown can take minutes before restic starts), so the hub
  does not give up on a quiet job.

  File-backed libvirt disks only (block and network disks are reported, not
  backed up). Tested on the dev VM with Incus 6.0.4 and libvirt 11.3 /
  QEMU 10.0 (emulated guest): live and stop backups, overlay merge, restore
  as new guests (the Incus copy holds the original's data; the VM copy gets
  its own UUID and runs).


### 2. Control channel

The agent enrols with a one-time token: it creates a key pair, sends a CSR,
and the hub's CA signs a client certificate (ADR-002 CA). Afterwards it
long-polls `https://hub:8444/agent/v1/…` with mTLS: heartbeat, next job,
progress, log lines, result. Port 8444 only accepts client certificates
signed by the hub CA. Agent offline = no heartbeat for a configurable time
(`agent.offline` event, `agent.online` when it is back; jobs for an offline
agent fail at once with the time of its last contact).

Certificate renewal (implemented 2026-10-27): client certificates last two
years. When fewer than `agents.renew_days_before` days (default 90) are
left, the hub sets `x-mb-renew-certificate` on poll answers; between jobs
the agent makes a new key, sends a CSR to `POST /agent/v1/renew` with its
current certificate, and replaces its files atomically (`client.pem`
last). The hub accepts the previous certificate until the new one is first
used, so a lost answer or a crash mid-renewal never locks an agent out;
then the old one is refused. Failed renewals are retried hourly.
`agent.cert_expiring` warns once, 14 days before the end, for an agent
that could not renew (offline for months). The agent CA and the agent
port's server certificate last ten years; the server certificate is
re-issued with the same key (the installer's pin stays valid).

### 3. Data plane (extends ADR-002)

For each job the hub starts `rclone serve restic --append-only
--private-repos` on a Unix socket in a 0700 directory, backed by the job's
destination: a mounted USB disk, or any online storage connection (the hub's
storage sessions from Phase 4b). The hub's mTLS listener forwards the job's
requests to that socket. The agent's restic talks `rest:https://hub:8444/…`
with `--tls-client-cert` and the hub CA pinned. Consequences: agents never
hold storage credentials; one path for disks and every cloud; the hub
carries all backup bytes.

restic's repository password is sent to the agent for the job only (over
mTLS, kept in memory, never written to disk) because restic encrypts on the
source.

Pruning, checks and retention stay on the hub, as today (agents cannot
delete: append-only).

How each storage kind is served (implemented 2026-10-27):

| Destination | Served by |
|---|---|
| USB disk, folder, NFS/SMB mount | `rclone serve restic <dir>` |
| WebDAV/Nextcloud, cloud drives, rclone remotes | `rclone serve restic <remote>` with the session's rclone config |
| S3, B2, Azure Blob, GCS | `rclone serve restic mb:<bucket>/<path>`; the remote `mb` is defined only through `RCLONE_CONFIG_MB_*` environment variables, so credentials never appear on a command line |
| SFTP | the same, with rclone's external `ssh` set to the hub's own ssh command (generated key, pinned host key) |
| rest-server | no rclone (it cannot talk to rest-server): the hub forwards the agent's requests to the server with the hub's login and CA |

The agent port enforces the append-only rules for every kind as well:
`DELETE` only on `locks/`, no `POST` to the repository root or `config`.
For rest-server, which may not be append-only itself, the hub also refuses a
`POST` to any existing file (it checks with `HEAD` first), so an agent can
never overwrite repository data.

### 3a. Link test and time estimates (implemented 2026-10-27)

On request only (agent page "Test link", or "Measure size and link" on a
source), the hub hands the agent a probe task: five small round trips, then
upload and download for 5 s each (`/agent/v1/probe/*`, at most 1 GiB per
direction, zeros: TLS does not compress). With a source, the agent also adds
up the files under its paths (60 s limit; `complete: false` when cut short).
Nothing runs in the background. The last result is stored with the agent;
measured sizes are kept in memory (a day for agents, 10 minutes for hub
folders, which the estimate measures itself).

`GET /api/v1/backup-jobs/{id}/estimate` (was `/sources/{id}/estimate` before ADR-009) (pure logic in `backup::estimate`): the
median wall-clock time of the last 5 successful runs, with their range; for
a first backup, the size over the measured upload (agents) or an assumed
80 MB/s (hub), plus 15 s fixed costs, marked as a lower bound when the size
is incomplete. While a job runs, restic's own remaining-time figure is
shown instead.

### 4. Fallback storage (staged mode, implemented 2026-10-27)

Owner's design (2026-10-27): per **schedule**, an optional always-online
storage connection is the **fallback**. The owner agrees once, when setting
it (`fallback_accepted`), that a fallback backup is a full backup when the
fallback holds nothing for the source, and that it is removed from the
fallback once moved.

* **When:** at the due time, none of the schedule's destinations is there
  (USB disk not plugged in, or an online destination whose last attempt
  found it unreachable). The run then goes to the fallback at once instead
  of waiting; no plug request is made.
* **Only if it fits:** the estimate (a full backup, or the usual change
  size when the fallback still holds the source's waiting snapshots) plus
  `[backup] fallback_reserve_mib` (default 1024) must fit the fallback's
  last known free space, counting other runs planned there in the same
  tick. Otherwise `fallback.skipped` (warning) and the run waits for its
  destination as before. One run never deletes another's data for room.
* **During the run** (fallback is a directory: local path, NFS, SMB) free
  space is checked every 15 s; below the reserve the backup is stopped,
  stale locks are removed and the repository is pruned, so nothing
  half-written stays. Network backends without a size (S3 …) rely on the
  provider's own quota errors.
* **Chunker parameters:** every repository the hub writes to gets a
  template on the hub (`<data_dir>/chunker/<repo id>`, `config` and `keys`
  only, a few KB). A new fallback repository is created like the template
  of its destination's repository; a destination repository that does not
  exist yet is created like the fallback one. `restic copy` then stores
  shared data once. Without a template (an older repository not written
  since) the first move may store data twice; a warning says so.
* **Move** (job kind `move`): when a destination with waiting snapshots is
  there (after its plug-in maintenance), the hub copies them with `restic
  copy`, confirms each one arrived (`original` of the copies), checks the
  destination repository, records `fallback.removed` in the audit log, then
  forgets them on the fallback and prunes. The copies keep their job, so
  history and estimates stay. A failed move keeps everything on the
  fallback and is retried at the next plug-in (USB) or after an hour
  (online). Events: `fallback.used`, `fallback.skipped`, `fallback.moved`.
* **Restore** works from the fallback while snapshots wait there (marked
  "On fallback · moves to …"). Retention ignores waiting snapshots; their
  copies follow the destination's policy.
* **Limits:** restic gives both repositories of a copy the same
  environment, so the fallback and the destination cannot both be network
  backends; the schedule form refuses such a pair (a USB disk is always a
  directory). An append-only rest-server fallback keeps moved snapshots
  until its admin removes them.

### 5. Distribution

The hub serves the agent binaries and the pinned restic binaries for each
platform (downloaded once by the hub with checksums, or bundled in release
packages), so source machines need no internet access. Install: one
command shown in the UI (`curl … | sh` on Linux, a PowerShell line on
Windows) with the one-time token; a systemd unit / Windows service keeps the
agent running.

## Alternatives considered

- **Agentless for everything (SSH from the hub).** Simpler install, but
  needs SSH root access to every host and sends secrets the other way.
  Kept only for ESXi, where no agent can run.
- **Agents write straight to the storage.** Faster for cloud targets, but
  every agent would hold storage credentials and could delete data.
- **rest-server per job (ADR-002 as written).** Works only for local paths;
  `rclone serve restic` covers local paths and all online kinds with the
  same append-only guarantee, and rclone is already required (Phase 4b).

## Open points / verification needed

- Tested on real hosts (see above and `docs/phases/phase-5.md`); still
  untested: Hyper-V running VMs, a real vCenter, a suspended VMware VM.
- VMware: every backup reads whole disks (no VDDK, so no changed block
  tracking reads); restic deduplicates. A later option: the API's
  `QueryChangedDiskAreas` with HTTP range reads, without VDDK
  `(unverified)`. Datacenters inside folders need their inventory path
  for `/folder?dcPath=`; only top-level datacenters are handled now.
