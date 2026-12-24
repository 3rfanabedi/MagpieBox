# ADR-012: The hub without mount rights: a small disk helper

- Status: Accepted (owner, 2026-11-14: "Do it" for the privilege-separation step of the security work)
- Date: 2026-11-14
- Decided by: owner (do it); developer (design)

## Context

The security assessment (HOST-01, HOST-02, finding F-006) ran code inside
the hub's systemd sandbox and found it could load kernel modules, inject
into PID 1, remount `/` read-write and write the system disk directly. The
unit listed no capabilities, and the hub needs `CAP_SYS_ADMIN` to mount
USB disks, NFS/SMB shares and rclone FUSE file systems. A process with
`CAP_SYS_ADMIN` can undo any read-only wall (`ProtectSystem=strict`), and
one with access to `/dev/sd*` can write the system disk under every file
system check. So a bug in the web-facing hub was a way to own the host.

The hub must keep doing all of this: format, mount, remount, unmount and
power off eligible USB disks, read SMART, mount NFS/SMB shares and rclone
remotes used as backup sources.

## Decision

Split the privileged part out into **`mb-diskd`**, a small helper started
as `mb-hub disk-helper` from its own unit `mb-diskd.service`, root, and
listening on `/run/magpiebox-diskd/diskd.sock` (root only). The hub asks it
for a fixed set of operations, one JSON line each:

`format`, `mount`, `remount`, `unmount`, `power_off`, `smart`,
`mount_share` (NFS, SMB), `rclone_mount`.

The hub then drops `CAP_SYS_ADMIN` and `CAP_SYS_RAWIO`, sees no device
nodes (`PrivateDevices=yes`) and cannot change kernel settings
(`ProtectKernelTunables=yes`). What it keeps is listed and justified in the
unit (restores need `CHOWN`, `FOWNER`…; backups read any file).

The helper does not trust the hub. It checks every request itself:

- **Disks.** A disk is formatted, mounted or powered off only if it is a
  whole USB disk, not virtual, and not in use by the system
  (`mb_core::eligibility` "never" rules). The system disk can never be
  touched, whatever the hub asks. The admin's allow-rules stay the hub's
  policy on top of this. SMART is read-only and allowed for any disk.
- **Where.** Mount points are only `disks.mount_root/<id>` and
  `connections.run_dir/<session>/mnt` (default `/run/magpiebox/mnt` and
  `/run/magpiebox/net`). The hub can write those folders, so it could swap
  one for a symlink to `/etc` between a check and a mount. The helper
  therefore mounts in a staging folder only it can reach, opens the target
  with `openat2(RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH)` and moves the mount
  onto that exact folder by file handle (`move_mount`). Remount and unmount
  also go through such a handle (`/proc/self/fd/N`), never a name.
- **Shares.** NFS and SMB options come from an allow-list; `nosuid`,
  `nodev` and `noexec` are always added; an SMB credentials file must be
  under the hub's run folder.
- **rclone.** Some rclone options run commands (SFTP's `ssh`, WebDAV's
  bearer-token command), so rclone never runs as root. The helper copies the
  config to a private folder and starts `rclone mount --read-only
  --allow-other` as the unprivileged system user `magpiebox-fuse`, which
  mounts through the standard setuid `fusermount3`. Then the helper moves
  the mount into place as above. A refreshed OAuth token comes back in the
  unmount reply.

The helper runs in the host's mount namespace (so its mounts reach the
hub), which rules out the namespace-based sandbox options. It is held by a
capability bounding set (`SYS_ADMIN`, `SYS_RAWIO`, `SETUID`, `SETGID`,
`CHOWN`, `KILL`, `NET_BIND_SERVICE`), a system-call filter and address
family limits. `NoNewPrivileges` is off so that `fusermount3` works for
rclone. That is the one setuid program it starts, as the unprivileged user.

A hub without the helper (development, tests, an install that has not got
the new unit yet) keeps mounting in-process, as before. It does so only if
the helper's socket is missing at start-up.

## Consequences

- Code execution inside the hub no longer gives the host: no mounting, no
  remounting, no device access, no kernel modules, no PID 1. What remains
  is what its job needs: read every file (backups), write the data paths
  (restores), and ask the helper for operations that are each limited as
  above. A compromised hub can still ask to format an eligible USB disk.
  That is its job, guarded in the hub by state checks, typed confirmation
  and the audit log (rule 7).
- The helper is the trusted part. It is small, takes no paths or programs
  from the hub that it does not check, and never runs a hub-supplied
  program.
- A new system user (`magpiebox-fuse`) and `user_allow_other` in
  `/etc/fuse.conf` are needed for rclone sources. The installer sets both up.
- Mounts are made in the host namespace under `/run/magpiebox` (0700, root
  only), visible to root on the host, as before when the hub ran there.

## Addendum (2026-11-21): disk checks

The helper also runs the disk tools (`check_start`, `check_status`,
`check_stop`, `self_test`): a read-only surface scan, an erase test that
writes and reads back every sector, and a filesystem check or repair
(`e2fsck` / `xfs_repair`, never with repair unless asked). The same
checks apply as for formatting: only eligible USB disks, never the system
disk; the erase test and the filesystem check only when no partition of
the disk is mounted, and while one of them runs the helper refuses to
mount or format that disk. A check runs in a thread of the helper and is
polled by the hub; its last result stays readable until the next check.
