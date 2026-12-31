# Troubleshooting

Start with the **Overview** page: it lists everything the hub knows is
wrong, each with a button to the place to fix it. Notifications have their
own page: [runbooks.md](runbooks.md).

## Where to look

| | |
|---|---|
| The hub's log | `journalctl -u mb-hub` (`-f` to follow, `-b` this boot, `--since "-1h"`) |
| More detail | `systemctl edit mb-hub`, add `Environment=MB_LOG=debug` under `[Service]`, restart; remove it afterwards |
| A job's log | its page (Backup jobs › a job › its runs, or Activity logs) |
| Who did what | Activity logs › Audit log |
| Notification delivery | Notifications › a channel › Delivery log |
| Health for monitoring | `https://<hub>:8443/healthz` (no sign-in), `/metrics` (see [monitoring](../monitoring.md)) |
| The installer | `/var/log/magpiebox-install.log` (ISO first boot); the install script prints to the terminal |

## Installation and start

**The console shows "systemd-ssh-generator: Failed to query local AF_VSOCK
CID: Cannot assign requested address".** Harmless: Debian 13's systemd
looks for a vsock device (SSH from the VM's host) at every boot and every
service reload, and a VM without one (Proxmox, KVM, most clouds) prints
this. Since 1.2.11 the installer turns that generator off on such a hub;
SSH is not affected. Upgrade (`sudo mbctl upgrade`), or on an older hub:
`sudo mkdir -p /etc/systemd/system-generators && sudo ln -s /dev/null
/etc/systemd/system-generators/systemd-ssh-generator && sudo systemctl
daemon-reload`.

**The setup page says the token is wrong.** It is in
`/var/lib/magpiebox/setup-token` (one line, one use). It is removed once
the first administrator exists; after that, sign in instead.

**"… is not installed on this machine", or *Needs attention* says a
program is missing.** Every hub gets every program its features use from
the installer (Settings › About this hub › Tools on this hub lists them).
One that went missing (removed by hand, an interrupted download) comes
back with, on the hub:
`sudo bash /usr/local/share/magpiebox/install.sh --tools-only`. A
download that failed during an upgrade is retried the same way. When the
message comes from an agent, the program is missing on that machine: the
agent uses the tools installed next to the database there.

**The browser refuses the certificate.** The hub makes its own certificate
authority at first start. Trust `/var/lib/magpiebox/tls/ca.crt` (import it
as an authority in the browser or the system), or set your own certificate
(`[server] tls = "files"`). A name you use to reach the hub that is not in
the certificate: add it to `[server] public_names` and restart (the
certificate is made again).

**Behind a reverse proxy or tunnel, everyone is locked out after a few
wrong passwords, and the audit log shows the proxy's address.** The hub
sees the proxy as the visitor. Set `[server] trusted_proxies` to the
proxy's address as the hub sees it (`["127.0.0.1"]` for a proxy or tunnel on
the same machine) and restart: requests from it are then attributed to the
address in `X-Forwarded-For`. Sign-in is refused for 15 minutes after
`max_failed_logins` (10) wrong passwords from one address, or five times
that for one user name from anywhere. Every attempt counts until one
succeeds, and checking the current password elsewhere (changing it, turning
off two-factor, the Recovery Kit) counts the same way.

**A webhook, push service, OTLP collector or heartbeat on the hub machine
itself fails with "the address points at this machine".** Since 1.2.1 the
hub refuses to call 127.0.0.1, ::1 and link-local addresses (169.254.x.x),
so a web session cannot use it to reach services that only listen locally.
If the receiver really runs on the hub machine, set
`[security] allow_internal_targets = true` in hub.toml and restart.
Addresses on your network (192.168.x.x, 10.x.x.x, host names) need nothing.
Redirects are not followed: give the receiver's final address.

**`mb-hub` does not start.** `journalctl -u mb-hub -n 50` shows why. The
usual causes:
- *configuration*: unknown keys are refused on purpose; the message names
  the key. `mb-hub --config /etc/magpiebox/hub.toml check-config` checks it.
- *"database schema version … is newer than this MagpieBox build"*: an older
  version was installed over a newer one. Install the newer one again, or
  `install.sh --rollback` (which also puts back the database copy from
  before the upgrade).
- *address in use*: something else listens on 8443 or 8444; change
  `[server] listen` / `[agents] listen`.

