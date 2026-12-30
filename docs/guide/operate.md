# Operating MagpieBox

How the pieces fit, and the routine: what MagpieBox does by itself, and
what it asks of you.

## Words

| | |
|---|---|
| **Source** | what is backed up: folders on the hub, a machine with an agent, a VM host, a database, a cloud drive |
| **Backup job** | a source, its retention policy, its schedules and destinations; one restic password per job |
| **Destination** | where copies go: a USB disk (offline, on a shelf) or online storage (a folder, NAS, SFTP, rest-server, S3/B2/Azure/GCS, rclone remotes, a linked hub's disk) |
| **Schedule** | when a job runs, for how long its window stays open, and which destinations it may use |
| **Copy rule** | how many good copies a job must have (destinations, sites, offsite, offline, age, verified recently) |
| **Site / linked hub** | another MagpieBox; organisation links share everything, partner links only what is shared |

## The daily routine

Mostly nothing. MagpieBox runs the schedules and tells you when it needs
something:

1. **A disk is needed** (`disk.requested`): the notification names the disk
   (by its label, `MBX-07`), why that one, and until when. Plug it in. The
   hub checks it, runs the backup, reads part of the data back, prunes old
   snapshots, and says **safe to unplug** (`disk.eject_safe`). Unplug it and
   put it back. The **Plug-in assistant** (Disks) shows the same on one
   screen.
2. **Something failed** (warning or critical): follow the
   [runbook](runbooks.md) for that notification. A failed, partial or
   missed backup stays under *Needs attention* until a later run of the
   same job to the same storage succeeds. *Run again* tries now; when you
   know why and nothing needs doing (a disk was away on purpose, say),
   **Dismiss** sets that run aside (operators and admins). The run and its
   log stay in the history, the dismissal is audited, the next scheduled
   run goes ahead as usual, and *Needs attention again* on the job page
   takes it back.
3. **Once a week**, look at the **Overview** (anything listed needs you) and
   **Verification › Copies** (every job's copies, and which ones do not
   count and why).

**The calendar** (*Schedules & policies › Calendar*) works like any
calendar: a month or a week, with ‹ › to move back and forward and *Today*
to come back. Past days show the backups that ran, one line per job,
coloured by how they ended (green succeeded, amber partial or missed, red
failed, blue running or waiting); today and later show the runs the
schedules plan (dashed). Click a day for everything on it, with a link to
each run. Days are in the hub's time zone. On a phone, a month shows
coloured dots and a week becomes a list.

## Disks

- **New disk**: allow its port or enclosure once (Devices), plug it in,
  open it and *Run the quick scan*: MagpieBox reads a sample of the disk
  (the start, the end and 256 pieces spread in between, about 400 MiB)
  and its SMART health, in a minute or two, writing nothing. Only a disk
  whose scan passed in the last day can be formatted: then *Approve and
  format…* (type its serial and size as shown, e.g. `4.00 TB`), print the
  label, stick it on the disk. A disk whose scan finds unreadable sectors,
  reads very slowly, or that SMART calls failing, is not formatted; run
  the full *Surface scan* (Tools) to see how much of it is affected. Its QR
  code holds a short note with the disk's details (name, model, serial,
  size, site, date registered, location and note): scan it with any phone
  camera, no app needed. It holds nothing secret and nothing about what is
  backed up. Edit the location or note, then print again to update it.
