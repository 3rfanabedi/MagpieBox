# ADR-003: Device provider — how the hub learns that a disk appeared or left

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner (2026-10-25)

## Context

The hub runs on a normal Linux kernel (bare metal or VM, ADR-000) on any
hardware (ADR-001). It must notice within seconds when a disk is plugged in or
removed, survive hub restarts with a disk already attached, and never act on
stale information (a device name such as `sdb` is reused by the kernel for
different disks). `mb-disk` already plans a device-provider trait (plan B.4)
so the rest of the system does not care where events come from.

## Options considered

1. **udev monitor (netlink) + full rescan.** Subscribe to udev `block` events
   (`add`, `change`, `remove`), and do a full `/sys/class/block` + udev-database
   rescan at start-up, after any netlink overflow, and on a slow timer (e.g.
   every 60 s) as a safety net. Events arrive *after* udev rules have run, so
   `ID_SERIAL_SHORT`, `ID_WWN`, `ID_PATH`, `ID_FS_UUID` are available.
   Pros: immediate, standard, full properties. Cons: needs a udev daemon
   (present on every systemd distro; absent in most containers).
2. **sysfs polling only.** Poll `/sys/block` every 1–2 s, read attributes
   directly. Pros: no udev dependency, works in containers. Cons: latency,
   reimplements what udev already computes (serial/WWN parsing for every bridge
   type), races with udev rules.
3. **udisks2 over D-Bus.** Pros: rich API, also does power-off. Cons: extra
   daemon and D-Bus dependency, desktop-oriented, auto-mount policies to fight.

## Decision (draft)

**Option 1 as the production provider**, with option 2 kept as a fallback
provider for environments without udev (containers, documented as advanced),
plus the **fake provider** (loopback files) for tests and CI. All three
implement the same trait:

```text
trait DeviceProvider {
    fn snapshot() -> Vec<BlockDevice>;          // full current state
    fn events() -> Stream<DeviceEvent>;         // Added / Changed / Removed
}
```

Rules that apply to every provider:

- Events are hints. On any event the hub re-reads the device and re-checks
  identity (ADR-004); it never trusts a cached `sdX` name.
- Removal of a device that is mounted or in use is an incident (`disk.unplugged`
  during WRITING → job FAILED, disk flagged for verify on next plug-in).
- Only whole disks on an allowed transport are candidates: `ID_BUS`/`ID_PATH`
  shows USB (or an admin-allowed SATA hot-swap path), not the system disk, not
  a device-mapper/loop/zram/optical device. The `removable` sysfs flag is
  **not** used (it was `0` for both USB HDDs in S2).
- A settle delay (udev queue empty + ~2 s) before identification, because
  partitions and filesystem probes arrive as separate events.

## Evidence

- `docs/spikes/S1-usb-into-vm.md`: on the hub VM, a USB disk hot-added at 10:53
  and the hot-unplug at 11:10:38 were both seen by the kernel; udev exposed
  serial/WWN/ID_PATH (S2).
- 2026-10-25: three hot-swaps into the running VM, all seen by the kernel and
  udev with full identity (12:02, 12:14, 12:16 GMT).
- 2026-10-25 11:10: one swap **crashed QEMU on the host** (`host-libusb.c:899
  usb_host_ep_update: Assertion 'alt < ... num_altsetting' failed`) when a
  `uas` disk was replaced by a `usb-storage`-only disk. Avoided by forcing
  `usb-storage` in the guest (S1, workaround B).

## Consequences

- mb-hub needs read access to the udev netlink socket and `/run/udev/data`
  (normal for a root service). A small, well-maintained crate for libudev or
  raw netlink parsing must be chosen and licence-checked in Phase 2.
- **Deployment guidance (product docs):** the provider is fine, but QEMU USB
  *port* passthrough (Proxmox `usbN: host=<bus>-<port>`) can crash the whole
  VM on an ordinary disk swap (pve-qemu-kvm 11.0.3-3). Recommended order:
  1. bare metal, 2. VM with **PCI passthrough of a dedicated USB controller**
  `(unverified)`, 3. VM with USB port passthrough **plus** the guest-side
  "ignore UAS" quirk for every enclosure model in use (supported, with a
  warning).
- When the hub detects it runs as a QEMU/KVM guest with QEMU-emulated USB
  (`systemd-detect-virt`, xHCI vendor `1b36` = QEMU), it shows this warning in
  the setup wizard, and on first sight of a new UAS enclosure model it offers
  to add the quirk (takes effect on the next plug-in).
- Upstream bug report to Proxmox/QEMU with the S1 evidence: to do.
