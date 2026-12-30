# Verification

A backup only counts when it can be restored. MagpieBox checks this all the
time: it reads data back, counts good copies against your rules, can
restore sample files on a schedule, and reports what is coming.

← [Schedules & policies](schedules.md) · [Help home](README.md) · Next: [Snapshots & restore](restore.md) →

The tiles show how much data was read back recently, failed checks, copy
rules met and the oldest check. Tabs: **Read-back**, **Copies (3-2-1)**,
**Restore drills** and **Reports**.

## Read-back

Every repository on every disk and storage, with its last check and result.

![Read-back verification](img/verification.webp)

- **Online storage** is checked after every backup there: the repository's
  structure, and one twelfth of the data read back.
- **USB disks** are checked at every plug-in: the structure, and a rotating
  twelfth of each repository, so in twelve plug-ins every piece has been
  read.
- **Verify now** on a disk or storage page checks it on demand.

A failed check (`verify.failed`, critical) **quarantines** the disk or
storage: nothing more is written there until the cause is fixed. See the
[runbook](../guide/runbooks.md#verifyfailed-critical).

## Copies (3-2-1)

Every backup job's copies: one copy is the job's backups on one
destination. A copy **counts** while it can be used, its last check found no
damage, and (if you say so) it is recent and recently verified. The page
says for each copy that does not count, why.

![Copies of every backup job](img/verification-copies.webp)

**Set rule** gives a job a **copy rule**:

| Field | Meaning |
|---|---|
| **Copies** | how many good copies, each on a different destination. The 3-2-1 rule (3 copies of your data, 2 kinds of media, 1 offsite) means **2** here: the original plus two backups. |
| **On different sites** | 2 means at least one copy at a [linked hub](sites.md). |
| **Offsite** | copies away from this place: at a linked hub, in cloud storage, or on a disk or storage marked *kept offsite*. |
| **Offline** | copies on USB disks, unplugged between backups: out of reach of ransomware. |
| **A copy counts if its newest snapshot is at most** | an age, for example 7 days: a disk on the shelf for months is not a current copy. |
| **Verified within (days)** | only copies whose last read-back passed this recently count. |

![A copy rule](img/verification-copy-rule.webp)

A job below its rule raises `copies.below_rule` and appears under *Needs
attention*; when it is met again, `copies.rule_met`. Before you retire or
throw away a disk, look here: never remove the only copy of something.

## Restore drills

A drill reads a random sample of each copy's files back (nothing is written
to the hub's disk) and checks every file: its size must match the snapshot,
and files that did not change on this hub must match the original. Off by
default; turn it on per job (on the job's *Copies & drills* tab):

| Field | Meaning |
|---|---|
| **Every (days)** | how often each copy is drilled; monthly is a good start |
| **Files per drill** | chosen at random from the newest snapshot each time |
| **Read at most (MiB)** | keep small over slow links or paid cloud storage: reading back is downloading |

Online storage is drilled at once, shelf disks at their next plug-in. A
drill that fails raises `drill.failed` (critical); one that passes,
`drill.passed`.

![Restore drills](img/verification-drills.webp)

## Reports

![Reports](img/verification-reports.webp)

- **Days until full**, for each disk and storage, from its measured growth.
- **Recovery point**: whether each job's newest good copy is as recent as
  its schedule promises.
- **Restore time**: how long a restore would take, from measured restores.
- **Disk ageing**: each USB disk's age, SMART warnings, and when to replace
  it.

---
← [Schedules & policies](schedules.md) · [Help home](README.md) · Next: [Snapshots & restore](restore.md) →
