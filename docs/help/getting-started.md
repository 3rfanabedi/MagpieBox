# Getting started

From a fresh hub to the first verified backup, in seven steps. Each step
links to the page of this help that explains it in full.

[Help home](README.md) · Next: [Overview](overview.md) →

## Before you start

You need:

- a machine for the hub: **Debian 13 or Ubuntu 24.04**, amd64 (arm64 from
  source), 1 GB of memory and a few GB of disk; a small VM, a mini PC or an
  old laptop is fine. Not a container: the hub formats and powers down USB
  disks;
- at least one place for backups: a **USB disk**, a **NAS share**, an
  **SFTP server**, a **bucket** (S3, B2, Azure, Google Cloud) or a **cloud
  drive** (Nextcloud, Google Drive, OneDrive…);
- the ports **8443** (web interface) and, for machines with the agent,
  **8444** open towards the hub.

## 1. Install

On the hub, as root, download and run the install script, or boot the
installer ISO on a new machine. Both check the release signature before
anything is installed. The [install guide](../guide/install.md) has every
option. At the end it prints the address of the web interface and a
**setup token**.

## 2. First setup

Open `https://<hub>:8443/setup`. The browser warns about the certificate:
the hub makes its own. Compare its fingerprint with the one in the hub's
log (see the [install guide](../guide/install.md#first-setup)) and accept it.

The setup asks for:

- the **site name**: what people call this hub, such as *Home* or *Head
  office*. It is on disk labels, in notifications and shown to linked hubs;
  you can rename it later;
- the **first administrator** (user name and a password of at least 12
  characters);
- the **vault passphrase** (at least 12 characters). The vault keeps every
  backup password encrypted. Choose **auto-unlock** (backups run by
  themselves after a reboot) or **passphrase only** (an admin unlocks the
  vault after each reboot; safer if someone could take the whole machine).

**Write the vault passphrase down and keep it offline.** Then sign in.

## 3. Turn on two-factor sign-in and notifications

- **Settings › My account › Turn on two-factor**: scan the code with an
  authenticator app. See [Settings](settings.md#my-account-and-two-factor-sign-in).
- **Notifications › Add channel**: email, ntfy, Telegram, Slack, Teams… then
  **Routes › Add route** (`*`, *warning* and above) and **Send test**. See
  [Notifications](notifications.md).

![Adding a notification channel](img/notifications-add-channel.webp)

## 4. Add a place for the backups

**A USB disk** (kept offline, safe from ransomware):

1. **Disks & storage › Devices & allow-rules**: allow the USB port or the
   enclosure model your backup disks use (once).
2. Plug the disk in. It appears under *Needs attention* as a new disk.
3. Open it and press **Run the quick scan** (a minute or two, writes
   nothing).
4. **Approve and format…**: type the serial and size shown. The disk gets
   its name (MBX-01, MBX-02…). Print its label and stick it on.

![A new disk, checked and ready to format](img/disk-new-scanned.webp)

Already have files on the disk? Choose **Keep my files, use a folder**
instead: MagpieBox uses one folder on it and never formats it. See
[Disks & storage](disks.md#your-own-disk-with-your-files-on-it).

**Online storage** (a NAS, a server, the cloud): **Disks & storage ›
Online storage › Add storage**, pick the kind, fill in the details, press
**Test connection**, choose the folder, save. See [Online storage](storage.md).

![Choosing the kind of storage](img/storage-new.webp)

## 5. Say what to back up

**Sources › Add a source**: folders on this hub (nothing to set up), another
machine (install the agent with the command shown), a database server, a
hypervisor, or storage whose files should be backed up. Each is tested
before it is saved. See [Sources](sources.md).

![The kinds of source](img/source-new.webp)

## 6. Make a backup job

**Backup jobs › New backup job** walks you through seven steps: the source,
what to back up, options (backup type, exclusions, speed limit), where to
store it (and in which folder), when, how long to keep it, and a review.
See [Backup jobs](backup-jobs.md#the-backup-job-wizard).

![The backup job wizard](img/job-new-from.webp)

Then open the job and press **Back up now**. The run page shows the
progress live; at the end the hub reads part of the backup back to check it.

## 7. Print the Recovery Kit

**Settings › Recovery › Recovery Kit**: every job's password, where its
copies are, and the hub's recovery code. **Print it and keep it offline.**
It is what you need if the hub itself is ever lost. See
[Settings](settings.md#recovery-kit-and-hub-backup).

![The Recovery Kit and the hub's own backup](img/settings-recovery.webp)

## And then

Mostly nothing. MagpieBox runs the schedules and tells you when it needs
you: a disk to plug in, or something that failed. Once a week, look at the
[Overview](overview.md) and at [Verification › Copies](verification.md#copies-3-2-1).

---
[Help home](README.md) · Next: [Overview](overview.md) →
