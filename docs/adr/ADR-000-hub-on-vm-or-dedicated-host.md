# ADR-000: Hub runs on a dedicated system or VM, not an LXC

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner

## Context

`docs/PROJECT_PLAN.md` (B.1, B.4, B.14) puts the hub in a privileged Proxmox LXC.
LXCs have no udev and may not see hotplugged block devices, which made device
handling the highest-risk part of the design (spike S1, Provider 1 / Provider 2).

## Decision

The hub runs on a **dedicated machine or a VM** (development VM: Debian 13
"trixie", KVM, kernel `6.12.113+deb13-amd64`). Wherever the plan says LXC, read
"hub host (VM or dedicated)".

## Consequences

- The hub host runs a real kernel with udev, so hotplug events, `/dev/disk/by-id`,
  `udevadm info` and normal mounting are available. The LXC sysfs poller
  (B.4 Provider 1) and the Proxmox host helper (B.4 Provider 2) are dropped.
  The device-provider trait and the fake provider stay.
- New real provider: **udev provider** (netlink uevents, with a `/sys/block`
  rescan on start-up).
- In a VM, the USB disk must reach the guest via **USB passthrough**. Passing a
  whole USB *port* (not a single device ID) is needed so that different disks
  plugged into the same port all arrive in the VM. `(unverified)`
- The dev VM currently exposes only a USB 1.1 UHCI controller (`lsusb -t`:
  `uhci_hcd/2p, 12M`). A USB 3 disk needs an xHCI controller in the VM config
  (Proxmox: `qemu-xhci` / "Use USB3"). `(unverified)`
- Spike S1 changes to: "port passthrough into the VM: plug disk A, then a
  different disk B, both appear in the guest with serial/WWN without restarting
  the VM."
- Safe eject becomes simpler: `udisksctl power-off` or writing to
  `/sys/block/<dev>/device/delete` works on a normal kernel. `(unverified on hardware)`
