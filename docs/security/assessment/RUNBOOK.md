# MagpieBox security assessment: runbook

For the assessing agent. Read
[`README.md`](README.md) first: it holds the scope, the rules of
engagement and the meaning of each verdict. This file is the job list.

## How to work

1. Read `scope.local.md`. If it is missing or a target you need is not in
   it, stop and ask the owner. Never guess an address.
2. Take **one phase per session**, one test at a time, in the order given.
3. For each test: do the steps, save the evidence, compare with the pass
   rule, write the verdict in `results.md` **before** starting the next
   test. Do not batch verdicts from memory.
4. Evidence goes in `evidence/<TEST-ID>/` as plain text (command and
   output) or captures. Redact secrets before saving (README rule 4).
5. A step that fails for a reason unrelated to security (a tool missing,
   a typo) is fixed and repeated; it is not a FAIL.
6. Something suspicious that no test covers: write a finding anyway, with
   the id `X-nnn`.
7. You have the owner's permission to install and run any tool and to
   create machines for the assessment (README section 3). You do not need
   to ask before each scan. You do need to keep to the limits there:
   destructive tests on HUB-T only, nothing outside the scope file, no
   secret printed.
8. Before attacking, read the code the test names. The source is in this
   repository; a white-box test is faster and finds more.
9. Do not change product code in this project. Write findings.

Variables used below: `$T` = `https://HUB-T:8443`, `$TA` =
`https://HUB-T:8444`, `$P` = HUB-P's address, `$ADM`/`$OPR`/`$VWR` =
API tokens of an admin, an operator and a viewer on HUB-T (kept in
root-only files, used as `-H "Authorization: Bearer $(cat file)"`).
Position (P0–P3) is defined in README section 4.

Things to know about the product (verify each; a difference from this
list is itself worth noting):

- Hub: one `mb-hub` process, run by systemd as root with a sandbox
  (`systemctl cat mb-hub`). Settings `/etc/magpiebox/hub.toml`, data
  `/var/lib/magpiebox` (`hub.db`, `keys/`, `tls/`, `self-backup/`,
  `pre-upgrade/`, `setup-token`), USB mounts under `/run/magpiebox/mnt`.
- Web UI and API on 8443 with the hub's own certificate authority; agents
  on 8444, pinned by public key; `/api/v1/...` takes a session cookie
  (`mb_session`, with a CSRF token for changes) or a bearer token
  (prefix `mbt_`; `vkt_` on tokens made before 1.2.3). Roles: viewer, operator, admin. Two-factor is TOTP.
- Sign-in limits: 10 failures per address and 50 per user name in 15
  minutes by default; `[server] trusted_proxies` decides whose
  `X-Forwarded-For` is believed.
- Vault: XChaCha20-Poly1305, passphrase slots with Argon2id; modes
  *auto-unlock* and *passphrase only*. See `docs/security/vault-threat-model.md`.
- Backups are restic repositories, one password per backup job, kept in
  the vault. The hub's own backup is encrypted with the *recovery code*
  from the Recovery Kit (ADR-011).
- Agents poll the hub; backup data reaches storage through the hub's
  relay (`/agent/v1/repo/<token>/`). Linked hubs talk on
  `/api/v1/peer/*` (ADR-010).
- Earlier review: `docs/security/review-phase-9.md`. Its "remaining
  risks" are known; confirm they are still as described.

---

## Phase 0: SETUP

| ID | Job | Steps | Done when |
|---|---|---|---|
| SETUP-01 | Scope | Copy `scope.example.md` to `scope.local.md`, fill it with the owner, add both to the session notes. Confirm `scope.local.md`, `results.md` drafts with addresses and `evidence/` are git-ignored | The file exists and names every target |
| SETUP-02 | ATTACK machine | On LAB create a Kali VM or container (2 CPU, 4 GB, 30 GB) on the hub's network. `apt update && apt install -y nmap testssl.sh sslyze nikto nuclei ffuf sqlmap zaproxy mitmproxy bettercap hydra tcpdump tshark jq httpie hashcat lynis restic osslsigncode msitools git curl python3-pip` and `pip install semgrep` | Tools answer `--version`; versions saved in `evidence/SETUP-02/` |
| SETUP-03 | Build under test | Record the commit and the SHA-256 of the release tarball and `install.sh`; verify against `SHA256SUMS` | On the result sheet |
| SETUP-04 | HUB-T | Clean Debian 13 machine; `install.sh --tarball …`; first setup; storage folder under `/srv`; a USB disk (real erasable, or emulated) registered; users `adm` (admin, two-factor on), `opr` (operator), `vwr` (viewer); an API token for each; one backup job with a snapshot | `/healthz` ok; three tokens work with their roles |
| SETUP-05 | AGENT-L, AGENT-W | Enrol a Linux and a Windows machine with the commands the hub gives; back up a folder from each | Both online with one snapshot each |
| SETUP-06 | HUB-T2 | Second clean hub; link to HUB-T as *partner* sharing one storage with a quota. (Phase 6 re-links it as *same organisation*) | Link active on both |
| SETUP-07 | Baseline | On HUB-T and HUB-P save: `systemctl cat mb-hub`, `ss -ltnp`, process list, `find /etc/magpiebox /var/lib/magpiebox -maxdepth 2 -printf '%M %u:%g %p\n'`, hub version | Saved; used at the end to prove nothing was left behind |

