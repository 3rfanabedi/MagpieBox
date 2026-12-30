# Snapshots & restore

Find a file in any backup and bring it back: one file, a folder, a whole
machine, a database or a virtual machine. Nothing existing is ever
overwritten.

← [Verification](verification.md) · [Help home](README.md) · Next: [Sites & federation](sites.md) →

The page is called **Storage catalogue** in the menu. The tiles show how
many snapshots there are, the newest backup, *Find a file* and restores
running. Tabs: **Snapshots** and **Find a file**.

## Snapshots

Every snapshot of every job: when it was taken, the job, where it is, how
many files, its size and whether it can be read now (**present**: on online
storage or a plugged-in disk; on a shelf disk it is listed too). The filter
finds snapshots by job, disk, path or id.

![The snapshots in the catalogue](img/catalogue.webp)

## Restore files and folders

1. Press **Restore…** on a snapshot (or on a file found with *Find a file*).
2. **What**: *everything in the snapshot*, or *chosen files and folders*:
   tick them in the tree (a ticked folder brings everything below it).
3. **Where**:
   - **a new folder on the hub**, below `/srv`, `/mnt` or `/media` (for
     example `/srv/restore-cc54e867`, the default). For a folder elsewhere,
     allow it first: `systemctl edit mb-hub`, add `[Service]` and
     `ReadWritePaths=/that/folder`, restart mb-hub;
   - **back on the machine it came from** (jobs that run on an agent): a
     new folder there.
4. **Start restore.** The restore runs as a job with its own page and log.

![Restoring a snapshot](img/catalogue-restore.webp)

The folder must be new or empty; files keep their full path below it.
Before it starts, a restore on the hub adds up the size of what it brings
back and refuses to start if it would not fit, leaving some room (5 % of the
file system, at most 1 GiB). Disk images and other sparse files take less
room than their size: tick **Restore even if it looks larger than the free
space**; the restore then stops before the file system fills up. Files
restored by the hub never keep setuid or setgid bits.

**If the copy is on a disk on the shelf**, the restore waits until you plug
it in (a plug request, like a backup).

## Find a file

**Find a file** searches the names of every file in every backup job, also
on disks on the shelf and at linked hubs of your organisation. Type part of
a name (case does not matter). Each result shows the path, size, the
snapshots it is in, and its **copies**: where it can be read now. Press
**Restore…** to bring back that file.

![Searching for a file](img/catalogue-find.webp)

![A file found, with its copies](img/catalogue-find-results.webp)

**Search the snapshots themselves** looks inside one job's snapshots
directly (slower; only copies that can be read now). Wildcards `*` and `?`
work. Use it for names the index does not have yet.

## Restore a database

On a database job's snapshot, **Restore…** offers, depending on the engine:

- **into a new database** (the default name ends in `_restored`);
- **replace it** if it exists: you type its name to confirm; its current
  contents are kept under another name first where the engine allows;
- only some tables or collections;
- **leave out owners and grants**, for another server where the original
  roles do not exist;
- **the dump in a folder**, to restore by hand.

For jobs with **point in time**, the job's **Point-in-time restore** tab
restores to any moment: the last full backup and the change log up to the
time you choose.

## Restore a virtual machine or container

On a guest's snapshot, **Restore as new guest** creates a new VM or
container on its hypervisor (Proxmox VE, KVM/libvirt, Incus, LXD, XCP-ng,
VirtualBox, Hyper-V, VMware) with a new id or name, optionally started when
it is restored. The original is never touched.

## When the hub itself is lost

Every backup is a standard restic repository. With the **Recovery Kit**
(printed from [Settings](settings.md#recovery-kit-and-hub-backup)) you can
rebuild the hub from its own backup, or restore without any hub using plain
restic. See the [recovery guide](../guide/recover.md).

---
← [Verification](verification.md) · [Help home](README.md) · Next: [Sites & federation](sites.md) →
