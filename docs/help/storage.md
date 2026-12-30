# Online storage

Network and cloud storage: always reachable, so backups to it run on
schedule without anyone plugging anything in. Add it once; every backup job
can then use it.

← [Disks & storage](disks.md) · [Help home](README.md) · Next: [Sources](sources.md) →

![Online storage on the Disks & storage page](img/disks-online.webp)

## Add storage

**Disks & storage › Online storage › Add storage** (admins). Three steps:

1. **Kind of storage**: pick one of the kinds below.
2. **Connection**: fill in the details and press **Test connection**. The
   hub tries them before anything is saved: it connects, checks the
   credentials and, for folders and shares, that it can write there. If
   something is wrong it says what to change; *Next* opens only once the
   test passed. Then **choose the folder** (below).
3. **Name and save**: a short name you will recognise, such as
   `office-nas`.

![The kinds of storage](img/storage-new.webp)

| Kind | You need | Notes |
|---|---|---|
| **Folder on this machine** | a folder path | An internal disk, or a share the operating system already mounts. |
| **NFS share** | server, export, optional folder inside it | Mounted only while a job runs (soft mount: a dead server fails the job instead of hanging it). |
| **SMB / Windows share** | server, share, user and password, optional folder | Mounted only while a job runs. |
| **SFTP (SSH)** | host, port, user, folder | MagpieBox makes an SSH key for this connection and shows its public key: add it to the server's `~/.ssh/authorized_keys`. You confirm the server's host key once. |
| **restic rest-server** | address, user and password | Tick *append-only* if the server runs with `--append-only`: MagpieBox then never deletes there. |
| **S3 or S3-compatible** | endpoint, bucket, access key, secret key, optional prefix | Amazon S3, MinIO, Wasabi, Cloudflare R2 and others. |
| **Backblaze B2** | bucket, application key id and key | Use a key restricted to this bucket. |
| **Azure Blob Storage** | account, key, container | |
| **Google Cloud Storage** | bucket, service account JSON key | |
| **Nextcloud, ownCloud or WebDAV** | WebDAV address, user, app password | Nextcloud's address ends in `/remote.php/dav/files/<user>/` (Files › Settings shows it). Use an app password. |
| **Google Drive**, **OneDrive** | sign in once (a token is made with `rclone authorize` on a computer with a browser) | |
| **Other rclone remote** | an rclone configuration | Any of the many services rclone supports. |

![SFTP connection details](img/storage-new-sftp.webp)

![S3 connection details](img/storage-new-s3.webp)

Passwords, keys and tokens are stored encrypted in the vault and are never
shown again. Leave a password empty when you change details to keep the
stored one.

## Choose the folder

Where on the storage MagpieBox keeps its backups:

- **Cloud drives** (Nextcloud, ownCloud, WebDAV, Google Drive, OneDrive,
  rclone) have a *Folder* step after the connection test.
- **A folder on this hub, NFS and SMB shares, SFTP, S3, B2, Azure and GCS**
  have **Choose a folder…** under the folder (or *Prefix*) field.

The picker lists the folders inside, and you can name a new one; a new
folder is made with the first backup. Each backup job can also choose its
own folder inside this one (see [Backup jobs](backup-jobs.md#4-store-on)).

Backups go to `<folder>/magpiebox/repos/<job>`. MagpieBox recognises this
folder and leaves it out when the same storage is also backed up as a
source.

## A storage's page

Open a storage from the list: its state and when it was last reached, how
full it is, whether it counts as **offsite** (cloud storage always does; tick
*Kept offsite* for a NAS in another building), which jobs keep backups on
it, and its checks.

![A storage's page](img/storage-page.webp)

| Action | What it does |
|---|---|
| **Test connection** | Connects again now and says whether it works. |
| **Verify now** | Checks the repositories on it, reading part of the data back. |
| **Change details** | The same steps as *Add storage*, without the kind: test, pick the folder, save. Point storage that holds backups only to the same data in its new place; a different place starts the backups from scratch. |
| **Remove** | Forgets the storage and its stored secret. Nothing on the storage is touched. Refused while a job uses it, and for storage that holds backups. |

## Checks

After every backup to online storage, the hub checks the repository's
structure and reads one twelfth of the data back, so in twelve runs all of
it has been read. Turn the read-back off per schedule for paid cloud storage
that charges for downloads. Storage that stops answering raises
`destination.unreachable` and recovers by itself when it answers again.

## Fallback storage

A schedule whose destination is a USB disk can name a **fallback**: an
always-online storage used when no destination of the schedule is connected
at the due time. The backup then goes to the fallback (a full backup there
the first time, and only if it fits) and moves to its destination by itself
when that is connected: copied, checked, then removed from the fallback. Set it on the schedule ([Schedules](schedules.md#when-jobs-run)).

## Storage at other sites

With [linked hubs](sites.md), the **At other sites** tab lists the storage
other hubs share with this one, as last synced, with how much space this
hub may use there. Backup jobs can store on it like on your own storage.

![Storage at another site](img/disks-sites.webp)

## Speed limits

Backups over the network can be limited per backup job: see
[Backup jobs › Options](backup-jobs.md#3-options) and
[Network and security](network-and-security.md#speed-limits).

---
← [Disks & storage](disks.md) · [Help home](README.md) · Next: [Sources](sources.md) →
