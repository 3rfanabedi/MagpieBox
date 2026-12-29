# Installing MagpieBox

MagpieBox runs on one machine (the **hub**): a small server, a mini PC or a
virtual machine, with the USB port(s) your backup disks plug into. It
needs:

- **Debian 13** or **Ubuntu 24.04**, amd64 or arm64, with systemd;
- 1 GB of memory and 2 GB of free disk space for the programs and the
  catalog (the catalog of a large installation: about 145 MB per million
  files in the search index, see *Sizing* below);
- ports **8443** (web interface and API, HTTPS) and, for agents on other
  machines, **8444**. Linked hubs use 8443 too.

Run it on a dedicated machine or VM, not in a container: it formats,
mounts and powers down USB disks (ADR-000).

## Option 1: the install script (an existing Debian or Ubuntu)

On the machine, as root:

```sh
curl -fsSLO https://github.com/3rfanabedi/MagpieBox/releases/latest/download/install.sh
sudo bash install.sh
```

### Check the download first (recommended)

Every release is signed. `SHA256SUMS` lists the checksum of each release
file and `SHA256SUMS.sig` is an SSH signature of it by the MagpieBox release
key, whose public half is
[`packaging/release-signing-key.pub`](../../packaging/release-signing-key.pub)
in the source repository. Check `install.sh` before you run it:

```sh
base=https://github.com/3rfanabedi/MagpieBox/releases/latest/download
curl -fsSLO $base/install.sh -O $base/SHA256SUMS -O $base/SHA256SUMS.sig
curl -fsSL https://raw.githubusercontent.com/3rfanabedi/MagpieBox/main/packaging/release-signing-key.pub \
  | awk '{print "magpiebox-release " $1 " " $2}' > allowed_signers
ssh-keygen -Y verify -f allowed_signers -I magpiebox-release -n magpiebox-release \
  -s SHA256SUMS.sig < SHA256SUMS
grep ' install.sh$' SHA256SUMS | sha256sum -c -
```

Both must say `Good` / `OK`. Compare the key's fingerprint
(`ssh-keygen -lf packaging/release-signing-key.pub`) with the one published
in the repository README. After that, `install.sh` carries the key and
checks everything it downloads itself: a tarball or checksum file that is
not signed by that key is refused before anything is unpacked.
`--skip-signature` installs a build you made yourself.

It installs what MagpieBox needs from your distribution (smartmontools,
the XFS, NFS and SMB tools, FUSE, ssh), restic 0.18 or newer (Debian's
package, or the official binary that comes with MagpieBox where the
distribution's is too old, as on Ubuntu 24.04), rclone (pinned version,
checksum checked), the hub and the `mbctl` command, then starts the hub and
prints:

```
==> MagpieBox 0.9.0 is running

  Open   https://192.0.2.10:8443/setup
  Setup token (one use): <REDACTED:setup token>
```

Without internet access on the hub, download the release tarball for its
processor (`magpiebox-<version>-linux-amd64.tar.gz` or `-arm64`) and
`SHA256SUMS` from the release page, check it with
`sha256sum -c --ignore-missing SHA256SUMS`, unpack it and run
`sudo ./install.sh` inside. Packages still come from the distribution's
mirror (a local mirror works).

### Everything is installed with the hub

The hub needs nothing more after the installer: every program a feature
uses is installed with it, and every upgrade installs what a new feature
needs. The list is [`packaging/hub-tools.txt`](../../packaging/hub-tools.txt)
(on a hub: `/usr/local/share/magpiebox/hub-tools.txt`):

- disk tools (SMART, formatting, checks), NFS and SMB, FUSE, the SSH
  client, rclone (pinned, checksum checked) and restic (in the release);
- the database clients that back up a server over the network:
  PostgreSQL (the newest client, from PostgreSQL's own repository
  apt.postgresql.org: it also backs up every older server), MariaDB/MySQL,
  SQLite, Redis/Valkey, etcd, Firebird, and, downloaded from their vendors
  with checksums checked, the MongoDB Database Tools, mongosh and the
  InfluxDB 2 CLI;
- net-snmp: `snmptrap` for trap channels, and `snmpd`, which stays off
  until you turn SNMP polling on in Settings › Monitoring.

SQL Server, Oracle, ClickHouse, Elasticsearch/OpenSearch, Neo4j and
Cassandra write their backup files on the database server's own disk, so
their tools run there, through the agent on that machine; the hub does not
install them.

**Settings › About this hub › Tools on this hub** shows each program and
where it is; *Needs attention* on the Overview says when one goes missing.
To put them back, on the hub:

```
sudo bash /usr/local/share/magpiebox/install.sh --tools-only
```

The downloaded tools live in `/usr/local/lib/magpiebox/tools` (about
260 MB), linked from `/usr/local/bin`; the PostgreSQL repository is
`/etc/apt/sources.list.d/magpiebox-pgdg.sources`, pinned so that only the
PostgreSQL client comes from it. `--uninstall` removes both (distribution
packages stay).

