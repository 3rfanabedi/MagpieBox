# Security assurance results — MagpieBox 1.2.0

![security assessment](docs/security/assets/badge.svg)

**94 of 119 security tests passed** (79%). 13 failed and 12 are partial; each is listed below with the reason.
Open findings: 0 critical, 2 high, 6 medium, 2 low (listed below). Assessed 2026-12-25.

<p align="center"><img src="docs/security/assets/score-ring.svg" width="260" alt="94 of 119 tests passed"></p>

> **What this is.** An AI-assisted self-assessment run against throwaway hubs, agents and a linked second site, with read-only access to the working system. It is evidence mapped to the standards below. It is **not** an independent third-party audit or a certification, and it applies to version 1.2.0 only. A one-page web version for printing or a website is in `docs/security/assurance/index.html` (download it and open it in a browser).

## What held under attack

Eleven guarantees, each proven by a test rather than assumed.

1. **Every connection is encrypted and pinned.** TLS 1.2/1.3 only. With traffic redirected to an imposter whose certificate the machine's own trust store accepted, the agent and the install command both refused it and sent nothing.
2. **No secret stored in the clear.** 21 known secrets were searched for in a full dump of the hub database, its write-ahead log, the journal, process environments and command lines: none was found in the clear. Passwords and tokens are hashed; vault contents are XChaCha20-Poly1305 encrypted.
3. **Backups are encrypted.** Repositories refuse a wrong password; pack contents and file names are opaque. A stolen disk reveals nothing.
4. **Least privilege on every action.** Operator and viewer got 403 on every admin and restore action across the whole route matrix, and object ids of other users' items gave the same answer as random ones.
5. **Ransomware-resistant by design.** The agent write path is append-only: with a source machine's own certificate, deleting or overwriting a snapshot was refused.
6. **Tampering is caught.** A deleted pack stopped the next backup and quarantined the storage; one flipped byte made verification fail.
7. **Hostile input is contained.** No SQL injection and no shell: sqlmap found nothing; hostile backup paths and database names stayed plain data; stored XSS was not possible in a real browser; 4 minutes of random input to the parsers caused no error and no crash.
8. **Hardened sign-in.** Per-address lockout that ignores spoofed headers, equalised timing against user enumeration, and a wrong vault passphrase locked out after 5 tries.
9. **A hacked service cannot take the host.** Code running with the hub's own sandbox could not write system folders, mount, change kernel settings or create user namespaces: disk work is done by a small helper that checks every request.
10. **Leak-free under load.** 28 backups, 8 of them cancelled mid-run, left no child process, no open file and no memory growth behind; 400 open event streams did not slow the admin.
11. **Safe restores.** Restores never overwrite: existing folders and databases are refused, replacing a database needs its name typed and keeps the old one.

## The attacks we ran

Run against throwaway hubs. The working system was only read, never attacked.

| Attack | What happened |
|---|---|
| On-path attacker | Agent traffic was redirected to an imposter with a certificate the machine itself trusted. The pin refused it. |
| Compromised machine | A stolen agent identity tried to delete backups. The append-only relay said no. |
| Flipped byte | A single corrupted byte in a backup was detected and the storage quarantined. |
| Replayed invitation | One enrolment token sent by six agents at the same moment enrolled exactly one. |
| Unlinked partner | Removing a partner hub made both link secrets useless at once. |
| Escape from the service | A shell with the hub's sandbox tried system folders, mounts, kernel settings and user namespaces. Every attempt was blocked. |
| Scanner sweep | nuclei (all templates) and nikto found only the documented self-signed certificate. |
| Connection and sign-in floods | These did hurt: slow connections made the hub unusable while they lasted, and a burst of parallel sign-ins crashed it. Both are open high findings (F-014, F-015). |

## Standards the tests map to

