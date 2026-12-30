# Disks & storage

USB disks are the heart of an offline backup: they are plugged in when a
backup needs them and kept on a shelf the rest of the time, out of reach of
ransomware and mistakes. This page covers USB disks. Network and cloud
storage have their own page: [Online storage](storage.md).

← [Overview](overview.md) · [Help home](README.md) · Next: [Online storage](storage.md) →

The page has tabs: **USB disks**, **Online storage**, **Offline**, **At
other sites**, **Plug-in assistant**, **Devices & allow-rules** and
**Labels**.

## USB disks: the shelf

Every registered USB disk as it sits on the shelf: its name, its state, how
full it was when last plugged in, when that was, and whether MagpieBox is
asking for it (**Plug it in**).

![The shelf of USB disks](img/disks-usb.webp)

## Register a new disk

1. **Allow the disk once** (admins): under [Devices & allow-rules](#devices-and-allow-rules),
   allow the USB port it is plugged into, or its enclosure model. Disks
   that are not allowed are listed but never touched.
2. **Plug it in.** MagpieBox notices it by itself and lists it under *Needs
   attention*. Not showing up? **Check for new disks** asks the system to
   look again (it only reads).
3. **Open it and press Run the quick scan.** MagpieBox reads a sample of
   the disk (the start, the end and 256 pieces in between, about 400 MiB)
   and its SMART health. It takes a minute or two and writes nothing.

   ![A new disk before its check](img/disk-new.webp)

4. **Approve and format…** appears once the scan passed (in the last day).
   Type the serial number and the size exactly as shown: this protects
   against formatting the wrong disk. Everything on the disk is erased; it
   becomes the next **MBX** disk (MBX-01, MBX-02…).

   ![Typing the serial and size to format the disk](img/disk-approve-format.webp)

5. **Print its label** ([Labels](#labels)) and stick it on the disk.

A disk whose scan finds unreadable sectors, reads very slowly, or that
SMART calls failing, cannot be formatted. Run the full **Surface scan**
([Disk tools](#disk-tools)) to see how much of it is affected.

## Your own disk, with your files on it

A USB disk you already use (ext4, XFS, Btrfs, NTFS or exFAT) does not have
to be erased. On its page choose **Keep my files, use a folder** and pick or
name a folder, for example `Backups/MagpieBox`.

- Backups go into that folder only. The disk keeps its file system, its
  name and your other files. MagpieBox never formats, erases or repairs it.
- It is mounted only while a job uses it and unmounted about 90 seconds
  later, so it is safe to unplug between jobs. The disk page says whether
  it is mounted right now.
- A Windows disk that was not closed cleanly (Fast Startup, hibernation,
  unplugged without *Safely remove*) is not mounted. Run `chkdsk /f` on it
  in Windows, or shut Windows down fully, and plug it in again.

## A disk's page

Open a disk from the shelf. Its tabs:

| Tab | Shows |
|---|---|
| **Overview** | state, health (SMART), size and free space, where it is kept, the label's details, and the actions |
| **Backups on it** | every repository on the disk: which job, how many snapshots, when it was last checked |
| **Tools** | the [disk tools](#disk-tools) |
| **History** | every plug-in, check, tool run and change of state |

![A disk's page](img/disk-page.webp)

The actions (admins, some for operators):

| Action | What it does |
|---|---|
| **Eject** | Unmounts the disk and powers it down: wait for *safe to unplug*. Always eject before unplugging. |
| **Kept offsite** (switch) | The disk is stored away from this site (another building, a safe deposit box); copy rules count it as an [offsite copy](verification.md#copies-3-2-1). |
| **Accept these SMART numbers…** | After checking a SMART warning: warn again only when a count grows. *Stop accepting SMART numbers* undoes it. |
| **Accept new hardware…** | A known disk came back in a different enclosure or with different IDs: confirm it is the same disk. |
| **Release from quarantine…** | After the cause of a quarantine is fixed (see the [runbook](../guide/runbooks.md#diskquarantined-critical)). |
| **Move backups and retire…** | Copies every backup on the disk to another destination, reads the copies back, then retires the disk. |
| **Mark as lost…** / **Mark as found** | The disk is gone: the planner stops asking for it; its backups stay listed as history. Found it again: back in use. |
| **Retire…** | The disk will not be used again; its backups stay readable and listed. |
| **Remove…** | Forget the disk completely (only a disk never formatted here, or a lost or retired one that holds no backups). |

![The backups on a disk](img/disk-backups.webp)

![A disk's history](img/disk-history.webp)

## The plug-in assistant

When a backup needs a disk that is on the shelf, MagpieBox makes a **plug
request**: it names the disk, says why that one ("does not have the latest
snapshot of photos; 4 TB free"), and until when the backup can wait (the
schedule's window). You get a notification, the Overview shows *Please plug
in*, and the disk's tile on the shelf has a **Plug it in** button.

The assistant guides you from the shelf to *safe to remove*, one step at a
time; it works well on a phone next to the hub:

1. **Take MBX-02 from the shelf** and plug it in.
2. MagpieBox recognises it, checks it, runs the backup, reads part of the
   data back and removes old snapshots. The page shows each step.
3. **Safe to remove**: unplug it and put it back on the shelf.

![The plug-in assistant with an open request](img/disks-plug.webp)

You can plug in a disk nobody asked for, too: MagpieBox uses it for any
backup that can go there.

**How MagpieBox picks a disk:** from the disks a job may use, it prefers one
that is plugged in now, then the one whose newest backup of that job is the
oldest, with enough free space, in good health, and what helps the copy
rules. A job with several disks alternates between them. Failing, full or
quarantined disks are never chosen.

## Disks that are not plugged in

The **Offline** tab lists every disk not plugged in: shelf disks, lost and
retired ones, new or foreign disks that were unplugged before they were
formatted, and online storage that is turned off or cannot be reached.

![Offline disks](img/disks-offline.webp)

From here an admin can **Mark lost…**, say **Found it**, **Retire…**, or
**Remove…** a disk (type `remove <name>`).

## Devices and allow-rules

MagpieBox only uses USB disks you allowed. **Allow-rules** are kept per USB
port (*Allow this port*), per enclosure model (*Allow this model*), or for
**any USB disk**. The list of **devices on this hub** shows every disk the
system sees, with its port, model and whether it is allowed. Internal disks
are never used as backup disks.

![Devices and allow-rules](img/disks-devices.webp)

## Labels

Every disk on an A4 sheet: 3 × 8 labels of 70 × 37 mm. Each label has the
disk's name, size, site and a QR code. The QR code holds a short note with
the disk's details (name, model, serial, size, site, date registered,
location and note), readable with any phone camera, no app needed. It holds
nothing secret and nothing about what is backed up. Change the location or
note and print again to update it.

![Disk labels](img/disks-labels.webp)

## Disk tools

A plugged-in disk's **Tools** tab (admins). One tool runs at a time and can
be stopped; each result goes into the disk's history and the audit log.

![Disk tools](img/disk-tools.webp)

| Tool | What it does | Time (4–5 TB) | Backups to the disk meanwhile |
|---|---|---|---|
| **SMART self-test**, short or long | The drive tests itself. | 2 min / 8–12 h | continue |
| **Surface scan** | Reads every sector and lists those that cannot be read. Writes nothing. | 8–12 h | wait |
| **Filesystem check** | Checks the file system; *Check and repair…* (type `repair`) fixes it. | minutes | wait |
| **Erase test** | Writes and reads back every sector (the fix for *pending* sectors), then formats the disk again under the same name, empty. Type `erase MBX-…`. Refused while the disk holds the only copy of a job's newest backup. | 16–24 h | wait |

## How a disk is recognised

By its serial number (and WWN when it has one) together with a signature
MagpieBox writes on it when it is formatted, signed with a key kept in the
vault. A disk with someone else's data is never written to without typed
confirmation; one with a known signature in different hardware is marked
*hardware changed* and is read-only until an admin confirms. Everything on
a backup disk is encrypted.

## Tips

- Keep at least two disks and rotate them; keep one somewhere else (mark it
  *kept offsite*).
- Never throw a disk away while it holds the only copy of something:
  [Verification › Copies](verification.md#copies-3-2-1) tells you.
- Read the alert runbooks for [SMART warnings](../guide/runbooks.md#disksmart_warning-warning)
  and [quarantined disks](../guide/runbooks.md#diskquarantined-critical).

---
← [Overview](overview.md) · [Help home](README.md) · Next: [Online storage](storage.md) →
