# F-001 rpcbind exposed on all interfaces by default

**Status: fixed (2026-11-14).** `install.sh` now disables and masks `rpcbind.socket` and `rpcbind.service` after installing `nfs-common` (`--keep-rpcbind` opts out). The hub adds `nolock` to NFSv3 mounts that do not choose their locking, so NFS storage needs no local rpcbind. Re-test on an upgraded hub: a full TCP scan shows only 22/8443/8444 and port 111 is closed on TCP and UDP. NFSv4, NFSv4.2 and NFSv3 storage tested reachable and writable with rpcbind off.

- **Test:** REC-01 / HOST-08
- **Component:** C7 host (install.sh package selection)
- **Position:** P0 (network, unauthenticated)
- **Severity:** Medium — CVSS 3.1 AV:N/AC:L/PR:N/UI:N/S:U/C:L/I:N/A:L ≈ 6.5

## What
`packaging/install.sh` installs `nfs-common cifs-utils fuse3` by default
(only skipped with `--minimal`). `nfs-common` hard-depends on `rpcbind`,
which systemd enables and which listens on `0.0.0.0:111` and `[::]:111`
on **both TCP and UDP**, enabled at every boot — even when the operator
never configures an NFS or SMB destination.

## Evidence
- `install.sh:142` `pkgs+=(nfs-common cifs-utils fuse3)`
- HUB-T `ss -lntup`: rpcbind LISTEN 0.0.0.0:111 and [::]:111 (tcp+udp)
- `systemctl is-enabled rpcbind rpcbind.socket` → enabled
- `rpcinfo -p <HUB-T address>` enumerates the portmapper remotely

## Impact
Unnecessary network attack surface on a backup appliance. rpcbind/
portmapper has a CVE history (e.g. CVE-2017-8779 "rpcbomb" memory
exhaustion) and is a classic UDP reflection/amplification vector
(third-party DoS). The portmapper also discloses registered RPC
programs. None of this is needed unless the user mounts an NFS/SMB
share, and even then it need not listen on every interface.

## Fix (suggested)
- Do not install `nfs-common`/`cifs-utils` until a destination that needs
  them is configured; or
- after install, `systemctl disable --now rpcbind rpcbind.socket` and
  start it on demand; or
- bind it to localhost (`/etc/default/rpcbind` `OPTIONS="-w -l -h 127.0.0.1"`).
Add a test (HOST-08) asserting nothing but the hub ports and SSH listens
on a non-loopback address after a default install.
