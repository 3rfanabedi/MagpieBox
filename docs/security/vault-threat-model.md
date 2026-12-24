# Vault and hub secrets — threat model (Phase 1)

Status: Phase 1, 2026-10-25. Revisit in Phase 9 (security review).

## What the hub protects

| Asset | Where | Protected by |
|---|---|---|
| restic repository passwords (Phase 3+) | `secrets` table, tier `data` | vault master key |
| disk-identity signing key (Phase 2) | `secrets` table, tier `data` | vault master key |
| SMTP password, webhook signing secrets | `secrets` table, tier `ops` | operational key |
| TOTP seeds | `users.totp_secret_enc` | operational key |
| login passwords | `users.password_hash` | Argon2id (m=64 MiB, t=3, p=1) |
| session cookies, API tokens | `sessions`, `api_tokens` | only SHA-256 stored |
| setup token | `setup_token`, `<data_dir>/setup-token` (0600) | single use, SHA-256 stored |
| TLS keys | `<data_dir>/tls/*.key` (0600) | file permissions |

All encryption is XChaCha20-Poly1305 (RustCrypto `chacha20poly1305`). Every
ciphertext is bound to its purpose with associated data (`vk:secret:<tier>:<name>`,
`vk:vault-slot:<kind>`, `totp:<user id>`), so rows cannot be swapped or reused
under another name without detection.

## Keys

- **Master key** — 32 random bytes, generated at setup, never written to disk
  in plaintext. Kept in memory only while the vault is unlocked (zeroised on
  lock and drop).
- **Passphrase key slot** — always present. Argon2id(passphrase, random salt)
  wraps the master key. The passphrase is the recovery key; the Recovery Kit
  (Phase 6) will carry it.
- **Key-file slot** — only in *auto-unlock* mode. A random key in
  `<data_dir>/keys/vault.key` (0600) wraps the master key so the hub unlocks
  itself at start-up. Switching to *passphrase-only* deletes the slot and
  overwrites and removes the file.
- **Operational key** — `<data_dir>/keys/ops.key` (0600), always present. It
  exists so that the hub can still log people in (TOTP) and send
  notifications (SMTP/webhook) while the vault is locked — otherwise a
  passphrase-only hub could not even send "the vault is locked, please unlock".

## Trust model (plan B.2, stated honestly)

The hub is a **trusted component**. To verify, prune, copy and restore restic
repositories it must hold their passwords. "The hub never sees plaintext" is
not true for this design, and the UI must not claim it.

## Attacker scenarios

| Attacker has | Auto-unlock mode | Passphrase-only mode |
|---|---|---|
| A stolen **backup disk** | Nothing: data is restic-encrypted; no keys on the disk | Same |
| A copy of `hub.db` only (e.g. a DB backup leaked) | Nothing readable: all secrets are encrypted; password hashes are Argon2id | Same |
| The hub's **whole data directory** (stolen disk/VM image, root on the hub while it is off) | Repo passwords **readable** (vault.key + hub.db), ops secrets readable | Repo passwords **safe** without the passphrase; ops secrets (SMTP password, webhook secrets, TOTP seeds) readable |
| **root on the running hub** | Everything (memory, files) | Everything once unlocked |
| Network access to the UI/API only | Must defeat login (Argon2id, rate limit 10 failures / 15 min per IP and per user, optional TOTP), CSRF and session protections | Same |

Choosing a mode is therefore a trade-off the admin makes in the setup
wizard: unattended backups after power cuts (auto-unlock) versus protecting
repository passwords if the hub's storage is taken (passphrase-only).

## Controls in Phase 1

- Argon2id for passwords and the passphrase slot; a real dummy hash is
  verified for unknown usernames so login timing does not reveal accounts.
- Login and unlock rate limits; repeated failures emit `user.login_failed`.
- Sessions: random 256-bit token, `HttpOnly; SameSite=Strict; Secure` (when the
  hub serves TLS), idle timeout (default 12 h) and absolute lifetime (7 days).
- CSRF: per-session token required in every UI form and for cookie-
  authenticated API writes (`X-CSRF-Token`); `Origin` check on the pre-login
  forms (setup, login).
- API tokens are scoped to a role no higher than the owner's current role and
  stop working when the owner is disabled.
- Security headers: strict CSP (no inline script), `X-Frame-Options: DENY`,
  `nosniff`, `Referrer-Policy: same-origin`, HSTS when TLS is on.
- Audit log is append-only (SQLite triggers reject UPDATE/DELETE) and written
  in the same transaction as the change.
- `Debug` output of the vault and of UI form structs never contains secrets
  (tested for the vault).

## Known limits / open items

- Overwriting `vault.key` before deletion is best effort on SSDs and
  copy-on-write filesystems.
- No TPM/hardware-backed key slot yet (candidate for later).
- No OIDC; no WebAuthn (plan: later).
- The local TLS CA key sits next to the hub; anyone with root on the hub can
  issue certificates for it. Acceptable for a self-contained appliance.
