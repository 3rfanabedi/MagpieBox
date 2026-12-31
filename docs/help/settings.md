# Settings

Your account, API tokens, users and roles, the vault, the Recovery Kit and
the hub's own backup, updates, and facts about this hub.

← [Notifications](notifications.md) · [Help home](README.md) · Next: [Network and security](network-and-security.md) →

The sections are on the left: **My account**, **API tokens**, **Users**
(admins), **Vault**, **Recovery** (admins), **Updates** and **About this
hub**.

## My account and two-factor sign-in

![My account](img/settings-account.webp)

- **Change password** (at least 12 characters). You are signed out
  everywhere afterwards.
- **Turn on two-factor**: scan the QR code with an authenticator app
  (Google Authenticator, Microsoft Authenticator, Aegis, 1Password…), or
  enter the key by hand, then type the 6-digit code. From then on signing in
  asks for a code. **Turn it on for every admin**; `require_totp_for_admins`
  in `hub.toml` makes it compulsory. Two-factor is needed to print the
  Recovery Kit.
- **Turn off two-factor** needs your password and a current code.

## API tokens

For scripts, `mbctl` and Prometheus: **Create token**, give it a name, a
role (never more than your own) and optionally an expiry. The token is shown
once; send it as `Authorization: Bearer <token>`. **Revoke** a token to
stop it working.

![API tokens](img/settings-tokens.webp)

## Users

Admins add people and choose their role:

| Role | Can |
|---|---|
| **Viewer** | see everything |
| **Operator** | also run backups and restores, verify, eject disks, dismiss problems |
| **Admin** | everything, including storage, sources, jobs, formatting and retiring disks, users, the vault and links to other hubs |

**Add a user**: user name, a first password (at least 12 characters; they
can change it), role. Change a role or remove a user from the list.

![Users](img/settings-users.webp)

## Vault

The vault keeps every backup password, storage password and key encrypted.

![The vault](img/settings-vault.webp)

- **Auto-unlock**: the hub unlocks the vault itself after a reboot, so
  scheduled backups run unattended. Someone who takes the whole machine
  could read it.
- **Passphrase only**: after each reboot an admin types the passphrase
  here; until then backups wait (`vault.locked`).
- **Lock** and **Unlock**, **Change passphrase**, and **After a reboot…**
  to switch between the two modes.

Keep the vault passphrase offline: with the Recovery Kit it is what brings
everything back.

## Recovery Kit and hub backup

![The Recovery Kit and the hub's own backup](img/settings-recovery.webp)

**Recovery Kit**: one printable sheet with every job's restic password,
where each job's copies are, and the hub's **recovery code**. It is what you
need if the hub is lost, or to restore with plain restic and no hub at all.

1. Turn on two-factor sign-in (above).
2. Type your password and a code; the kit opens.
3. **Print or save as PDF**, then **Close** (the page forgets it).

Anyone holding the sheet can read every backup on it: keep it offline and
locked away, and destroy old copies when you make a new one. **Make a new
kit after adding backup jobs.** Making one is announced to admins
(`vault.recovery_kit_exported`) and recorded in the audit log.

**Hub backup**: the hub backs itself up (its catalog, settings and vault,
encrypted with the recovery code) to every destination with each backup, to
linked hubs of your organisation, and to a local folder every day. The card
shows where the copies are and when each was made. *Kept for linked hubs*
holds other hubs' own backups: if one of them is lost, download its newest
file here and restore it there. See the
[recovery guide](../guide/recover.md#rebuild-a-lost-hub).

## Updates

The hub looks once a day on GitHub for a newer signed release and shows it
here, with its release notes. A security fix is a warning. Turn the checks
off for no outside calls.

![Updates](img/settings-updates.webp)

To upgrade, on the hub: `sudo mbctl upgrade`. It checks the release's
signature, waits for running backups, keeps a copy of the database, and goes
back by itself if the new version does not start. Agents are then upgraded
from their pages. Every change gets a small release (1.2.x) with notes; see
the [install guide](../guide/install.md#upgrading).

## About this hub

The MagpieBox and restic versions, the site name (**Rename site…**: shown
in notifications, on new disk labels, in the Recovery Kit and to linked
hubs), the site id, uptime, and the **tools on this hub**: every program
MagpieBox uses (restic, rclone, the database tools, smartmontools…) and
whether it is installed. Every install and upgrade installs all of them, so
the card normally says **complete**. If one went missing, a warning lists
it with the command that puts it back, on the hub as root:
`sudo bash /usr/local/share/magpiebox/install.sh --tools-only`. *Show all*
lists every program and where it is.

![About this hub](img/settings-about.webp)

## Memory use

MagpieBox is meant to stay small: the hub itself needs about 50 MB, and
2 GB of RAM is plenty for the whole machine (4 GB for large repositories
or many jobs at once).

Backups read and write many files, and Linux keeps them in RAM as **file
cache**. That is normally harmless, since Linux gives cache back as soon as
a program needs memory. On a virtual machine, though, the host cannot take
it back, and the VM looks full. So the hub's service has a **soft memory
limit** (2 GB): above it, Linux drops the hub's own cache first, the files
a backup read once.

*About this hub* and the **Memory** line of *Hub health* on the
[Overview](overview.md#hub-health) show:

| Figure | Meaning |
|---|---|
| **Used** (the large number) | memory of the hub and the programs it runs: restic, rclone, database tools |
| **Limit** | the soft limit (systemd's `2G` is 2 GiB, shown as 2.1 GB) |
| **Cache** | files kept in RAM for the hub; given back first |

If the programs reach 80 % of the limit, the Overview warns: past the limit
Linux slows them down rather than stopping them. Very large repositories
(tens of TB) can need more. Raise the limit on the hub:

    sudo systemctl edit mb-hub

add

    [Service]
    MemoryHigh=4G

save, then `sudo systemctl restart mb-hub`. Upgrades keep your setting.

**Machines with the agent** get a limit of 1 GB, so backups don't push
the machine's own useful cache (its databases, its applications) out of
RAM. To change it, on that machine: `sudo systemctl edit mb-agent`, the
same lines, then `sudo systemctl restart mb-agent`.

**The VM's own RAM:** if the hub is a VM, give it 2 to 4 GB. RAM beyond
that only fills with cache that the host could use for other machines.

---
← [Notifications](notifications.md) · [Help home](README.md) · Next: [Network and security](network-and-security.md) →
