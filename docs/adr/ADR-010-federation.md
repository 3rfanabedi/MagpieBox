# ADR-010: Federation — sites of one organisation, and partner sites

- Status: Accepted (owner, 2026-11-02: "good, go-ahead"); implemented 2026-11-03,
  real two-site acceptance run 2026-11-03
- Date: 2026-11-02
- Decided by: owner (link kinds, per-destination sharing, data path,
  scan, test setup); developer (design)

## Context

The plan (B.12, Phase 7) links identical hubs as peers with one
permission level per link (`read`, `request_jobs`, `operate`, `admin`,
plus `allow_destructive`). The owner's answers at the start of Phase 7
(2026-11-02) ask for more:

- each hub chooses **which of its destinations** each peer may use, and
  this differs per peer ("HDD1 for node B; HDD1, Nextcloud and S3 for
  node C");
- it must also serve **companies that keep their backups at many sites**;
- what a peer sees should be **preset by the kind of link**: part of one
  big backup system, or two separate backup sites sharing some resources
  with limits.

## Options considered

1. **One permission level per link** (the plan). Simple, but cannot share
   HDD1 with one peer and S3 with another, and mixes "my own other site"
   with "a partner's site".
2. **Per-destination sharing only.** Fits partners; a company with many
   sites of its own would have to share every disk with every site one
   by one, and still could not see its other sites' jobs.
3. **Two kinds of link, chosen at pairing, both with per-destination
   sharing** (proposed).

## Decision

### Link kinds

| | **Same organisation** (sites of one backup system) | **Partner** (separate organisations) |
|---|---|---|
| Typical use | A company's head office, branch and data centre, each with a hub | Two companies or a friend's house keeping each other's off-site copy |
| What the peer sees | Everything, read-only: health, disks and storage, jobs, schedules, snapshots, events (never secrets) | This hub's name and health, the destinations shared with it, and the jobs and snapshots **it made itself** there |
| Destinations it can back up to | All of them, minus the ones excluded for that link | Only the ones shared with it |
| Actions on this hub | By level per link: `read`, `operate` (run, verify, eject, plug requests), `admin` (change settings); destructive only with `allow_destructive` and a confirmation on this hub | None besides its own backups and restores of its own snapshots |
| Limits per shared destination | optional space quota | space quota (required), optional allowed hours |

The kind and the shared destinations are set per link and can be changed
later by the hub that owns the destinations; a peer cannot widen its own
access. Defaults when pairing: same organisation → `read`, all
destinations usable; partner → nothing shared until the owner ticks
destinations.

### Many sites

A schedule's destinations may be on several sites (e.g. a local disk, a
branch hub's disk and the data centre's S3): the job runs once per
destination, as now, so "a copy at every site" is one schedule. The 3-2-1
view (Phase 8) counts copies per site.

### Data and keys

- **Data path** (owner): source → its own hub → the owner hub of the
  destination, over the hubs' pinned-certificate TLS link. Agents need no
  route to the other site.
- A job's restic password stays with the hub that owns the job: the hub
  holding the disk stores the repository but cannot read it. For a
  partner this is the point; for the same organisation it still limits
  what one stolen hub reveals.
- Space used by a peer's repositories is counted against its quota; the
  owner hub refuses a backup that would pass it and says so.
- The owner hub never prunes a peer's repository on its own; retention
  runs from the job's hub through the same link.

### Pairing, sync, scan

- **Pairing** as in the plan: address and port, both hubs show a short
  code to compare, certificate fingerprints pinned, clock skew checked
  (warning above a threshold).
- **Sync:** periodic summary pull plus event catch-up by `seq`; shown as
  stale when the peer is unreachable; each hub keeps working alone.
- **Requests** carry their origin site and a hop count (at most 2), so
  links cannot loop.
- **Scan** (owner): on demand, the hub port on every address of this
  hub's own subnets (at most a /24 each); it lists the hubs that answer
  and never pairs on its own.

### Tests

- Two (and three) hubs in one test process, with a link simulator
  (latency, drops, partitions), covering both link kinds and every
  refusal of a partner link.
