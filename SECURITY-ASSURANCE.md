# Security assurance results — MagpieBox 1.2.2

![security assessment](docs/security/assets/badge.svg)

**119 of 119 security tests passed** (100%). None failed and none is partial on 1.2.2.
No open critical, high, medium or low finding; 1 informational item open (see the findings table). Assessed 2026-12-25.

<p align="center"><img src="docs/security/assets/score-ring.svg" width="260" alt="119 of 119 tests passed"></p>

> **What this is.** An AI-assisted self-assessment run against throwaway hubs, agents and a linked second site, with read-only access to the working system. It is evidence mapped to the standards below. It is **not** an independent third-party audit or a certification, and it applies to version 1.2.2 only. A one-page web version for printing or a website is in `docs/security/assurance/index.html` (download it and open it in a browser).

## How this round was run

31 tests were run again by hand on 1.2.2 (or its release build), 19 more were repeated by script on the published 1.2.2, and 69 stand from the full 1.2.0 assessment: they passed there, and the changes since were reviewed for each of them.

Failed during this round and fixed before the release:

| Test | What | What happened |
|---|---|---|
| PEER-02 | Partner link limits | Failed on 1.2.1: parallel uploads passed the partner quota check together (F-017; 18 of 20). Fixed in 1.2.2, verified live. |
| PEER-04 | Hostile linked hub | Failed on 1.2.1: a hostile partner's inventory stalled the hub for 15 minutes and could name another site (F-019). Fixed in 1.2.2, verified live. |
| RST-02 | Malicious backup content | Failed on 1.2.1: a restore could still fill the disk (F-013 reopened) and a setuid file failed the whole restore (F-018). Fixed in 1.2.2, verified live on the published build. |
| HOST-05 | USB attack surface | Failed on 1.2.1: symlinks planted on a USB disk or an NFS share moved backups onto the hub (F-020). Fixed in 1.2.2, verified live on the published build. |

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
11. **Safe restores.** Restores never overwrite: existing folders and databases are refused, replacing a database needs its name typed and keeps the old one, and a restore that would not fit is refused before it writes anything.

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
| Connection and sign-in floods | Hundreds of slow connections and 300 sign-ins at the same moment: the web UI and agent port kept answering in a tenth of a second and memory stayed bounded (fixed in 1.2.1: F-014, F-015). |
| Hostile partner hub | A fake partner holding the real link key answered with 200,000 storages, huge names and another site's id. Before 1.2.2 it stalled the hub; now it is refused in under 3 seconds (F-019). |
| Tampered disk, hostile file server | Symlinks planted on a registered USB disk and on an NFS share tried to steer backups onto the hub itself. Before 1.2.2 they worked; now every disk and share is mounted so no link is followed (F-020). |
| Cloned and look-alike disks | Crafted partition tables, HTML and escape codes in labels, a copy under another serial and two disks with one identity: never mounted for writing, shown as text, flagged or quarantined. |

## Standards the tests map to

| Standard | Used for | How it is covered |
|---|---|---|
| OWASP ASVS 4.0.3 (level 2 target) | Application security controls | 12 chapters touched, 93 tests mapped |
| OWASP WSTG | Web and API test methods | 5 tests cite a WSTG id (4 categories); the rest cite ASVS or API Top 10 |
| OWASP API Security Top 10 (2023) | API risks | 7 of 10 risks have a dedicated test |
| NIST SP 800-115 | Order of work: plan, discover, attack, report | followed as the method |
| CIS Benchmark for Debian + `systemd-analyze security` + `lynis` | Host hardening | host phase, lynis index 65/100 on the 1.2.0 throwaway hub |
| CVSS 3.1 | Scoring findings | all findings |

## Results by area

<p align="center"><img src="docs/security/assets/areas.svg" width="720" alt="Tests passed by area"></p>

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
| Supply chain | 9 | 9 | – | – |
| Outgoing calls | 4 | 4 | – | – |
| Logging & audit | 3 | 3 | – | – |
| Remote monitoring | 4 | 4 | – | – |
| Data safety | 2 | 2 | – | – |
| Resilience | 5 | 5 | – | – |

## ASVS coverage

