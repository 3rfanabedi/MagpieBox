# ADR-005: Backup destinations: removable disks and online storage

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner

## Context

Phases 1–3 assume one kind of backup target: an offline USB disk that a
person plugs in. The owner wants MagpieBox to also back up to network and
local storage: internal disks and mounted shares, NFS/SMB, SFTP, restic's
rest-server, S3-compatible object storage, Backblaze B2, Azure, GCS, and
consumer/self-hosted clouds such as Nextcloud, ownCloud, Google Drive and
OneDrive.

restic already speaks most of these natively (local path, `sftp:`, `rest:`,
`s3:`, `b2:`, `azure:`, `gs:`, `swift:`) and everything else through rclone
(`rclone:`; Nextcloud/ownCloud via WebDAV, Google Drive, OneDrive and about 70
more). NFS and SMB are filesystems: once mounted they are local paths.

## Options considered

1. **USB disks only** (status quo). Simple; does not meet the product scope.
2. **Implement protocols in MagpieBox.** Rejected: plan rule 8 — MagpieBox
   orchestrates restic; it does not reimplement storage or encryption.
3. **A destination abstraction over restic backends** (chosen).

## Decision

Introduce **destinations**. Every repository lives on a destination; a
destination is one of two classes:

| Class | Examples | Availability | Planner behaviour |
|---|---|---|---|
| `removable` | MagpieBox USB disks (Phase 2) | only while plugged in | plug requests, reminders, auto-start on plug-in, optional eject |
| `online` | local/mounted path, hub-managed NFS/SMB mount, SFTP, rest-server, S3, B2, Azure, GCS, rclone remotes | reachable on demand | runs at the scheduled time; a reachability check replaces the plug request |

Destination kinds map to restic repository strings; credentials (passwords,
keys, access tokens, rclone config) are vault secrets (data tier), never
config files. Hub-managed NFS/SMB shares are mounted only while a job runs.

Phasing (owner decision 2026-10-25): **Phase 4** builds the destination model
and the planner for both classes, with *local/mounted path* as the first
online kind. **Phase 4b** (new, directly after Phase 4) adds the remaining
kinds: hub-managed NFS/SMB, SFTP, rest-server, S3/B2/Azure/GCS and rclone
(Nextcloud, ownCloud, Google Drive, OneDrive, …).

## Consequences

- The data model generalises `repositories.disk_id` to a destination id;
  USB disks become destinations of class `removable` (migration keeps
  existing data).
- Online destinations are **not an air gap**: an attacker with control of
  the hub can reach them. Documentation and UI recommend them as additional
  copies next to offline disks, and offer append-only modes where the
  protocol has them (rest-server `--append-only`, object-lock buckets).
- Verification and pruning of online destinations run on their own schedule
  instead of "at plug-in"; quarantine becomes a general "destination
  unhealthy" state.
- Network destinations need timeouts and retry policies per kind (spike S3:
  restic retries forever on some network errors); rclone becomes an optional
  runtime dependency (MIT, called as a binary).
- The Recovery Kit (Phase 6) must list destinations and how to reach them
  with plain restic.

## Addendum 2026-10-25: storage connections are also sources

At the start of Phase 4b the owner decided that a storage connection is
usable in both directions: as a destination, and as a source that the hub
mounts read-only while a backup job runs (e.g. Nextcloud → USB disk).
Credentials stay in the vault either way. Online destinations are checked as
part of each scheduled run (next 1/12 subset), not on a separate timer.
