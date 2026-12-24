#!/usr/bin/env bash
# MagpieBox Phase 2 acceptance: a throwaway hub with REAL disk access.
#
# Run as root on the hub machine/VM. Everything is done in your browser:
# setup wizard, allow rule, approving (and possibly erasing) a disk with
# typed confirmation, printing the label, eject. Nothing is formatted
# unless you type the disk's serial number and size (and ERASE for disks
# that hold data) on the disk page.
#
# On Ctrl-C the hub unmounts its disks and the temporary data is deleted;
# the hub log is kept in /var/tmp/mb-accept-<time>.log.
# Disks you registered keep their MagpieBox filesystem; a later hub will
# see them as disks of an unknown installation (their identity is signed by
# this throwaway hub's key).
#
# Settings: LISTEN (default 0.0.0.0:18443).
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
  echo "Run as root (it mounts and formats disks): su -c '$0'  or  sudo $0" >&2
  exit 1
fi
REPO="$(cd "$(dirname "$0")/.." && pwd)"
LISTEN="${LISTEN:-0.0.0.0:18443}"
PORT="${LISTEN##*:}"
HUB="$REPO/target/release/mb-hub"
if [ ! -x "$HUB" ]; then
  echo "Build first: cargo build --release -p mb-hub" >&2
  exit 1
fi
umask 077
WORK="$(mktemp -d /var/tmp/mb-accept.XXXXXX)"
MNT="/run/mb-accept-$$/mnt"
HUB_PID=""
KEEP_LOG="/var/tmp/mb-accept-$(date +%Y%m%d-%H%M%S).log"

cleanup() {
  set +e  # cleanup must run to the end even if a step fails
  if [ -n "$HUB_PID" ]; then
    kill -TERM "$HUB_PID" 2>/dev/null || true
    wait "$HUB_PID" 2>/dev/null || true
  fi
  # Belt and braces: nothing may stay mounted under our mount root.
  { grep -o " $MNT[^ ]*" /proc/self/mountinfo 2>/dev/null || true; } | while read -r mp; do umount "$mp"; done
  # Keep the hub log (it never contains passwords or tokens) for review.
  [ -f "$WORK/hub.log" ] && cp "$WORK/hub.log" "$KEEP_LOG"
  rm -rf "$WORK" "/run/mb-accept-$$"
  echo "Stopped. Temporary hub data deleted; nothing is mounted."
  [ -f "$KEEP_LOG" ] && echo "Hub log kept: $KEEP_LOG"
}
trap cleanup EXIT
# Ctrl-C / kill: leave via exit so the EXIT trap always runs.
trap 'exit 130' INT TERM

cat > "$WORK/hub.toml" <<EOF
[server]
listen = "$LISTEN"
[storage]
data_dir = "$WORK/data"
[site]
name = "acceptance"
[disks]
mount_root = "$MNT"
EOF

"$HUB" --config "$WORK/hub.toml" > "$WORK/hub.log" 2>&1 &
HUB_PID=$!
for _ in $(seq 1 50); do [ -f "$WORK/data/setup-token" ] && break; sleep 0.2; done

HOST_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
cat <<EOF

  MagpieBox Phase 2 acceptance hub is running.

  1. Open  https://${HOST_IP:-localhost}:$PORT/setup
     (accept the certificate warning: this hub uses its own temporary CA)
  2. Setup token: $(cat "$WORK/data/setup-token")
     Choose your own admin password and vault passphrase.
  3. Disks page: allow the disk (this port / this enclosure model / any USB).
  4. Open the disk, type its serial and size (and ERASE if it has data),
     click the button. Watch it become MBX-01.
  5. Print label, then Eject. Unplug, plug back in: it is recognised.

  Live log: tail -f $WORK/hub.log
  Press Ctrl-C here to stop and delete everything.

EOF
wait "$HUB_PID"
