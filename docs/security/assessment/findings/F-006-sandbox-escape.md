# F-006 Code inside the hub service could take over the host

**Status: fixed (2026-11-14), found by the HOST-02 re-test.** Design: ADR-012.

- **Tests:** HOST-01 (service sandbox), HOST-02 (from service to host)
- **Component:** C7 the hub host (systemd unit)
- **Position:** P3: needs code execution inside the hub first (a bug in the
  web/API service, a malicious hook)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:H/UI:N/S:C/C:H/I:H/A:H ≈ 6.8
  as a chained step. On its own it is a missing defence in depth, not an
  entry point.

## What

A script run under the hub's exact unit settings tried the usual ways to
persist on the host. On 0.9.0 as released it could:

| Attempt | 0.9.0 |
|---|---|
| load a kernel module | possible |
| write into PID 1's memory (`/proc/1/mem`) | possible |
| remount `/` read-write, then change system files | possible (it changed root's password on the test VM) |
| open the system disk's block device read-write | possible |
| write `/etc/cron.d`, systemd units, `/root/.ssh`, `/usr` directly | blocked (ProtectSystem=strict) |

The unit listed no capabilities, so the root service kept all of them. It
also needed `CAP_SYS_ADMIN` (mounting) and device access, and with those
any read-only wall can be remounted away. **Correction:** the first
assessment round recorded the dangerous capabilities as dropped (F-004).
The live test shows that was wrong.

## Fix

1. **Capabilities.** The unit lists only what the hub uses, each justified
   in the unit. Kernel modules, kernel logs, clock, host name, namespaces
   and the obsolete, swap, reboot and CPU-emulation system calls are off.
2. **Privilege separation (ADR-012).** Formatting, mounting, power-down and
   SMART moved to the small root helper `mb-diskd`. The hub drops
   `CAP_SYS_ADMIN` and `CAP_SYS_RAWIO` and sees no device nodes
   (`PrivateDevices=yes`, `ProtectKernelTunables=yes`).

   The helper checks every request itself:
   - the system disk and non-USB disks are never touched;
   - mounts go only to the hub's own mount points, reached without
     following symlinks, and are moved there by file handle;
   - share options come from an allow-list with `nosuid,nodev,noexec`;
   - rclone runs as the unprivileged user `magpiebox-fuse`.

## Verification (Debian 13 test hub, upgraded with the installer)

- The same escape script under the new unit: **every attempt above is
  blocked**. Only the hub's own data folder and the data paths stay
  writable.
- `systemd-analyze security mb-hub`: **8.3 EXPOSED → 3.2 OK**. mb-diskd:
  5.9 MEDIUM. It runs in the host's mount namespace by design, and its
  rights are listed in its unit.
- Acting as a compromised hub on the helper's socket, every misuse was
  refused:
  - format, mount or power off the system disk;
  - mount over `/etc`, by `../`, or on a symlink to `/etc`;
  - unmount `/` or remount `/etc`;
  - the NFS option `bind`, or an address that injects options;
  - `/etc/shadow` as SMB credentials or as an rclone config;
  - an unknown request field, and a non-root caller.
- Everything still works through the helper:
  - a USB-disk backup (mount read-only, remount read-write, back to
    read-only);
  - NFSv4, NFSv4.2 and NFSv3 storage;
  - SMB with a password (credentials file);
  - an SFTP source through rclone (browsed as `magpiebox-fuse`).

  The full hub test suite passes.

## What remains, and why (HOST-01)

`systemd-analyze` still flags these for the hub. Each is needed:

| Flag | Why it stays |
|---|---|
| runs as root, no RootDirectory | backups read files of every owner anywhere on the host; restores write them back with their owners |
| CAP_DAC_*, FOWNER, CHOWN, FSETID, SETFCAP | the same: read any file, restore owners, modes and file capabilities |
| CAP_SETUID/SETGID, AUDIT_WRITE, PrivateUsers off | `runuser` for database dumps on this host |
| CAP_KILL | stop its own restic, rclone, ssh and dump processes, some running as other users |
| CAP_NET_BIND_SERVICE | a listen port below 1024 if configured |
| SystemCallFilter allows @privileged, @resources | `runuser`, and child tools that set limits and priorities |
| MemoryDenyWriteExecute off | user hooks and database client tools may need executable memory (JIT runtimes) |
| AF_NETLINK, AF_UNIX, AF_INET(6), no IP allow-list, PrivateNetwork off | disk plug events (udev), the helper's socket, storage, agents and linked hubs anywhere |
| ProtectHome read-only, PrivateTmp off | home folders are backed up; restored files must be visible to the admin |
| ProtectProc/ProcSubset off | the orphan sweep reads its children's /proc entries |
| DeviceAllow (null, zero, random…) | the device set PrivateDevices gives; no disks |

A compromised hub can still ask the helper to format an **eligible** USB
disk. That is its job, guarded in the hub by state checks, typed
confirmation and the audit log.
