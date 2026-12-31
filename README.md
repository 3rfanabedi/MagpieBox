<p align="center"><img src="crates/mb-hub/ui/icons/icon-192.png" width="96" alt="MagpieBox"></p>

<h1 align="center">MagpieBox</h1>

<p align="center"><b>Backups you can actually trust: encrypted, verified, and kept offline where ransomware can't reach them.</b></p>

<p align="center">
<a href="SECURITY-ASSURANCE.md"><img src="docs/security/assets/badge.svg" alt="security assessment"></a>
&nbsp;Version 1.2.12 · Free and open source (AGPL-3.0) · Debian 13 / Ubuntu 24.04 · amd64 (arm64 from source)
</p>

<p align="center">
<a href="#get-started-in-five-minutes"><b>Install in five minutes</b></a> ·
<a href="#why-people-choose-magpiebox">Features</a> ·
<a href="#how-your-data-travels">How data travels</a> ·
<a href="#works-with-the-monitoring-you-already-run">Monitoring</a> ·
<a href="#security-you-can-check">Security</a> ·
<a href="docs/help/README.md">Help</a> ·
<a href="docs/guide/README.md">Docs</a>
</p>

---

Most home and small-office backups fail quietly. A disk fills up, a job
stops running, a password is lost, and nobody notices until the day a
restore is needed. **MagpieBox is built so that day goes well.**

It runs on one small Linux machine (a VM, a mini PC, an old laptop), backs
up your servers, virtual machines and databases, and keeps the copies on
**USB disks you unplug and put in a drawer** as well as on **network or
cloud storage**. Every copy is encrypted, deduplicated and checked
regularly, and one screen tells you plainly what is protected, what is not,
and what needs you today.

<p align="center"><img src="docs/assets/overview.png" alt="The MagpieBox Overview: hub health, 30 days of backup runs, backup operations and disks at a glance" width="900"></p>

## Who it is for

- **Home labs and self-hosters** who want the 3-2-1 rule without a
  spreadsheet: one copy offline, one offsite, all of them checked.
- **Small offices and IT freelancers** who look after a few servers and a
  NAS and need to *prove* the backups work, not hope they do.
- **Teams with several sites**, or friends who want to keep each other's
  offsite copy, safely and with quotas.

## Why people choose MagpieBox

- **🔌 Real offline copies.** Rotate USB disks the way professionals rotate
  tapes. MagpieBox recognises each disk by its hardware, asks for the right
  one when a backup is due ("plug in MBX-02"), and powers it down for safe
  removal. A disk in a drawer cannot be encrypted by ransomware. Plug a disk
  into the hub, or into a VM's passed-through USB port, and it shows up by
  itself; *Check for new disks* looks again on demand.
- **☁️ Any storage you already have.** Local folders, NFS and SMB shares, SFTP,
  rest-server, S3, Backblaze B2, Azure, Google Cloud Storage, Nextcloud,
  ownCloud, WebDAV, Google Drive, OneDrive and any other rclone remote.
- **🐢 Kind to slow and shared connections.** Give any backup job an
  **upload and download speed limit** (in Mbit/s), so a nightly backup never
  fills the office line or a home upload. Only **changed data** is sent,
  **compressed** and **deduplicated**. An interrupted backup **picks up where
  it stopped** instead of starting over, and a dead connection is noticed
  and reported instead of hanging all night.
- **🖥️ Back up everything, not just files.** Lightweight agents for Linux and
  Windows. Virtual machines and containers on Proxmox VE, KVM/libvirt,
  Incus, LXD, XCP-ng, VirtualBox, Hyper-V and VMware. Consistent dumps of
  PostgreSQL, MySQL/MariaDB, SQL Server, Oracle, MongoDB, Redis, SQLite,
  ClickHouse, Cassandra, CouchDB, Elasticsearch, InfluxDB, Neo4j, etcd and
  Firebird.