Useful options (`bash install.sh --help` lists them all):

| Option | |
|---|---|
| `--version 0.9.0` | a specific release |
| `--site-name "Head office"` | the site's first name (default: the host name; asked again at setup, and changeable in Settings) |
| `--keep-rpcbind` | leave `rpcbind` running. By default the installer turns it off, because it listens on port 111 on every interface. NFSv4 storage never needs it, and NFSv3 storage is mounted with `nolock` (restic locks with its own files). Only an NFSv3 share whose options ask for `lock` needs it |
| `--tools-only` | install or repair only the programs the hub uses (below), then stop |
| `--restore-from /dev/sdb1` | rebuild a lost hub instead of setting up a new one (see [recover.md](recover.md)) |
| `--no-start` | install only |

## Option 2: the installer ISO (a new machine or VM)

`magpiebox-<version>-amd64.iso` installs Debian 13 and MagpieBox in one go.
It comes with each new version (1.3.0, 1.4.0, …), not with the fix
releases in between (1.3.1, 1.3.2): take the newest release that has one,
then upgrade from the web UI or with `sudo mbctl upgrade`.
Write it to a USB stick (`dd if=magpiebox-….iso of=/dev/sdX bs=4M`, or a
tool such as Balena Etcher), or attach it to a VM, and boot it (BIOS or
UEFI). Choose **Install MagpieBox … (erases a disk)**; the menu waits for
you, nothing starts by itself. It asks for:

1. your location (the country: it sets the time zone and the locale;
   *other* lists every country);
