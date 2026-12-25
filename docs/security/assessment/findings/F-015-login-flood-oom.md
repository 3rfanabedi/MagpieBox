# F-015 Parallel sign-in attempts exhaust memory (hub OOM-killed)

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Attempts are counted before the password is checked, in one step, and at most one Argon2 check per CPU (four at most) runs at once; the rest wait up to 10 s or get 429. Found in the 1.2.0 re-test.

- **Test:** DOS-02
- **Component:** C1 hub sign-in (`service::check_rate` and password hashing)
- **Position:** P0 (network, unauthenticated)
- **Severity:** High. CVSS 3.1 AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H = 7.5

## What
300 failed sign-ins sent at the same time from one address (no account needed)
drove the hub to a 1.9 GB memory peak plus 503 MB of swap. On a 2 GB machine the
kernel's OOM killer ended the hub, and systemd restarted it about 5 seconds later.

Cause: the limiter checks first and records afterwards. A failure is recorded only
after the Argon2id hash (64 MiB, about 0.18 s) has finished. Nothing limits how many
hashes run at once, so simultaneous requests all pass the 10-per-address check and
hash in parallel. The same pattern applies to every password check: setup, turning
two-factor off, password change and Recovery Kit export.

## Impact
Anyone who can reach the web port can crash the hub repeatedly. Running jobs are
interrupted ("the hub stopped while the job was running"). On machines without
swap this is quicker.

## Fix (suggested)
- Count an attempt *before* hashing (reserve a slot, release it on success).
- Limit concurrent password hashes with a small semaphore (for example, the number of CPUs) and answer 429 when it is full.
- Set `MemoryMax` in the unit as a backstop.
