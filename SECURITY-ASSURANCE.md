# Security assurance results — MagpieBox 0.9.0

[![security assessment](docs/security/assets/badge.svg)](docs/security/assurance/index.html)

**114 of 115 security tests passed** (99%). 0 failed and 1 are partial; each is listed below with the reason.
No critical or high finding. Assessed 2026-11-14.

<p align="center"><img src="docs/security/assets/score-ring.svg" width="260" alt="114 of 115 tests passed"></p>

> **What this is.** An AI-assisted self-assessment run against throwaway hubs, agents and a linked second site, with read-only access to the working system. It is evidence mapped to the standards below. It is **not** an independent third-party audit or a certification, and it applies to version 0.9.0 only. **Web version with graphics:** [`docs/security/assurance/index.html`](docs/security/assurance/index.html).

## Standards the tests map to

| Standard | Used for | How it is covered |
|---|---|---|
| OWASP ASVS 4.0.3 (level 2 target) | Application security controls | 12 chapters touched, 89 tests mapped |
| OWASP WSTG | Web and API test methods | 5 tests cite a WSTG id (4 categories); the rest cite ASVS or API Top 10 |
| OWASP API Security Top 10 (2023) | API risks | 7 of 10 risks have a dedicated test |
| NIST SP 800-115 | Order of work: plan, discover, attack, report | followed as the method |
| CIS Benchmark for Debian + `systemd-analyze security` + `lynis` | Host hardening | host phase, lynis index 65/100 on the throwaway hub |
| CVSS 3.1 | Scoring findings | all findings |

## Results by area

| Area | Tests | Pass | Partial | Fail |
|---|---:|---:|---:|---:|
| Discovery | 6 | 6 | – | – |
| Transport security | 7 | 7 | – | – |
| Cryptography | 5 | 5 | – | – |
| Authentication | 8 | 8 | – | – |
| Sessions | 5 | 5 | – | – |
| Web client | 6 | 6 | – | – |
| Access control | 5 | 5 | – | – |
| API abuse | 9 | 9 | – | – |
| Agents | 10 | 10 | – | – |
| Hub-to-hub links | 7 | 7 | – | – |
| Vault & secrets | 6 | 6 | – | – |
| Data at rest | 6 | 6 | – | – |
| Restore safety | 4 | 4 | – | – |
| Host hardening | 8 | 8 | – | – |
| Supply chain | 9 | 8 | 1 | – |
| Outgoing calls | 4 | 4 | – | – |
| Logging & audit | 3 | 3 | – | – |
| Data safety | 2 | 2 | – | – |
| Resilience | 5 | 5 | – | – |

## ASVS coverage

| ASVS 4.0.3 chapter | Tests mapped | Pass | Partial | Fail |
|---|---:|---:|---:|---:|
| V2 Authentication | 17 | 17 | – | – |
| V3 Session management | 4 | 4 | – | – |
| V4 Access control | 10 | 10 | – | – |
| V5 Input validation | 10 | 10 | – | – |
| V6 Stored cryptography | 7 | 7 | – | – |
| V7 Logging & errors | 5 | 5 | – | – |
| V8 Data protection | 12 | 12 | – | – |
| V9 Communication | 6 | 6 | – | – |
| V10 Malicious code | 8 | 7 | 1 | – |
| V12 Files & resources | 6 | 6 | – | – |
| V13 API & web service | 5 | 5 | – | – |
| V14 Configuration | 19 | 19 | – | – |

## API Top 10 coverage

| OWASP API Top 10 (2023) | Tests mapped | Result |
|---|---:|---|
| API1 Broken object-level authorization | 5 | all pass |
| API2 Broken authentication | 1 | all pass |
| API3 Broken object-property authorization | 1 | all pass |
| API4 Unrestricted resource consumption | 6 | all pass |
| API5 Broken function-level authorization | 3 | all pass |
| API6 Sensitive business flows | 0 | no dedicated test |
| API7 Server-side request forgery | 2 | all pass |
| API8 Security misconfiguration | 2 | all pass |
| API9 Improper inventory management | 0 | no dedicated test |
| API10 Unsafe consumption of APIs | 0 | no dedicated test |

## What did not pass

| Test | What | Result |
|---|---|---|
| SUP-08 | Windows installer | PARTIAL |

| Finding | Title | Severity | Status |
|---|---|---|---|
| F-001 | rpcbind listens on all interfaces by default (pulled in by nfs-common) | Medium ~6.5 | fixed |
| F-002 | Core dumps enabled for the hub service (LimitCORE=infinity) | Low ~3.9 | fixed |
| F-003 | hub.db file mode not set to 0600 explicitly (0700 directory protects it) | Informational  | open |
| F-004 | Hub service runs as root (now without mount rights or devices; disk work in mb-diskd) | Informational (accepted)  | mitigated |
| F-005 | Partner quota bypass by chunked upload, unbounded agent log lines and sign-in audit growth | Medium ~4.9 | fixed |
| F-006 | Code inside the hub service could take over the host (modules, PID 1, remount /, raw system disk) | Medium ~6.8 | fixed |

Details and fixes: [`docs/security/assessment/findings/`](docs/security/assessment/findings/).
Releases are signed (key fingerprint in the README). The Windows installer is not Authenticode-signed yet. The hub runs as root (to read and restore files of every owner) but without mount rights or device access.

## The licence for this version

![Security assurance licence](docs/security/assets/licence.svg)

Copy and fill [`ASSURANCE-LICENSE-TEMPLATE.md`](docs/security/assessment/ASSURANCE-LICENSE-TEMPLATE.md) for the next release.

## Reproduce or re-run

- The plan, rules of engagement and every test: [`docs/security/assessment/`](docs/security/assessment/)
- Full per-test verdicts: [`results.json`](docs/security/assessment/results.json)
- Regenerate this page, the graphics and the web report: `python3 scripts/gen-security-report.py`
