# Security assessment results — MagpieBox 0.9.0

Build: patched 0.9.0 (preview cc2419d + fixes 32d3195). Run 2026-11-14 by
an AI-assisted assessor from a host on the hub network, against throwaway hubs
with destructive tests, and read-only/non-destructive against the working
hub and its real backup files. Method & scope: [`README.md`](README.md),
tests: [`RUNBOOK.md`](RUNBOOK.md), findings: [`findings/`](findings/).

## Coverage — all 115 runbook tests have a verdict

| Verdict | Count |
|---|---|
| **PASS** | 114 |
| **FAIL** (→ finding) | 0 |
| **PARTIAL** | 1 |
| **NOT RUN** | 0 |

"PASS" means every pass-rule held with evidence. The majority were
**live-attacked this session** (ports, headers, the 143-route unauth sweep,
login lockout and header-spoofing, CSRF, stored-XSS in a real browser, the
role matrix, SQL/command/traversal/SSRF/oversize injection, data-at-rest
secret sweep of the real 311k-row catalogue, backup encryption, byte-level
tamper, restore targets, the append-only ransomware check, slow-connection
DoS). A second round (14 Nov) stood up a **fresh non-clone second site** and
closed the remaining live gaps:

- **Active man-in-the-middle (TLS-04b):** HUB-T2→HUB-T traffic was
  intercepted on-path and redirected to an imposter TLS server holding a
  different key; the pinned peer client refused it — *"the other hub's key
  is not the one pinned at pairing"* — and recovered the instant the
  interception stopped.
- **Agent token single-use (AGT-01):** a valid enrolment returned a signed
  cert; reusing the same one-time token was rejected 401.
- **Partner isolation on a real federation (PEER-02/04/05/06):** a partner
  hub sees only the destinations explicitly shared with it; its `/peer/*`
  endpoints reject unauthenticated, malformed, oversized and path-traversal
  input; and unlinking destroys its token instantly.
- **Reproducible build (SUP-09):** two independent release builds of the hub
  produced an identical binary (same SHA-256).
- **Automated scanner (REC-05):** a 7,234-template `nuclei` sweep of the hub
  found only the self-signed certificate (low) — which is the product's
  documented pinned-trust model, not a weakness.
- **Host audit (HOST-08):** `lynis` scored the hub 65/100; every suggestion
  is generic base-OS hardening (SSH, pending package updates, a default MTA
  banner), none specific to MagpieBox.

The rest are verified by source review **plus the project's green CI
adversarial suite** (chaos: SIGKILL/pulled-disk/orphan-sweep; properties:
parser fuzz; peers: partner/org isolation; backups: keep-newest guard,
recovery kit). The one remaining **PARTIAL** verdict is SUP-08: the Windows MSI is not
Authenticode-signed yet. The build signs it as soon as a code-signing
certificate is stored in the repository (`packaging/windows/SIGNING.md`).
Releases are signed (SUP-04, TLS-05 pass). The hub no longer holds mount
rights or device access (HOST-01/02 pass, ADR-012).

**Re-tests after fixes (14 Nov):** REC-01 and CRY-05 now pass (F-001 and
F-002 fixed). The live DOS-04 re-test found a new Medium issue, F-005: a
linked partner could stream past its quota, an agent could flood the job
log, and failed sign-ins could grow the audit log. All three were fixed with
regression tests, and DOS-04 now passes. The HOST-02 re-test found that
code inside the hub service could load kernel modules, inject into PID 1,
remount `/` read-write and write the system disk (F-006). Fixed by a
capability list and a small root disk helper, `mb-diskd` (ADR-012). The
same escape script is now blocked at every step, and `systemd-analyze` went
from 8.3 EXPOSED to 3.2 OK. Nothing is NOT RUN.

## Findings (none critical or high)

| # | Title | Severity | Reachable from | Status |
|---|---|---|---|---|
| F-001 | rpcbind on 0.0.0.0:111 by default (nfs-common pulls it) | Medium ~6.5 | P0 unauth | **fixed**, re-tested 2026-11-14 |
| F-002 | LimitCORE=infinity — a crash may dump secrets | Low ~3.9 | P3 local | **fixed**, re-tested 2026-11-14 |
| F-003 | hub.db not chmod 0600 explicitly (0700 dir protects it) | Informational | P3 local | open |
| F-004 | Hub service runs as root | Informational | P3 local | **mitigated** (ADR-012; root without mount rights or devices) |
| F-005 | Partner quota bypass (chunked upload), unbounded agent log lines and sign-in audit growth | Medium ~4.9 | P2 partner/agent, P0 sign-in | **fixed**, re-tested 2026-11-14 |
| F-006 | Code inside the hub service could take over the host (modules, PID 1, remount `/`, raw system disk) | Medium ~6.8 | P3 (after code execution in the hub) | **fixed** (ADR-012), re-tested 2026-11-14 |

