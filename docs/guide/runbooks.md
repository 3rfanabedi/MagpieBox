# Runbooks: what to do for each notification

Every notification MagpieBox sends has a type (shown in the event list and
in each message, e.g. `job.failed`) and a severity: **critical** (act now),
**warning** (act soon), **info** (nothing to do). Routes on the
Notifications page choose which types reach which channel; a sensible start
is `*` at warning and above to your phone or mail.

Each entry: what it means, what MagpieBox already did, and what to do.
Pages named in **bold** are in the web interface's menu.

Contents: [Hub and vault](#hub-and-vault) · [Disks](#disks) ·
[Plug requests](#plug-requests) · [Jobs](#jobs) ·
[Verification and copies](#verification-and-copies) ·
[Storage](#storage-destinations) · [Agents](#agents) ·
[Linked hubs](#linked-hubs) · [The hub's own backup](#the-hubs-own-backup)

---

## Hub and vault

### `system.started` (info)
The hub started (after a reboot, an upgrade or a crash). Nothing to do. If
you did not expect it, look at why it stopped: `journalctl -u mb-hub -b -1`
(previous boot) or `journalctl -u mb-hub --since "-1h"`.

### `system.error` (critical)
Something the hub needs failed. The message says what; the usual ones:
- **Vault auto-unlock failed**: the key file `/var/lib/magpiebox/keys/vault.key`
  is missing, damaged or from another vault. Unlock with the passphrase
  (**Settings › Vault**); then switch auto-unlock off and on again to make a
  new key file.
- **Notification could not be delivered**: a channel failed (wrong
  password, server down). Open **Notifications**, use *Test* on the channel
  and read its delivery log. Until it works, other channels still deliver.

### `system.test` (info)
Someone pressed *Send test event*. Proves the route and channel work.

### `vault.locked` (warning)
The vault is locked: an admin locked it, or the hub started in
passphrase-only mode. Scheduled backups, restores and verifications wait
(they need repository passwords); sign-in and notifications keep working.
**Do:** unlock it under **Settings › Vault** with the vault passphrase.

### `vault.unlocked` (info)
Unlocked (or set up). Nothing to do; if it was not you, check the audit log
(**Activity logs › Audit log**) for who and from where.

### `vault.recovery_kit_exported` (warning)
An admin printed or saved the Recovery Kit. It holds every repository
password and the hub's recovery code. **Do:** if this was expected, nothing.
If not, treat every backup as exposed: find out who (the event names the
user and address), change their password, and consider new repository
passwords by creating new backup jobs.

### `user.login_failed` (warning)
Repeated failed sign-ins for one user or from one address; further tries
are blocked for 15 minutes. **Do:** if it was you, wait. If not, look at the
address in the event; restrict access to the hub's port (8443) to your
network, and make sure admins use two-factor sign-in.

### `hub.restored` (warning)
This hub was rebuilt from its own backup (`mb-hub restore`). **Do:** make
sure the old hub stays switched off (two hubs with one identity confuse
agents and linked hubs). Plug in each USB disk once, or press *Verify now*
on online storage, so backups made after the copy show up again.

---

## Disks

### `disk.detected_new` (info)
A blank USB disk was connected that the allow-rules let MagpieBox use.
**Do:** to make it a backup disk, open **Devices**, choose it, *Approve and
format…* (you type its serial number and size to confirm). Otherwise unplug
it.

### `disk.detected_foreign` (warning)
A connected disk has data or partitions. MagpieBox does not touch it.
**Do:** if it is a disk you want to reuse for backups, be sure its contents
are not needed, then on its page *Run the quick scan* (reads only) and
*Approve and format…* (you type its serial number, size and `ERASE`).
If it is a MagpieBox disk from another hub, it is recognised there, not here.

### `disk.not_eligible` (info)
A disk was connected but no allow-rule covers it (port, enclosure model or
"any USB"). **Do:** if it should be usable, add a rule under **Settings ›
Device allow-rules** (or **Devices**). System disks are never eligible.

### `disk.registered` (info)
The disk was formatted and given its name (`MBX-…`). **Do:** print its label
(disk page › *Label*), stick it on, *Eject*, put it on the shelf.

### `disk.format_failed` (critical)
Formatting failed (the disk was unplugged, is read-only or failing). Nothing
was registered. **Do:** look at the message; try another port or cable; check
SMART on the disk page. A disk that fails twice should not hold backups.

### `disk.plugged_in` (info)
A registered disk was recognised and mounted read-only. If it was requested,
its backups start; its regular check (a part of the data read back, old
snapshots pruned) runs. **Do:** wait for *Safe to unplug*.

### `disk.unplugged` (info, or warning when removed without eject)
The disk left. "Removed without eject" (warning) means it was pulled while
in use: the running job stopped (run it again, or wait for its schedule);
restic's repository stays consistent, and a lock left by the interrupted
run is cleared at the next check. **Do:** next time use
*Eject* and wait for `disk.eject_safe`.

### `disk.eject_safe` (info)
Everything is written and unmounted (or a linked hub is done with the disk).
**Do:** unplug it and put it back on the shelf.

### `disk.hardware_changed` (warning)
A disk was recognised by its identity file but the hardware looks different
(new enclosure, different reported size or model). It is mounted read-only.
**Do:** if you moved it to a new enclosure, confirm on its page (*Accept new
hardware…*). If not, someone may have copied the identity file to
another disk: keep it read-only and investigate.

### `disk.smart_warning` (warning)
The drive reports reallocated, pending or uncorrectable sectors, or runs
hot. Backups continue. One or two sectors are common and often harmless; a
count that keeps growing is a disk wearing out. **Do:**
1. Make sure its jobs have another copy (**Verification › Copies**) and
   check the backups on it (*Verify*, or a restore drill).
2. On the disk page, **Tools**: run the long *SMART self-test*, then a
   *Surface scan* to see how many sectors cannot be read.
3. A pending sector is resolved when it is written again. Once every job
   on the disk has a newer copy elsewhere, run the *Erase test*: it writes
   every sector (pending goes to 0, or reallocated goes up), reads them
   back, and formats the disk again under the same name.
4. If the numbers stay the same, *Accept these SMART numbers…* on the disk
   page: the disk warns again only when a count grows. If they keep
   growing, plan its replacement (**Verification › Reports**, disk ageing)
   and use *Move backups and retire*.

### `disk.check_finished` (info or warning)
A disk tool ended (surface scan, filesystem check or repair, erase test).
**Do:** read the result on the disk page (**Tools**). A surface scan that
found unreadable sectors: check the backups on the disk, then use the erase
test once they have a copy elsewhere. An erase test that found sectors that
cannot be written: the disk is quarantined; *Move backups and retire* is no
longer needed (it is empty): retire it. A filesystem check with errors: run
*Check and repair…*.

### `disk.quarantined` (critical)
Nothing is written to this disk any more: SMART says it is failing, a check
found damage in a repository, or a restore drill could not read it back.
Its copies no longer count. **Do:**
1. Read the reason on the disk page.
2. Make sure the affected jobs have another good copy (**Verification › Copies**); run a
   backup to another destination if not.
3. A failing drive: replace it (copy what you can with *Move backups and
   retire*, which reads everything back before it retires anything).
4. Damage after a pulled cable or power loss: plug it in, run *Verify now*;
   if it passes, *Release from quarantine…* (you type `release <name>`).

---

## Plug requests

### `disk.requested` (info)
A scheduled backup needs this disk (the message says which job, about how
much, why this disk and until when). A linked hub may ask too ("for site
B"). **Do:** plug it in before the window ends; the backup starts by itself.
A different disk of the same rotation is fine if the planner allows it (it
tells you with `disk.not_requested` otherwise).

### `disk.request_reminder` (info)
The requested disk is still missing. Same as above.

### `disk.request_escalated` (warning)
The disk has been missing for the schedule's escalation time (set per
schedule). The backup is missed at the end of its window. **Do:** plug it in
now, or, if the disk is away, run the backup to another destination
(**Backup jobs** › *Back up now*).

### `disk.not_requested` (info)
You plugged in a disk that is not the one asked for. It is checked and
pruned as usual, but the requested backup still waits for its disk. **Do:**
eject it and plug in the requested one, unless you meant to.

### `job.missed` (warning)
A scheduled backup did not run in its window (the disk never came, the
vault was locked, the agent was offline; the message says). **Do:** fix the
cause and run *Back up now*; the copy-count view shows how old the newest
copy is now.

### `job.unplaceable` (warning)
No destination could take a scheduled backup (none connected, all full,
quarantined or excluded by the schedule). **Do:** read the reason; free space
(**Verification › Reports**), add a destination, or change the schedule's
targets.

### `fallback.used` (info)
The schedule's disk was not connected, so the backup went to its fallback
storage; it is copied to the disk the next time that disk is connected.
**Do:** nothing, unless it keeps happening.

### `fallback.skipped` (warning)
The disk was not connected and the fallback could not take the backup
either (not enough space, unreachable). It runs when the disk is connected.
**Do:** plug the disk in, or make room on the fallback.

### `fallback.moved` (info)
Snapshots that waited on the fallback were copied to their disk and checked.
Nothing to do.

---

## Jobs

### `job.started` (info)
A job was queued (manual backup, restore, consolidation). Nothing to do.

### `job.succeeded` / `restore.done` (info)
Finished. A restore's message says where the files are.

### `job.partial` (warning)
The snapshot was made, but some files could not be read (permissions, files
removed during the backup, a missing path). **Do:** open the job: its log
lists the files. Fix permissions or exclude what does not need a backup.
A missing path usually means the source moved: update the job's paths.

### `job.failed` (warning)
The job did not finish. Common reasons, as shown in the message:
- *vault is locked*: unlock it (`vault.locked`).
- *disk … is not mounted / was removed*: plug it in again; the job is retried.
- *unreachable / refused*: see `destination.unreachable`.
- *repository is locked*: another restic process holds it; stale locks are
  removed automatically once, so a repeat means something still runs there.
- *not enough space*: see **Verification › Reports**; prune, retire or add storage.
**Do:** fix the cause and run it again (*Back up now*), or wait for the next
schedule.

### `job.cancelled` (info)
Someone cancelled it, or the hub stopped while it ran. Nothing to do; the
next run continues from where restic left off (only new data is sent).

### `retention.pruned` (info)
Expired snapshots were removed and space freed. Nothing to do.

---

## Verification and copies

### `verify.failed` (critical)
A check found damage in a repository (missing or corrupt data). The
destination is quarantined. **Do:** as for `disk.quarantined`: make sure the
jobs have another good copy, then investigate. For online storage, check the
storage itself (bit rot, a sync tool that changed files, a full disk).

### `drill.failed` (critical)
A restore drill could not read files back or they did not match. The copy
cannot be trusted; if damage was found, the destination is quarantined.
**Do:** read the reason (job page › *Restore drills*); back the job up to
another destination now; then treat as `verify.failed`.

### `drill.passed` (info)
The sampled files were read back and matched. Nothing to do.

### `copies.below_rule` (warning)
A job has fewer good copies than its copy rule asks for (too few
destinations, sites, offsite or offline copies, or copies too old or not
verified recently). **Do:** the **Verification › Copies** page shows what is missing and why
a copy does not count; back up to another destination, plug in its disks,
or run *Verify now*.

### `copies.rule_met` (info)
The rule is met again.

---

## Storage (destinations)

### `destination.unreachable` (warning)
Online storage (NAS, SFTP, S3, rclone remote, a linked hub's disk) does not
answer or refuses the login. Jobs to it fail until it answers. **Do:** check
the server, the network, the credentials (destination page › *Test*). For
SFTP, a changed host key is refused on purpose: confirm the new key only if
you know why it changed.

### `destination.reachable` (info)
It answers again. Nothing to do.

---

## Agents

### `agent.enrolled` (info)
A machine was enrolled and can run backups. If you did not expect it,
revoke it (its page under **Sources**) and make a new enrolment token.

### `agent.offline` (warning)
No contact from an agent for 10 minutes (`[agents] offline_minutes`). Its
backups cannot run. **Do:** check the machine and its service
(`systemctl status mb-agent` on Linux, *Services* on Windows) and
that it reaches the hub's agent port (8444).

### `agent.online` (info)
Back. Missed backups run by their schedule.

### `agent.cert_renewed` (info)
The agent renewed its certificate (valid two years). Nothing to do.

### `agent.cert_expiring` (warning)
An agent's certificate ends within 14 days and it could not renew (it is
offline). **Do:** bring it online; if it stays offline past the date,
enrol it again.

### `agent.upgraded` (info)
An agent upgraded itself to the hub's version (the Upgrade button).
Nothing to do.

### `agent.upgrade_failed` (warning)
An agent could not upgrade and runs its previous version again; the
message says why (no network to the hub after the restart, a file it could
not replace, …). **Do:** read `upgrade.log` in the agent's folder
(`/etc/magpiebox-agent` or `C:\ProgramData\MagpieBox\agent`), fix the cause and
press *Upgrade* again, or upgrade it with the install command on its page.

### `update.available` (info; warning for a security fix)
A newer signed MagpieBox release is out. **Do:** read its notes on
Settings › Updates and upgrade with `sudo mbctl upgrade` when it suits
you; a security fix soon.

### `update.withdrawn` (warning)
The release this hub runs was withdrawn (the notes say why). **Do:**
upgrade to a newer release, or go back with `sudo mbctl upgrade
--rollback`.

### `agent.revoked` (info)
An admin revoked the agent: its certificate is refused and its sources are
disabled. If it was not you, see the audit log.

---

## Linked hubs

### `peer.pairing_requested` (warning)
Another hub asks to link. **Do:** approve it under **Sites** only if the code
shown matches the code on the other hub's screen and you started the
pairing; otherwise reject it.

### `peer.approval_requested` (warning)
A linked hub asks to do something that needs approval here (for example a
destructive action). **Do:** approve or reject under **Sites**.

### `peer.linked` (info)
The link is active.

### `peer.unreachable` (warning)
A linked hub does not answer. Its last known state stays visible (marked
stale); both hubs keep working on their own; backups to its disks wait.
**Do:** check the other hub and the network between the sites (VPN, port).

### `peer.reachable` (info)
The link works again.

### `peer.paused` (warning)
The two hubs run versions that no longer work together (one was upgraded
past what the other knows). The message says which one to upgrade. Backups
to the other hub's storage and requests between the two wait; nothing is
deleted, and each hub keeps working on its own.
**Do:** upgrade the older hub (`sudo mbctl upgrade`). The link resumes on
the next sync (or press *Sync* under Sites).

### `peer.resumed` (info)
Both hubs fit together again; backups to the other hub's storage resume.

### `peer.removed` (warning)
The link was removed (here or by the other hub). Backups to the other hub's
destinations stop. If nobody meant to, pair again.

---

## The hub's own backup

### `hub_backup.failed` (warning)
The copy of the hub's catalog and vault could not be saved to a place (a
destination, a linked hub, or the hub's own folder); the message says which
and why. Backups themselves are not affected. **Do:** fix the place as for a
failed job; then **Settings › Hub backup** › *Back up the hub now*. As long
as at least one place has a recent copy (shown there), the hub can be
rebuilt.
