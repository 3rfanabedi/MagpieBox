# F-018 A restore with a setuid file is reported as failed

**Status: fixed in 1.2.2, verified live.** Found in the 1.2.1 re-test.

- **Test:** RST-02
- **Component:** C1 hub restore (`restic restore` call, started through the API)
- **Position:** P3 (anyone whose files are backed up)
- **Severity:** Low. CVSS 3.1 AV:N/AC:L/PR:L/UI:R/S:U/C:N/I:L/A:N = 3.5

## What
The hub's service may not create setuid or setgid files (`RestrictSUIDSGID`), so
restic cannot set those bits and counts each as an error. A restore that wrote
every file was then reported as failed ("There were 1 errors"), and the job log
did not say which file or why.

## Impact
An operator is told a good restore failed (and may act on it), and anyone who
can put a setuid file into a backed-up folder can make every restore of it look
failed. No security boundary is crossed: the bit is never restored.

## Fix
A restore whose only errors are modes restic could not set ends as *partial*;
the job log names each file "restored without its original permissions". Any
other error still fails the restore.
