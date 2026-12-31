# Overview

The first page you see: whether everything is protected, and what needs you
now. Open it once a week, or whenever a notification arrives.

← [Getting started](getting-started.md) · [Help home](README.md) · Next: [Disks & storage](disks.md) →

![The Overview](img/overview.webp)

## The four tiles at the top

| Tile | Shows | Click it to |
|---|---|---|
| **Hub health** | *All good*, or the most serious open problem | open that problem |
| **Please plug in** | the USB disk MagpieBox is asking for, and when its window ends | open the [plug-in assistant](disks.md#the-plug-in-assistant) |
| **Backups OK · 24 h** | backups that succeeded in the last day, out of all that ended; how many run or wait for a disk | see the history, or the problems |
| **Copy rules met** | backup jobs that have enough good copies, out of those with a [copy rule](verification.md#copies-3-2-1) | open Verification › Copies |

## Needs attention

Everything that needs you, the most serious first, each with a button that
takes you where it can be fixed:

- a failed, partial or missed backup (it stays until a later run of the
  same job to the same storage succeeds, or you **Dismiss** it);
- a disk to plug in, a new disk waiting for approval, a disk that is
  failing, quarantined or came back in different hardware;
- storage that cannot be reached;
- a job with too few good copies;
- a locked vault, a missing program, failed notifications, a linked hub
  that cannot be reached, a newer MagpieBox release.

![Needs attention with a new disk and a plug request](img/overview-attention.webp)

**Dismiss** (operators and admins) sets a failed run aside when you know
why and nothing needs doing, for example a disk that was away on purpose.
The run stays in the history, the dismissal is in the audit log, and the
next scheduled run goes ahead as usual. *Needs attention again* on the run
page takes it back.

## Hub health

Each part of the hub with its state: the web API, the vault, restic, its
**memory** ([what the numbers mean](settings.md#memory-use)), online
storage, notifications and links to other hubs. Below: how many sources are
protected, the newest backup, the last day's results, and the oldest copy
that has not been read back recently. The arrow at the top right evaluates
everything again.

## The cards below

| Card | Shows |
|---|---|
| **Backup runs** | 30 days of runs, one bar per day, coloured by how they ended: green succeeded, amber partial, red failed |
| **Storage** | how full each disk and storage is |
| **Upcoming** | the next planned runs, and which disk each will ask for |
| **Backup operations** | the latest runs with their progress, and live progress of running ones |
| **Disks & storage** | every disk and storage with its state |
| **Verification** | when data was last read back, and any failed check |
| **Snapshots** | how many snapshots, and the newest |
| **Sites & federation** | this hub and the hubs linked to it |
| **Recent events** | the latest events, live |

Every card has a link to its full page. Times are in UTC.

## On a phone

The same information, one card under another. The bar at the bottom holds
the main pages; **More** opens the rest.

<img src="img/overview-phone.webp" alt="The Overview on a phone" width="320">

---
← [Getting started](getting-started.md) · [Help home](README.md) · Next: [Disks & storage](disks.md) →
