# Security assurance licence: template

A one-page statement a release can carry, saying which security tests it
passed, against which standards, and what it did not pass. Copy this file for
each release, fill every `<...>`, and publish it next to the release.

**This is not the software licence** (that is [AGPL-3.0](../../../LICENSE)) and
**it is not a third-party certification** unless an independent assessor
signed it. It states what was tested and what the evidence showed.

The numbers come from `results.json`; `python3 scripts/gen-security-report.py`
fills the graphics and tables. Never type a number that is not in that file.

---

## SECURITY ASSURANCE LICENCE

| | |
|---|---|
| Product and version | `<product> <version>` (commit `<sha>`) |
| Date assessed | `<YYYY-MM-DD>` |
| Valid for | this exact version only; any change to code in scope needs a re-run of the affected areas |
| Assessor | `<name or tool>` · independent of the developers? `<yes/no>` |
| Owner review | `<name, date>` or `pending` |

### 1. Standards claimed (tick only what the evidence supports)

| Standard | Edition | Claim | Evidence |
|---|---|---|---|
| OWASP ASVS | 4.0.3 | tests mapped to chapters `<V..>` (not full level compliance unless every control is covered) | `results.json` |
| OWASP WSTG | `<ed>` | web/API test method used for `<categories>` | |
| OWASP API Security Top 10 | 2023 | `<n>` of 10 risks have a dedicated test; list the rest as "no dedicated test" | |
| NIST SP 800-115 | | method: plan, discover, attack, report | |
| CIS Benchmark / lynis / systemd-analyze | `<ver>` | host hardening, index `<n>` | |
| CVSS | 3.1 | all findings scored | |

### 2. Scope

Components tested: `<C1..C10>`. Components **not** tested, and why: `<...>`.
Test systems: `<throwaway hubs/agents>`. Working systems were `<read-only / not touched>`.

### 3. Result

| Tests | Pass | Partial | Fail | Not run |
|---:|---:|---:|---:|---:|
| `<N>` | `<n>` | `<n>` | `<n>` | `<n>` |

Findings by severity: critical `<n>` · high `<n>` · medium `<n>` · low `<n>` · informational `<n>`.

### 4. Everything that did not pass

List every FAIL and PARTIAL test and every open finding with its ID and
status. A licence with a hidden item is void.

### 5. Known limits (always state these)

- `<e.g. releases are not code-signed>`
- `<e.g. the service runs as root because it manages raw disks>`
- Self-assessment or AI-assisted work is not an independent audit.

### 6. Declaration

"The results above are complete and were produced by the tests named in the
runbook on the date shown. Nothing that failed has been removed."

Signed: `<name>` · `<role>` · `<date>`

---

## Rules for issuing it

1. Generate the numbers from `results.json`, never by hand.
2. A re-run that changes any verdict replaces the old licence; keep the old one in history.
3. Do not use the words "certified", "compliant" or "secure" unless an
   independent assessor signed and the standard's own conformance rules are met.
4. Link the licence from the release notes and the root `SECURITY-ASSURANCE.md`.
