# Recovering: files, a lost disk, a lost hub

Three situations, from the most common:

1. [You need files back](#restore-files) (the hub works).
2. [A backup disk is lost or broken](#a-disk-is-lost-or-broken).
3. [The hub itself is lost](#rebuild-a-lost-hub), or you need the backups
   [without any hub](#without-a-hub-plain-restic).

Keep the **Recovery Kit** (Settings › Recovery Kit) printed and offline:
cases 3 and 4 need it.

## Restore files

**Find a file** (on the **Storage catalogue** page) searches every job's
file names, also on disks on the shelf and at linked hubs of your
organisation, and shows each version and where its copies are. Or open a
job, pick a snapshot, browse it.

*Restore* asks where to: a new folder on the hub, or back on the machine it
came from (agents), or for a VM or database backup, a new VM or database.
Nothing existing is overwritten: the target folder must be new or empty; a
database restore asks you to type its name before it replaces one. If the
copy is on a disk on the shelf, the restore waits for you to plug it in.

On the hub, a restore can go below `/srv`, `/mnt` or `/media` straight
away (for example `/srv/restore`). For a folder elsewhere, allow it first:
`systemctl edit mb-hub`, then

```ini
[Service]
ReadWritePaths=/data/restore
```

and `systemctl restart mb-hub`.

A restore on the hub first adds up the size of the files it brings back
and refuses to start if they do not fit in the target's file system with
some room left (5 % of it, at most 1 GiB). Sparse files, such as disk
images, take less room than their size: tick *Restore even if it looks
larger than the free space* (API: `"restore_anyway": true`) and the
restore starts if the snapshot's distinct data fits, and stops when the
free space runs low. Files restored by the hub never keep setuid or setgid
bits; the job log names each one and the restore ends as *partial*.

## A disk is lost or broken

- **Gone (stolen, dropped, never coming back):** its page › *Mark lost…*
  (you type `lost <name>`). The planner stops asking for it; its backups
  stay in the catalog as history. **Verification › Copies** shows which jobs now
  have too few copies: back them up elsewhere.
- **Failing (SMART warnings, read errors):** *Move backups and retire…*
  copies every backup on it to another destination, reads the copy back in
  full and only then retires the disk. If it cannot be read any more,
  *Mark lost*.
- **Damaged repository (quarantined):** see `disk.quarantined` in the
  [runbooks](runbooks.md).

## Rebuild a lost hub

The hub keeps a copy of its own catalog, settings and vault in every place
it knows (ADR-011):

- on **every destination** (USB disks and online storage), in a folder
  `magpiebox-hub/<site id>`, renewed with every backup there;
- at **every linked hub** of your organisation (Settings › Hub backup ›
  *Kept for linked hubs* there);
- in the hub's own folder `/var/lib/magpiebox/self-backup/` (helps after a
  mistake, not after losing the machine).

One **recovery code**, printed on the Recovery Kit (13 groups of 4
characters), opens all of them. With the code and any one copy, a new
machine becomes the same hub: same site, disks, jobs, schedules, users,
links, agents and history. Kits printed before version 0.9 do not have the
code: print a new one (Settings › Hub backup warns about it).

1. **Keep the old hub off** (if it still exists). Two hubs with one identity
   confuse agents and linked hubs.
2. **Install MagpieBox** on the new machine with the install script or the
   ISO. Do not do the browser setup.
3. **Restore**, as root, from whichever copy you have:

   - a USB disk: plug it in and find its partition (`lsblk`, e.g. `/dev/sdb1`):

     ```sh
     sudo systemctl stop mb-hub
     sudo mb-hub restore --from /dev/sdb1
     ```

   - online storage: the same with its restic location, and its login in
     the usual restic variables, e.g. for S3:

     ```sh
     export AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=…
     sudo -E mb-hub restore --from s3:https://s3.example.com/bucket/magpiebox-hub/<site id>
     ```

     A NAS share mounted on the new machine: `--from /mnt/nas` (the folder
     that holds `magpiebox-hub/`).
   - a file from a linked hub: on that hub, Settings › Hub backup › *Kept
     for linked hubs* › *Download*, copy it over, then
     `sudo mb-hub restore --from site-a-….mbhub`.

   It asks for the recovery code (or reads it from `MB_RECOVERY_CODE`),
   checks the copy (a wrong code, a damaged or cut-off copy, a copy made by
   a newer MagpieBox are refused before anything changes), installs it,
   unlocks the vault with the code and makes a new auto-unlock key if that
   mode was in use. `--list` shows the copies at a place; `--snapshot`
   picks an older one; `--new-passphrase` sets a new vault passphrase; an
   existing hub's data is only replaced with `--replace` (it is kept aside).

   With the install script, steps 2 and 3 are one:
   `sudo bash install.sh --restore-from /dev/sdb1`.
4. **Start it**: `sudo systemctl start mb-hub`, and sign in as before
   (sessions were not kept). The event `hub.restored` confirms it.
5. **Catch up**: backups made after the copy appear when each disk is next
   plugged in, or with *Verify now* on online storage.

Give the new machine the old hub's address (IP or DNS name) if you can:
agents and linked hubs reach the hub by it, and the restored certificate
keys are the ones they trust, so they simply carry on. With a new address,
agents must be enrolled again and links paired again (a link's address
cannot be changed yet).

### Without a hub: plain restic

If you only need the data, no hub is needed at all. The Recovery Kit lists
each backup job's restic password and where its repositories are; with
restic 0.18 on any computer:

```sh
read -rs RESTIC_PASSWORD; export RESTIC_PASSWORD   # the job's password
restic -r /mnt/disk/magpiebox/repos/<job id> snapshots
restic -r /mnt/disk/magpiebox/repos/<job id> restore latest --target /restore
```

(`magpiebox/repos` is the repositories' folder on disks.) A database dump is restored with its engine's
tool, a VM disk with its hypervisor's import.

The hub's own copy can be read the same way, with the recovery code as the
password (`restic -r <place>/magpiebox-hub/<site id> restore latest
--target /tmp/hub`): it holds `catalog.db` (SQLite), which lists every
disk, job and snapshot.