2. the keyboard (the country's layout is preselected);
3. the root password, twice (do set one: this installation makes no
   other user, so an empty password leaves no way to sign in on the
   machine);
4. the time zone, only where the country has several;
5. the disk to install on, when the machine has more than one, and then,
   before anything is erased, **"Write the changes to disks?"**, listing
   what will be formatted (the default answer is *No*: choose *Yes* only if
   that disk may be wiped).

Everything else is answered for you: English, network by DHCP, the
`deb.debian.org` mirror, standard system tools and an SSH server.
The installer needs the network (it fetches Debian's packages). After the
reboot MagpieBox installs itself (a few minutes) and the console shows the
setup address and token. Without network at that moment it tries again at
the next boot (`/var/log/magpiebox-install.log` says why).

For another language or your own partitioning, choose the plain *Install*
entry to install Debian yourself, then use the install script.

## First setup

Open the address shown (`https://<hub>:8443/setup`). The browser warns about
the certificate: the hub makes its own certificate authority. Compare the
fingerprint the browser shows for the certificate with the one in
`journalctl -u mb-hub` (`hub TLS CA … sha256=…`), then accept it, or better trust
`/var/lib/magpiebox/tls/ca.crt` on your computers. With your own
certificate, set `[server] tls = "files"` and `cert_file`/`key_file`.

The setup token is on the console after an ISO install, at the end of
`install.sh`'s output, and in `/var/lib/magpiebox/setup-token` (root only).
Each part of the setup page has a *?* section that explains it.

The setup asks for the **site name** (what people call this hub, such as
"Head office"; shown in notifications, on disk labels and to linked hubs;
rename it any time in **Settings › About this hub**), the first
administrator and the **vault passphrase** (at least 12 characters). The vault keeps every repository password,
encrypted with it. Choose:

- **Auto-unlock** (default): the hub unlocks the vault itself after a
  reboot, so scheduled backups run unattended. Someone who takes the whole
  machine can read the vault.
- **Passphrase only**: after each reboot an admin unlocks the vault; until
  then backups wait (`vault.locked`).

Then, in this order:
1. **Settings › My account**: turn on two-factor sign-in.
2. **Notifications**: add a channel (email, ntfy, Telegram, Gotify,
   WhatsApp, webhook) and a route (`*`, warning and above), and *Test* it.
3. **Devices**: allow the USB port or enclosure your backup disks use, plug
   in a disk, *Run the quick scan* on its page, then *Approve and
   format…*, print its label.
4. **Disks & storage › Online storage › Add storage**: where backups are
   kept besides USB disks (step 3): a folder or mounted share, a NAS share,
   SFTP server, rest-server, S3 bucket or cloud drive. Fill in the details
   and press **Test connection**: the hub tries them before anything is
   saved and says what to change if they do not work; *Save* opens only
   once the test passed. For Nextcloud, ownCloud and other cloud drives
   you then pick the folder. Nextcloud's WebDAV address ends in
   `/remote.php/dav/files/<user>/` (Files › Settings shows it); use an app
   password.
5. **Sources › Add a source**: what to back up: this hub's folders, a
   machine with the agent, a database server, a hypervisor or
   virtualization server (each tested before it is saved), or storage you
   added in step 4 whose files should be backed up too. Storage that also
   keeps backups may be picked; you get a reminder, and MagpieBox leaves
   its own backup folders on it out.
6. **Backup jobs**: a source, the storage to keep the backups on, when, and
   the backup type (incremental, full, or full every few days).
7. **Settings › Recovery Kit**: print it and keep it offline. It is what
   you need if the hub is ever lost.

## Upgrading

The hub looks once a day on GitHub (and nowhere else) for a newer signed
release and says so in its health list and on
**Settings › Updates**, with the release notes (a security fix is a
warning). It sends nothing about your site; turn it off
there if you want no outside calls.

To upgrade, on the hub:

    sudo mbctl upgrade            # the newest release
    sudo mbctl upgrade --check    # only say what would be installed

`mbctl` checks the release's signature itself before it runs anything,
then runs that release's installer. Without internet, download the
release's tarball, `SHA256SUMS` and `SHA256SUMS.sig` elsewhere and run
`sudo mbctl upgrade --tarball magpiebox-X.Y.Z-linux-amd64.tar.gz`.
Options after `--` go to the installer (`sudo mbctl upgrade -- --wait 30`).

Running the install script again does the same (`sudo bash install.sh`,
or a newer release folder's `./install.sh`). Before it stops anything it
checks:

- the release's signature (as on a new install);
- that the release is newer than the installed one (an older one is
  refused: `--rollback` is the way back);
- that the new version accepts your `/etc/magpiebox/hub.toml` and the hub's
  database;
- that there is room for the new release next to the old one and for a copy
  of the database;
- that nothing is running: if a backup, a restore or a disk format is
  running, it waits for it (up to 2 hours, `--wait MINUTES` changes that),
  and the hub starts no new job while it waits. Run by hand, it asks
  whether to wait, go ahead now or cancel. `--force` goes ahead and cuts
  the work off.

If one check fails, nothing was changed and the hub keeps running.

Then it stops the hub, copies its database to
`/var/lib/magpiebox/pre-upgrade/`, switches to the new version in one step
and starts the hub, which updates its database by itself. Jobs that were
waiting to start, start after the restart. Your `/etc/magpiebox/hub.toml`
is kept. Disks, storage and repositories need no change.

**If the new version does not start**, the installer goes back to the
previous one by itself (programs, services and the database copy) and
shows the hub's log. The hub keeps running the version it ran before.

**After a power cut or a crash during an upgrade**, run the same command
again: each version lives in its own folder
(`/usr/local/lib/magpiebox/releases/`), and the switch between them is a
single step, so the machine always has one whole version.

To go back by hand: `sudo mbctl upgrade --rollback` (or
`sudo bash install.sh --rollback`). It reinstalls the
previous version completely (programs, the disk helper's service or its
absence, the agent files) and the database copy from before the upgrade.
Changes made since the upgrade, such as new snapshots in the catalog, are
lost from the catalog; the snapshots themselves stay on the disks and
reappear at their next check. To return to the newer version, run the
install script again.

A database made by a newer version is refused by an older one (it says so
and does not start): that is what `--rollback`'s database copy is for.

## Uninstalling

`sudo bash install.sh --uninstall` removes the programs and the service and
keeps `/etc/magpiebox` and `/var/lib/magpiebox`. Add `--purge` to delete
them too (you type `purge`): the catalog and the vault are gone then, but
the backups on disks and storage stay readable with the Recovery Kit and
plain restic.

## Sizing

| | |
|---|---|
| Memory | the hub itself: about 25 MB (measured on the development hub after 17 hours); a running restic job adds what restic needs (hundreds of MB for millions of files) |
| Hub disk | the catalog grows with snapshots and the file-name index: about 145 bytes per file per indexed copy (145 MB per million files); restic's cache in `/var/lib/magpiebox/restic` |
| CPU | modest; restic's encryption and compression dominate during backups (arm64 builds exist; not yet tested on a small board) |

## Files

| Path | |
|---|---|
| `/usr/local/bin/mb-hub`, `mbctl` | the programs (links into the current release) |
| `/usr/local/lib/magpiebox/` | `releases/` (the current and the previous version, each with its programs, services and the agents offered to other machines; `current` and `previous` point at them), bundled restic in `bin/` (if used) |
| `/etc/magpiebox/hub.toml` | configuration (every key: `/usr/local/share/magpiebox/hub.toml.example`) |
| `/var/lib/magpiebox/` | catalog (`hub.db`), keys, TLS, the hub's own backups (`self-backup/`) |
| `/etc/systemd/system/mb-hub.service` | the service: `systemctl status mb-hub`, logs `journalctl -u mb-hub` |
| `/etc/systemd/system/mb-diskd.service` | the disk helper, which formats, mounts and reads SMART for the hub (the hub has no mount rights): `systemctl status mb-diskd`, logs `journalctl -u mb-diskd` |
