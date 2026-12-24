# MagpieBox security assessment: project plan

Status: plan, not yet run. Written 2026-11-14 at the owner's request, to be **executed by an
AI-assisted assessor** on a machine in the hub's network.

The goal is a result the product can show its users: for every security
property MagpieBox claims, a named test, how it was run, and whether it
passed. Nothing is "assumed secure": a test that could not be run is
reported as not run.

| File | What it is |
|---|---|
| `README.md` (this file) | The project: scope, method, rules, phases, deliverables, what "pass" means |
| [`RUNBOOK.md`](RUNBOOK.md) | The job list: every test with its steps, commands, pass rule and evidence |
| [`results-template.md`](results-template.md) | The result sheet and the assurance statement to fill in |
| [`scope.example.md`](scope.example.md) | Copy to `scope.local.md` (git-ignored) and fill in the real addresses |

## 1. What is assessed

Every part that holds, moves or protects backup data:

| # | Component | Where | Why it matters |
|---|---|---|---|
| C1 | Hub web UI and API (`/`, `/api/v1`, SSE) | hub, port 8443 by default | Full control of backups and restores |
| C2 | Agent port (`/agent/v1`: enrol, poll, repository relay, installer downloads) | hub, port 8444 by default | Machines authenticate here; backup data passes through |
| C3 | Agents (Linux, Windows service and MSI) | source machines | Run as root/SYSTEM, execute what the hub sends |
| C4 | Links between hubs (`/api/v1/peer/*`, pairing, shared storage, hub-backup exchange) | both hubs | One hub acts on another |
| C5 | Vault and catalog (`hub.db`, key files, auto-unlock, recovery code) | hub disk | Every repository password |
| C6 | Backup data at rest (restic repositories on USB disks and online storage, the hub's own backup, `.mbhub` files) | disks and storage | The backups themselves |
| C7 | The hub host (systemd unit, file modes, child processes, mounts) | hub OS | Containment if the service is abused |
| C8 | Delivery (install script, release tarballs, ISO, agent installers) | GitHub release, hub downloads | A tampered installer owns the machine |
| C9 | Outgoing calls (webhooks, push channels, heartbeat, storage backends, hypervisor and database logins) | hub and agents | SSRF, leaked credentials |
| C10 | The browser client (the React app, session handling, printed Recovery Kit and labels) | admin's browser | Stolen sessions, injected content |

Out of scope: restic's own cryptography and repository format (an
upstream, audited component; only its *use* is tested), third-party
storage services themselves, the owner's unrelated machines, and anything
on the internet that is not the owner's.

## 2. Standards the tests map to

Each test in the runbook names the control it checks.

- **OWASP ASVS 4.0.3, level 2** (the bar for an application that handles
  sensitive data): V2 authentication, V3 sessions, V4 access control, V5
  validation, V6 cryptography, V7 logging, V8 data protection, V9
  communication, V10 malicious code, V12 files, V13 API, V14 configuration.
- **OWASP Web Security Testing Guide** (WSTG) for the web and API methods.
- **OWASP API Security Top 10 (2023)**.
- **NIST SP 800-115** for the order of work (plan, discover, attack, report).
- **CIS Benchmark for Debian Linux** (the parts that apply to one service)
  and systemd's own `systemd-analyze security` for the host.
- **CVSS 3.1** for scoring findings.

## 3. Authorization and rules of engagement

The owner's instruction (2026-11-14): the assessing agent "has full
permission to run anything needed (even a Kali linux) to test every
dimension of security".

That covers, without asking again:

- creating, starting and deleting **assessment machines** (a Kali VM or
  container, throwaway hubs and agents) on the lab host named in
  `scope.local.md`;
- installing and running any security tool on those machines;
- scanning, fuzzing, intercepting and attacking **the targets listed in
  `scope.local.md`**, including with valid credentials, as root on the
  backup server, and reading the backup service's files and backed-up
  files there;
- brute-force, man-in-the-middle and denial-of-service tests **against
  throwaway hubs made for the assessment**.

The limits below are part of the same instruction's intent (testing the
product, not harming the owner) and are not negotiable:

1. **Only targets in `scope.local.md`.** Nothing else on the network, and
   nothing on the internet that is not the owner's. A public address of
   the hub may be tested at application level only, at a gentle rate; never
   the infrastructure of the company that carries it (tunnel, CDN, DNS).
2. **Destructive, lock-out and flooding tests run only on throwaway
   hubs** (section 5), never on the owner's working hub or its storage.
3. **Protected disks**: the serial numbers listed as protected in
   `scope.local.md` are never formatted, written or tested.
4. **Secrets**: never print, commit or copy off their machine any real
   password, token, private key, recovery code or vault content. Evidence
   shows that a secret *was reachable* (path, length, first 4 characters at
   most, a hash), never the secret. Use `<REDACTED:what>`.
5. **Leave it as found**: record every change made to a target and undo
   it (test users disabled, test channels removed, rules removed, machines
   stopped). The working hub must be healthy at the end
   (`/healthz` ok, vault unlocked, no leftover child process).
6. **Do not fix during the assessment.** A failed test is a finding with
   evidence. Fixes come afterwards, as normal commits with tests, then the
   failed tests are run again.
