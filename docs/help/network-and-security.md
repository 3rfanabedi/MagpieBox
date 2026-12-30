# Network and security

What MagpieBox needs from the network, how your data is packed, encrypted
and sent, how to limit the speed of backups, and what happens on a slow or
unstable connection.

← [Settings](settings.md) · [Help home](README.md)

## Ports

| Direction | Port | Needed for |
|---|---|---|
| Your browser → hub | 8443/TCP | The web interface and the API (HTTPS) |
| Machine with the agent → hub | 8444/TCP | Agents. The agent only connects out: nothing on the machine needs to be reachable. |
| Hub ↔ linked hub | 8443/TCP, both ways | [Linked hubs](sites.md) |
| Hub → storage | the storage's own port (SSH 22, HTTPS 443, SMB 445, NFS 2049, …) | [Online storage](storage.md) |
| Hub → GitHub | 443/TCP, once a day | Looking for updates (can be turned off) |

The ports are set in `/etc/magpiebox/hub.toml` (`[server] listen`,
`[agents] listen`). When agents or linked hubs reach the hub by another name
or address (NAT, VPN), set `[agents] public_url` and `[peers] public_url`.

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

## Speed limits

- **Bandwidth limit per backup job.** In the job wizard, under *Options*, tick
  *Limit the network speed* and set **Upload** (backups) and **Download**
  (restores and checks) in Mbit/s, from 0.13 Mbit/s up; leave either empty for no limit.
  The limit applies whenever the job's data crosses the network: network and
  cloud storage, linked hubs, and every job that runs on an agent. USB disks
  and folders on the hub always run at full speed.
- **Agents** apply the limits from version 1.2.8 on; older agents run at
  full speed until they are upgraded (from the machine's page).
- **Where to see it:** the job's page shows *Network speed* under its
  options. In the API a job has `bandwidth`:
  `{"upload_kib": 2441, "download_kib": 0}` (KiB/s, 0 for no limit; 1 Mbit/s
  is about 122 KiB/s).
- **Choosing a value:** leave room for everything else on the line. On a 50
  Mbit/s upload shared by an office, 20 Mbit/s for a daytime backup is
  polite; at night, no limit. A job that must finish overnight needs at
  least *data changed per day ÷ hours available*.

![The speed limit in the job wizard](img/job-new-options.webp)

## Weak and unstable connections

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

## The web interface

HTTPS with a certificate the hub makes from its own certificate authority
(or your own certificate: `[server] tls = "files"`). Passwords of at least
12 characters, two-factor sign-in, roles, rate limits on sign-in, and every
change in the [audit log](activity-logs.md#audit-log). Releases are signed:
the installer and `mbctl upgrade` refuse a download whose signature does not
match the MagpieBox release key.

The security assessment and its findings: [SECURITY-ASSURANCE.md](../../SECURITY-ASSURANCE.md).

---
← [Settings](settings.md) · [Help home](README.md)
