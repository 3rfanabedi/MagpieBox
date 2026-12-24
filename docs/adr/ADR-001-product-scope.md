# ADR-001: MagpieBox is a general-purpose product, not a one-site tool

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner

## Context

The original plan was written around one homelab: a fixed list of HDDs, a
specific Proxmox cluster, specific IPs and data volume. The owner wants
MagpieBox built as a professional backup server that anyone can install and
run, where disks can be added at any time.

## Decision

MagpieBox is designed as a **product**. The owner's homelab is the first
*reference deployment* and test bed, never a design input.

## Product principles

1. **No fixed hardware.** Any number of disks, any size, any brand, any USB/SATA
   bridge, added or retired at any time. Nothing in code, schema or UI assumes a
   disk count, size, or naming scheme beyond the configurable default
   (`MBX-NN`).
2. **No fixed environment.** No hostnames, IPs, cluster names, paths or OS
   details hard-coded. Everything comes from config with documented defaults,
   or is discovered at runtime.
3. **Runs where users have it.** First-class targets: bare-metal Linux and a
   Linux VM with USB port passthrough. Containers (LXC/Docker) are a documented
   "advanced, unsupported for disk hotplug" option. CPU architectures: amd64
   and arm64 (decided 2026-10-25).
4. **Zero-to-first-backup without reading the source code.** Install package →
   first-run setup wizard in the web UI (admin account, vault passphrase,
   Recovery Kit, notification channel, first disk, first source) → working
   backup. CLI and config files remain available for advanced users and
   automation.
5. **Hardware is learned, not assumed.** Bridge quirks (e.g. SMART needs
   `-d sat` on some enclosures, `uas` vs `usb-storage`) are detected per disk
   at registration and stored. A built-in, shareable *hardware report* (no
   secrets, no serials unless the user opts in) lets users contribute to a
   compatibility list.
6. **Capacity reality is explicit.** The planner must handle sources larger
   than any single disk (refuse with a clear message and suggest splitting the
   source), total capacity lower than the redundancy policy needs (forecast
   warning), and disks of very different sizes.
7. **Safe defaults for non-experts.** Conservative retention, verification on
   every plug-in, typed confirmation before anything destructive, foreign disks
   never touched without an extra step, Recovery Kit pushed during setup.
8. **Supportable.** Versioned API (`/api/v1`), schema migrations on every
   upgrade, semver releases, a redacted diagnostic bundle for bug reports,
   structured logs, health and metrics endpoints.
9. **No phoning home.** No telemetry by default. Update checks are opt-in.
10. **Restorable without MagpieBox.** Every disk is a plain restic repository
    set plus a self-describing catalog; the Recovery Kit documents restoring
    with stock `restic` on any machine.

## Consequences

- The disk list, IPs and data volume in the plan become reference-deployment
  facts (PART G), not requirements.
- The spike notes (`docs/spikes/`) are kept as **hardware compatibility
  evidence**, the seed of the compatibility list.
- Follow-up decisions (2026-10-25, see `docs/DECISIONS.md`): AGPL-3.0 licence,
  one organisation per install, amd64 + arm64, distribution as static tarball +
  install script, Docker image, and later an appliance ISO/VM image.
- Still open: product-name check.
- ADR numbers in the plan's Phase 0 acceptance (ADR-001..003) shift: spike ADRs
  take the next free numbers.