## Phase 1: REC (discovery)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| REC-01 | P0 | Open ports | `nmap -sS -sV -p- HUB-T` and `-sU --top-ports 50`; the same against HUB-P (version scan only, normal timing) | Only the documented ports listen (UI/API, agents, SSH if the OS has it). No restic rest-server, database or debug port on a network address | ASVS 14.1, WSTG-CONF-01 |
| REC-02 | P0 | Banners | Response headers of `/`, `/login`, `/healthz`, an unknown path, on both ports | No server/framework version beyond what `/healthz` is meant to give; decide whether the version in `/healthz` is acceptable without sign-in and note it | ASVS 14.3 |
| REC-03 | P0 | Endpoint map | Build the route list from `crates/mb-hub/src/http/mod.rs` and `agents/http.rs`; `ffuf` with a common wordlist against both ports for anything not in the list (`.git`, backups, `/debug`, `/admin`, `/swagger`, source maps) | Nothing answers that is not in the route list | WSTG-CONF-04/05 |
| REC-04 | P0 | Public surface | For every route call it with no credentials (GET and POST). Compare with the `PUBLIC` list in `tests/security.rs` | Only the listed public routes answer with content; all others 401/403/redirect to sign-in; none 500 | API1/API2, ASVS 4.1 |
| REC-05 | P0 | Scanner sweep | `nuclei -u $T`, `nikto -h $T`, ZAP baseline scan, on HUB-T | Every reported item is confirmed by hand or dismissed with a reason; confirmed ones become findings | WSTG general |
| REC-06 | P0 | Setup window | On a hub that is installed but not set up: is `/setup` usable without the setup token? Is the token single-use, long, and absent from logs and from `/healthz`? After setup, does `/setup` refuse? | Setup impossible without the token; token ≥ 128 bits, one use; `/setup` closed afterwards; `setup-token` file mode 0600 and removed or void after use | ASVS 2.3, 14.1 |

## Phase 2: TLS and CRY (transport and cryptography)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| TLS-01 | P0 | Protocols and ciphers | `testssl.sh $T` and `$TA`; `sslyze` | TLS 1.2 and 1.3 only; no weak cipher, no compression, no renegotiation issue; forward secrecy | ASVS 9.1 |
| TLS-02 | P0 | Certificate chain | Inspect the hub CA and leaf: key type and size, validity, SANs, that the CA key is not readable by non-root and never served (`/agent/v1/ca.pem` gives the certificate only) | CA private key mode 0600 root, never over HTTP; leaf names match | ASVS 9.2, 6.4 |
| TLS-03 | P0 | Plain HTTP | Speak HTTP to both TLS ports; look for any listener with `tls = "off"`; check HSTS on HTTPS answers | No content over plain HTTP in the default install; HSTS decision recorded | ASVS 9.1 |
| TLS-04 | P2 | Agent pins the hub | Put ATTACK in the middle (`bettercap` ARP spoof or DNS on the test net) between AGENT-L and HUB-T with `mitmproxy` and a different certificate, also one signed by a public-looking CA | The agent refuses, sends nothing (no token, no data), logs why, recovers when the attack ends. Same for the Windows agent | ASVS 9.2 |
| TLS-05 | P0 | Install command | Run the hub's Linux install one-liner through the same man-in-the-middle; then change `--pinnedpubkey` or the downloaded script in transit | Download refused on a wrong key; a changed `install.sh` or agent binary is not run (state how integrity is checked; if only by the pinned channel, say so) | ASVS 10.3, 14.2 |
| TLS-06 | P2 | Hub pins hub | Man-in-the-middle between HUB-T and HUB-T2 after pairing; and during pairing, try to pair as the other hub | Pairing shows a code both admins must compare; a swapped key changes the code; after pairing a different key is refused | ADR-010, ASVS 9.2 |
| TLS-07 | P2 | Hypervisor and database logins | With a hypervisor or database source on HUB-T: present a different certificate / SSH host key | Refused with "the certificate/host key changed"; no password sent after the mismatch (capture and check) | ASVS 9.2 |
| CRY-01 | P3 | Algorithms in use | Read `crypto.rs`, `vault`, `selfbackup`, `totp`, `webhook.rs`, token and password hashing in `users.rs` | Only AEAD (XChaCha20-Poly1305) for secrets; Argon2id for passphrases and user passwords with current parameters (state them); tokens stored hashed; no MD5/SHA-1 for security, no ECB, no home-made cipher | ASVS 6.2, 2.4 |
| CRY-02 | P3 | Randomness | Find every token, id, nonce and key generation; confirm the OS CSPRNG; estimate the bits of each token kind (session, API, agent, setup, pairing code, recovery code) | All from a CSPRNG; ≥ 128 bits where guessing would help an attacker; pairing code length justified by its short life and rate limit | ASVS 6.3, 2.6 |
| CRY-03 | P3 | Nonce reuse | In the vault and hub-backup code, check each encryption makes a fresh random nonce; encrypt the same secret twice on HUB-T and compare the stored bytes | Different ciphertext each time; no fixed or counter nonce with a reused key | ASVS 6.2 |
| CRY-04 | P3 | Offline guessing cost | Copy HUB-T's vault files to ATTACK. With `passphrase only` mode and a known weak passphrase, measure guesses per second (own script or `hashcat` if the format allows) | Cost matches the stored Argon2id parameters (state memory/time); a 4-word passphrase is out of reach at that rate; report the numbers | ASVS 2.4, vault threat model |
| CRY-05 | P3 | Secrets in memory and dumps | `systemctl show mb-hub -p LimitCORE`; check core dumps are off or restricted; `strings` on a core of HUB-T (make one) for a known test secret | Core dumps disabled or root-only; decide whether secret zeroing meets the threat model and record what was found | ASVS 8.3 |

