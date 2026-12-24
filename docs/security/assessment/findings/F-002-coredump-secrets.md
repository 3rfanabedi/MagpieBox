# F-002 Service allows core dumps that may contain vault secrets

**Status: fixed (2026-11-14).** `mb-hub.service` and the agent unit set `LimitCORE=0`, and both programs call `prctl(PR_SET_DUMPABLE, 0)` at start-up, so even a process run by hand with an unlimited core limit writes no core. Re-test with SIGABRT: no core from the service, none from the binary with `ulimit -c unlimited`; the pre-fix binary under the same conditions wrote a 3 MB core.

- **Test:** CRY-05 / HOST-01
- **Component:** C7 host (systemd unit)
- **Position:** P3 (local, after a crash)
- **Severity:** Low — CVSS 3.1 AV:L/AC:H/PR:H/UI:N/S:U/C:H/I:N/A:N ≈ 3.9

## What
`mb-hub.service` does not set `LimitCORE=0`; systemd reports
`LimitCORE=infinity` and the host `kernel.core_pattern=core`. The hub
holds decrypted repository passwords and the vault key in memory. A crash
(or `kill -SEGV` by root) could write a core file containing these.

## Mitigating factors
Secrets use `Zeroizing` across the codebase, shrinking the window; the
running process currently shows `CoreDumping: 0` and a seccomp filter.
Reading the core needs local root and a crash at the right moment.

## Fix
Add `LimitCORE=0` to `[Service]` in `packaging/systemd/mb-hub.service`.
Optionally set `coredump.conf`/`ProtectKernelTunables` as defence in depth.
