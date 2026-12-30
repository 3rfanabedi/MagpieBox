# Sites & federation

Link MagpieBox hubs together: your own sites (a head office and a branch,
home and a holiday house), or a partner's hub, such as a friend's, to keep
each other's offsite copy. Each hub stays complete on its own; a link only
adds.

← [Snapshots & restore](restore.md) · [Help home](README.md) · Next: [Activity logs](activity-logs.md) →

![Sites & federation](img/sites.webp)

The tiles show linked hubs that can be reached, links that cannot, pairings
in progress, and this hub. Tabs: **Linked hubs**, **Approvals** and **This
hub** (its name, site id, version; **Rename…**).

![The This hub tab](img/sites-hub.webp)

## Two kinds of link

| | **Same organisation** | **Partners** |
|---|---|---|
| For | your own sites, one team | two owners who trust each other with storage, not with data |
| Sees | the other hub's health, disks, storage, jobs and backups | only what is shared, and only its own backups there |
| May | read only, **operate** (start backups, verify, eject), or **admin** (also change settings) there; destructive actions only if allowed, and then each one is approved by an admin there | back up to the disks and storage shared with it, within a space quota and optional hours |
| Backups | can go to any disk or storage of the other site | go only to what is shared; the host can never read them (they are encrypted with the guest's keys) |

## What you need

- **Both hubs reach each other** on port **8443** (the web interface's
  port), in both directions. Across sites this means a site-to-site VPN or
  a port forward.
- If a hub is reached by another name or address than its own (NAT, VPN),
  set `[peers] public_url` in its `/etc/magpiebox/hub.toml`, for example
  `https://backup.branch.example:8443`.
- An **admin** on each hub.
- **Clocks within 2 minutes** (use NTP); pairing warns otherwise.
- Versions that work together: each version works with the one before it.

## Link two hubs

**On the first hub** (it asks): **Linked hubs › Link another hub**.

1. **Find hubs on** (optional): a network such as `192.168.1.0/24`; the hub
   lists MagpieBox hubs that answer there. It only suggests.
2. **The other hub's address**: the address you open its web interface
   with.
3. **Same organisation** or **Partner**.
4. **This hub's address, as the other one reaches it** (filled in from
   `[peers] public_url` when set).
5. **Contact it.** Both hubs now show the same **code**.

![Linking another hub](img/sites-link.webp)

![The code to compare](img/sites-code.webp)

**On the other hub**: the request appears under *Linked hubs* (and as a
`peer.pairing_requested` notification). Press **Compare and approve…**,
check the code is the one on the first hub's screen, choose what to share
(and for a partner, the space it may use and optional hours), then **The
code matches: link**.

![The request on the other hub](img/sites-request.webp)

![Comparing the code and choosing what to share](img/sites-approve.webp)

*(The demo hubs in these pictures talk over plain HTTP, so the dialog says
"Key: none". A real link shows the other hub's TLS key, which is pinned:
from then on each hub trusts only that key.)*

**Back on the first hub**: **Compare and confirm…**, check the code again,
**The code matches: link**. The link is active (`peer.linked`).

![The linked hub](img/sites-linked.webp)

A different code means something between the two hubs is not what it
claims: do not link, and find out why.

## A linked hub's page

Open a linked hub: its state, version and last sync; what it shares with
this hub; and for a same-organisation link, its **Backup jobs** (turn them on
or off, run them, with the level the link allows) and **Events**.

![A linked hub's page](img/site-page.webp)

## Storage at other sites

**Disks & storage › At other sites** lists the disks and storage that
linked hubs share with this one, with the space this hub may use. Backup
jobs store on them like on your own storage (the data travels between the
two hubs only, encrypted).

![Storage shared by a linked hub](img/disks-sites.webp)

## Approvals

When a same-organisation hub asks to do something that needs an admin here
(for example deleting a backup job, if destructive actions are allowed), the
request waits under **Approvals** (`peer.approval_requested`). An admin
approves it by typing the same confirmation as for the action itself, or
rejects it.

## When a link has trouble

- **Stale** (`peer.unreachable`): the other hub does not answer. Its last
  known state stays visible; both hubs keep working; backups to its storage
  wait. Check the network between the sites. Over a VPN with a small MTU,
  small requests work but large transfers stall: clamp the MSS on the
  tunnel.
- **Paused** (`peer.paused`): the two versions no longer work together.
  Upgrade the older hub (`sudo mbctl upgrade`); the link resumes by itself.
- **Remove the link**: on either hub. The other hub can no longer see or
  use anything here; backups it already stored stay on the disks until you
  remove them. To link again, pair again with a new code.

---
← [Snapshots & restore](restore.md) · [Help home](README.md) · Next: [Activity logs](activity-logs.md) →
