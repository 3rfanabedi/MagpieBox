# ADR-009: Sources and backup jobs, set up step by step

- Status: Accepted
- Date: 2026-10-31
- Decided by: owner (request, layout and order); developer (implementation)

## Context

Adding a backup meant one long dialog ("Add a source") that mixed where
the data is (this hub, an agent, a storage connection, a hypervisor, a
database server), what to take, and the retention policy, while the
schedule and destination lived on another page. The owner found it hard to
understand and asked for:

- a **Sources** section of reusable connections: file locations (the hub,
  machines with an agent, S3, SFTP, SMB and other storage), virtualization
  hosts and database servers, each with a **test** and a view of **what
  MagpieBox can reach** with that login, so users trust the connection;
- **backup jobs** that pick one source and some of its child resources
  (some databases, some VMs, a subfolder), so one source feeds several jobs
  with different schedules (these databases daily, those weekly);
- every form **step by step**, with what was chosen in the earlier steps
  visible and reachable, and a **help** (?) on each field explaining where
  to find the value.

## Options considered

1. **Keep the dialogs, add help texts.** Little work; does not separate
   connections from jobs, and long forms stay long.
2. **Sources and backup jobs as separate things, full-page wizards**
   (chosen with the owner, 2026-10-31): a step rail on the left with a
   summary of each finished step, the current step on the right; schedule,
   destination and retention inside the job wizard (retention as a named
   preset or the job's own rules).
3. **Wizards in large dialogs, steps across the top.** Less room for the
   folder tree and the database and VM lists; the owner preferred option 2.

## Decision

Option 2, after Phase 5b step 4 (owner). The API follows the words of the
UI (agreed before the first release, so nothing outside MagpieBox breaks):

- `/backup-jobs` holds what `/sources` held: a job is what to back up, from
  which source, with which retention (`GET/POST /backup-jobs`, `GET/PUT/
  DELETE /backup-jobs/{id}`, `…/{id}/backup`, `…/{id}/estimate`,
  `…/{id}/restore-point-in-time`). The JSON field `source_id` on runs,
  schedules, repositories and snapshots keeps its name and means the
  backup job (renaming it would need a database migration for no visible
  gain).
- `POST /backup-jobs/setup` stores a job with its own retention (or a named
  preset) and its schedule in one transaction: a failed step leaves
  nothing half made (the vault secret of the job is removed again).
- `GET /sources` lists everything backups read from, gathered from the
  tables that already held them: this hub (`files/hub`), each agent's
  machine (`files/<agent>`) and, when it has platforms, its VMs and
  containers (`host/<agent>`), storage connections that can be read
  (`storage/<id>`, not rest-server), hypervisors (`hypervisor/<id>`) and
  database servers (`database/<id>`), with how many jobs use each.
- `POST /sources/{kind}/{id}/test` answers in sentences: whether it works,
  what the login can reach (folders and files at the top, guests by
  platform and kind, databases and backup methods, point in time), the
  problems and notes. It uses the paths backups use: the folder listing,
  the agent or hypervisor inventory, the database inventory.
- `GET /sources/{files|storage}/{id}/list?path=` lists one folder as the
  account MagpieBox runs as there sees it: on the hub directly, on an agent
  through a new `ListDir` task, on a storage connection through the same
  read-only mount a job uses (paths relative to its root; `..` refused).
  Links are listed and never followed; at most 2000 entries per folder.
  Folder names can be private, so listing needs the manage-sources
  permission. Database and guest children come from their inventories.

The connections themselves stay where they were (`/agents`,
`/destinations`, `/hypervisors`, `/databases`); the add-source wizard uses
their forms inline.

The UI (`ui/app/pages-sources.js`): a **Sources** page (one list in four
groups, Test and Browse on each row, "New backup job" from a source), an
**add-source wizard** (what kind → connect → test and look → done), and
the **backup-job wizard** (source → what to back up → options → where →
when → keep → review), also used to edit a job. The step rail shows a
summary of each finished step; a step opens only once those before it are
ready, and Next says what is missing. Fields carry a `?` that unfolds how
to find the value (storage fields, retention, schedules, excludes, hooks,
agent install), and each step has a "How does this work?" explanation.
A job on the files of the hub or an agent can instead save what a command
prints (one file, streamed into restic); with that, every kind of job is
made and edited in the wizard and the old one-page form is gone.

The **Schedules** page lists every backup job with when it runs (the cron
in words, as the wizard says it), where to and what it keeps; jobs without
a schedule show as "by hand only". Edit opens the job wizard; a job with a
second schedule (e.g. weekly to another destination, added with "Add
another schedule") edits that one in the schedule form. The database and
hypervisor forms carry the same `?` help as the storage forms: where the
tools must be installed, which address and account to use, and the long
permission lists moved from the hint line into the help.

## Evidence

On the dev hub, 2026-10-31, in a headless browser (Chromium through the
DevTools protocol, no console errors on any page):

- Sources page: 37 sources in four groups; Test of this hub ("Connected:
  the top folder (/) can be read"), Browse of `/` (links shown as "link,
  not followed").
- Add-source wizard: a folder storage connection made inline, tested
  (top folder, 1 folder and 1 file, read-only note), browsed, done.
- Job wizard from that source: `docs` ticked in the tree, an exclude,
  the `nas` destination, daily at 02:00, 7 daily / 4 weekly / 6 monthly,
  created in one request; the API shows the job, its schedule
  (`0 2 * * *`, destination `nas`) and its retention, and the job backs up
  only `docs`. Edited back through the wizard: weekdays and 14 daily; the
  job's own retention was changed in place, the schedule's cron and name
  followed.
- A database job (SQLite connection, all databases) and a VM job (the dev
  VM's libvirt guest `mbvm1`, live snapshot) made through the wizard.
- Phone width (390 px): the rail stacks above the step.
- Integration test `sources_and_one_step_job_setup`: the combined list,
  browsing the hub and a storage connection, `..` refused, a test, the
  one-step setup, and a bad schedule leaving no job and no retention
  behind.

- Follow-up (same day): a command-output job (`/bin/echo` on the hub, saved
  as `hello.txt`) made in the wizard, backed up to `nas` (1 file, snapshot
  saved, data subset checked) and reopened for editing with its command;
  the Schedules page listing jobs with "weekdays at 02:00" and "by hand
  only"; the `?` help opening on the database and Hyper-V forms.

Found and fixed on the way: the VM and container picker crashed (a line
meant for the database picker had been copied into it in `6319212`), so
VM sources could not be made in the old dialog either; a primary button
that is a link had text the colour of its background.

## Consequences

- The sidebar has **Sources** between Disk inventory and Backup jobs (the
  design system's navigation gained one entry).
- The Backup jobs page lists jobs and runs; managing agents, hypervisor
  and database connections moved to the Sources page.
- Listing a folder on an agent waits while the agent runs a job (agents
  take one task at a time), as the guest inventory already did.
- Open point: storage connections are mounted for each listing (a few
  seconds for network storage).