- **🔒 Encrypted end to end.** Built on [restic](https://restic.net), the
  proven open-source backup engine. Repository passwords live in an
  encrypted vault on the hub, and a printable **Recovery Kit** gets you
  your data back even if the hub itself is lost.
- **✅ Backups that are proven, not assumed.** Scheduled integrity checks
  read back samples of every repository, optional restore drills restore
  real files and compare them, and the dashboard shows when each copy was
  last verified.
- **🩺 Disk health built in.** SMART monitoring with clear warnings, plus
  one-click disk tools: SMART self-tests, surface scans, filesystem check
  and repair, and an erase test that brings tired sectors back into service
  or retires the disk safely.
- **👀 You always know what is happening.** The Overview opens with
  *Needs attention*: every failed job, disk waiting for you or problem,
  most serious first, each with a button to fix it. Below it, hub health,
  a month of backup runs at a glance, and live progress with named steps,
  real speed, time remaining and the file being read right now.
- **🔔 Alerts where you already are.** Email, webhooks, Slack, Microsoft
  Teams, Discord, Google Chat, Telegram, WhatsApp, ntfy, Gotify, PagerDuty
  incidents and SNMP traps. Route each kind of event to the right people,
  and get silence when nothing needs you.
- **🏢 One hub or a whole network of them.** Link MagpieBox hubs over the
  network, in two ways:
  - **Same organisation:** for two or more sites, or a bigger project.
    From one hub you see the others' health, disks, storage, jobs and
    backups. You can let it run jobs, verify, eject or change settings
    there too, and back up to any site's disks and storage. Many hubs,
    managed as one backup system.
  - **Partners:** two independent hubs with different owners share
    chosen resources, such as a disk or a storage, each with a space
    quota and optional hours. Each side sees only its own backups, and
    the host can never read the other's data. Running a home server?
    Link with a friend's hub and keep each other's offsite copy.
- **🔍 Find any file fast.** Search file names across every backup and
  restore a single file, a folder or a whole machine to where it came from
  or anywhere else.
- **🪶 Light and safe to run.** Written in Rust, fast on low-spec hardware,
  no busy loops, every helper process cleaned up. Dangerous actions
  (formatting, erasing, pruning) need typed confirmation and land in the
  audit log. Roles for admins, operators and viewers, with two-factor
  sign-in.
- **⬆️ Painless upgrades.** Signed releases, a one-command upgrade that checks
  everything first, waits for running backups, and rolls itself back if
  anything goes wrong.

## How your data travels

MagpieBox does not invent its own cryptography. It runs
[restic](https://restic.net) for the backup data and standard, well-reviewed
protocols for everything else.

**1. Packed and encrypted before it leaves the machine.** restic cuts every
file into **content-defined chunks** (about 1 MiB on average, 512 KiB to
8 MiB), names each chunk by its **SHA-256** hash and stores it only once,
across all runs and all files of a job. New chunks are **compressed
(zstd)**, **encrypted with AES-256** and **authenticated with Poly1305**,
then grouped into **pack files of about 16 MiB**: a few large files instead
of millions of small ones, which is what cloud and network storage handle
best. Storage only ever sees encrypted packs, never your file names or
contents. Each job's repository has its own random password, kept in the
hub's vault.

**2. Sent over an authenticated, encrypted channel.**

| From → to | Protocol | Protection |
|---|---|---|
| Agent → hub | HTTPS, **mutual TLS** (TLS 1.2 / 1.3) | The hub's own certificate authority. Every agent has its own client certificate (revocable), and the hub's key is pinned when the agent is installed. |
| Hub → S3, B2, Azure, GCS, Google Drive, OneDrive | The provider's HTTPS API | Provider credentials stay on the hub, in the vault, and reach the tools only through their environment. |
| Hub → SFTP | SSH | Key authentication and **strict host-key checking**: the host key is confirmed by you, and a changed key is refused. |
| Hub → rest-server, WebDAV, Nextcloud | HTTPS (HTTP only if you enter an `http://` address) | Account password in the vault; a rest-server can be **append-only**. |
| Hub → NFS, SMB | The share's own protocol | The data inside is already encrypted by restic. |
| Hub → linked hub | HTTPS with the other hub's **key pinned** at pairing | Pairing with a code both admins compare. No certificate authority is trusted, so nothing else is accepted. |
| You → hub (web UI, API) | HTTPS (TLS 1.2 / 1.3) | Roles, two-factor sign-in, rate limits, audit log. |

**3. Locked against tampering at the far end.** Agents never hold storage
credentials. They write through the hub's **append-only relay**, which can
add backups but never delete or overwrite them, so a compromised server
cannot erase its own history. Only the hub prunes, after its own safety
checks. Scheduled checks read a rotating twelfth of the data back each time,
so in time every pack is read and verified.

### Speed limits and weak connections

- **Bandwidth limit per backup job.** In the job wizard, under *Options*, tick
  *Limit the network speed* and set **Upload** (backups) and **Download**
  (restores and checks) in Mbit/s, from 0.13 Mbit/s up; leave either empty for no limit.
  The limit applies whenever the job's data crosses the network: network and
  cloud storage, linked hubs, and every job that runs on an agent. USB disks
  and folders on the hub always run at full speed.
- **Retries, then a clear answer.** Short drops are retried automatically.
  If the storage stays unreachable for 10 minutes (configurable), the job
  stops, is marked failed with the reason, and you are notified. A
  connection that goes silent for 30 minutes counts as hung and is stopped
  the same way. SFTP links are checked every 15 seconds.
- **Nothing half-written, nothing sent twice.** A backup that is cut off
  records no broken snapshot. The chunks it already uploaded stay, and the
  next run skips them, so it continues instead of starting over.
- **A plan B.** When a job's storage is offline at backup time, the backup
  can go to a **fallback storage** and move over by itself, checked, once
  the storage is back. A run that cannot happen in its time window is shown
  as **missed** on the calendar, not silently dropped.

## Works with the monitoring you already run

MagpieBox fits into your existing tools instead of asking you to watch
another dashboard. Switch each one on in **Notifications › Remote
monitoring**:

| Standard | What it sends | Use it with |
|---|---|---|
| **OpenTelemetry (OTLP)** | Logs, metrics and a trace span per job | OpenTelemetry Collector, Grafana Cloud / Alloy, Datadog, New Relic, Honeycomb, Elastic, SigNoz |
| **Prometheus / OpenMetrics** | Metrics, scraped from `/metrics` | Prometheus, VictoriaMetrics, Grafana (dashboard and alert rules included), Zabbix, Netdata |
| **Syslog** (RFC 5424, UDP / TCP / TLS) | Events and log lines | rsyslog, syslog-ng, Graylog, Splunk, Wazuh, your NAS's log center |
| **SNMP** (v1 / v2c / v3) | Polled figures and traps, with a MIB | Zabbix, LibreNMS, PRTG, Nagios / Icinga, OpenNMS |
| **Webhooks and chat** | Alerts | Slack, Teams, Discord, Google Chat, PagerDuty, Mattermost, any HTTP endpoint (signed) |

A **heartbeat** to Uptime Kuma, healthchecks.io or Gatus covers the one thing
a hub cannot report itself: being switched off. Details:
[docs/monitoring.md](docs/monitoring.md).

## Get started in five minutes

On a fresh Debian 13 or Ubuntu 24.04 machine (amd64; on arm64, [build from source](#build-from-source)):

```sh
curl -fsSLO https://github.com/3rfanabedi/MagpieBox/releases/latest/download/install.sh
sudo bash install.sh
```

The installer sets up everything MagpieBox needs (restic, rclone, the hub
and its service), starts it, and prints the address and a one-time setup
token. Open the address in your browser and the setup wizard walks you
through the rest: your admin account, your first disk or storage, your
first backup job.

Prefer a dedicated box? Use the **installer ISO**: write it to a USB
stick, boot, answer a few questions, done.

<p align="center">
<a href="https://github.com/3rfanabedi/MagpieBox/releases/download/v1.2.4/magpiebox-1.2.4-amd64.iso"><b>Download the installer ISO (1.2.4, amd64)</b></a> ·
<a href="https://github.com/3rfanabedi/MagpieBox/releases/download/v1.2.4/SHA256SUMS">SHA256SUMS</a> ·
<a href="https://github.com/3rfanabedi/MagpieBox/releases/download/v1.2.4/SHA256SUMS.sig">signature</a> ·
<a href="https://github.com/3rfanabedi/MagpieBox/releases">all releases</a>
</p>

A new ISO comes with each new version (1.3.0, 1.4.0, …). Every change in
between is published at once as a small update (1.2.5, 1.2.6, …, each
explained in the [changelog](CHANGELOG.md)) without an ISO: a hub installed
from the ISO gets them as updates. The hub checks GitHub once a day and
says on its Overview when a new version is available (details in
*Settings › Updates*); upgrade with one command on the hub:

```sh
sudo mbctl upgrade
```
Full guide: [docs/guide/install.md](docs/guide/install.md).

## Security you can check

[![security assessment](docs/security/assets/badge.svg)](SECURITY-ASSURANCE.md)

MagpieBox went through **119 security tests across 20 areas**, mapped to
OWASP ASVS 4.0.3, the OWASP Web Security Testing Guide, the OWASP API
Security Top 10, NIST SP 800-115 and the CIS Debian benchmark. Version
1.2.2: **all 119 passed**, with no open critical, high, medium or low
finding (one informational item stayed open; it is fixed in 1.2.3). It took work to get there:
1.2.0 passed 94; its 10 findings (2 high) were fixed in 1.2.1, the 1.2.1
re-test found 4 more and reopened one; all were fixed in 1.2.2 and every fix
was tested again live. 1.2.3 to 1.2.12 add the features listed in the
[changelog](CHANGELOG.md); they are covered by the automated tests, and
the next re-test will include them.
Every finding is published, with its fix.

- The full report, by standard and area: [`SECURITY-ASSURANCE.md`](SECURITY-ASSURANCE.md)
- Method, runbook and findings: [`docs/security/assessment/`](docs/security/assessment/)

This is an AI-assisted self-assessment, not an independent audit or a
certification. Releases and installers are signed: `install.sh` refuses
any download whose checksums are not signed by the MagpieBox release key
(fingerprint `SHA256:QMCjMP/c/hmlrCboJpLYy5cg/o7zzBnoJS1wRe4/wuE`,
[`packaging/release-signing-key.pub`](packaging/release-signing-key.pub)).
See [Check the download first](docs/guide/install.md#check-the-download-first-recommended).
The Windows installer is not Authenticode-signed yet.

## Documentation

**[The help](docs/help/README.md)**: every page of the app, step by step, with
screenshots, from the first sign-in to linking two sites. Each page of the
app has a **Help** link (top right) to its own section.

| Guide | For |
|---|---|
| [Install](docs/guide/install.md) | Installing, first setup, upgrading |
| [Operate](docs/guide/operate.md) | Daily use: disks, storage, jobs, agents, disk tools |
| [Recover](docs/guide/recover.md) | Restoring files, machines, and the hub itself |
| [Runbooks](docs/guide/runbooks.md) | What each alert means and what to do |
| [Troubleshoot](docs/guide/troubleshoot.md) | When something does not work |
| [Releases](docs/guide/releases.md) | For maintainers: making, signing and checking releases |

## Why this project

MagpieBox grew out of the open-source tools that keep small labs and
offices running. It is free for everyone to use, study and improve, as a
way of giving something back to that community. Ideas, bug reports and
contributions are welcome.

## Build from source

```sh
cargo build --release -p mb-hub -p mbctl
sudo install -m 755 target/release/mb-hub target/release/mbctl /usr/local/bin/
sudo install -D -m 640 packaging/hub.toml.example /etc/magpiebox/hub.toml
sudo install -m 644 packaging/systemd/mb-hub.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now mb-hub
sudo cat /var/lib/magpiebox/setup-token
```

Then open `https://<host>:8443/setup`. The browser warns about the
certificate until you trust `/var/lib/magpiebox/tls/ca.crt`. A throwaway
demo hub: `./scripts/demo-phase1.sh`.

Backups need restic 0.18.0 or newer.

Every program the hub's features use (database clients, rclone, NFS/SMB,
FUSE, disk and SNMP tools) is listed in
[`packaging/hub-tools.txt`](packaging/hub-tools.txt); the installer puts
them all in place. On a hub built from source, install them with
`sudo bash packaging/install.sh --tools-only`. Passwords, keys and tokens are kept in the vault
and only written to a private per-job directory under `/run` while a job
runs. With the packaged systemd unit the hub can
read the whole system but only write its own directories; to restore
elsewhere, add a `ReadWritePaths=` (see the comment in the unit file).

## Repository layout

| Path | Contents |
|---|---|
| `crates/mb-core` | Domain types, IDs, state machines, errors (no I/O) |
| `crates/mb-planner` | Pure planning logic: disk selection, retention, forecasts |
| `crates/mb-restic` | Wrapper around the `restic` binary |
| `crates/mb-disk` | Device providers, identification, format, mount, SMART, eject |
| `crates/mb-proto` | API / event / peer protocol types |
| `crates/mb-notify` | Notification channels and routing |
| `crates/mb-hub` | Hub server; web app in `crates/mb-hub/ui` (MagpieBox design system, see its README); setup and sign-in pages in `crates/mb-hub/templates` |
| `crates/mb-agent` | Agent for source servers |
| `crates/mbctl` | Admin CLI |
| `docs/` | The help (`docs/help`), user guides, architecture decisions (ADRs), monitoring, security assessment |
| `packaging/` | Install script, systemd units, example configuration, Windows installer |
| `scripts/` | Demo and helper scripts |
| `spikes/` | Throwaway spike code (not part of the product workspace) |

## Development

Requires `rustup`; the toolchain version is pinned in `rust-toolchain.toml`.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
cargo deny check        # licences, RustSec advisories, sources
```

The CI workflow runs the same checks on amd64 and arm64, plus a gitleaks secret scan.

## Contributing

Bug reports, ideas and pull requests are welcome: see
[CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md).
Report security problems privately, as described in [SECURITY.md](SECURITY.md).
What changed in each release: [CHANGELOG.md](CHANGELOG.md).

## Licence

[AGPL-3.0](LICENSE). Design decisions: [`docs/adr/`](docs/adr/).