- **Your own disk, with your files on it**: a USB disk you already use
  (formatted as ext4, XFS, Btrfs, NTFS or exFAT) does not have to be
  erased. On its page, choose *Keep my files, use a folder* and pick or
  name a folder (for example `Backups/MagpieBox`); the partitions and
  folders are read with the disk mounted read-only for a moment. Backups
  go into that folder only: the disk keeps its filesystem, its name and
  your other files, and MagpieBox never formats, erases or repairs it
  (check it with your computer's own tools: chkdsk, fsck, First Aid). It
  is mounted only while a job uses it and unmounted about 90 seconds
  after (`disks.user_disk_idle_secs`), so it is safe to unplug between
  jobs; the disk page says whether it is mounted right now. Your other
  files take space too: free space is what the filesystem has left. A
  Windows disk that was not closed cleanly (Fast Startup, hibernation,
  unplugged without *Safely remove*) is not mounted: run `chkdsk /f` on
  it in Windows, or shut Windows down fully, and plug it in again.
  *Use the whole disk* is the other choice: checked, then formatted for
  MagpieBox only, everything on it erased.
- **Not showing up?** MagpieBox notices plugged-in disks by itself, and
  looks at a disk again when what the system reports about it changes (a
  disk that spun up late, for example); one it could not read is tried
  again every five minutes. *Check for new disks* (Disks › USB disks or
  Devices) asks the system to probe the USB disks again right away. It only
  reads; nothing is written to any disk. New disks also appear on the
  Overview under *Needs attention*.
- **Rotation**: the planner picks the disk for each run from free space,
  how long ago each disk was used, its health, and the copy rules. A job
  with several disks alternates between them.
- **Checks**: every time a disk is plugged in, a rotating part of each
  repository is read back (all data over twelve plug-ins), and the repository
  structure is checked. Damage quarantines the disk.
- **Health**: SMART is read at every plug-in; warnings and the disk's age
  are in **Verification › Reports**. Any reallocated, pending or
  uncorrectable sector warns. After checking the disk (see the runbook
  *SMART warning*), an admin can *Accept these SMART numbers…* on the disk
  page: the disk then warns again only when a count grows. A count that
  goes down (a pending sector rewritten) lowers what is accepted, so the
  same trouble coming back warns again. Heat and a failing drive always
  warn; *Stop accepting SMART numbers* undoes it.
- **Replacing a disk**: *Move backups and retire…* copies its backups to
  another destination, reads them back, then retires it. Never just throw a
  disk away while it holds the only copy of something: the Copies page
  tells you.
- **Disks that are not plugged in** are all on **Disk inventory ›
  Offline**: shelf disks, lost and retired ones, and new or foreign disks
  that were unplugged before they were formatted, with online storage that
  is turned off or cannot be reached. From there an admin can *Mark lost…*
  a missing disk (the planner stops asking for it), say *Found it*,
  *Retire…* a disk that will not be used again (its backups stay readable
  and listed), or *Remove…* it from the inventory for good (type `remove
  <name>`; audited). Remove is only for a disk never formatted here
  (plugged in again, it is a new disk) or a lost or retired disk that
  holds no backups.
- **Eject before unplugging**: *Eject* (or the safe-to-unplug notification
  after a job) unmounts it and powers it down.
- **How a disk is recognised, and the limit**: a disk is known by its
  serial number (and WWN, when it has one) together with the MagpieBox
  signature written on it at *Approve and format…*. A disk with someone
  else's data is never mounted for writing or formatted without typed
  confirmation; one that carries a registered disk's signature but
  different hardware IDs is marked *hardware changed* (read-only until an
  admin confirms); two plugged-in disks that claim the same identity are
  quarantined. A bit-for-bit copy that also reports the same serial number
  cannot be told apart from the original when it is plugged in on its own:
  no software can. The signature is signed with a key the hub keeps in its
  vault, so it cannot be forged, only copied. Everything on such a copy is
  encrypted (the backups, and the hub's own backup, which only the recovery
  code opens), so the risk is that backups land on a disk you do not
  hold. Keep the disks where you keep other valuables, and check the label
  on a disk before you trust it.

### Disk tools

A USB disk's page has a **Tools** tab (admins; the disk must be plugged
in and no job may be using it). One tool runs on a disk at a time; it can
be stopped. Each result goes into the disk's history, the audit log and a
`disk.check_finished` event.

