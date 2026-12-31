# Changelog

All notable changes to MagpieBox. Each release lists what changed, what to
do before upgrading, and whether agents and linked hubs need upgrading too.

Versions follow [Semantic Versioning](https://semver.org/). Releases before
1.2.0 predate the public repository and are not listed here.

## Unreleased

## [1.2.12] - 2026-12-31

- **Fixed:** for a moment after a backup was stopped or finished, its page
  (and `GET /api/v1/jobs/<id>`) could still show live progress ("Stopping…")
  next to the final state. A finished job never has live progress now.

#### Help

- [A run's page](docs/help/backup-jobs.md#a-runs-page): following and
  stopping a backup.

#### Upgrading

Nothing to do: no database change; agents and linked hubs need nothing.

## [1.2.11] - 2026-12-31

No more AF_VSOCK messages on the console of a hub VM.

- **Fixed:** on Debian 13 VMs without a vsock device (Proxmox, KVM, most
  clouds) the console showed "systemd-ssh-generator: Failed to query local
  AF_VSOCK CID: Cannot assign requested address" at every boot and every
  service reload, several times during each install and upgrade. The
  installer now runs that generator once at the start; if it fails this
  way, it is turned off (`/etc/systemd/system-generators/systemd-ssh-generator`
  links to `/dev/null`). It only adds SSH over vsock and a local-only SSH
  socket, which a hub does not use; the normal SSH server is unchanged. A
  setting of your own there is left alone, and `--uninstall` puts the
  generator back. Machines with the agent are not changed: the message
  there does not come from MagpieBox.

#### Help

- [Troubleshooting: the AF_VSOCK message](docs/guide/troubleshoot.md#installation-and-start)
  — and the [help home](docs/help/README.md).

#### Upgrading

`sudo mbctl upgrade`: the new installer turns the generator off at its
start, so this upgrade is already quiet. No database change; agents and
linked hubs need nothing. A rollback keeps the generator off (delete the
link to turn it on again).

## [1.2.10] - 2026-12-31

The hub and its agents keep their memory small, and a fix on the tools
card.

- **A soft memory limit for the hub** (`MemoryHigh=2G` in
  `mb-hub.service`). Backups read and write many files, and Linux keeps
  them in RAM as file cache charged to the hub's service; on a VM the host
  cannot take that back, so a hub with 12 GB of RAM showed about 10 GB in
  use while its programs needed about 50 MB. Above the limit Linux now
  drops the hub's own cache first. Programs are only slowed if their own
  memory reaches the limit.
- **Agents on Linux get a 1 GB limit** the same way, so backups do not push
  a machine's own useful cache (its databases, its applications) out of
  RAM. New installs get it from the install command; agents already
  installed add it themselves when they start after the upgrade.
- **Memory on the Overview:** *Hub health* has a *Memory* line (the
  programs' memory, the limit, the cache), *About this hub* shows the
  same, and the Overview warns when the programs reach 80 % of the limit,
  with how to raise it. `GET /api/v1/status` has `memory`
  (`program_bytes`, `cache_bytes`, `limit_bytes`).
- **Fixed:** with `[tools] check = false` (development hubs) the *Tools on
  this hub* card said "complete, all installed" above a list of missing
  programs. It now says that missing programs are not reported there, and
  how many are installed. `GET /api/v1/system/tools` has `checked`.

#### Help

- [Memory use](docs/help/settings.md#memory-use): what the numbers mean
  and how to change the limit for the hub or an agent.
- [About this hub](docs/help/settings.md#about-this-hub): the tools card
  and what to do when a program is missing.
- [Hub health](docs/help/overview.md#hub-health) on the Overview.

#### Upgrading

`sudo mbctl upgrade` installs the new service file with the limit; no
database change. A limit you set yourself with `systemctl edit mb-hub` is
kept and wins. Agents need upgrading only for their own limit; 1.2.9
agents keep working. Rollback to 1.2.9 puts the old service file back,
without the limit.

## [1.2.9] - 2026-12-30

A full help, with screenshots, for every page of the app, and a check that
keeps it that way.

- **The help** ([docs/help](docs/help/README.md)): one page per area of
  the app (Overview, disks, online storage, sources, backup jobs,
  schedules, verification, restore, linked sites, logs, notifications,
  settings, network and security), each saying step by step what the
  screen is for, what every field and button does and what happens next,
  with 77 screenshots of a demo hub.
- **A Help link on every page** (top right) opens the help section of the
  page and tab you are on, for the version your hub runs.
- **Restores into the hub now default to a folder below `/srv`**
  (`/srv/restore-<snapshot>`; point-in-time restores `/srv/<job>-pitr`).
  The old default under `/var/tmp` is read-only for the installed hub's
  service, so a restore there failed; the field now says where the hub
  may write.
- **For contributors:** every change users can see brings its help. The
  CI job *Help* (`scripts/help-check.py`) fails when a page of the app has
  no help, a help link, section or picture is missing, a release has no
  *Help* part, or a change to the app, API, configuration or database comes
  without a change under `docs/help` (unless its commit says
  `Help: none (<why>)`). `scripts/help-shots.sh` remakes the screenshots
  and refuses any that show the machine's own names or addresses.

#### Help

- Start here: [the help home](docs/help/README.md) and
  [getting started](docs/help/getting-started.md).
- The Help link and the list of help pages: [the help home](docs/help/README.md#the-pages-of-magpiebox).
- Restoring into the hub: [restore files and folders](docs/help/restore.md#restore-files-and-folders).
- Writing help for a change: [writing help](docs/help/writing-help.md).

#### Upgrading

Nothing to do: no database change. Agents and linked hubs on 1.2.8 keep
working; agents need no upgrade. A rollback to 1.2.8 just loses the Help
link.

## [1.2.8] - 2026-12-30

Speed limits for backup jobs, and a README that explains how data
travels and how it is protected.

- **Limit the network speed** (backup job wizard, *Options*): an upload
  limit for backups and a download limit for restores and checks, in
  Mbit/s. They apply whenever the job's data crosses the network: network
  and cloud storage, linked hubs, and every job that runs on an agent. USB
  disks and folders on the hub stay at full speed. The job's page shows
  the limits. Jobs in the API have `bandwidth`
  (`{"upload_kib": n, "download_kib": n}`, KiB/s, 0 for none, 16 to
  10000000); restic gets them as `--limit-upload` / `--limit-download`.
- **README:** a new *How your data travels* section: how restic packs,
  compresses, deduplicates and encrypts the data, the protocol and
  protection of each path (agent, cloud, SFTP, rest-server, shares, linked
  hubs, web UI), and how MagpieBox handles slow or unstable connections.

#### Upgrading

- Agents need upgrading: only for speed limits on jobs that run on an
  agent. Older agents keep working and run those jobs at full speed.
- Linked hubs: hubs on 1.2.7 keep working with this one.
- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database (a backup job's speed limits): a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost.

## [1.2.7] - 2026-12-29

A real calendar, and a folder per backup job on its storage. Agents and
linked hubs need no upgrade.

- **Calendar** (Schedules & policies): a month or a week, moved back and
  forward like any calendar, with *Today*. Past days show the backups that
  ran, coloured by how they ended; today and later the runs the schedules
  plan. A click on a day lists everything on it, with a link to each run.
  On a phone, a month shows coloured dots and a week becomes a list. New
  API: `GET /api/v1/schedules/calendar?from=YYYY-MM-DD&days=N` (up to 42).
- **Folder on the storage** in the backup job wizard (*Store on*): choose
  where on each online storage the job keeps its backups, the top by
  default; the picker lists the folders inside the storage and can name a
  new one. New API: `POST /api/v1/destinations/{id}/folders`; jobs have
  `dest_folders`. Backups already on a storage stay in their folder.

#### Upgrading

- Agents need upgrading: no.
- Linked hubs: hubs on 1.2.6 keep working with this one.
- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database (a backup job's folders): a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost.

## [1.2.6] - 2026-12-29

Choose the folder of any storage. Agents and linked hubs need no upgrade.

- **Choose a folder…** for every storage with folders, not only the cloud
  drives: a folder on this hub, NFS and SMB shares, SFTP, and S3, B2,
  Azure and Google Cloud Storage buckets. The hub lists the folders with
  the details as typed (a share is mounted read-only for a moment), and a
  new folder can be named.
- NFS and SMB storage can use a folder inside the export or share
  (*Folder inside the export / share*); it is made when the first backup
  is written. Two storages may use different folders of the same share.

#### Upgrading

- Agents need upgrading: no. Agents from 1.2.5 keep working.
- Linked hubs: hubs on 1.2.5 keep working with this one.
- Rollback possible: yes (sudo mbctl upgrade --rollback); the database is unchanged. NFS or SMB storage saved with a folder inside the share is refused by 1.2.5: clear that folder before rolling back.

## [1.2.5] - 2026-12-29

Use a folder on your own USB disk instead of erasing it, and dialogs that
close by themselves. Agents and linked hubs need no upgrade.

- **A folder on your own USB disk.** A disk you already use for your own
  files no longer has to be erased: on its page, *Keep my files, use a
  folder* lets you pick or name a folder on it (ext4, XFS, Btrfs, NTFS or
  exFAT), and backups go into that folder only. The disk keeps its
  filesystem, label and files; MagpieBox never formats, erases or repairs
  it. It is mounted only while a job uses it, so it is safe to unplug
  between jobs. *Use the whole disk* (format it for MagpieBox) is still
  there. New API: `GET /disks/{id}/partitions`, `POST /disks/{id}/folders`
  and `POST /disks/{id}/use-folder`.
- Dialogs close by themselves once they have saved (adding a database
  server, a hypervisor, a schedule, a policy, a channel, a user…); until
  now they stayed open until Cancel. *Add an agent* stays open to show its
  install command.
- Dialogs take the width they are made for (the database and hypervisor
  dialogs are wider), always fit the window with their buttons visible
  (also on a phone), and fields side by side line up even when a label
  takes two lines. Narrow dialogs stack their fields in one column.
- The installer ISO comes with each new 1.x version (1.3.0, 1.4.0, …),
  no longer with every fix release; a new machine installs from the last
  ISO and upgrades.

#### Upgrading

- Agents need upgrading: no. Agents from 1.2.4 keep working.
- Linked hubs: hubs on 1.2.4 keep working with this one.
- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database (the folder of a disk): a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost. If you added `user_disk_idle_secs` to `hub.toml`, remove it before rolling back: 1.2.4 does not know it.

## [1.2.4] - 2026-12-28

Every hub is complete after installing or upgrading: the programs all its
features use come with it. Upgrading installs them (about 300 MB with
the database clients; the upgrade needs internet access for the
distribution's packages and the pinned downloads). Agents and linked hubs
need no upgrade.

- A hub is complete after the installer: every program a feature uses is
  installed with it, on every new install and on every upgrade, so
  nothing needs installing by hand. Until now the database clients needed
  `--db-clients`, and SNMP needed manual `apt install` steps. The list is
  `packaging/hub-tools.txt` (on a hub
  `/usr/local/share/magpiebox/hub-tools.txt`):
  - disk, NFS/SMB, FUSE and SSH tools, and rclone, as before;
  - the database clients that back up a server over the network:
    PostgreSQL from PostgreSQL's own repository (apt.postgresql.org,
    pinned to its client packages; the newest pg_dump also backs up every
    older server), MariaDB/MySQL, SQLite, Redis/Valkey, etcd and Firebird
    from the distribution, and the MongoDB Database Tools, mongosh and the
    InfluxDB 2 CLI from their vendors (pinned versions, checksums
    checked, in `/usr/local/lib/magpiebox/tools`, about 260 MB);
  - net-snmp: `snmptrap`, and `snmpd`, which stays off until you turn it
    on.
- **Settings › About this hub › Tools on this hub** lists every program
  and where it is. *Needs attention* says when one is missing, and a test
  run on the hub says how to put it back:
  `sudo bash /usr/local/share/magpiebox/install.sh --tools-only` (a new
  option; it also retries a download that failed).
- SNMP polling can be turned on in Settings › Monitoring: an SNMP v3 user
  (SHA-256, AES), on this machine only or on every interface. snmpd then
  runs with MagpieBox's own configuration only (no community "public"),
  through a read-only token. A root service applies the change, because
  the hub itself stays sandboxed. Audited.
- The database dialog starts on *This hub* for engines whose client the
  hub has. SQL Server, Oracle, ClickHouse, Elasticsearch, Neo4j and
  Cassandra write their backups on the server's own disk: for these it
  picks the agent on the database server, and warns when *This hub* is
  chosen.
- `--minimal` and `--db-clients` are no longer needed and are ignored.
  A new test fails when the code runs a program that the list does not
  name, and CI installs the whole list on Debian 13 and Ubuntu 24.04
  (amd64 and arm64) every week.

## [1.2.3] - 2026-12-25

The first release published on GitHub by the release workflow. Updates
now come from GitHub only.

- Releases come from GitHub only. The hub's update check, `mbctl upgrade`
  and `install.sh` read this repository's GitHub releases and download
  nowhere else; every file is still checked against the release
  signature. The private release server options (`[updates] url`,
  `mbctl upgrade --releases-url`, `install.sh --release-server`) are gone;
  `[updates] check = false` turns the check off (an old `url = ""` still
  does). Release tags now build and publish on GitHub Actions, after the
  maintainer approves.
- The site can be named at setup and renamed any time (Settings › About
  this hub, or Sites › This hub; admins only, audited). Linked hubs show
  the new name after their next sync. The name in `hub.toml` is only the
  starting value.
- A failed, partial or missed backup can be dismissed from the
  Overview's *Needs attention* list or its job page (operators and
  admins; audited, and undoable). The run stays in the history; until now
  the only way out was to run it again.
- Changing the storage of a backup job now says what happens: backups on
  the old storage stay there (still restorable), and on new storage the
  job starts over with a full first backup. Saving asks for a
  confirmation.
- New and foreign disks are checked before they are formatted: a quick
  scan reads a sample of the disk (both ends and 256 pieces in between)
  and its SMART health in a minute or two, writing nothing. The hub
  formats only a disk whose scan passed within the last day and that
  SMART does not call failing. Registered disks can run the quick scan
  from Tools too.
- Disk inventory has an **Offline** tab: every USB disk that is not
  plugged in (on the shelf, lost, retired, or unplugged before it was
  formatted) and online storage that is off or unreachable, with Mark
  lost, Found it, Retire and a new Remove (`DELETE /api/v1/disks/{id}`,
  typed confirmation, audited) for disks never formatted here and lost or
  retired disks without backups.
- Formatting a new disk accepts the size as the dialog shows it ("5.00
  TB", also "5.0 TB" or the byte count); before, "5.0 TB" was shown but
  only "5.00 TB" was accepted.
- API tokens now start with `mbt_` and setup tokens with `mbs_`. Tokens
  created earlier keep working.
- The hub database (`hub.db`) is created with mode 0600 whatever the
  umask, as is its write-ahead log (F-003).
- Guest restores say which value was refused: the new guest id or name,
  or the storage.
- A bare `#storage` address in the web app opens the storage list instead
  of an error.
- The project now has a security policy, contributing guide, code of
  conduct, issue forms and this changelog.

#### Before you upgrade

Hubs installed from a build made for a private release server keep
looking there for updates. Upgrade them once by hand from this release's
files: download the tarball for your machine, `SHA256SUMS` and
`SHA256SUMS.sig` into one folder, then run
`sudo mbctl upgrade --tarball magpiebox-1.2.3-linux-amd64.tar.gz`. From
then on they check GitHub. A `[updates] url` line in `hub.toml` is
ignored (logged at start-up); `url = ""` still turns the check off.

#### Upgrading

- Agents need upgrading: no. Agents from 1.2.2 keep working; upgrade them when convenient.
- Linked hubs: hubs on 1.2.2 keep working with this one; upgrade them one at a time.
- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database (dismissed runs, removed disks): a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost. If you added `[updates] check = false` to `hub.toml`, remove it before rolling back: 1.2.2 does not know it.

## [1.2.2] - 2026-12-25

Security: fixes the findings of the 1.2.1 security re-test (F-013 reopened, F-017 to F-020). Upgrade every hub.

- Backup disks and network shares: MagpieBox no longer follows symlinks
  on them (they are mounted with `nosymfollow`). A USB disk changed while
  away, or the NFS server of a storage connection, could plant links that
  made the hub write a backup onto its own disk while reporting it saved
  on the storage (F-020).
- Hub links:
  - a linked hub's uploads to shared storage are checked against its
    quota and counted in one step, so uploads sent at the same moment can
    no longer go past the quota (F-017);
  - a linked hub's answers are read up to 16 MiB, and its inventory is
    used only if it names the paired site and lists at most 1000 storages
    and 5000 jobs, schedules, runs and snapshots. A hostile partner can no
    longer stall this hub or take over another site's storage (F-019).
- Restores:
  - a restore that would not fit in the free space is refused before it
    starts; *Restore even if it looks larger than the free space*
    (`restore_anyway` in the API) checks only the data actually stored,
    for sparse files such as disk images (F-013);
  - files whose setuid/setgid bits the target refuses are restored without
    them; the restore is marked partial with a warning per file, instead
    of failed (F-018);
  - guest restores refuse new names and storages that start with "-".
- The hub's own backup shows restic's message when it fails, not
  "internal error".
- Guest commands and hooks: the form now says they run with full rights on
  the machine, admin-only and audited.
- rclone 1.76.1 (installed by install.sh; fixes 14 Go advisories in
  1.75.2). The hub uses the restic shipped in the release unless the
  system's restic is newer.
- The guide says how a USB disk is recognised, and the limit for an exact
  copy that also reports the same serial number.

#### Before you upgrade

If you made the `magpiebox` or `magpiebox-hub` folder on an NFS share or a
USB disk a symlink on purpose, backups there fail after the upgrade
("Too many levels of symbolic links"): move the real folder into its
place. The export path in an NFS connection, Samba shares (Samba resolves
links itself) and folders on the hub (MagpieBox does not mount them) are
not affected.

#### Upgrading

- Agents need upgrading: no. Agents from 1.2.1 keep working; upgrade them when convenient.
- Linked hubs: hubs on 1.2.1 keep working with this one; upgrade them one at a time.
- Rollback possible: yes (sudo mbctl upgrade --rollback); the database is unchanged.

## [1.2.1] - 2026-12-25

Security: fixes every finding of the 1.2.0 security assessment (F-007 to F-016). Upgrade every hub.

- Sign-in floods: every sign-in attempt is counted before the password is
  checked, and only a few password checks run at once (each takes 64 MB).
  Hundreds of sign-ins sent at the same moment can no longer use up the
  hub's memory (F-015).
- Slow connections: the hub caps connections overall and per address,
  closes connections that send nothing, and may hold up to 65,536 open
  files. A few hundred slow connections can no longer stop the web UI
  and the agent port (F-014).
- Two-factor sign-in:
  - each code works once, even when sent to several sign-ins at the same
    moment (F-016);
  - the session gets a new id once the code is accepted (F-007);
  - turning two-factor off needs a current code as well as the password,
    and wrong passwords there (and when changing the password) count like
    failed sign-ins (F-009).
- Outgoing calls (webhooks, push and chat services, the OTLP collector,
  the heartbeat monitor):
  - redirects are not followed;
  - 127.0.0.1, ::1 and link-local addresses (169.254.x.x, cloud metadata)
    are refused unless `[security] allow_internal_targets = true` is set in
    hub.toml. Addresses on your network work as before;
  - an OTLP endpoint may not carry a query, fragment or user:password, and
    the collector's answer text is no longer kept (F-011).
- Viewers no longer see webhook addresses, ntfy topics or the OTLP endpoint
  in full: only scheme, host and port. Delivery errors no longer repeat
  full addresses (F-008).
- SNMP trap receivers may not start with "-" (F-010).
- Restores keep sparse files sparse, check the free space first and stop
  before the target's file system is full (F-013).
- Wrong agent-enrolment and setup tokens are limited per address and logged
  once per address every 15 minutes; wrong setup tokens no longer block
  sign-ins from that address.
- Dependencies updated; the bundled restic is now 0.20.0, which also fixes
  two restore security issues in restic itself (F-012).
- The hub binary is now reproducible byte for byte from its tag (see
  "Rebuilding a release to check it" in docs/guide/releases.md).

#### Before you upgrade

If a webhook, push service, OTLP collector or heartbeat monitor runs on the
hub machine itself (127.0.0.1 or localhost), set
`allow_internal_targets = true` under `[security]` in
/etc/magpiebox/hub.toml, or it stops working after the upgrade.

Scripts that turn two-factor off through the API
(`POST /api/v1/account/totp/disable`) must now send `code` as well as
`password`.

#### Upgrading

- Agents need upgrading: no. Agents from 1.2.0 keep working; upgrade them when convenient.
- Linked hubs: hubs on 1.2.0 keep working with this one; upgrade them one at a time.
- Rollback possible: yes (sudo mbctl upgrade --rollback); the database is unchanged.

## [1.2.0] - 2026-12-24

- Overview: a new "Needs attention" card lists every failed job, disk
  waiting for you and other problem, most serious first, each with a
  button to fix it. Thirty days of backup runs have their own card with a
  readable chart, the success rate over 7 days and days with a failure.
  New USB disks waiting for a decision now show on the Overview too.
- USB disks: a disk that stays plugged in is looked at again when the
  system reports something new about it (a late spin-up), and one that
  could not be read is retried every five minutes. "Check for new disks"
  (USB disks and Devices) asks the system to probe the USB disks again;
  it only reads. Helpful on VMs with a passed-through USB port.
- Remote monitoring (Notifications > Remote monitoring):
  - OpenTelemetry (OTLP/HTTP): events and log lines, metrics, and one
    trace span per finished job, to any collector or OTLP backend.
  - Syslog (RFC 5424) over UDP, TCP or TLS.
  - /metrics speaks OpenMetrics 1.0 as well as the Prometheus format, with
    many new figures (health, open items, runs in 24 hours, per-source last
    success, per-destination size, free space and oldest verification).
  - SNMP: the machine's own snmpd answers polls through `mbctl snmp-pass`
    (v1/v2c/v3); MAGPIEBOX-MIB is installed under
    /usr/local/share/magpiebox/snmp.
- New notification channels: Slack (and Mattermost, Rocket.Chat), Microsoft
  Teams, Discord, Google Chat, PagerDuty (de-duplicated incidents) and SNMP
  traps or informs, v2c or v3 (needs net-snmp's snmptrap: apt install snmp).

#### Before you upgrade

Nothing to do first. The database gains one migration (new channel kinds).

#### Upgrading

- Agents need upgrading: no. Agents from 1.1.0 keep working; upgrade them when convenient.
- Linked hubs: hubs on 1.1.0 keep working with this one; upgrade them one at a time.
- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database: a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost.

[1.2.3]: https://github.com/3rfanabedi/MagpieBox/releases/tag/v1.2.3
[1.2.2]: https://github.com/3rfanabedi/MagpieBox/releases/tag/v1.2.2
[1.2.1]: https://github.com/3rfanabedi/MagpieBox/releases/tag/v1.2.1
[1.2.0]: https://github.com/3rfanabedi/MagpieBox/releases/tag/v1.2.0
