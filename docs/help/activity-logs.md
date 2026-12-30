# Activity logs

Everything that happened on the hub, and everything anyone did, with who
and when.

← [Sites & federation](sites.md) · [Help home](README.md) · Next: [Notifications](notifications.md) →

The tiles count the last 24 hours: events, warnings, critical events and
changes. Tabs: **Events** and **Audit log**.

## Events

What the hub noticed and did: backups started and finished, disks plugged
in and ejected, checks, plug requests, storage that stopped answering, linked
hubs, updates. Each event has a type (such as `job.failed` or
`disk.requested`), a severity (**info**, **warning**, **critical**), a time
and what it is about, with a link to it. New events appear live.

![Events](img/logs.webp)

Every event type is explained, with what to do, in the
[runbooks](../guide/runbooks.md). The same events go to your
[notification channels](notifications.md) through routes, and to
[remote monitoring](notifications.md#remote-monitoring) (syslog,
OpenTelemetry, SNMP traps).

## Audit log

Every change and every sensitive action: who (a user, an API token, a
linked hub), from which address, what, and on what. For example signing in
(and failed sign-ins), adding storage, formatting or retiring a disk,
creating or editing a job, dismissing a run, restoring, making a Recovery
Kit, unlocking the vault, linking a hub, approving a request.

![The audit log](img/logs-audit.webp)

The audit log cannot be edited or cleared from the web interface. Actions
that can destroy data (formatting, erasing, retiring, deleting) always need
a typed confirmation, and the confirmation is in the audit log too.

## Times

Times are shown in UTC. The calendar ([Schedules](schedules.md#calendar))
uses the hub's time zone.

---
← [Sites & federation](sites.md) · [Help home](README.md) · Next: [Notifications](notifications.md) →
