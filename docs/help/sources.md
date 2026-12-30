# Sources

A source is something MagpieBox backs up from. Add it once; then one or more
[backup jobs](backup-jobs.md) say what to take from it, where to keep it and
when.

← [Online storage](storage.md) · [Help home](README.md) · Next: [Backup jobs](backup-jobs.md) →

![The Sources page](img/sources.webp)

The tiles show how many sources are ready, how many machines are online,
and sources no job backs up yet. The tabs filter by kind: **This hub**,
**Machines**, **Databases**, **Hypervisors**, **Storage**. Each source lists
the backup jobs that use it.

## Add a source

**Sources › Add a source** (admins). Every kind is tested before it is
saved.

![The kinds of source](img/source-new.webp)

| Kind | Backs up | Set up |
|---|---|---|
| **Folders on this hub** | The hub's own disks and the shares its system mounts | Nothing: it is always there. |
| **Another machine** | That machine's folders, and its VMs and containers when it is a hypervisor (Proxmox VE, KVM/libvirt, Incus, LXD, Hyper-V, VirtualBox) | Install the agent (below). |
| **A database server** | PostgreSQL, MySQL/MariaDB, SQL Server, Oracle, MongoDB, Redis, SQLite, ClickHouse, Cassandra, CouchDB, Elasticsearch/OpenSearch, InfluxDB, Neo4j, etcd, Firebird, with their own tools | A login for backups; the tools run on the hub or on an agent. |
| **A hypervisor or virtualization server** | Hyper-V over SSH, an XCP-ng pool, VMware ESXi or vCenter | Reached through an agent; nothing is installed on the hypervisor. |
| **Storage you already added** | The files on a NAS share, SFTP server, bucket or cloud drive | Pick it; it is read-only while a job reads it. |

## A machine with the agent

The agent is a small program on the machine you back up. It runs the
backups there and sends the data, encrypted, to the hub. It **only connects
out** to the hub (port 8444): nothing on the machine needs to be reachable.

1. **Another machine › Next.** Give it a name (for example `pve-01`) and
   how long the install command stays valid (24 hours by default).

   ![Naming the machine](img/source-new-machine.webp)

2. **Make the install command.** Choose what the machine runs:
   - **Linux**: run the command as root. It needs `curl`.
   - **Windows (PowerShell)**: run it in PowerShell as Administrator
     (Windows 10 1803 or newer, Server 2019 or newer).
   - **Windows (MSI)**: for RMM tools or group policy.

   ![The install command for the agent](img/source-new-machine-command.webp)

   The command downloads the agent from the hub, checks the hub's key (the
   `--pin` in the command), enrols with a one-time token and starts the
   agent service. The token works once and expires.

3. The page notices by itself when the machine connects. **Next** tests it
   and lists what it found (folders, VMs, containers, databases).

**Requirements:** the machine reaches the hub on port 8444 (through a VPN or
port forward across sites); the clocks of both are correct; root on Linux
or Administrator on Windows. See [Network and security](network-and-security.md#ports).

### A machine's page

Open it from Sources. Tabs: **Overview** (state, version, last contact),
**Link to the hub** (the connection, a link test with speed and delay, and
an estimate of backup sizes) and **Backup jobs** (the jobs that run there).

- **Upgrade to …** (admins): after the hub is upgraded, its agents show
  *upgrade available* or *upgrade needed*. The agent fetches the new
  version from the hub, checks its signature, restarts and goes back by
  itself if the new version cannot reach the hub.
- **Revoke**: the machine's certificate stops working at once; its backups
  stay. Enrol it again with a new install command.

A machine that has not been in touch for 10 minutes is **offline**
(`agent.offline`). On the machine: `systemctl status mb-agent` (Linux) or
the *MagpieBox agent* service (Windows).

## A database server

**A database server › Next.** Choose the engine and fill in:

- **Tools run on**: the hub, or an agent on (or near) the database server.
  The database's own tools are used (`pg_dump`, `mysqldump`, `sqlcmd`,
  `mongodump`…); the hub has them preinstalled, an agent uses the ones on
  its machine.
- **Address**: host and port as seen from where the tools run; empty for
  the local server.
- **User and password**: best a login made only for backups, with read
  rights (and restore rights if you restore through MagpieBox). The
  password is kept in the vault.
- Engine-specific fields, each explained by its *?*: TLS, authentication
  database, Oracle's directory object, Elasticsearch's snapshot folder…

![A database server's connection](img/source-new-database.webp)

**Test** lists what the account can see, so a missing right shows up before
the first backup. In the backup job you then choose all databases or some,
the method (a logical dump, or the physical methods the server offers, as
the test found them) and, for PostgreSQL, MySQL/MariaDB, SQL Server and
MongoDB, **point in time**: the change log (WAL, binary log, log backup or
oplog) is saved at every run and a full backup only every few hours, so you
can restore to any moment. Schedule such a job often, for example every 15
minutes.

## A hypervisor

Hyper-V over SSH (with a key made for it), an XCP-ng pool through its API,
or VMware ESXi (SSH) or vCenter (vSphere API). An agent that can reach the
hypervisor does the work; add that agent first. Backup jobs then pick all
guests or some, as a snapshot (running) or stopped.

## Storage as a source

Storage you added under [Online storage](storage.md) can also be backed up:
the files on a NAS, an SFTP server, a bucket or a cloud drive. Pick it under
*Storage you already added*. When that storage also keeps backups, you get a
reminder, and MagpieBox leaves its own backup folders out. **Not a source**
stops offering it (it stays under Disks & storage).

## Change or remove

Database servers and hypervisors have **Edit** (tested again before saving)
and **Remove**. Machines with the agent are managed on their own page.
Removing is refused while a backup job uses the source.

---
← [Online storage](storage.md) · [Help home](README.md) · Next: [Backup jobs](backup-jobs.md) →