| Standard | Used for | How it is covered |
|---|---|---|
| OWASP ASVS 4.0.3 (level 2 target) | Application security controls | 12 chapters touched, 93 tests mapped |
| OWASP WSTG | Web and API test methods | 5 tests cite a WSTG id (4 categories); the rest cite ASVS or API Top 10 |
| OWASP API Security Top 10 (2023) | API risks | 7 of 10 risks have a dedicated test |
| NIST SP 800-115 | Order of work: plan, discover, attack, report | followed as the method |
| CIS Benchmark for Debian + `systemd-analyze security` + `lynis` | Host hardening | host phase, lynis index 65/100 on the throwaway hub |
| CVSS 3.1 | Scoring findings | all findings |

## Results by area

<p align="center"><img src="docs/security/assets/areas.svg" width="720" alt="Tests passed by area"></p>

| Area | Tests | Pass | Partial | Fail |
|---|---:|---:|---:|---:|
| Discovery | 6 | 6 | – | – |
| Transport security | 7 | 5 | 2 | – |
| Cryptography | 5 | 5 | – | – |
| Authentication | 8 | 7 | – | 1 |
| Sessions | 5 | 4 | – | 1 |
| Web client | 6 | 6 | – | – |
| Access control | 5 | 4 | – | 1 |
| API abuse | 9 | 6 | – | 3 |
| Agents | 10 | 7 | 3 | – |
| Hub-to-hub links | 7 | 5 | 2 | – |
| Vault & secrets | 6 | 6 | – | – |
| Data at rest | 6 | 5 | 1 | – |
| Restore safety | 4 | 2 | 1 | 1 |
| Host hardening | 8 | 7 | 1 | – |
| Supply chain | 9 | 7 | 1 | 1 |
| Outgoing calls | 4 | 3 | – | 1 |
| Logging & audit | 3 | 3 | – | – |
| Remote monitoring | 4 | 2 | – | 2 |
| Data safety | 2 | 2 | – | – |
| Resilience | 5 | 2 | 1 | 2 |

## ASVS coverage

| ASVS 4.0.3 chapter | Tests mapped | Pass | Partial | Fail |
|---|---:|---:|---:|---:|
| V2 Authentication | 17 | 16 | – | 1 |
| V3 Session management | 4 | 3 | – | 1 |
| V4 Access control | 10 | 7 | 1 | 2 |
| V5 Input validation | 11 | 6 | 2 | 3 |
| V6 Stored cryptography | 7 | 7 | – | – |
| V7 Logging & errors | 5 | 5 | – | – |
| V8 Data protection | 13 | 11 | 1 | 1 |
| V9 Communication | 9 | 5 | 2 | 2 |
| V10 Malicious code | 8 | 5 | 3 | – |
| V12 Files & resources | 6 | 2 | 1 | 3 |
| V13 API & web service | 5 | 4 | – | 1 |
| V14 Configuration | 19 | 16 | 2 | 1 |

## API Top 10 coverage

| OWASP API Top 10 (2023) | Tests mapped | Result |
|---|---:|---|
| API1 Broken object-level authorization | 5 | 4 pass, 1 partial, 0 fail |
| API2 Broken authentication | 1 | all pass |
| API3 Broken object-property authorization | 1 | all pass |
| API4 Unrestricted resource consumption | 6 | 3 pass, 1 partial, 2 fail |
| API5 Broken function-level authorization | 3 | 2 pass, 1 partial, 0 fail |
| API6 Sensitive business flows | 0 | no dedicated test |
| API7 Server-side request forgery | 3 | 0 pass, 0 partial, 3 fail |
| API8 Security misconfiguration | 3 | 2 pass, 1 partial, 0 fail |
| API9 Improper inventory management | 0 | no dedicated test |
| API10 Unsafe consumption of APIs | 0 | no dedicated test |

## What did not pass