| ASVS 4.0.3 chapter | Tests mapped | Pass | Partial | Fail |
|---|---:|---:|---:|---:|
| V2 Authentication | 17 | 17 | – | – |
| V3 Session management | 4 | 4 | – | – |
| V4 Access control | 10 | 10 | – | – |
| V5 Input validation | 11 | 11 | – | – |
| V6 Stored cryptography | 7 | 7 | – | – |
| V7 Logging & errors | 5 | 5 | – | – |
| V8 Data protection | 13 | 13 | – | – |
| V9 Communication | 9 | 9 | – | – |
| V10 Malicious code | 8 | 8 | – | – |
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
| API7 Server-side request forgery | 3 | all pass |
| API8 Security misconfiguration | 3 | all pass |
| API9 Improper inventory management | 0 | no dedicated test |
| API10 Unsafe consumption of APIs | 0 | no dedicated test |

## What did not pass

| Test | What | Result |
|---|---|---|
| — | None: every test passes on 1.2.2 | — |

| Finding | Title | Severity | Status |
|---|---|---|---|
| F-001 | rpcbind listens on all interfaces by default (pulled in by nfs-common) | Medium ~6.5 | fixed |
| F-002 | Core dumps enabled for the hub service (LimitCORE=infinity) | Low ~3.9 | fixed |
| F-003 | hub.db file mode not set to 0600 explicitly (0700 directory protects it) | Informational  | open in 1.2.2 (0600 on installed hubs through the unit's umask); fixed in 1.2.3 |
| F-004 | Hub service runs as root (now without mount rights or devices; disk work in mb-diskd) | Informational (accepted)  | mitigated |
| F-005 | Partner quota bypass by chunked upload, unbounded agent log lines and sign-in audit growth | Medium ~4.9 | fixed |
| F-006 | Code inside the hub service could take over the host (modules, PID 1, remount /, raw system disk) | Medium ~6.8 | fixed |
| F-007 | Session cookie not renewed at the two-factor step | Medium 4.2 | fixed in 1.2.1 |
| F-008 | Viewers can read secrets carried inside URLs (webhook URL, ntfy topic, OTLP endpoint, error texts) | Medium 5.4 | fixed in 1.2.1 |
| F-009 | Two-factor can be turned off with the password alone; password checks not rate-limited | Medium 4.2 | fixed in 1.2.1 |
| F-010 | SNMP trap target can inject snmptrap options | Low 2.7 | fixed in 1.2.1 |
| F-011 | Outgoing calls accept internal addresses, endpoint-chosen paths and follow redirects | Medium 5.5 | fixed in 1.2.1 |
| F-012 | Known-vulnerable dependencies (18 RustSec advisories) and an old bundled restic | Medium 4.8 | fixed in 1.2.1 |
| F-013 | A restore can fill the hub's disk (sparse files, no space check) | Low 3.5 | fixed in 1.2.2 (reopened in 1.2.1) |
| F-014 | Slow or many connections make the hub unusable (no connection limits or timeouts) | High 7.5 | fixed in 1.2.1 |
| F-015 | Parallel sign-in attempts exhaust memory; the hub is OOM-killed | High 7.5 | fixed in 1.2.1 |
| F-016 | One two-factor code can be used several times at once (race) | Medium 4.2 | fixed in 1.2.1 |
| F-017 | Parallel uploads from a linked hub could pass its shared-storage quota | Medium 6.5 | fixed in 1.2.2 |
| F-018 | A restore with a setuid file the target refuses was reported as failed | Low 3.5 | fixed in 1.2.2 |
| F-019 | A linked hub could stall this hub with its inventory, or name another site | Medium 5.5 | fixed in 1.2.2 |
| F-020 | Symlinks on a USB disk or NFS share could move backups off it, onto the hub | Medium 5.0 | fixed in 1.2.2 |

Details and fixes: [`docs/security/assessment/findings/`](docs/security/assessment/findings/).
No open critical, high, medium or low finding; 1 informational item open (see the findings table). Releases are signed (key fingerprint in the README). The Windows installer is not Authenticode-signed yet. The hub runs as root (to read and restore files of every owner) but without mount rights or device access.

## The licence for this version

![Security assurance licence](docs/security/assets/licence.svg)

Copy and fill [`ASSURANCE-LICENSE-TEMPLATE.md`](docs/security/assessment/ASSURANCE-LICENSE-TEMPLATE.md) for the next release.

## Reproduce or re-run

- The plan, rules of engagement and every test: [`docs/security/assessment/`](docs/security/assessment/)
- Full per-test verdicts: [`results.json`](docs/security/assessment/results.json)
- Regenerate this page, the graphics and the web report: `python3 scripts/gen-security-report.py`