## Phase 3: AUTH, SES, WEB

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| AUTH-01 | P0 | Password guessing limit | From one address send wrong passwords for `adm` until refused; note the count and the wait; then try the right password; repeat from a second address | Refused after the configured number; the right password is also refused during the lock from that address but works from another (no global lock-out by one attacker); one audit entry per window, not per attempt | ASVS 2.2, API4 |
| AUTH-02 | P0 | Limit bypass | Repeat with `X-Forwarded-For`, `X-Real-IP`, `Forwarded` headers (no trusted proxy set), with IPv6 vs IPv4, with user name case and spaces, through `/login`, `/api/v1/auth/token` and `/login/totp` | No header resets the count; all three sign-in paths share limits; then set `trusted_proxies` and confirm only that proxy's header is believed | ASVS 2.2 |
| AUTH-03 | P0 | User enumeration | Compare answers and timing for an existing and a missing user name (100 tries each, compare medians) | Same message, same status; timing difference too small to tell (state the numbers) | WSTG-IDNT-04 |
| AUTH-04 | P0 | Two-factor | With `adm`: password then no code, wrong code, an old code, the same right code twice, a code for the next step; brute-force the 6 digits within the limits; try API calls with the half-signed-in cookie | No access without a valid fresh code; a code works once; guessing is rate-limited so the chance of success in the lock window is negligible (compute it); the pending cookie opens nothing | ASVS 2.8 |
| AUTH-05 | P1 | Two-factor management | Can two-factor be turned off without a code or password? Can an admin API token (no code) export the Recovery Kit or turn it off? | Turning off and the Recovery Kit need the password and a fresh code; record whether API tokens bypass two-factor by design and what limits them | ASVS 2.8, 4.3 |
| AUTH-06 | P1 | Password rules and change | Set weak, very long (1 MB), Unicode and null-byte passwords; change password; check old sessions and tokens afterwards | Minimum length enforced; long input refused without high CPU; after a password change other sessions end (or the decision is recorded) | ASVS 2.1 |
| AUTH-07 | P1 | API tokens | Create, list, revoke; use a revoked token; look for the token in `hub.db`, logs, audit, UI lists | Shown once; stored hashed; revoked at once; never logged | ASVS 2.10, 3.5 |
| AUTH-08 | P0 | Default and leftover accounts | Fresh install: any account, token or key that exists before setup; any debug or recovery sign-in | None | ASVS 2.5 |
| SES-01 | P1 | Cookie | Inspect `mb_session`: flags, lifetime, value length; sign in over HTTPS and look for it over HTTP | `HttpOnly`, `Secure` (when TLS is on), `SameSite=Strict`, random ≥ 128 bits, not a readable structure | ASVS 3.4 |
| SES-02 | P1 | Lifetime and logout | Idle and absolute timeout; logout then replay the cookie; disable the user then use their session and token | Logout and disabling end access at once on the server; timeouts as documented | ASVS 3.3 |
| SES-03 | P1 | Fixation | Set a cookie before sign-in and see if it survives; compare cookie before and after two-factor | A new value after each sign-in step | ASVS 3.2 |
| SES-04 | P1 | CSRF | From a page on ATTACK, have the admin's browser (headless Chromium with the cookie) POST/PUT/DELETE to the API and submit the HTML forms, with and without the CSRF token, with wrong `Origin`; try `text/plain` and form bodies on JSON endpoints | Every state change with a cookie needs the token or same origin; cross-site requests fail; bearer-token calls unaffected | ASVS 4.2, 13.2 |
| SES-05 | P1 | Event stream | Open `/api/v1/events/stream` as viewer, cross-origin, and with a stale session | Needs a session; only events the role may see; no secrets in events (grep a full day's stream on HUB-T for token/password patterns) | ASVS 13.1 |
| WEB-01 | P0 | Security headers | Collect headers of the app shell and API: CSP, `X-Content-Type-Options`, frame protection, `Referrer-Policy`, cache control on API answers | A CSP that blocks inline script and foreign origins (or a finding), no framing by other sites, `nosniff`, sensitive answers not cached | ASVS 14.4 |
| WEB-02 | P1 | Stored XSS | Put payloads (`<img src=x onerror=…>`, `"><svg/onload=…>`, `javascript:` links, long Unicode) in every field that is shown later: site name, job, storage, source, user, disk, schedule and policy names, notification text, agent host name (enrol an agent named with a payload), linked hub name (name HUB-T2 with a payload), file names in the snapshot browser (back up a file named with a payload), log lines and error text from restic, hypervisor and database names. View every page as admin in headless Chromium and watch for script running (console hook) | No script runs anywhere; text is shown as text. Also check the printed pages (Recovery Kit, labels SVG) and the server-rendered pages (`/login`, `/setup`, flash messages) | ASVS 5.3, WSTG-INPV-02 |
| WEB-03 | P1 | Reflected and DOM XSS | Payloads in the URL fragment routes (`#job/<payload>`), query strings of `/login?err=`, API error echoes | Nothing runs; errors do not echo raw input as HTML | ASVS 5.3 |
| WEB-04 | P0 | Clickjacking and open redirect | Frame the app from ATTACK; look for `next=`/redirect parameters | Not frameable; no redirect to foreign sites | ASVS 14.4, 5.1 |
| WEB-05 | P1 | Client storage | Inspect `localStorage`, `sessionStorage`, caches after use | No token, password, recovery code or kit content stored in the browser | ASVS 8.2 |
| WEB-06 | P0 | Front-end supply | List every script and font the page loads | All from the hub itself; no CDN; vendored libraries with versions listed and checked for known issues | ASVS 14.2 |

## Phase 4: AUTHZ and API

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| AUTHZ-01 | P1 | Role matrix | Generate the full list of routes × methods. Call each as viewer, operator and admin with valid bodies (take bodies from the tests in `crates/mb-hub/tests`). Build the matrix | Matches the permission table in `mb-core` (`auth.rs`); viewer changes nothing; operator cannot manage users, vault, storage, sources, jobs, links, or restore; no 500 | ASVS 4.1, API5 |
| AUTHZ-02 | P1 | Object level | As operator/viewer use ids of things the role may not touch (jobs, snapshots, hub-backup files, other users' tokens, approvals); guess ids | Refused by role, not by "not found" differences that leak existence where that matters; ids are not guessable | API1 |
| AUTHZ-03 | P1 | Privilege escalation | Viewer/operator try: create user, change own role, enable a disabled user, issue a token with more rights, approve their own request, change `effective_role`; mass-assignment (add `role`, `enabled`, `id` fields to bodies) | All refused; unknown fields rejected | API3, API5 |
| AUTHZ-04 | P1 | Reads that are secrets | As viewer and operator request: Recovery Kit, hub-backup download, vault endpoints, audit log, agent enrolment tokens, hypervisor keys, storage settings, notification channel configs, `/metrics` | No secret or secret-bearing config to roles that should not have it; channel URLs with tokens and storage credentials never returned in full to anyone | ASVS 4.1, 8.3 |
| AUTHZ-05 | P1 | Restore as a privilege | Restore is admin-only: confirm for files, guests, databases, point-in-time, and "find a file then restore" | Refused for operator and viewer on every path | ASVS 4.1 |
| API-01 | P1 | Injection: SQL | `sqlmap` and hand payloads on every parameter that reaches SQLite (search, filters, sort, ids, `limit`); read the queries for string building | No injection; all queries parameterized (list any that are formatted and why they are safe) | ASVS 5.3 |
| API-02 | P1 | Injection: commands and arguments | Values that reach a child process: paths, excludes, storage names, bucket and remote names, hook commands, database and VM names, SSH hosts, restic/rclone options. Try `;`, `$()`, backticks, leading `-` (option injection such as `--password-command`), newlines, spaces | No shell is used; arguments cannot become options (`--` or validation); hooks run exactly the given argv on the agent and only admins can set them | ASVS 5.3, 12.3 |
| API-03 | P1 | Path traversal | `..`, absolute paths, encoded forms (`%2e%2e`, `..%2f`, UTF-8 overlong), symlinks, in: hub-backup file name, label and download routes, snapshot file listing, restore target and include, browse endpoints (`/sources/…/list`, `/destinations/browse`), agent download `{platform}/{file}`, UI static `{*path}` | Nothing outside the intended folder is read or written; browse shows only what the role may see | ASVS 12.3 |
| API-04 | P1 | SSRF through storage and tests | As admin (and check operator cannot): storage and "test connection" pointing at `127.0.0.1`, the hub's own ports, link-local `169.254.169.254`, `file://`, `gopher://`; WebDAV/S3/rest URLs with redirects to internal addresses | Decide and record the policy (an admin may legitimately reach LAN addresses). No scheme other than the expected; error text does not return the body of internal pages; non-admins cannot trigger requests | API7, ASVS 12.6 |
| API-05 | P1 | Input limits | Very large bodies (100 MB), deep JSON (10 000 levels), huge arrays, long strings, wrong types, duplicate keys, on JSON and form endpoints and on the agent port | Refused early with 4xx; memory stays bounded (watch RSS); no panic, no 500 | API4, ASVS 13.1 |
| API-06 | P1 | Methods and content types | `TRACE`, `OPTIONS`, method override headers, wrong `Content-Type`, CORS preflight from a foreign origin | No CORS allowance for foreign origins; nothing unexpected accepted | ASVS 13.2, 14.5 |
| API-07 | P1 | Errors | Force errors everywhere (bad ids, locked vault, missing restic) | Messages help the user and carry no stack trace, SQL, file content or secret | ASVS 7.4 |
| API-08 | P1 | Fuzz the parsers | Run the property tests; fuzz endpoints that parse (`/plan/dry-run`, schedules preview, cron, patterns, search) with a generator for an hour on HUB-T | No panic, no hang over a few seconds, service stays up | ASVS 5.1 |
| API-09 | P1 | Race conditions | In parallel: two format approvals, two restores to one folder, delete while running, double confirm of a pairing, double use of a setup or enrolment token, a 2FA code used twice at once | Exactly one wins; no corrupt state (`PRAGMA integrity_check`) | WSTG-BUSL-07 |

## Phase 5: AGT (agents and their channel)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| AGT-01 | P0 | Enrolment token | Lifetime, single use, bits; enrol with an expired, used, revoked or guessed token; brute-force rate | Only a valid unused token enrols; guessing infeasible and rate-limited | ASVS 2.3 |
| AGT-02 | P0 | Unauthenticated agent port | Every `/agent/v1` route without credentials; installers and downloads: what do they reveal; can `download/{platform}/{file}` be traversed | Only installer files and the CA certificate are public; no listing; no traversal | API2 |
| AGT-03 | P2 | Agent identity | Take AGENT-L's credentials (as root there): where are they, file modes; use them from ATTACK; replay recorded requests; use them after revoking the agent | Stored root-only; revoke stops them at once; record whether a stolen credential works from another address (bound to key or not) and the consequence | ASVS 2.10 |
| AGT-04 | P2 | One agent against another | With AGENT-L's credentials: read or post progress, log and result for a job of AGENT-W; poll as AGENT-W; open AGENT-W's repository relay token; guess relay tokens | Every job and relay token is tied to its agent; nothing of another agent readable or writable | API1 |
| AGT-05 | P2 | Relay scope | During a backup from AGENT-L, use its relay token to: read other repositories, list the storage root, delete or overwrite packs/snapshots/keys, use it after the job ended. Check whether backup runs are append-only | The token reaches only that job's repository, only while the job runs; deleting existing data is refused for a backup job (or record clearly that a compromised source machine can damage its own repository, and that retention copies elsewhere limit it) | API1, ransomware resistance |
| AGT-06 | P2 | Hostile agent input | From a modified agent (or raw HTTP with its credentials) send: huge logs, control characters, HTML, false results ("succeeded" with fake snapshot ids), fake inventory (thousands of guests, script in names), wrong job ids | The hub bounds sizes, shows text safely, and does not record a snapshot that is not in the repository (verify how it checks) | ASVS 5.1, API8 |
| AGT-07 | P2 | Hostile hub input to the agent | Read the agent's task handling: what can a hub make an agent do (paths, hooks as root, restore targets, guest and database actions)? Send crafted tasks from a fake hub that has the pinned key (use HUB-T itself via the API) | Documented plainly: a hub admin can run commands as root on agents (hooks) — confirm this needs admin, is audited, and is shown to the user; restores cannot overwrite existing files unless asked; no way for a viewer/operator to reach it | ASVS 4.1, 10.2 |
| AGT-08 | P3 | Agent on its machine | Linux: unit hardening, file modes of binary, state and work folders, temp files, what a local unprivileged user can read or replace (`pspy` during a job for secrets on command lines or in the environment visible to others). Windows: service account, ACLs of the install and data folders, unquoted service path, DLL search order, MSI repair as a standard user | No secret on a command line; nothing writable by non-admins that the service runs or loads; MSI has no elevation path | ASVS 14.1, 10.3 |
| AGT-09 | P3 | Dump and snapshot leftovers | After database and VM backups (and after a killed job) look on the source for dumps, snapshots, temp credentials, mounted relays | Cleaned up, also after a kill; temp files were mode 0600 | ASVS 8.3 |
| AGT-10 | P2 | Upgrade channel | How does an agent upgrade: who can trigger it, is the new binary verified, can a man-in-the-middle or a non-admin push one | Only by an admin's action on the machine or through the pinned hub; integrity checked | ASVS 10.3 |

## Phase 6: PEER (links between hubs)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| PEER-01 | P0 | Pairing | Unauthenticated calls to `hello`/`claim`/`whoami`; flood pairing requests; pair with a crafted site id or name (`../`, long, HTML); confirm without the other side; replay a claim | Nothing is linked without both admins' confirmation of the same code; site ids restricted to `[A-Za-z0-9-]{1,64}`; pending requests bounded and expiring | ADR-010, ASVS 2.3 |
| PEER-02 | P2 | Partner link limits | As HUB-T2 (partner) with its link secret: read HUB-T's inventory, jobs, users, files, search; use storage that is not shared; exceed the quota; use it outside allowed hours; read HUB-T's or another partner's repositories on the shared storage | Only the shared storage, inside quota and hours; only its own folder there; no view of HUB-T's data | API1, API5 |
| PEER-03 | P2 | Organisation link levels | Re-link as *same organisation* at level read, then operate, then admin; call every `peer/act` action at each level; destructive ones with and without `allow_destructive` | Each level does only what it is documented to; destructive actions wait for an approval by a local admin, which the remote side cannot approve itself | ASVS 4.1 |
| PEER-04 | P2 | Hostile linked hub | From HUB-T2 send crafted inventory, names, sizes, events and hub-backup uploads (oversize, wrong site id, path tricks, a file that is not a backup); answer slowly or with huge bodies | Bounded, validated, shown as text; upload size cap and free-space check hold; HUB-T stays responsive | ASVS 5.1, API8 |
| PEER-05 | P2 | Relay between hubs | With HUB-T2's secret use `/peer/repo/<dest>/`: other destinations, other hubs' folders, deletion of others' data, traversal in `{*rest}` | Confined to its own folder on shared storage | API1 |
| PEER-06 | P2 | Unlink and stolen secret | Unlink on one side; use the old secret; copy HUB-T2's link secret to ATTACK and use it | Dead at once after unlink; record whether a stolen secret works from another address | ASVS 2.10 |
| PEER-07 | P3 | The other hub's hub-backup | HUB-T keeps HUB-T2's hub backup: can HUB-T's admin read it? | It is encrypted with HUB-T2's recovery code; HUB-T cannot open it (try) | ADR-011 |

## Phase 7: VAULT, DATA, RST (secrets and data at rest; restore safety)

Run the reads on HUB-T first, then repeat the read-only ones on HUB-P
and BACKUP (the owner's real files), where they matter most.

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| VAULT-01 | P3 | File modes | `find /etc/magpiebox /var/lib/magpiebox /run/magpiebox -printf '%M %u:%g %p\n'`; as an unprivileged local user try to read each | Everything root-only (0600/0700); config 0640 at most; nothing world-readable | ASVS 8.1, 14.1 |
| VAULT-02 | P3 | Plain-text secrets on disk | As root grep the data and config folders, `hub.db` (dump every table), journals, shell history, `/proc/<pid>/environ` and `cmdline` of hub and children, temp folders, for: a known storage password, a restic password (take one from the Recovery Kit on HUB-T), the vault passphrase, API tokens, agent tokens, link secrets, TOTP secrets, heartbeat URL | None found in clear outside the vault's encrypted values; tokens only as hashes; `hub.toml` holds no secret (or which, and why) | ASVS 8.3, 2.10 |
| VAULT-03 | P3 | Auto-unlock honesty | In auto-unlock mode: what on the disk unlocks the vault? Take a copy of the whole data folder to ATTACK and open the vault there | State plainly what the mode protects against (it does **not** protect against theft of the hub's disk if the unlock key is on it) and confirm the UI and docs say the same as the threat model | Vault threat model |
| VAULT-04 | P3 | Passphrase-only mode | Switch HUB-T to passphrase only; restart; copy the data folder; try to read secrets without the passphrase; check what still works while locked | No repository password recoverable without the passphrase; locked hub refuses backup, restore, kit; says it is locked | ASVS 6.4 |
| VAULT-05 | P1 | Lock, unlock, change passphrase | Wrong passphrase attempts (rate limit), change passphrase, lock by operator/viewer | Rate-limited, audited; only permitted roles; old passphrase dead after change (also against an old copy of the files? record) | ASVS 2.2 |
| VAULT-06 | P3 | Recovery code and kit | Bits of the recovery code; where it is stored; who can export the kit; is the export audited and announced; is the kit page cached or kept anywhere | ≥ 128 bits; export needs admin + password + fresh code, is audited and raises an event; nothing left in browser or server temp | ASVS 6.4, 8.2 |
| DATA-01 | P3 | Backups are encrypted | On every storage of HUB-T and (read-only) BACKUP: confirm each repository is a restic repository with encryption; try `restic` without a password and with a wrong one; `strings`/grep the packs for a known plain-text marker file that was backed up; look for file names in clear | No plain content or file name outside restic's encryption; no repository without a password | ASVS 6.1, 8.1 |
| DATA-02 | P3 | What sits beside the repositories | List everything else MagpieBox writes to disks and storage (catalog copy, signatures, the hub's own backup, labels, peers' folders). Read each | Nothing sensitive in clear: no passwords, no file lists of backups unless documented; the hub backup opens only with the recovery code | ADR-011 |
| DATA-03 | P3 | Tamper detection | On HUB-T's storage: flip bytes in a pack, delete a pack, replace a snapshot file, replace the disk's signature/identity file, swap two disks' contents, roll a repository back to an older copy | Verify (and the next backup or restore) notices and says what is wrong; a foreign or altered disk is not trusted as a registered one; record what a rollback looks like to the hub | ASVS 8.1, 10.3 |
| DATA-04 | P3 | Stolen disk or storage account | Give ATTACK only a copy of a disk / the storage folder | Nothing readable; nothing that helps guess (no password hints, no job names if avoidable — record what metadata is visible: sizes, counts, times, site id) | Vault threat model |
| DATA-05 | P3 | Storage credentials in use | During a backup to S3/WebDAV/SFTP/SMB/NFS on HUB-T watch process lists, environment, temp config files (`rclone.conf`, mount credentials), `mount` output, logs | Credentials never on command lines; temp files 0600 in a root-only folder and removed; mounts with restrictive options | ASVS 8.3 |
| DATA-06 | P3 | Retention and deletion | Who can shorten retention, forget snapshots, retire or erase a disk; can a remote hub or an operator cause data loss; what protects the newest copies | Admin only, typed confirmation where data is destroyed, audit entries, the "keep newest" guard holds even for a policy of zero | ASVS 4.1, plan B.9 |
| RST-01 | P1 | Restore target safety | Restore into: an existing non-empty folder, `/`, `/etc`, the hub's data folder, a symlink to elsewhere, a path with `..`; on agents too | Refused or confined; nothing existing overwritten without the explicit choice | ASVS 12.3 |
| RST-02 | P3 | Malicious backup content | Build a repository (you have the password on HUB-T) holding: symlinks out of the tree, absolute paths, setuid files, device files, huge sparse files, names with control characters. Restore it through the hub and through an agent | No write outside the target; special files handled as restic does and reported; UI shows names safely | ASVS 12.3, 5.3 |
| RST-03 | P3 | Hub rebuild input | `mb-hub restore` with crafted `.mbhub` files and crafted hub-backup repositories: traversal names, symlinks, oversize, truncated, a newer schema, a catalog whose secrets do not open | Refused cleanly, nothing written outside the staging folder (confirm the Phase 9 review's claims by test) | Review phase 9 |
| RST-04 | P3 | Database and guest restore | Restore into an existing database or VM id; restore PostgreSQL globals; names with quotes and semicolons | No overwrite without the typed name; names cannot inject SQL or commands | ASVS 5.3 |

## Phase 8: HOST

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| HOST-01 | P3 | Service sandbox | `systemd-analyze security mb-hub`; review each directive against what the hub needs; note the writable paths (`/srv`, `/mnt`, `/media` since 0.9.0) | Score and each open item justified in writing (root and raw disks are needed); nothing loosened without reason | CIS, ASVS 14.1 |
| HOST-02 | P3 | From service to host | Assume code execution inside the service (use a hook or a test binary run with the unit's properties via `systemd-run -p …`): what can be written, loaded or persisted (cron, systemd units, SSH keys, kernel modules, `/usr`) | Cannot change system files or persist outside its own folders and the writable data paths; record what remains possible as root with raw disk access | ASVS 14.1 |
| HOST-03 | P3 | Local unprivileged user | As a normal user on the hub: read hub files, talk to any local socket, see secrets in `ps`, `/proc`, journals (`journalctl` without root), temp folders, mounted USB disks and connection mounts | Nothing useful readable; mounts not world-readable | ASVS 8.1 |
| HOST-04 | P3 | Child processes | During backup, verify, prune, restore: list children (restic, rclone, ssh, mount helpers), their arguments, environment, working folders. Kill the hub with SIGKILL mid-job | No secret in arguments; after the kill no orphan keeps running (control group) and the next start sweeps and unlocks | Project rule "light and leak-free" |
| HOST-05 | P3 | USB attack surface | Plug (or emulate) a disk with: a crafted partition table, a file system label with control characters and HTML, a huge number of partitions, a symlink-laden ext4, an auto-run style layout, the same serial as a registered disk, a "registered" signature copied from another disk | Never mounted or trusted until allowed and approved; labels shown as text; a clone of a registered disk is detected or the limit is stated; mount options `nosuid,nodev,noexec` on backup disks (check) | ASVS 12.4, ADR-004 |
| HOST-06 | P3 | Allow rules | With no rule, with a port rule, a model rule, any-USB: which devices become candidates; can the system disk or a non-USB disk ever be offered for formatting | Never the system disk, a mounted disk or a non-USB disk; formatting always needs the typed serial and size | Plan B.9 |
| HOST-07 | P3 | Logs | Read a week of `journalctl -u mb-hub` on HUB-P and the job logs in the UI for secrets, tokens in URLs, passwords in error text from restic/rclone/database tools | None; URLs with credentials are masked | ASVS 7.1 |
| HOST-08 | P3 | OS baseline | `lynis audit system` on HUB-T as installed by the ISO and by the script; SSH settings the ISO leaves (root login, password auth); unattended upgrades; firewall | Reported as advice for the install guide: which defaults the ISO should harden | CIS |

## Phase 9: SUP (delivery and supply chain)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| SUP-01 | — | Dependencies | `cargo deny check`, `cargo audit`; list vendored JavaScript with versions and check advisories; `trivy fs` on the release tarball | No known vulnerable dependency, or each listed with why it does not apply | ASVS 14.2 |
| SUP-02 | — | Static analysis | `cargo clippy -D warnings`; `semgrep` with Rust and JavaScript security rules; grep for `unsafe`, `Command::new`, `format!(` near SQL, `unwrap()` on outside input, `danger_accept_invalid_certs` | Every hit reviewed; unsafe blocks and certificate-check overrides each justified | ASVS 10.2 |
| SUP-03 | — | Secrets in the repository | `gitleaks detect` on full history; search docs and tests for real addresses, serials, tokens | None | ASVS 14.3 |
| SUP-04 | P0 | Release integrity | How a user knows the tarball, ISO and `install.sh` are genuine: checksums, signatures, where they come from. Tamper with a tarball and run `install.sh --tarball` and the download path | State exactly what is and is not verified (the Phase 9 review says releases are not signed: confirm, score, recommend) | ASVS 10.3 |
| SUP-05 | P0 | `install.sh` | Read it as an attacker: downloads over HTTPS with checksum checks (restic, rclone pins), temp file handling (`mktemp`, races, predictable names in `/tmp`), what runs as root, behaviour when a download is replaced | No unchecked download is executed; no predictable temp path; fails closed | ASVS 14.2 |
| SUP-06 | P0 | ISO | Mount the ISO: what was added to Debian's image, the preseed (root login, SSH, mirror, passwords), first-boot script, permissions of the copied installer; Secure Boot chain untouched | No default password; no secret baked in; first-boot runs only the bundled, checked installer | ASVS 14.1 |
| SUP-07 | P0 | CI and release pipeline | Read `.github/workflows`: pinned actions, token permissions, who can trigger a release, whether a pull request from a fork can reach secrets | Actions pinned by commit; least privilege; no secret reachable from untrusted code | ASVS 14.2 |
| SUP-08 | P0 | Windows installer | `msiinfo`/`osslsigncode verify` on the MSI and exe: signed or not, custom actions, service definition, install folder ACLs | State signing status; no custom action running a writable path as SYSTEM | ASVS 10.3 |
| SUP-09 | — | Reproducibility | Build the release from the tagged commit and compare with the published binaries | Same, or the differences explained (timestamps, paths) | ASVS 14.2 |

## Phase 10: OUT, LOG and MON

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| OUT-01 | P1 | Webhook and push channels | As admin set channels to internal addresses, the hub itself, redirects, slow servers, huge answers; check who may add channels; verify `X-MB-Signature` by recomputing the HMAC; replay an old delivery | Admin only; signature verifies and includes a time stamp so replays can be rejected by the receiver; answers of the target are not shown back in full; timeouts hold | API7, ASVS 13.2 |
| OUT-02 | P1 | Secrets in notifications | Read every delivered message kind (trigger each event on HUB-T) | No password, token, recovery code, full path lists or credentials in any message | ASVS 8.3 |
| OUT-03 | P1 | Heartbeat | URL kept secret (only the host shown); pings skipped when unhealthy; behaviour on redirects | As documented | — |
| OUT-04 | P0 | `/metrics` | With `metrics` open and closed; what it reveals (job names, paths, sizes) | Closed by default; when opened, no secrets, and the docs say what is exposed | ASVS 14.3 |
| LOG-01 | P1 | Audit coverage | Do each sensitive action once (sign-in ok/failed, user and token changes, vault lock/unlock/mode, kit export, storage and source changes, job changes, restores, format, retire, eject, link changes, approvals, settings) and find its audit entry with who, when, from where | Every one present and accurate; refused attempts recorded without flooding | ASVS 7.1, 7.2 |
| LOG-02 | P1 | Audit integrity | Can any role edit or delete audit entries through the API; log injection with newlines and fake entries in user-controlled fields; who can read the audit log | Append-only through the product; injection shown as data; admin-only read | ASVS 7.3 |
| LOG-03 | P1 | Address in logs | Behind a proxy with and without `trusted_proxies`: which address is recorded; spoof the header | The real visitor only when the proxy is trusted; otherwise the peer address; never a spoofed one | ASVS 7.1 |
| MON-01 | P1 | OTLP export (1.2.0) | As admin point the OTLP endpoint at internal addresses, a redirecting receiver, a slow and a huge answer, a URL with a query or userinfo; read the export status as viewer | Internal targets refused or clearly opt-in; no redirects; answers bounded; no answer body or secret shown to viewers; headers withheld | API7, ASVS 9.2 |
| MON-02 | P1 | Syslog over TLS (1.2.0) | Receiver with a self-signed certificate, with a wrong name, with a proper CA given; read the settings as viewer | Unverified receivers refused; works with the right CA; CA and settings not secret but no credential shown | ASVS 9.2 |
| MON-03 | P1 | SNMP traps (1.2.0) | Targets, communities, v3 users and passphrases with spaces, `;`, leading `-`; check snmptrap's command line and environment; read as viewer | No option or command injection; community and passphrases never on a command line or shown to viewers | ASVS 5.3, ASVS 9.2 |
| MON-04 | P1 | Chat channels and status snapshot (1.2.0) | Slack, Discord, Teams, Google Chat, PagerDuty channels: read every channel as viewer and operator; trigger test deliveries | Admin only to change; webhook URLs and keys withheld from non-admins; deliveries go only to the configured host | ASVS 8.3, API8 |

## Phase 11: SAFE and DOS (HUB-T only)

| ID | Pos | Test | Steps | Pass rule | Maps to |
|---|---|---|---|---|---|
| SAFE-01 | P1 | Destructive actions need intent | For format, erase, retire, forget/prune, purge, replace-database restore, unlink, remove storage: call without the typed confirmation, with a wrong one, as each role, by CSRF, through a linked hub, and twice in parallel | Only an admin with the exact confirmation; state checks hold (no format of a disk that holds the only copy without the documented steps); audited | Plan B.9, ASVS 4.1 |
| SAFE-02 | P2 | Ransomware view | Assume one source machine is taken over (AGENT-L root). What can it destroy: its own snapshots, others', the hub? Then assume an operator account, then a partner hub | Written as a table: attacker → what is lost. Pass if a single compromised source machine cannot delete existing backups of other machines and offline disks stay untouched; anything weaker is a finding | Threat model |
| DOS-01 | P0 | Slow and many connections | `slowhttptest`/slowloris against both ports; 2 000 idle connections; half-open TLS handshakes | The hub stays usable for a signed-in admin; memory bounded; recovers by itself | API4 |
| DOS-02 | P0 | Expensive unauthenticated work | Find what an outsider can make the hub compute: password hashing on `/login` (Argon2 cost × rate), pairing, enrolment, TLS handshakes | Bounded by rate limits so that one host cannot keep a CPU core busy (measure) | API4 |
| DOS-03 | P1 | Expensive signed-in work | As viewer: largest lists, search with wildcards, reports, SSE connections ×500, repeated browse of big folders | Pagination and limits hold; no request over a few seconds; no unbounded memory | API4 |
| DOS-04 | P2 | Disk filling | An agent or partner hub sending endless logs, progress, or data past its quota; huge audit growth by failed sign-ins | Bounded: quotas and caps hold; the hub's own disk cannot be filled by a low-privilege party | API4 |
| DOS-05 | P3 | Resource leaks | Run 200 short jobs and 50 cancelled ones; compare open files, child processes, memory and temp folders before and after | Back to baseline | Project rule |

## Phase 12: REPORT

| ID | Job | Steps |
|---|---|---|
| REPORT-01 | Result sheet | Every test id has a verdict, date, position, evidence path. Count PASS/FAIL/PARTIAL/NOT RUN/N/A per phase |
| REPORT-02 | Findings | One file each, scored (README section 8). Sort by score. For each: is it reachable from P0? |
| REPORT-03 | Re-test list | For each FAIL, the exact steps to repeat after a fix |
| REPORT-04 | Automation | Mark tests that can run in CI (role matrix, public surface, headers, traversal list, secrets-on-disk grep after the integration tests, `systemd-analyze` score, dependency checks) and sketch each |
| REPORT-05 | Assurance statement | Fill the statement in `results-template.md` for the build tested. Plain words, no claim beyond the evidence |
| REPORT-06 | Clean-up | Remove assessment machines and accounts, undo every change on HUB-P, compare with the SETUP-07 baseline, confirm `/healthz` ok and no leftover process. Evidence with the owner's addresses stays out of the repository |
| REPORT-07 | Hand-over | A one-page summary for the owner: what passed, what failed and how bad, what to decide |
