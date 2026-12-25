# F-019 A linked hub can stall this hub with its inventory, or name another site

**Status: fixed in 1.2.2, verified live.** Found in the 1.2.1 re-test.

- **Test:** PEER-04 (also DOS-01)
- **Component:** C4 links between hubs (`peers/mod.rs` sync, `peers/remote.rs` mirror)
- **Position:** P2 (a linked hub, or anyone holding its TLS key and link secret)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:L/PR:H/UI:N/S:U/C:N/I:L/A:H = 5.5

## What
A hub read a linked hub's answers whole, with no size limit, and used its
inventory without checking how many items it listed or which site it named.
Live, a fake partner holding the partner's real key answered with 200,000
storages: the hub's database writer was busy for more than 15 minutes (RSS
744 MB, CPU above 70 %) and its web API and agent port stopped answering until
it was restarted. An inventory naming another site's id was used as-is; the
"paired again with the same site" step matches old storages by that id, so a
partner could take over the storage record (and the schedules on it) of another
site whose link is not active.

## Impact
A linked hub can stop this hub (backups, sign-in, agents) for as long as it
likes, and may redirect backups scheduled to another site's old storage to
itself. Backups stay encrypted, but they can be withheld or dropped.

## Fix
Answers from a linked hub are read up to 16 MiB; an inventory is used only if
it names the paired site and lists at most 1000 storages and 5000 jobs,
schedules, runs and snapshots; at most 1000 events are taken per fetch. A
refused inventory changes nothing and shows the reason on the link. Test:
`a_hostile_inventory_is_refused_quickly`.