| Tool | What it does | Time (4–5 TB) | Backups to the disk meanwhile |
|---|---|---|---|
| **SMART self-test**, short or long | The drive tests itself; the page shows its progress and the last result. Some USB enclosures stop a long test when the drive sleeps. | 2 min / 8–12 h | continue |
| **Surface scan** | Reads every sector and lists those that cannot be read. Writes nothing. | 8–12 h | wait |
| **Filesystem check** | Checks the MagpieBox partition's filesystem (`e2fsck -n` / `xfs_repair -n`); *Check and repair…* (type `repair`) fixes what it finds. The disk is unmounted meanwhile and checked again when it comes back. | minutes | wait |
| **Erase test** | Writes zeros to every sector and reads them back: the drive rewrites or replaces sectors it could not read (the fix for *pending* sectors). Then the disk is formatted again under the **same name**, empty. Type `erase MBX-…`. Refused while the newest backup of any job is only on this disk, or linked hubs keep backups on it. If sectors still fail, the disk is quarantined: retire it. | 16–24 h | wait |

While a tool runs, backups for the disk wait as if it were away (no
plug-in request is made) and *Eject* is refused. After an erase test the
disk's backups are gone from the catalog; the next backup to it starts a
new repository.

## Online storage

Online destinations are checked after each backup there: the structure,
plus one twelfth of the data read back. *Verify now* runs a check on
demand. A destination that stops answering raises `destination.unreachable`
and recovers by itself.

Storage is added in one place, **Disks & storage** (*Add storage*), and
stores backups. **The folder** it uses is chosen, not only typed: cloud
drives (Nextcloud, ownCloud, WebDAV, Google Drive, OneDrive, rclone) have a
*Folder* step after the connection test; a folder on this hub, NFS and SMB
shares (*Folder inside the export / share*), SFTP and the buckets of S3,
B2, Azure and GCS (*Prefix*) have *Choose a folder…* under that field. It
lists the folders with the details as typed (a share is mounted read-only
for the moment it takes) and can name a new folder, which is made with the
first backup (on this hub, create it first). An SFTP connection whose key
MagpieBox makes lists its folders once saved and the key is on the server
(*Change details*). To change it (a new address, user, password or folder),
choose *Change details* on its page, or *Edit* beside it under Sources:
the steps of *Add storage* without the kind: test, pick the folder, save.
Leave the password empty to keep the stored one. Point storage that holds
backups only to the same data in its new place; a different place starts
the backups from scratch. *Remove* on its page forgets it and its stored
secret; nothing on the storage is touched. It is refused while a backup
job uses it, and for storage that holds backups (disable that instead).

**Sources** lists what backup jobs read: this hub, machines with an agent
and their VMs, database servers, hypervisors, and storage picked to back
up from, with the backup jobs that use each. *Add a source* adds machines,
database servers and hypervisors (tested before saving), or picks storage
already added. When that storage also keeps backups, MagpieBox reminds you
which jobs; backups made from it leave MagpieBox's own folders out. *Not a
source* stops offering storage as a source (it stays under Disks &
storage); it is refused while a backup job reads from it. Database servers
and hypervisors have *Edit* (tested again before saving) and *Remove*;
machines with an agent are managed on their own page.

### Upgrading agents

After the hub is upgraded, its agents show *upgrade available* (they keep
working) or *upgrade needed* (too old for this hub: their jobs stop with
that message). On the agent's page, *Upgrade to …* (admin) does it from
the hub: the agent fetches the new version from the hub, checks the
release signature, restarts with it and, if the new version cannot reach
the hub within a few minutes, goes back to the previous one by itself.
The button waits until the agent is not running a job. The activity log
shows *agent upgraded* or *agent could not upgrade* with the reason.

Agents older than 0.9.1, and agents that do not run as a service, are
upgraded once by hand with the command on the same page (it keeps the
enrolment).

## Backup type

Every backup can be restored in full on its own, and only data that
changed is stored again. A backup job's **backup type** says how much each
backup reads:

- *Incremental* (the default): files whose size and time did not change
  are not read again. Fast.
- *Full*: every file is read again, catching changes that size and time do
  not show. Slower; more disk and network reads.