| Test | What | Result |
|---|---|---|
| TLS-06 | Hub pins hub | PARTIAL |
| TLS-07 | Hypervisor and database logins | PARTIAL |
| AUTH-05 | Two-factor management | FAIL |
| SES-03 | Fixation | FAIL |
| AUTHZ-04 | Reads that are secrets | FAIL |
| API-02 | Injection: commands and arguments | FAIL |
| API-04 | SSRF through storage and tests | FAIL |
| API-09 | Race conditions | FAIL |
| AGT-07 | Hostile hub input to the agent | PARTIAL |
| AGT-08 | Agent on its machine | PARTIAL |
| AGT-10 | Upgrade channel | PARTIAL |
| PEER-02 | Partner link limits | PARTIAL |
| PEER-04 | Hostile linked hub | PARTIAL |
| DATA-05 | Storage credentials in use | PARTIAL |
| RST-02 | Malicious backup content | FAIL |
| RST-04 | Database and guest restore | PARTIAL |
| HOST-05 | USB attack surface | PARTIAL |
| SUP-01 | Dependencies | FAIL |
| SUP-09 | Reproducibility | PARTIAL |
| OUT-01 | Webhook and push channels | FAIL |
| MON-01 | OTLP export | FAIL |
| MON-03 | SNMP traps | FAIL |
| DOS-01 | Slow and many connections | FAIL |
| DOS-02 | Expensive unauthenticated work | FAIL |
| DOS-04 | Disk filling | PARTIAL |

| Finding | Title | Severity | Status |
|---|---|---|---|
| F-001 | rpcbind listens on all interfaces by default (pulled in by nfs-common) | Medium ~6.5 | fixed |
| F-002 | Core dumps enabled for the hub service (LimitCORE=infinity) | Low ~3.9 | fixed |
| F-003 | hub.db file mode not set to 0600 explicitly (0700 directory protects it) | Informational  | open |
| F-004 | Hub service runs as root (now without mount rights or devices; disk work in mb-diskd) | Informational (accepted)  | mitigated |
| F-005 | Partner quota bypass by chunked upload, unbounded agent log lines and sign-in audit growth | Medium ~4.9 | fixed |
| F-006 | Code inside the hub service could take over the host (modules, PID 1, remount /, raw system disk) | Medium ~6.8 | fixed |
| F-007 | Session cookie not renewed at the two-factor step | Medium 4.2 | open |
| F-008 | Viewers can read secrets carried inside URLs (webhook URL, ntfy topic, OTLP endpoint, error texts) | Medium 5.4 | open |
| F-009 | Two-factor can be turned off with the password alone; password checks not rate-limited | Medium 4.2 | open |
| F-010 | SNMP trap target can inject snmptrap options | Low 2.7 | open |
| F-011 | Outgoing calls accept internal addresses, endpoint-chosen paths and follow redirects | Medium 5.5 | open |
| F-012 | Known-vulnerable dependencies (18 RustSec advisories) and an old bundled restic | Medium 4.8 | open |
| F-013 | A restore can fill the hub's disk (sparse files, no space check) | Low 3.5 | open |
| F-014 | Slow or many connections make the hub unusable (no connection limits or timeouts) | High 7.5 | open |
| F-015 | Parallel sign-in attempts exhaust memory; the hub is OOM-killed | High 7.5 | open |
| F-016 | One two-factor code can be used several times at once (race) | Medium 4.2 | open |

Details and fixes: [`docs/security/assessment/findings/`](docs/security/assessment/findings/).
Open findings: 0 critical, 2 high, 6 medium, 2 low (listed below). Releases are signed (key fingerprint in the README). The Windows installer is not Authenticode-signed yet. The hub runs as root (to read and restore files of every owner) but without mount rights or device access.

## The licence for this version

![Security assurance licence](docs/security/assets/licence.svg)

Copy and fill [`ASSURANCE-LICENSE-TEMPLATE.md`](docs/security/assessment/ASSURANCE-LICENSE-TEMPLATE.md) for the next release.

## Reproduce or re-run

- The plan, rules of engagement and every test: [`docs/security/assessment/`](docs/security/assessment/)
- Full per-test verdicts: [`results.json`](docs/security/assessment/results.json)
- Regenerate this page, the graphics and the web report: `python3 scripts/gen-security-report.py`
