# F-013 A restore can fill the hub's disk (sparse files, no space check)

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Restores pass `--sparse`; the hub checks free space at the target first and stops a restore before less than 5 % (at most 1 GiB) is left. Found in the 1.2.0 re-test.

- **Test:** RST-02 (also SAFE-02)
- **Component:** C2 restore (`restic restore` call)
- **Position:** P3 (operator, or anyone whose files are backed up)
- **Severity:** Low. CVSS 3.1 AV:N/AC:L/PR:L/UI:R/S:U/C:N/I:N/A:L = 3.5

## What
Restores do not pass `--sparse` to restic, and the hub does not check that the
restore will fit before it starts. A 50 GB sparse file (0 bytes in the repository)
was written out in full until the hub's root file system was 100 % full. restic
reported "There were 87478 errors". The hub stayed up.

## Impact
Anyone who can put a large sparse file into a backed-up folder can make a later
restore fill the target disk. On the hub this can stop backups, the database and
logging until space is freed.

## Fix (suggested)
Pass `--sparse` to `restic restore`. Before a restore, compare the snapshot's size
with the free space at the target and refuse (or warn) when it does not fit. Keep
a reserve on the hub's own file system.