- *Full every N days*: full when the last full backup to that place is N
  days old, incremental in between. The first backup to each place is full.

**Network speed** (*Options*): tick *Limit the network speed* and set
*Upload* (what backups send) and *Download* (what restores and checks read
back) in Mbit/s, from 0.13 up; an empty field means no limit. The limits
apply whenever the job's data crosses the network: network and cloud
storage, linked hubs, and every job that runs on an agent (agents 1.2.8 or
newer; older agents run at full speed). USB disks and folders on the hub
always run at full speed. The job's page shows its limits under
*Network speed*. In the API a job has `bandwidth`:
`{"upload_kib": n, "download_kib": n}` in KiB/s (restic's unit), 0 for
none, otherwise 16 to 10000000.

**The folder on the storage** (*Store on*): under each online storage you
tick, *Folder* says where on it this job keeps its backups, the top of the
storage by default. *Choose a folder…* lists the folders inside it (below
the folder the storage itself uses) and can name a new one, made with the
first backup. The backups go to `<folder>/magpiebox/repos/<job>`. Not for
USB disks, rest-servers and linked hubs, which keep their own layout. Once a
job has backups on a storage, they stay in their folder: the line says
where, and a different folder applies only to storage the job has not used
yet.

**Changing where a job stores its backups** (edit the job, *Store on*):
backups already on the storage you take away are not moved and not
deleted. They stay there and can still be restored from the Catalogue; the
job's retention keeps thinning them out whenever that storage is used. On
storage the job has not used before it starts over, like a new job: the
first run there is a full backup. The wizard says so and asks you to
confirm before it saves.

Full backups are tagged `mb-full` in the snapshot list. Database backups
are full dumps; with point in time, a full one runs every few hours and the
change log in between.

## Copies and drills

- **Copy rules** (per job, none by default): e.g. "2 copies, 1 offsite,
  none older than 7 days". A job below its rule raises `copies.below_rule`.
- **Restore drills** (per job, off by default): every N days, a sample of
  files is read back from a copy and compared with the snapshot and, where
  the hub can read the source, with the source. A drill that cannot read
  back raises `drill.failed` (critical). A drill reads a sample; the regular
  checks read everything over time.

## Reports

**Verification › Reports**: days until each destination is full (from its
measured growth), whether each job's newest good copy is as recent as its
schedule promises, how long a restore would take (from measured restores),
and when to replace each disk.

## Users and access

Roles: **viewer** (sees everything), **operator** (also runs jobs, ejects
disks), **admin** (everything, including formatting, retiring, users, the
vault). Turn on two-factor sign-in for admins (Settings ›
`require_totp_for_admins` in `hub.toml` forces it). API tokens (Settings ›
My API tokens) are for scripts, `mbctl` and Prometheus.

## The Recovery Kit and the hub's own backup

- **Recovery Kit** (Settings): every job's restic password, where its
  copies are, and the hub's recovery code. Print it after creating backup
  jobs and keep it offline. Making one is announced to admins
  (`vault.recovery_kit_exported`).
- **Hub backup** (Settings): where copies of the hub itself are and when
  they were last made: on every destination with each backup, at linked
  hubs and locally every day. See [recover.md](recover.md).

## Monitoring from outside

A hub that is switched off cannot send alerts. Set a **heartbeat**
(Notifications › Heartbeat) to an outside monitor (Uptime Kuma,
healthchecks.io), and/or scrape `/metrics` with Prometheus; a Grafana
dashboard and alert rules come with the release. Notifications › Remote
monitoring also sends events, log lines, metrics and job traces to an
OpenTelemetry collector or a syslog server, and the machine's snmpd can
serve MagpieBox's figures to SNMP monitors. See
[monitoring](../monitoring.md).

## mbctl

`mbctl` is the command-line client of the same API, for scripts:
`mbctl --help`. It uses an API token and the hub's CA certificate
(`--cacert /var/lib/magpiebox/tls/ca.crt` on the hub).
