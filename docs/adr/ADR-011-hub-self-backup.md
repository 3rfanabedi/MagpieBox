# ADR-011: The hub's own backup, and rebuilding a hub

- Status: Accepted (owner's decision at the Phase 9 start, 2026-11-04)
- Date: 2026-11-04
- Decided by: owner (where copies are kept); developer (format, key, restore path)

## Context

The plan's Phase 9 acceptance: "a clean hub can be rebuilt from the
Recovery Kit and a disk, and all catalog data reappears". The Recovery Kit
(Phase 6) already lets an admin restore every backup with plain restic,
but the hub's own state would be lost with the hub: the catalog of disks,
jobs, schedules, snapshots and the file index; users; links to other hubs;
the vault with every repository password and storage credential; the
agent CA (agents trust only it); the TLS key other hubs pin.

Owner, 2026-11-04: keep it "in every locations and backup servers
database should keep it. it can be sql lite or encrypted file in local as
well. because server should know what it has in every locations".

What exists: everything except a few files is inside `hub.db` (SQLite):
the vault's secrets are rows encrypted with the master key, which is
wrapped by a passphrase slot (and, in auto-unlock mode, a key-file slot).
Outside the database are `keys/ops.key` (the operational tier),
`keys/vault.key` (auto-unlock), `agents/` (agent CA and port TLS),
`tls/` (the hub's own CA and certificate) and `hub.toml`.

## Options considered

1. **Plain copies of `hub.db` next to the repositories.** Simple, but the
   copy would be readable metadata (hostnames, paths, users, audit log)
   on every disk, and useless without the vault passphrase and the files
   outside the database.
2. **One encrypted file format everywhere.** Uniform, but online storage
   can only be reached through restic for most kinds (S3, B2, Azure, GCS,
   rclone), and each copy would upload the whole file every time.
3. **A restic repository per destination, and an encrypted file for the
   places restic cannot reach.** restic does the encryption, the
   deduplication (a daily copy of a large catalog uploads only what
   changed) and reaches every backend; linked hubs and the local folder
   keep a single encrypted file.

## Decision

Option 3.

- **One recovery code per hub**: 32 random bytes, written as 13 groups of
  4 base32 characters. It is kept in the vault (data tier), printed on the
  Recovery Kit and nowhere else. It is the restic password of the hub's own
  repositories and, through SHA-256 with a domain label, the key of the
  file copies.
- **A hub backup** is a folder made fresh for each run: `catalog.db`
  (`VACUUM INTO`, a consistent copy), `files/` (`keys/ops.key`, `agents/`,
  `tls/`), `hub.toml`, `recovery.json` (the vault master key wrapped with a
  key derived from the recovery code, so the code alone unlocks the
  restored vault; the master key is never written in the clear) and
  `manifest.json` (site, version, schema version, what the catalog holds).
- **Where:**
  - **every destination**: a restic repository `magpiebox-hub/<site id>`
    (`magpiebox-hub-<site id>` on rest-server), written at the end of every
    backup job there, at most once an hour per destination, and on USB disks
    every time they are written; the last 7 snapshots are kept. Linked hubs'
    destinations are not used for this: those hubs keep the file instead.
  - **every linked hub of the same organisation** keeps the newest 3 files
    (`.mbhub`) it was sent, sent daily and after changes;
  - **locally**, the newest 7 files in `<data dir>/self-backup/` (against
    mistakes and a damaged database, not against the loss of the machine).
- **Rebuilding** is `mb-hub restore --from <disk device | restic location |
  .mbhub file>`, with the recovery code, on a freshly installed hub (or with
  `--replace`, keeping the old data folder aside). It checks the copy,
  installs it, unlocks the vault with the code, makes a new auto-unlock key
  when that mode was in use, and optionally sets a new vault passphrase.
  Snapshots made after the copy are found when each destination is next
  checked (the plug-in maintenance reads the repository's snapshot list).
- The Recovery Kit gains the recovery code and where the copies are; a kit
  printed before the code existed is flagged as outdated.

## Evidence

To be recorded by the Phase 9 acceptance run: a hub rebuilt on a clean
machine from the Recovery Kit and one disk (`docs/phases/phase-9.md`).

## Consequences

- The Recovery Kit is now the only thing needed besides one copy: it
  already held every repository password; it now also unlocks the hub's own
  backup (users' password hashes, TOTP seeds, notification credentials,
  links' tokens). The threat model says so.
- A copy is as old as the last backup to that place. The newest one is found
  by `mb-hub restore --list`.
- Two hubs restored from the same copy would both claim the site's
  identity; the restore tells the admin to keep the old hub off.
