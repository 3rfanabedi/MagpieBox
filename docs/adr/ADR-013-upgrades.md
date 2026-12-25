# ADR-013: Upgrades of the hub, agents and partner hubs

- Status: Accepted (owner, 2026-11-15: "now go ahead" on the reviewed update plan)
- Date: 2026-11-15
- Decided by: owner (plan and order); developer (design). The three open choices
  were taken as recommended: an upgrade button for agents (the agent checks
  the release signature itself), compatibility one version back, part A first.

## Context

A hub was upgraded by running `install.sh` again. The review of that path
(2026-11-15) found:

1. `--rollback` restored only `mb-hub`, `mbctl` and the database. Services,
   agent files and `mb-diskd` stayed new, so going back from a release with
   the disk helper (ADR-012) gave an old hub in the new sandbox, unable to
   mount anything.
2. The hub was stopped without looking: a running backup, restore or disk
   format was cut off.
3. Nothing checked that the new version started; the user had to notice
   and roll back.
4. No free-space check before the copies.
5. Files were replaced one by one: a power cut could leave a mix.
6. Agents and partner hubs send their version, but nothing compares them.

## Decision

### A. Safe hub upgrade (install.sh)

- **Pre-flight, before anything stops**: the new release's signature, a
  downgrade (refused without `--allow-downgrade`; `--rollback` is the way
  back), the configuration as the *new* build reads it (`check-config`), a
  database made by a newer build (`mb-hub upgrade-check`, exit 4), free
  space for the new release and the database copy. On an upgrade the
  distribution packages come after these checks, so that the hub is
  stopped right after it was found idle.
- **Running work**: `mb-hub upgrade-check` reads the database read-only and
  lists running jobs (backups, restores, the hub's own backup, drills,
  moves) and disks being formatted, written or ejected. The installer then
  writes `/run/magpiebox/upgrade.hold`: the hub starts no new job and
  refuses to format a disk while it exists. It waits (`--wait`, default 120
  minutes), asks when run by hand, or cuts off with `--force`. The hold is
  in the hub's runtime folder, which systemd removes when the hub stops,
  and an older hold than 3 hours is ignored. Hubs from before this change
  ignore the hold.
- **Queued jobs survive a restart** (found by the live test: a backup
  requested during the wait was held, then cancelled by the restart).
  Before, every job that had not started was cancelled at start-up, and a
  scheduled run was lost until its next time. Now only running jobs fail;
  `ready` jobs start again after the first disk scan, and `planned` or
  waiting-for-disk jobs stay with the scheduler, which still applies their
  window.
- **One release, one folder**: `/usr/local/lib/magpiebox/releases/<version>-<time>/`
  with `bin/`, `agents/`, `share/` (services included) and `.complete`.
  `current` and `previous` are links; `/usr/local/bin/mb-hub`, `mbctl`,
  `lib/magpiebox/agents` and `share/magpiebox` point into `current`. Each
  switch is a rename. A power cut leaves the old or the new version;
  running `install.sh` again finishes. An unfinished release folder is
  removed at the next run. Two releases are kept: current and previous.
- **Health check, automatic way back**: after the start the hub must answer
  `/healthz` within 90 seconds. If it does not, the previous release comes
  back (programs, services, agents and the database copy taken for this
  upgrade) and the installer says so, with the hub's log.
- **`--rollback`** does the same by hand. The newer release is removed;
  `install.sh` installs it again. An install made by an older installer is
  kept as a complete release on its first upgrade.
- Restic (`lib/magpiebox/bin`) and the configuration stay outside the
  releases: they are the machine's, not a version's.

### B. Finding and fetching updates

- **The hub checks once a day** (first two minutes after start; *Check
  now* on Settings › Updates) GitHub's release list
  (`[updates] url`). It takes the newest published release that is newer
  than itself, not a pre-release and not withdrawn, and offers it only if
  that release's `SHA256SUMS.sig` verifies with the release key built into
  the hub. The request carries nothing about the site (user agent
  `MagpieBox`, no version).
- What it found shows as an item in the hub's health list (info; a warning
  for a security fix) linking to Settings › Updates, which shows the
  release notes as plain text and the command. A new release raises
  `update.available`; the version the hub runs being withdrawn raises
  `update.withdrawn` (warning).
