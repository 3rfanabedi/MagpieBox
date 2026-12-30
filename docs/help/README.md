# MagpieBox help

Everything MagpieBox can do, page by page, with pictures. Each page of the
web interface has a **Help** link (top right) that opens its part of this
help, for the version your hub runs.

New here? Start with **[Getting started](getting-started.md)**: from a fresh
hub to the first verified backup in about fifteen minutes.

![The Overview of a MagpieBox hub](img/overview.webp)

## The pages of MagpieBox

The order follows the menu on the left of the web interface.

| | Page | What you do there |
|---|---|---|
| 🚀 | [Getting started](getting-started.md) | Install, first setup, first backup, the Recovery Kit |
| 🏠 | [Overview](overview.md) | See at a glance whether everything is protected and what needs you |
| 💽 | [Disks & storage](disks.md) | USB disks: register, rotate, eject, check, replace; the plug-in assistant; devices; labels |
| ☁️ | [Online storage](storage.md) | NAS shares, SFTP, rest-server, S3/B2/Azure/GCS, Nextcloud, Google Drive, OneDrive, any rclone remote |
| 📦 | [Sources](sources.md) | What is backed up: this hub, machines with the agent, databases, hypervisors, storage |
| 🗂️ | [Backup jobs](backup-jobs.md) | The job wizard step by step, running and following backups, problems, editing |
| 📅 | [Schedules & policies](schedules.md) | The calendar, when jobs run, how long backups are kept, capacity forecast |
| ✅ | [Verification](verification.md) | Read-back checks, copy rules (3-2-1), restore drills, reports |
| 🔍 | [Snapshots & restore](restore.md) | Find a file, restore files, folders, databases and machines |
| 🏢 | [Sites & federation](sites.md) | Link two or more hubs: your own sites, or a partner's hub for offsite copies |
| 📜 | [Activity logs](activity-logs.md) | Every event and every action, with who did it |
| 🔔 | [Notifications](notifications.md) | Email, chat, push, PagerDuty, SNMP; routes; heartbeat; remote monitoring |
| ⚙️ | [Settings](settings.md) | Your account and two-factor sign-in, users and roles, the vault, Recovery Kit, updates |
| 🔐 | [Network and security](network-and-security.md) | Ports, how data travels and is protected, speed limits, weak connections |

## Words used everywhere

| Word | Meaning |
|---|---|
| **Hub** | The machine MagpieBox runs on. It plans, runs and checks every backup. |
| **Source** | What is backed up: folders on the hub, a machine with the agent, a database server, a hypervisor, or storage you added. |
| **Backup job** | One source, what to back up from it, where to keep the backups, when, and for how long. Each job has its own encryption password. |
| **Destination** | Where backups are kept: a **USB disk** (kept offline on a shelf) or **online storage** (a NAS, a server, a bucket, a cloud drive, a linked hub's storage). |
| **Snapshot** | One backup run: the state of the source at that moment. Every snapshot can be restored in full on its own. |
| **Repository** | The encrypted store of one job's snapshots on one destination. |
| **Schedule** | When a job runs, how long it may wait for its destination (the *window*), and where it may go. |
| **Retention policy** | How many snapshots are kept (for example 7 daily, 4 weekly, 6 monthly); older ones are removed. |
| **Copy rule** | How many good copies a job must have, and where (for example 3-2-1). |
| **Plug request** | MagpieBox asking you to plug in a particular USB disk, with the reason and a deadline. |
| **Linked hub** | Another MagpieBox you have paired with, at your own site or a partner's. |

## Who can do what

| Role | Can |
|---|---|
| **Viewer** | See everything. |
| **Operator** | Also start backups and restores, verify, eject disks, dismiss problems. |
| **Admin** | Everything: storage, sources, jobs, disks (format, retire), users, the vault, links to other hubs. |

Actions that can destroy data (formatting, erasing, retiring a disk,
deleting backups) always ask you to type a confirmation and are written to
the audit log.

## More

- [Install guide](../guide/install.md): every install option, upgrading, files.
- [Runbooks](../guide/runbooks.md): what each alert means and what to do.
- [Troubleshooting](../guide/troubleshoot.md): when something does not work.
- [Recovery guide](../guide/recover.md): a lost disk, a lost hub, restoring without a hub.
- [Writing help](writing-help.md): for contributors, how every change gets its help.