- In-memory rate limits reset on restart.
- Phase 3: restic gets a repository password through the `RESTIC_PASSWORD`
  environment variable of its own process (the environment is otherwise
  cleared). Only root (and the same user) can read another process's
  environment, and root can already reach the vault, so this adds no new
  exposure; it is never logged. One random 256-bit password per source,
  shared by that source's repositories on all disks (so `restic copy`
  between disks works and the Recovery Kit stays short).

## Storage connection credentials (Phase 4b)

- Each connection's one secret (password, SSH private key, S3/B2/Azure key,
  GCS service-account JSON, OAuth token, rclone config section) is a
  **data-tier** vault secret `storage/<id>/secret`: unavailable while the
  vault is locked, like repository passwords. It is never returned by the
  API or shown in the UI, and is deleted with the connection.
- During a job, restic gets credentials through its environment (cleared
  otherwise); files that tools insist on (SSH key, known_hosts, rclone
  config, GCS key, SMB credentials) are written 0600 into a fresh 0700
  directory under `connections.run_dir` (tmpfs under `/run`) and removed
  when the job ends (also on failure; lazily on a crash path). That
  directory is excluded from every backup.
- rclone receives the WebDAV password obscured (`rclone obscure -`, stdin)
  — obscuring is not encryption; the protection is the file mode and the
  short lifetime. OAuth tokens that rclone refreshes are written back to
  the vault.
- SFTP: the hub's key is generated per connection; the server's host key is
  pinned and must be confirmed by an admin (fingerprint typed in) before any
  connection; a changed key fails the job.
- Every value that reaches a config file, mount option or ssh command line
  is validated against injection (newlines, `,` in mount options, spaces
  and `-` prefixes in hosts and users).

## Recovery Kit (Phase 6)

The kit (`POST /api/v1/recovery-kit`) returns every backup job's restic
password and where its repositories are, so backups can be restored with
plain restic when the hub is lost. It is the most sensitive thing the hub
gives out:

- Only an administrator (vault permission) with two-factor sign-in turned
  on, who sends their password and a fresh code with the request. A code
  works once (the TOTP step is stored); wrong attempts count against the
  login rate limit and are audited (`recovery_kit.refused`).
- Each export is audited (`recovery_kit.exported`) and emitted as the
  warning event `vault.recovery_kit_exported`, so a notification route can
  tell other admins.
- The hub keeps no copy; the answer is sent with `Cache-Control: no-store`.
  The UI keeps it in the page's memory only, shows it as a sheet to print
  or save as PDF, and drops it on Close.
- Storage logins (S3 keys, SFTP keys, share passwords) are not in the
  kit: the owner restores with the storage's own login.
- Since Phase 9 the kit also holds the hub's **recovery code** (below).
  With it, the kit opens more than the backups: the hub's own copy, which
  holds the storage logins too.

## The hub's own backup (Phase 9, ADR-011)

A copy of `hub.db`, `keys/ops.key`, `agents/` and `tls/` goes to every
destination (a restic repository `magpiebox-hub/<site id>`), to linked
hubs of the same organisation and to `<data dir>/self-backup/` (`.mbhub`
files). One recovery code opens them all.

- **The code** is 32 random bytes (13 groups of 4 base32 characters), in
  the vault's data tier and on the Recovery Kit only. It is the restic
  password of the hub repositories; `.mbhub` files use XChaCha20-Poly1305
  in 1 MiB chunks with a key derived from it (SHA-256 with a label), each
  chunk bound to the file's header, its position and whether it is the
  last, so damage, reordering and cut-off files are refused.
- **The vault master key** is in the copy only wrapped with another key
  derived from the code (`recovery.json`), never in the clear; the
  auto-unlock key file is not copied (a restore makes a new one). So the
  code alone unlocks a restored vault: holding the kit and one copy gives
  everything the hub knew, including storage logins, users' password
  hashes, TOTP seeds and links' tokens. That is the point of the kit; keep
  it accordingly.
- **Sign-ins** are removed from the copy.
- **Readable without the code:** an `.mbhub` file's header (site id and
  name, version, when, row counts). restic repositories show nothing.
- **Linked hubs** keep the newest 3 files of each organisation hub; a
  partner link never receives one, and a hub accepts only a file whose
  header names the hub that sends it. Their admins can download them
  (audited `hub_backup.downloaded`) but not read them.
- **The staged copy** (`<data dir>/tmp/hub-backup/`, mode 0700) holds the
  same as the data folder and is removed after about 10 minutes.
- **Restore** (`mb-hub restore`) runs as root with the hub stopped. It
  checks the copy's integrity and that the code's master key opens the
  catalog's secrets before it installs anything, keeps an existing data
  folder aside, and emits `hub.restored` on the next start. Two hubs
  restored from one copy share an identity; the restore says to keep the
  old one off.