- Release notes carry the marks, one per line: `Security: <what>` and
  `Withdrawn: <why>` (a withdrawn release is edited to add the line).
- Off with one setting (Settings › Updates, admin, audited), or
  `[updates] url = ""` in hub.toml.
- `sudo mbctl upgrade [--version X | --tarball FILE] [--check] [-y]
  [-- installer options]`: finds the release, downloads its `SHA256SUMS`
  and `.sig`, checks the signature with the key built into mbctl, then
  the tarball against the checksums, and only then unpacks it and runs
  the installer inside it (part A does the rest). `--releases-url`
  (`MB_RELEASES_URL`) reads another list in GitHub's format (an internal
  mirror); releases from it must be signed the same way.
  `mbctl upgrade --rollback` runs the installer kept with the installed
  release (`share/install.sh`) with `--rollback`.
- There is no upgrade button for the hub: the web-facing hub has no root
  rights (ADR-012), and must not get them back through an upgrade path.

### C. Agents

- Every poll carries the agent's version and a **protocol number**
  (`mb_proto::agent::PROTOCOL`; agents from before this change count as
  protocol 1). The hub works with its own protocol and the one before
  (`MIN_PROTOCOL`); a job or task for an older agent is refused with
  "upgrade it on the Agents page".
- The Agents list and the agent's page show its version against the hub's:
  *up to date*, *upgrade available*, *upgrade needed* (too old to work),
  *newer than the hub*.
