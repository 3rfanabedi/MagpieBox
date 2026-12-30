# Schedules & policies

When backup jobs run, the calendar of what ran and what is planned, how long
backups are kept, and when storage will be full.

← [Backup jobs](backup-jobs.md) · [Help home](README.md) · Next: [Verification](verification.md) →

The tiles show the next run, how many schedules are on, the retention
policies, and storage that will be full within 30 days. Tabs: **Calendar**,
**When jobs run**, **Retention policies**, **Capacity forecast** and
**Planner dry run**.

## Calendar

A month or a week, like any calendar. **‹ ›** go back and forward, **Today**
comes back, **Month / Week** switches the view.

![The calendar, a month](img/schedules-calendar.webp)

- **Past days** show the backups that ran, one line per job with its time,
  coloured by how they ended: **green** succeeded, **amber** partial or
  missed, **red** failed, **blue** running or waiting.
- **Today and later** show the runs the schedules plan (dashed, with a
  clock).
- A plug icon marks a day with a disk to plug in.
- **Click a day** for everything on it: time, job, storage and status, with
  **Open** for each run that happened and **Edit** for planned ones.

![The runs of one day](img/schedules-calendar-day.webp)

![The calendar, a week](img/schedules-calendar-week.webp)

Days are in the hub's time zone (shown under the calendar). On a phone a
month shows coloured dots and a week becomes a list. The calendar shows
backup runs; disk checks and restores are on their own pages.

## When jobs run

Every job with its schedules. Each schedule has:

| Field | Meaning |
|---|---|
| **How often** | every day, every few hours, days of the week, once a month, a cron line, or by hand |
| **Destination** | any shelf disk (the planner picks), or chosen disks and storage |
| **Window (hours)** | how long a run may wait for its disk before it is **missed** |
| **Reminders** | when to remind about a plug request, e.g. `4h, every 24h` |
| **Escalate after** | hours after which a plug request becomes a warning |
| **Fallback storage** | always-online storage used when no destination is connected at the due time; the backup moves to its destination later ([how](storage.md#fallback-storage)) |
| **Eject the disk when done** | power the USB disk down after the run |
| **Read back 1/12 of the data each run** | the check after each run; off for paid cloud storage |
| **Enabled** | off: no runs are planned, settings stay |

![Backup jobs and when they run](img/schedules-list.webp)

**Edit** changes a schedule, **Add another schedule** gives a job a second
one (for example nightly to the NAS and weekly to a USB disk). Deleting a
schedule cancels runs waiting for it; finished runs stay in the history.

**How a run happens:** at the due time the run is planned. If its
destination is online storage or a disk that is plugged in, it starts at
once. Otherwise MagpieBox makes a [plug request](disks.md#the-plug-in-assistant)
for the best disk and waits until the window ends; then the run is
**missed** (or goes to the fallback). A newer run of the same schedule
replaces an older one still waiting.

## Retention policies

Shared rules for how long snapshots are kept, used by any job that picks
them as a preset (a job can also have its own rules).

![Retention policies](img/schedules-policies.webp)

| Rule | Keeps |
|---|---|
| **Last** | the newest N snapshots |
| **Hourly, daily, weekly, monthly, yearly** | the newest snapshot of each of the last N hours, days, weeks, months, years |

Two guards protect against mistakes whatever the rules say: **never remove
the newest** N snapshots, and **never remove snapshots younger than** N
days. Old snapshots are removed after each backup (`retention.pruned`);
space is freed on the storage. A policy can only be deleted while no job
uses it. Changing a policy changes every job that uses it.

## Capacity forecast

For each disk and storage: how fast its backups grow (measured), how much
is free, and the date it will be full. Storage that will be full within 30
days is counted in the tile.

![Capacity forecast](img/schedules-capacity.webp)

## Planner dry run

What the planner would do at a moment you choose (empty: now): which
planned run would go to which disk and why, and runs that cannot be placed
anywhere, with the reason. Nothing is started.

---
← [Backup jobs](backup-jobs.md) · [Help home](README.md) · Next: [Verification](verification.md) →
