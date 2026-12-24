# ADR-004: Disk identity — how the hub knows which disk it is looking at

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner (2026-10-25)

## Context

Disks are moved between ports, hosts and sites, enclosures get swapped, and
cheap USB bridges can hide or duplicate serial numbers. The hub must never
write to the wrong disk, never treat a re-formatted or cloned disk as the
original, and must still recognise a known disk after its enclosure was
replaced. Identity is checked on every plug-in (plan B.9.3).

## Identity layers

| Layer | Source | Survives enclosure swap | Survives re-format | Can be spoofed / duplicated |
|---|---|---|---|---|
| **H1 drive serial** | udev `ID_SERIAL_SHORT`, or `smartctl -i` | yes | yes | bridges may replace it with their own serial or a constant |
| **H2 WWN** | udev `ID_WWN`, `smartctl` | yes | yes | missing on some bridges / drives |
| **H3 model + exact size in bytes** | udev `ID_MODEL`, `/sys/block/<dev>/size` | yes | yes | not unique |
| **B bridge serial** | udev `ID_USB_SERIAL` | **no** | yes | often constant per model |
| **F filesystem UUID** | `blkid` / udev `ID_FS_UUID` | yes | **no** | copied by block-level clones |
| **V identity file** `/mb-disk.json` | written by the hub at registration: disk UUID, seq number, name, H1–H3 + F at registration, site ID, created-at; **signed with the hub's key** | yes | **no** | cannot be forged without the hub key; a block clone copies it |

Device names (`sdb`) and `ID_PATH`/`by-path` are **never** identity: both S2
disks got the same `/dev/sdb` and the same `ID_PATH`.

## Decision (draft)

A disk is **recognised** when all of these hold:

1. **V** is present, its signature verifies against a key of this hub or a
   paired peer, and its disk UUID exists in the catalog.
2. **F** matches the catalog.
3. **Hardware match:** H2 matches when both sides have a WWN; otherwise H1 + H3
   match. If the bridge is known to report unreliable serials (learned at
   registration, see below), H3 + F + V are accepted with a warning.

Outcomes:

| Situation | Result |
|---|---|
| All match | `REGISTERED`, normal use |
| V + F match, hardware differs (new enclosure, or bridge hides serial) | **read-only** mount allowed for verify/restore; admin confirms "enclosure replaced" in the UI, then the new hardware IDs are recorded |
| V valid but F differs, or two disks present with the same V/F (block clone) | `QUARANTINE`, notify, no writes |
| V signature invalid or from an unknown hub | `UNKNOWN_FOREIGN`, no writes, no format without the extra confirmation (B.9.2) |
| No V, has a filesystem, partition table or volume signature (LVM, MD, ZFS, LUKS, bcache) | `UNKNOWN_FOREIGN` (S2 disks so far: NTFS, ext4, whole-disk LVM PV) |
| No V, blank | `NEW` → approval flow |

**Learned per disk at registration** (and stored in `disks` / `disk_events`):
which SMART device type works (`auto` or `-d sat`, S2), whether the bridge
passes through H1/H2, USB driver (`uas`/`usb-storage`), and the bridge's USB
ID. Two different physical disks reporting the same H1 or H2 mark that bridge
model as **unreliable serial** for all disks behind it.

## Evidence

`docs/spikes/S2-disk-identity.md`:

- WD 4 TB in ADATA HV620S (`125f:a64a`, `uas`): real H1 + H2 through udev;
  SMART only with `-d sat`.
- A second WD 4 TB in another ADATA HV620S: distinct drive serial, WWN and
  bridge serial; identical model and size → H3 alone is never enough.
- WD 5 TB in WD Elements (`1058:2620`, `usb-storage`): real H1 + H2; SMART
  works without `-d`; bridge serial is the drive serial hex-encoded.
- Same `/dev/sdb` and `ID_PATH` for both → port-based identity rejected.

Not yet tested: a bridge that hides or duplicates serials, a drive without WWN,
an enclosure swap, and a block-level clone. These go into the Phase 2 hardware
test checklist and the fake provider's test cases.

## Consequences

- The hub needs a long-lived **signing key** (in the vault) and the Recovery Kit
  must include what is needed to verify identity files after a hub rebuild.
- `mb-core` gets an `IdentityCheck` result type with the outcomes above; the
  comparison is pure logic and property-tested.
- `/mb-disk.json` is written on the MagpieBox filesystem itself, so it is
  lost when a disk is re-formatted outside MagpieBox. That is intended: such
  a disk comes back as foreign.