- **Upgrade button** (admin, typed confirmation, audit log). Refused while
  the agent runs a job (the hub keeps one task per agent). The agent:
  1. fetches `SHA256SUMS` and `SHA256SUMS.sig` of the hub's agent files
     (`/agent/v1/download/`) and checks the signature with the release key
     built into the agent (`mb_proto::release`; SSH signature, namespace
     `magpiebox-release`, ed25519 checked with ring). A hub can therefore
     only hand it files of a real release; a development build of the hub
     has no signature and the button says so;
  2. downloads `mb-agent` and `restic` for its platform, checks their
     checksums, runs the new program once (`--version` must name the
     hub's version); refuses an older version;
  3. keeps `mb-agent.previous` and `restic.previous`, and starts the guard,
     that copy run as `mb-agent upgrade-apply`, outside the agent's
     service (`systemd-run` on Linux; on Windows a process that leaves the
     agent's job object, which now allows that for this one child);
  4. the guard stops the service, renames the new files into place, starts
     it, and waits 150 s for the new agent's first poll (it writes
     `upgrade-ok`). If it does not come, the guard puts the previous files
     back and starts the service again.
  The outcome comes with the next poll: `agent.upgraded` or
  `agent.upgrade_failed` (warning) in the activity log.
- Agents older than 0.9.1 cannot upgrade themselves: the page shows the
  install command (run once), as before. Agents not run by systemd or the
  Windows service manager are refused for the same reason.
- Releases sign `agents/SHA256SUMS` in each tarball with the release key
  (`build-release.sh`, `sign-release.sh DIST FILE`; CI passes the key).

### D. Partner hubs

- The version and a link-protocol number go with every contact and are
  shown on both sides. If the two no longer fit, replication pauses with a
  warning on both hubs and resumes by itself after the upgrade. One
  version back is supported.

Built (2026-11-16):

- `mb_proto::peer::LINK_PROTOCOL` (now 1) and `MIN_LINK_PROTOCOL` (the
  oldest still served and called; at most one behind). The number goes up
  only for a change that would break a hub that does not know it; adding a
  field with a default does not count.
- Every hub-to-hub request carries the header `magpiebox-link: <protocol>
  <oldest>`; the hello and its reply and the inventory carry `protocol`
  and `min_protocol`. Nothing sent counts as 1 (hubs before 0.9.1), so
  0.9.0 hubs keep working with this one.
- The inventory's `site_id`, `name`, `version`, `protocol` and
  `min_protocol` keep their names and meaning in every later protocol: a
  hub reads them first, before the rest, which may be in a form it does
  not know.
- On each sync a hub checks the other's numbers. If they do not fit it
  keeps what it knew of the other hub with the new version, marks that
  hub's storage *paused* (not used for backups; nothing is deleted), stops
  plug requests to it and emits `peer.paused` (warning) once. When they fit
  again: `peer.resumed`, storage usable. The other hub does the same on its
  own sync, so both sides warn. A paused link is not shown as unreachable.
- Served to a hub that does not fit (after its secret is checked): only
  its inventory, events, whoami and unlink; everything else (repository
  traffic, plug requests, actions, hub backups) is refused with 409 and
  the reason.
- Pairing is refused, with the reason, when the two hubs do not fit.
- The pause is recorded with the cached inventory, not worked out again
  from it: in the live test the hub that was upgraded judged the
  inventory its old build had fetched by its new rules, took the link as
  already paused and never warned.
- The Sites page shows each linked hub's version and *Paused* with the
  reason; the health list shows a warning per paused link.

### E. Releases

- Before each release, CI installs the previous release, upgrades, runs a
  backup, rolls back, runs a backup (Debian 13 and Ubuntu 24.04).
- Release notes say "agents need upgrading: yes/no" and "rollback
  possible: yes/no".
- A key change goes through a release signed by the current key that names
  the next one.

**Superseded (1.2.3):** releases are published on GitHub only. The
private release server (`MB_RELEASE_SERVER`, `scripts/local-release.sh`,
`install.sh --release-server`, `mbctl upgrade --releases-url` and
`[updates] url`) was removed: the hub, `mbctl` and `install.sh` read
GitHub's release list and download only this repository's GitHub release
files, always checked against the release signature. See
[the release guide](../guide/releases.md). The history below is kept as a
record.

Built (2026-11-16), for private use: the repository stays private and its
free Actions minutes ran out, so releases are made and served on the
owner's own machines (guide since removed).

- The workflows run only when started by hand. Every change is tested on
  the development machine before it is pushed.
- `scripts/local-release.sh` builds a release on the build machine (Linux
  amd64 hub, mbctl and agent; Windows agent; ISO with `--iso`), signs it
  with the release key, publishes `v<version>/` on the **release server**
  in one step, writes `releases.json` (GitHub's list format), `latest` and
  `install.sh` (`scripts/release-index.py`) and pushes the tag.
  `--withdraw X.Y.Z "why"` adds the `Withdrawn:` mark.
- The release server's address is built in (`MB_RELEASE_SERVER`): the
  hub's update check, `mbctl upgrade` and the published `install.sh` use it
  instead of GitHub (`install.sh --release-server URL` overrides it). Every
  release from it must carry the release signature, as before.
  `scripts/release-server.sh` serves the folder read-only (python3's
  http.server as a sandboxed systemd service, plain HTTP: the content is
  signed).
- Notes generated from commits put the short hash first, so a subject such
  as "security: ..." is not read as a mark (found in the first test run:
  every release would have been flagged as a security fix).
- Every release's notes end with **Upgrading**, worked out from the code
  against the previous tag: agents need upgrading yes/no (agent
  `MIN_PROTOCOL` against the previous `PROTOCOL`), linked hubs keep working
  yes/no (the same for the link protocol), rollback possible and whether
  it puts back the database copy (new migrations).
- `scripts/release-test.sh OLD NEW` replaces the CI upgrade test: fresh
  Debian 13 and Ubuntu 24.04 containers on a Proxmox host; install OLD from
  the release server with its published install.sh, set up, back up; the
  hub's update check must offer NEW; `mbctl upgrade -y`, back up;
  `mbctl upgrade --rollback`, back up; each backup must succeed. Passed on
  both systems on 2026-11-16 (test releases signed with a throwaway key).
  Its first run found that install.sh read `/etc/os-release` into its own
  variables, so `VERSION` became "13 (trixie)": `--version` and the
  download of the newest release never worked; fixed (read in a subshell).
- Key change: `local-release.sh --next-key NEW.pub` makes the handover
  release, signed with the current key, whose programs trust NEW.pub; then
  the repository's public key is replaced. Hubs further behind upgrade to
  the handover release first.

## Consequences

- An upgrade either finishes with a running hub or leaves the previous
  version running; it never cuts off work unless told to.
- Disk use: two releases (about 150 MB each with the agents) and up to
  three database copies.
- The installed layout changes once (links instead of files); `--uninstall`
  removes both layouts.
