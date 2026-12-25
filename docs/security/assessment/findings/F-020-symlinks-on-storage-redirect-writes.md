# F-020 A symlink on a disk or share could move backups off it, onto the hub

**Status: fixed in 1.2.2, verified live.** Found in the 1.2.1 re-test.

- **Test:** HOST-05 (also DATA-05)
- **Component:** C7 the hub host, mounts (`mb-disk` `real.rs` disk mounts, `diskd.rs` share mounts)
- **Position:** P3 (a storage account or a disk: whoever runs the NFS server of a storage connection, or can take a registered USB disk away and change it)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:H/UI:N/S:U/C:N/I:L/A:H = 5.0
  (through a USB disk: AV:P/AC:L/PR:N/UI:R/S:U/C:N/I:L/A:L = 3.2)

## What
The hub (root) writes into a USB disk or a network share mounted under
`/run/magpiebox`, and followed symlinks it found there. Live, on 1.2.1:

- an NFS server answered with `magpiebox -> /var/lib/magpiebox` and
  `magpiebox-hub -> /var/lib/magpiebox/nfs-escape`: the backup succeeded,
  but its repository was written to `/var/lib/magpiebox/repos/…` and the
  hub's own backup to `/var/lib/magpiebox/nfs-escape/…`, both on the hub's
  disk, while the job reported the share;
- a registered USB disk changed offline with `magpiebox-hub -> /srv/…`: the
  hub's own backup went to the hub's `/srv`; with `magpiebox -> /var/tmp`
  the backup failed only because the service's sandbox
  (`ProtectSystem=strict`) does not allow `/var/tmp`. The sandbox allows
  `/var/lib/magpiebox`, `/srv`, `/mnt` and `/media`.

The files written stay encrypted (restic, and the recovery code for the
hub's own backup), and restic never overwrites a file it did not write: the
hub's database and keys were not touched (a link at `mb-catalog.json` to a
file in `/var/lib/magpiebox` was not followed).

## Impact
The copy the admin counts on is not where it is reported to be: an
"offsite" or "offline" copy can silently sit on the hub itself, and a large
backup can fill the hub's disk until it stops. Samba resolves links on the
server and keeps them inside the share by default, so SMB was not affected
in the lab; NFS links are resolved on the hub.

## Fix
Every disk and share MagpieBox mounts gets `nosymfollow` (Linux 5.10 or
newer) with `nosuid,nodev,noexec`: the kernel then refuses to follow any
symlink on it, whatever the hub, restic or rclone does. Disks get it in the
mount options; shares get it by a bind remount of the fresh mount before it
is moved into place (`mount.cifs` and `mount.nfs` refuse the word). A link
planted where the hub writes now makes that step fail with "Too many levels
of symbolic links"; a disk whose repository folder is a link is quarantined
at plug-in ("repository … is missing"). The hub's own backup now logs
restic's message instead of "internal error". Test:
`a_symlink_planted_on_a_disk_is_never_followed` (loop device).

## Verified
1.2.2 test build: the same NFS export: backup refused, nothing written on
the hub; both changed USB disks: nothing outside the disk, the backup to the
real repository succeeded, the hub's own backup was refused with a warning;
SMB backups still work and the mount carries `nosymfollow`.