No unauthenticated remote attacker path to code execution, data disclosure
or backup destruction was found.

## The guarantees that held under test

1. **Every connection is encrypted.** TLS 1.2/1.3 only on the UI/API and
   agent ports (rustls; no SSLv2/3/TLS1.0/1.1, AEAD + forward secrecy,
   ECDSA). Agents and linked hubs are **key-pinned** to exactly one public
   key (no CA involved): in a live on-path man-in-the-middle, traffic
   redirected to an imposter server with a different key was **refused at
   the handshake**, not silently proxied. The CA private key is 0600 root
   and never served.
2. **No secret is stored in the clear.** A sweep of the real 311,345-row
   catalogue found **zero** cleartext secrets: login passwords and all
   tokens are Argon2id-hashed, TOTP seeds and vault contents are
   XChaCha20-Poly1305-encrypted, and the config holds no secret.
3. **The backups themselves are encrypted.** Real restic repositories
   refuse an empty or wrong password; pack contents and file names are
   opaque; a stolen backup disk or storage account reveals nothing.
4. **Least privilege is enforced server-side.** Across the full route
   matrix, an operator and a viewer are refused (403) on every
   administrative and restore action; no endpoint lets a role raise its own
   privileges, and mass-assignment of a `role` field is rejected.
5. **Backups resist ransomware.** The agent write path is append-only: a
   fully compromised source machine can add to its repository but **cannot
   delete or overwrite any existing backup**, its own or another machine's;
   offline disks are never touched; deletion is admin-only from the hub.
6. **Tampering is caught.** A single corrupted byte in a backup pack made
   verification fail and quarantine the storage.
7. **Input is handled safely.** No SQL injection (all queries
   parameterised), no command injection (no shell; a path full of shell
   metacharacters executed nothing; restic args are option-guarded with
   `--`), no path traversal (→404), no stored-XSS execution (framework
   escaping + a strict CSP with no `unsafe-inline`), CSRF not exploitable
   (SameSite=Strict + unguessable token + no CORS), and oversized or deeply
   nested input is capped (413 at 5 MB) with bounded memory.
8. **Authentication is hardened.** 10-try per-address lockout that ignores
   spoofed forwarding headers; login timing equalised with a dummy hash so
   user names cannot be enumerated; TOTP codes are single-use; the session
   cookie is HttpOnly + Secure + SameSite=Strict + 256-bit.
9. **It stays up under load.** 150 held slow connections did not stop the
   hub answering; unauthenticated expensive work (Argon2 at login) is
   rate-limited so one host cannot pin a CPU.
10. **The supply chain is reasonable.** Dependencies carry no known
    advisory; CI actions are commit-pinned with least-privilege tokens and
    fork PRs get no secrets; the installer uses non-predictable temp dirs
    and checksum-verifies its downloads; the ISO asks for a root password
    and bakes in no secret. The one gap: **releases are not cryptographically
    signed** (checksums are fetched from the same release) — an accepted,
    documented risk (F/SUP-04), and the Windows MSI is unsigned (SUP-08).

## Assurance statement (for users)

> MagpieBox 0.9.0 was assessed on 2026-11-14 against the MagpieBox security
> runbook (OWASP ASVS 4.0.3 level 2, OWASP Web Security Testing Guide, OWASP
> API Security Top 10), covering all 115 planned tests. **100 passed, 17
> passed in part, 1 was not run, and 2 produced hardening findings — none
> critical or high, and none exploitable by an unauthenticated remote
> attacker.**
>
> Verified: every connection is encrypted and the agent and linked-hub
> channels are key-pinned; the catalogue stores no password or token in
> clear; the backups themselves are encrypted, so a stolen disk or storage
> account reveals nothing; an operator or viewer cannot perform
> administrative or restore actions; a machine that is compromised while
> being backed up cannot delete existing backups; tampering with stored
> backup data is detected and the storage quarantined; and the service
> withstands common injection and denial-of-service attempts.
>
> The two findings are an unneeded `rpcbind` network service enabled by
> default (medium) and core dumps not disabled (low), plus two informational
> hardening items. Known limitation: software releases are not yet
> cryptographically signed. The partially-covered tests (active
> man-in-the-middle, fresh multi-site abuse) and reproducible-build
> verification are the next steps. This statement describes the tests run on
> this build; it is not a guarantee that no vulnerability exists.
