#!/usr/bin/env bash
# The release test (ADR-013 E), on fresh containers on a Proxmox host
# instead of GitHub Actions:
#
#   scripts/release-test.sh OLD NEW
#   scripts/release-test.sh NEW NEW     (the first release: install, set up, back up)
#
# For each template (Debian 13 and Ubuntu 24.04 by default) it creates a
# throwaway container, runs scripts/release-test-guest.sh in it (install
# OLD from the release server, back up, `mbctl upgrade` to NEW, back up,
# roll back, back up) and removes it again. Both releases must be on the
# release server (scripts/local-release.sh). Run it before you announce a
# release; it prints PASS or FAIL per system and exits non-zero on a FAIL.
#
# Settings (release.local.conf or the environment):
#   MB_RELEASE_SERVER  the release server, as the containers reach it
#   PVE_HOST           root@proxmox-host (ssh; the key in PVE_SSH_KEY)
#   PVE_SSH_KEY        default ~/.ssh/id_ed25519
#   RT_CTID            first container id to use (default 9140; ids in use are refused)
#   RT_STORAGE         storage for the containers (default local-lvm)
#   RT_BRIDGE          network bridge, DHCP (default vmbr0)
#   RT_TEMPLATES       space-separated templates (default Debian 13 and Ubuntu 24.04)
#   RT_KEEP=1          keep the containers afterwards (to look around)
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f release.local.conf ] && . ./release.local.conf
OLD=${1:?OLD version} NEW=${2:?NEW version}
: "${MB_RELEASE_SERVER:?set MB_RELEASE_SERVER}" "${PVE_HOST:?set PVE_HOST (root@host)}"
KEY=${PVE_SSH_KEY:-$HOME/.ssh/id_ed25519}
CTID=${RT_CTID:-9140}
STORAGE=${RT_STORAGE:-local-lvm}
BRIDGE=${RT_BRIDGE:-vmbr0}
TEMPLATES=${RT_TEMPLATES:-"local:vztmpl/debian-13-standard_13.6-1_amd64.tar.zst local:vztmpl/ubuntu-24.04-standard_24.04-2_amd64.tar.zst"}
pve() { ssh -i "$KEY" -o BatchMode=yes "$PVE_HOST" "$@"; }
for v in "$OLD" "$NEW"; do
  curl -fsS -o /dev/null "${MB_RELEASE_SERVER%/}/v$v/SHA256SUMS.sig" || { echo "v$v is not on $MB_RELEASE_SERVER" >&2; exit 1; }
done

results=() status=0 id=$CTID
for t in $TEMPLATES; do
  name="mb-rt-$(basename "$t" | cut -d_ -f1)"
  # Ids are shared by containers and VMs: refuse one either uses.
  if pve "ls /etc/pve/nodes/*/lxc/$id.conf /etc/pve/nodes/*/qemu-server/$id.conf 2>/dev/null | grep -q ."; then
    echo "id $id is in use: set RT_CTID" >&2; exit 1
  fi
  echo "### $name ($id, $t)"
  pve pct create "$id" "$t" --hostname "$name" --memory 1536 --cores 2 --rootfs "$STORAGE:8" \
    --net0 "name=eth0,bridge=$BRIDGE,ip=dhcp" --unprivileged 1 --features nesting=1 >/dev/null
  pve pct start "$id"
  for _ in $(seq 60); do pve "pct exec $id -- sh -c 'ip -4 route | grep -q default'" && break; sleep 2; done
  scp -q -i "$KEY" -o BatchMode=yes scripts/release-test-guest.sh "$PVE_HOST:/tmp/rt-guest-$id.sh"
  pve "pct push $id /tmp/rt-guest-$id.sh /root/rt.sh && rm -f /tmp/rt-guest-$id.sh"
  log="${TMPDIR:-/var/tmp}/release-test-$name.log"
  if pve pct exec "$id" -- bash /root/rt.sh "$MB_RELEASE_SERVER" "$OLD" "$NEW" > "$log" 2>&1; then
    results+=("PASS $name"); else results+=("FAIL $name (see $log)"); status=1
  fi
  grep -E '^(=== |backup |offered|snapshots|RELEASE-TEST)' "$log" | sed 's/^/  /'
  if [ "${RT_KEEP:-0}" = 1 ]; then
    echo "  kept container $id"
  else
    # Only the container made here, checked by its name.
    if pve pct config "$id" | grep -qx "hostname: $name"; then
      pve pct stop "$id" >/dev/null 2>&1 || true
      pve pct destroy "$id" --purge >/dev/null
    fi
  fi
  id=$((id + 1))
done
printf '%s\n' "${results[@]}"
exit "$status"
