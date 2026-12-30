# Backup jobs

A backup job says **what** to back up from a source, **where** to keep the
backups, **when** to run and **how long** to keep them. Each job has its own
encryption password, kept in the vault.

← [Sources](sources.md) · [Help home](README.md) · Next: [Schedules & policies](schedules.md) →

![The list of backup jobs](img/jobs.webp)

The tiles count the jobs with a copy, successes in the last 7 days, runs
running or waiting, and problems. The tabs:

| Tab | Shows |
|---|---|
| **Backup jobs** | every job, its source, where it stores, its last run and next run |
| **Running now** | runs in progress, with live progress |
| **Problems** | failed, partial and missed runs that still need attention |
| **History** | every run, newest first, with a filter |

![Problems](img/jobs-problems.webp)

![The history of every run](img/jobs-history.webp)

## The backup job wizard

**Backup jobs › New backup job** (admins). Seven steps; each step shows a
summary once you move on, and you can go back to any of them.

### 1. Back up from

Pick the source: this hub, a machine, a database server, a hypervisor or
storage. No source yet? *Add a source* first ([Sources](sources.md)).

![Step 1: back up from](img/job-new-from.webp)

### 2. What to back up

Depends on the source:

- **Files and folders**: tick folders in the tree, or type paths, one per
  line. For storage: *All of it* or chosen folders.
- **What a command prints** (files sources): a program and its arguments,
  one per line (no shell), and the file name its output gets in the backup.
  Good for a dump made by your own tool.
- **Databases**: all databases or some, the method, and point in time
  ([Sources](sources.md#a-database-server)).
- **VMs and containers**: all guests or some (and guests to leave out), as a
  snapshot while running or stopped.

![Step 2: what to back up](img/job-new-what.webp)

### 3. Options

![Step 3: options](img/job-new-options.webp)

| Option | What it means |
|---|---|
| **Backup type** | Every backup can be restored in full on its own, and only data that changed is stored again. **Incremental** (default) reads only files whose size or time changed: fast. **Full** reads every file again, catching changes those do not show: slower. **Full every N days** mixes both. |
| **Leave out** | Patterns, one per line: `*.tmp` leaves out every .tmp file, `node_modules` every folder with that name, a full path exactly that path. Leave out caches and temporary files. |
| **Stay on one file system** | Do not cross into other disks mounted below the chosen folders (keeps `/proc`, `/sys`, network shares out when you back up `/`). |
| **Limit the network speed** | **Upload** (backups) and **Download** (restores and checks) in Mbit/s, from 0.13 up; empty for no limit. Applies when the data crosses the network: network and cloud storage, linked hubs, and every job on an agent. USB disks and folders on the hub always run at full speed. See [speed limits](network-and-security.md#speed-limits). |
| **Commands before and after** (agents) | A program to run before the backup (for example to pause an application) and after it (also when it failed). Runs with full rights on that machine; only admins can set them, and each change is audited. |
| **Enabled** | A disabled job keeps its settings and backups but does not run. |

### 4. Store on

- **Any shelf disk**: the planner picks a USB disk at each run and asks for
  it ([plug requests](disks.md#the-plug-in-assistant)).
- **This storage**: tick one or more disks and online storage.

Under each online storage you tick: **Folder: the top · Choose a folder…**
picks where on that storage this job keeps its backups (the top of the
storage by default). The picker lists the folders inside it and can name a
new one, made with the first backup. The backups go to
`<folder>/magpiebox/repos/<job>`. Once a job has backups on a storage they
stay in their folder; a different folder applies only to storage the job
has not used yet. USB disks, rest-servers and linked hubs keep their own
layout.

![Step 4: store on, with the folder](img/job-new-store.webp)

### 5. When

| How often | Fields |
|---|---|
| Every day | time (HH:MM) |
| Every few hours | every N hours, at minute |
| On days of the week | the days and the time |
| Once a month | day of month (1-28) and time |
| Cron line | five fields: `30 2 * * 1-5` is 02:30 on weekdays |
| By hand only | no schedule; run it with *Back up now* |

- **Window (hours)**: how long a run may wait for its destination (a shelf
  disk to be plugged in) before it counts as **missed**. Online storage
  starts at once.
- **Read some data back after each run**: checks 1/12 of the backup each
  time. Turn it off for paid cloud storage that charges for downloads.
- **Eject the disk when done**: a USB disk is powered down after the run,
  ready to unplug.

Times are in the hub's time zone.

![Step 5: when](img/job-new-when.webp)

### 6. Keep

Each run makes a snapshot; older ones are thinned out. *Keep 7 daily, 4
weekly, 6 monthly* keeps a week of days, a month of weeks and half a year of
months. Use a shared **preset** ([retention policies](schedules.md#retention-policies)),
or **its own rules**: last, hourly, daily, weekly, monthly, yearly. Two
safety guards override every rule: **never remove the newest** N snapshots,
and **never remove snapshots younger than** N days.

![Step 6: keep](img/job-new-keep.webp)

### 7. Review

Everything on one page, and the **name of the job** (shown in the job list,
notifications and the catalogue). **Create backup job** saves the job and its schedule (**Save changes** when editing).

![Step 7: review](img/job-new-review.webp)

## A backup job's page

Open a job from the list. Tabs:

| Tab | Shows |
|---|---|
| **Overview** | the source and what it backs up, the options, where it stores, its copies, the last backup and recent runs |
| **Copies & drills** | its copies on each destination and whether they count, its [copy rule](verification.md#copies-3-2-1) and [restore drills](verification.md#restore-drills) |
| **Runs** | every run of this job |
| **Point-in-time restore** | for database jobs with point in time: pick a moment and restore to it |

![A backup job's page](img/job-page.webp)

Actions:

- **Back up now** (operators and admins): choose the destination; the run
  starts at once (a shelf disk must be plugged in).
- **Edit** (admins): the wizard again, with the job's settings. Moving a
  job to other storage asks you to confirm that the old backups stay where
  they are and that the new storage starts with a full backup.
- **Delete…** (admins). A job that has backups cannot be
  deleted: untick *Enabled* in its options instead, so its backups stay restorable.

![A job's copies and drills](img/job-copies.webp)

![A job's runs](img/job-runs.webp)

## A run's page

Open a run from anywhere (the Overview, the history, a notification). It
shows the state, the steps with live progress (the file being read, speed,
time left), files and data added, the duration, why it did not complete if
it did not, and the full log.

![A run's page](img/run-page.webp)

- **Stop** a running backup: restic is stopped cleanly; nothing half-written
  is kept as a snapshot.
- **Run again** a failed, partial or missed run.
- **Dismiss** a failed, partial or missed run you know about: it leaves
  *Needs attention* but stays in the history; the dismissal is audited.
  *Needs attention again* takes it back.

What *partial* means: the backup finished, but some files could not be read
(for example in use or no permission); the log names them. See the
[runbooks](../guide/runbooks.md#jobpartial-warning) for each state.

---
← [Sources](sources.md) · [Help home](README.md) · Next: [Schedules & policies](schedules.md) →
