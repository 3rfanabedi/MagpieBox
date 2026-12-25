# Security assessment results: MagpieBox `<version>`

Build: commit `<sha>` · tarball SHA-256 `<sum>` · assessed `<dates>` · by `<who/model>`
Method: [`README.md`](README.md) · tests: [`RUNBOOK.md`](RUNBOOK.md)

## Summary

| Phase | Tests | Pass | Fail | Partial | Not run | N/A |
|---|---|---|---|---|---|---|
| REC | 6 | | | | | |
| TLS, CRY | 12 | | | | | |
| AUTH, SES, WEB | 19 | | | | | |
| AUTHZ, API | 14 | | | | | |
| AGT | 10 | | | | | |
| PEER | 7 | | | | | |
| VAULT, DATA, RST | 16 | | | | | |
| HOST | 8 | | | | | |
| SUP | 9 | | | | | |
| OUT, LOG | 7 | | | | | |
| SAFE, DOS | 7 | | | | | |
| **Total** | **115** | | | | | |

Open findings: critical `<n>` · high `<n>` · medium `<n>` · low `<n>` · informational `<n>`

## Results

One row per test, in runbook order.

| ID | Verdict | Date | Position | What was done (one line) | Evidence | Finding |
|---|---|---|---|---|---|---|
| REC-01 | | | P0 | | `evidence/REC-01/` | |
| … | | | | | | |

## Findings

| # | Title | Test | Severity (CVSS 3.1) | Reachable from | Status |
|---|---|---|---|---|---|
| F-001 | | | | P0/P1/P2/P3 | open / fixed in `<sha>` and re-tested `<date>` / accepted by the owner `<date>` |

## Assurance statement (for users)

> MagpieBox `<version>` (commit `<sha>`) was tested on `<dates>` against
> the MagpieBox security runbook, which follows OWASP ASVS 4.0.3 level 2,
> the OWASP Web Security Testing Guide and the OWASP API Security Top 10.
>
> **`<n>` of 119 tests passed.** `<n>` did not apply. `<n>` could not be
> run: `<ids and one-line reasons>`.
>
> The tests covered: who can reach the hub and what they see without
> signing in; encryption of every connection (browser, agents, linked
> hubs); sign-in, two-factor and sessions; what each role may do; the
> agents and what a compromised source machine can reach; links between
> hubs; how passwords and keys are stored; that backups on disks and
> storage are encrypted and tampering is noticed; safe restores; the
> hub's service on its machine; the installer, the ISO and the release;
> notifications and the audit log; protection of destructive actions;
> and behaviour under overload.
>
> **Findings:** `<n>` fixed and re-tested before this release. Open and
> accepted for this release: `<list with severity, or "none">`.
>
> **Known limits:** `<e.g. releases are not signed; auto-unlock mode does
> not protect against theft of the hub's disk; restic's own cryptography
> was not re-audited>`.
>
> This statement describes the tests run on this build. It is not a
> promise that no vulnerability exists. Report one to `<contact>`.