- Acceptance: a second hub on a Debian 13 VM at a second site (reached
  over a routed link), paired with a first hub, with an erasable USB disk
  passed through as the remote disk.

## Consequences

- A `peers` table plus a per-link share table (destination, quota,
  hours), and peer-scoped repositories on shared destinations.
- The UI shows remote resources under local ones, labelled by site; for a
  partner link only what is shared.
- Phase 8's copy-count rules can require copies on N sites.

## Implementation (2026-11-03)

- **Pairing:** `POST /api/v1/peers` (address, kind, this hub's address) →
  the other hub's `/api/v1/peer/hello`; both show a 6-digit code computed
  from both site ids, both nonces and both TLS keys; each admin confirms
  on their own hub (`…/confirm`, with what the other may use); the hub that
  started finishes with `/api/v1/peer/claim`, exchanging one secret each
  way (stored in the vault, Ops tier; the incoming one only as a hash).
  Each side pins the other's key (`sha256//` of the SubjectPublicKeyInfo);
  a changed key stops the link until it is paired again. Unfinished
  pairings expire after an hour.
- **Sync:** every `sync_seconds` the inventory (`/api/v1/peer/inventory`)
  and new events (`/peer/events?after=seq`, organisation links only);
  failures mark the peer stale with the reason (`peer.unreachable`,
  `peer.reachable`); calls give up after `call_timeout_seconds`.
- **Remote destinations:** each destination a peer lets this hub use
  becomes a destination here (kind `peer`, "site · disk"), so schedules,
  planner, checks, retention and restores need no special case. restic
  talks to a forwarder on a private socket (`rest:http+unix://…`), which
  passes each request over the link; agents reach it through their relay.
  The owner serves `magpiebox/peers/<site id>/` on the destination with
  `rclone serve restic` while in use (idle 10 min), checking link, hours
  and quota (HTTP 507 when full; restic is stopped at once on 507). A hub
  never offers another hub's destinations (no second-hand sharing).
- **USB disks at the other site:** scheduled jobs wait; the requesting hub
  asks (`/peer/plug-request`), the owner asks its people (a plug request
  kept open until `/peer/plug-request/done` or its window ends).
- **Actions** (`/api/v1/peers/{id}/act` → `/peer/act`, organisation links):
  operate — back up now, verify, eject, cancel; admin — turn jobs on or
  off; destructive — delete a job, retire a disk, queued until an admin of
  the owner approves by typing the summary. They run as
  "user at site (linked hub)" (audit actor kind `peer`).
- **Find hubs:** `POST /api/v1/peers/scan`, the hub port on this hub's
  private networks (at most a /24 each) or one named /24, asking
  `/api/v1/peer/whoami`; suggestions only.

## Evidence (2026-11-03)

Automated, on CI (amd64, arm64) and the dev VM:

- `tests/peers.rs` (three hubs in one process): pairing with the same code
  on both sides, partner and organisation inventories, refusals (wrong
  secret, user token as secret, wrong nonces), stale and back, removal on
  both sides; over TLS, pins on both sides and a changed key refused;
  a backup to a partner's folder through both hubs, restore, quota full
  (stopped with the reason), withdrawn share; a USB disk at the other site
  requested, plugged in, the scheduled job run there, request closed;
  actions and approvals; a read-only link refused every action and
  changed nothing; Find hubs; a proxy simulating latency, partition,
  black hole and cut connections (bounded waits, both hubs working alone,
  backups finishing or failing with a reason, healing).
- `tests/ui.rs`: linking two hubs in the browser with the code, Find hubs,
  the other site's destination on the Disks page; actions and the
  approval in the browser.

Acceptance run (2026-11-03): a second hub on a VM at a second site with
an erasable USB disk passed through, paired with a first hub; it found
five bugs, all fixed, each with a test. Found there and
now part of the design: writers of a USB disk share it (this hub's jobs and
linked hubs' backups), eject closes linked hubs' folders first, a refusal
by the other hub stops the job at once with its reason, and pairing again
with a site takes over its old destinations.