**restic is not usable** (Overview). The hub needs restic 0.18.0 or newer at
`[backup] restic`. `restic version` shows which one is there; the install
script installs a suitable one.

## Vault

**Scheduled backups wait with "vault is locked".** Unlock it under
Settings › Vault. With *passphrase only* this is needed after every
restart; switch to auto-unlock there if the hub should run unattended.

**The vault passphrase is lost.** The hub keeps working while the vault is
unlocked, but after a restart it cannot be unlocked any more. With the
Recovery Kit's recovery code, `mb-hub restore --from <data dir>/self-backup/<newest>.mbhub
--replace --new-passphrase` (hub stopped) restores the newest local copy of
the hub and sets a new passphrase. Without the code, the backups stay
readable with the Kit's repository passwords and plain restic.

## Disks

**A disk is plugged in but nothing happens.**
1. Devices: is it listed? Press *Check for new disks* first: it asks the
   system to probe the USB disks again (it only reads). Still missing? The
   kernel did not see it: `lsblk` and `dmesg | tail` on the hub. In a VM,
   the USB device or port must be passed through to *this* VM: on Proxmox
   VE, Hardware › Add › USB Device, by port (*Use USB Port*) so that any disk
   plugged into it reaches the hub. Two VMs given the same port compete for
   it: only one gets the disk.
2. Listed as *not allowed*: add an allow-rule (port, enclosure model, or any
   USB).
3. Listed as *foreign* (has data): MagpieBox does not touch it until you
   run its quick scan (reads only) and *Approve and format…*.
4. A registered disk shows *hardware changed*: see the runbook for
   `disk.hardware_changed`.

**Eject is refused.** A job is running on it, or a linked hub is backing up
to it; the message says which. Wait or cancel the job.

**A disk was pulled out during a backup.** Plug it in again: the job can run
again, only what is missing is sent, and a lock the interrupted run left is
removed at the next check. If the check reports damage, the disk is
quarantined (runbook `disk.quarantined`).

**The same disk shows up twice / two disks with the same serial number.**
Some USB enclosures report one serial for every disk. MagpieBox tells disks
apart by the identity file it writes on each and the filesystem's UUID, not
by the serial alone; a disk whose identity does not match is mounted
read-only and flagged.

## Storage and connections

**`destination.unreachable`.** Destination page › *Test* shows what fails:
the network, the login or the path. SFTP: a changed host key is refused
until you confirm it on the destination page. rclone remotes (Nextcloud,
Google Drive, OneDrive): an expired or revoked token must be replaced
(set the connection's secret again on its page).

**A folder on the hub is refused with "read-only file system".** The hub's
service may write only its own folders, the shares it mounts itself, and
anything below `/srv`, `/mnt` and `/media`. For a folder elsewhere, allow
it: `systemctl edit mb-hub`, add `[Service]` and
`ReadWritePaths=/data/backups`, then `systemctl restart mb-hub`.

## Agents

**An agent is offline.** On that machine: `systemctl status mb-agent`
(Linux) or the *MagpieBox agent* service (Windows); it must reach the hub's
port 8444. Its log says whether the certificate was refused (revoked, or a
hub rebuilt with a new identity: enrol it again).

## Linked hubs

**Pairing does not show the other hub's request.** Both hubs must reach each
other's port 8443, and the address you give must be the one the other hub
can use (`[peers] public_url`). Sites › *Find hubs* looks for hubs on this
hub's own networks.

**A linked hub is marked *Paused*.** It answers, but runs a version this
hub cannot work with (`peer.paused`), or the other way round. Upgrade the
older of the two; the link resumes by itself. Upgrade linked hubs one at a
time: each version works with the one before it.

**A linked hub is marked stale.** It does not answer (`peer.unreachable`);
its last known state is shown. Check the network between the sites
(VPN tunnels with a small MTU: large transfers stall while small requests
work; clamp the MSS on the tunnel).

## Performance

**The hub is slow while a backup runs.** restic uses the CPU for
compression and encryption. On a small machine, schedule backups at night;
one job runs at a time.

**The catalog has grown large.** Each indexed copy costs about 145 bytes per
file. `du -sh /var/lib/magpiebox/hub.db`; the Reports page shows the
destinations' growth.

## Getting help

Open an issue at <https://github.com/3rfanabedi/MagpieBox/issues> with the
version (`mb-hub --version`), the OS, what you did, and the relevant part of
`journalctl -u mb-hub`. The log never contains passwords or tokens; check
for host names or paths you would rather not share.