7. **Stop and report at once** if real backup data is damaged, a secret
   is exposed outside its machine, or a critical finding is exploitable
   from outside the local network.

## 4. Method

White-box and authenticated: the assessor has the source code, a shell
on the hub, admin credentials, and a place on the same network. Tests are
run from four positions, and each test says which:

| Position | Has | Stands for |
|---|---|---|
| P0 outsider | network access only | anyone on the LAN, or the internet if the hub is published |
| P1 low user | a *viewer* account, then an *operator* account | a curious or compromised colleague |
| P2 machine | an enrolled agent's credentials, or a linked hub's | a compromised source machine or partner hub |
| P3 host | a shell on the hub as an unprivileged user, then read access to the disks | malware on the hub, a stolen disk or storage account |

Tools are suggestions, results matter. Where a scanner reports
something, confirm it by hand before calling it a finding.

## 5. Environment

Build it first (runbook phase 0):

- **ATTACK**: a Kali Linux VM or container on the lab host, on the hub's
  network. All scanning and interception runs from here.
- **HUB-T**: a throwaway hub installed from the release under test with
  the install script, with its own storage folder, one USB disk if the lab
  has an erasable one (otherwise an emulated USB disk), a viewer, an
  operator and an admin with two-factor on.
- **AGENT-L** and **AGENT-W**: a Linux and a Windows machine enrolled to
  HUB-T.
- **HUB-T2**: a second throwaway hub linked to HUB-T, once as *partner*
  and once as *same organisation*.
- **HUB-P**: the owner's working hub and its backup server. Read-only
  inspection, configuration review and non-destructive tests only.

The release under test is identified by commit and by the SHA-256 of its
tarball; both go on the result sheet. Results apply to that build only.

## 6. Phases and effort

| Phase | Content | Runbook | Rough effort |
|---|---|---|---|
| 0 | Set up the environment, record versions | SETUP | 1 session |
| 1 | Discovery: ports, services, endpoints, documentation against reality | REC | short |
| 2 | Transport and cryptography | TLS, CRY | 1 session |
| 3 | Authentication, sessions, browser client | AUTH, SES, WEB | 1–2 sessions |
| 4 | Access control and the API | AUTHZ, API | 1–2 sessions |
| 5 | Agents and their channel | AGT | 1–2 sessions |
| 6 | Links between hubs | PEER | 1 session |
| 7 | Secrets and data at rest, restore safety | VAULT, DATA, RST | 1–2 sessions |
| 8 | Host hardening and child processes | HOST | 1 session |
| 9 | Delivery and supply chain | SUP | 1 session |
| 10 | Outgoing calls, logging, notifications | OUT, LOG | 1 session |
| 11 | Destructive-action safety and availability | SAFE, DOS | 1 session |
| 12 | Report, assurance statement, clean-up | REPORT | 1 session |

Phases 2 to 11 are independent after phase 0 and can be run in any order
or in parallel sessions. One session should take one phase, write its
results, and stop: a smaller model keeps quality by working one test at a
time from the runbook, not by holding the whole plan in mind.

## 7. Verdicts

Every test ends with exactly one of:

| Verdict | Meaning |
|---|---|
| **PASS** | Every pass rule of the test held, with evidence saved |
| **FAIL** | A pass rule did not hold. A finding is written (section 8) |
| **PARTIAL** | Some rules held; the rest are listed as failed or not run |
| **NOT RUN** | Could not be run; the reason and what is needed are stated |
| **N/A** | Does not apply to this build or setup; the reason is stated |

Rules for the assessor: no PASS without saved evidence; no PASS from
reading code alone when the runbook asks for a live test (say PARTIAL and
"code read only"); a surprising PASS on a critical test is run a second
way before it is recorded.

## 8. Findings

One file per finding in `findings/` (`F-001-short-name.md`): title, test
id, component, position needed (P0–P3), steps to reproduce on HUB-T,
evidence, impact in plain words, CVSS 3.1 vector and score, suggested
fix. Severity: critical ≥ 9.0, high ≥ 7.0, medium ≥ 4.0, low < 4.0,
plus *informational*.

## 9. What "guarantee" means

The outcome for users is the **assurance statement** in the result sheet:
the build tested, the date, the standard, how many tests passed, every
test that did not, and the accepted risks. It is honest about its limits:
it states what was tested on which build, not that the product cannot be
broken.

Release rule proposed to the owner: no open critical or high finding; every
medium finding fixed or accepted in writing; every NOT RUN on a critical
test explained. The statement is published with the release
(`docs/security/assurance-<version>.md`) and repeated for each minor
version, with the automated part (runbook tests marked *auto*) in CI.

## 10. Deliverables

1. `results.md`: the filled result sheet (every test id, verdict, date, evidence path).
2. `findings/`: one file per finding.
3. `evidence/`: command output and captures, secrets redacted (git-ignored if it holds addresses of the owner's network; a cleaned copy may be committed).
4. `docs/security/assurance-<version>.md`: the statement for users.
5. A list of tests worth automating in CI, with a sketch of each.
6. A clean-up record: every machine, account and rule created, and that it is gone.
