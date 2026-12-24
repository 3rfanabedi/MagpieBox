#!/usr/bin/env bash
# MagpieBox Phase 4 acceptance: a scheduled backup asks for the disk,
# starts when it is plugged in, verifies, prunes and ejects it.
#
# Run as root on the hub machine/VM. Hub data is kept between runs in
# /var/tmp/mb-accept-p4; `reset` deletes it.
#
#   phase4-acceptance.sh          start the hub (Ctrl-C stops it)
#   phase4-acceptance.sh reset    delete the hub data and the test data
#
# Settings: LISTEN (default 0.0.0.0:18443), TZ_NAME (site time zone,
# default: the system's).
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
  echo "Run as root: su -c '$0 $*'" >&2
  exit 1
fi
REPO="$(cd "$(dirname "$0")/.." && pwd)"
LISTEN="${LISTEN:-0.0.0.0:18443}"
PORT="${LISTEN##*:}"
HUB="$REPO/target/release/mb-hub"
STATE=/var/tmp/mb-accept-p4
SRC=/var/tmp/mb-test-src
MNT=/run/mb-accept-p4/mnt
umask 077

hub_running() { pgrep -f "^$HUB --config $STATE/hub.toml" >/dev/null; }

cmd_start() {
  [ -x "$HUB" ] || { echo "Build first: cargo build --release -p mb-hub" >&2; exit 1; }
  hub_running && { echo "The acceptance hub is already running." >&2; exit 1; }
  if [ ! -d "$SRC" ]; then
    echo "Creating test data in $SRC (about 200 MB) ..."
    mkdir -p "$SRC/docs" "$SRC/media"
    head -c 200000000 /dev/urandom > "$SRC/media/big-1.bin"
    for i in $(seq 1 100); do echo "document $i" > "$SRC/docs/doc-$i.txt"; done
  fi
  mkdir -p "$STATE"
  cat > "$STATE/hub.toml" <<EOF
[server]
listen = "$LISTEN"
[storage]
data_dir = "$STATE/data"
[site]
name = "acceptance"
timezone = "${TZ_NAME:-}"
[disks]
mount_root = "$MNT"
[backup]
restic = "/usr/bin/restic"
[scheduler]
tick_seconds = 15
EOF
  local log="$STATE/hub-$(date +%Y%m%d-%H%M%S).log"
  HUB_PID=""
  cleanup() {
    set +e
    if [ -n "$HUB_PID" ]; then
      kill -TERM "$HUB_PID" 2>/dev/null
      wait "$HUB_PID" 2>/dev/null
    fi
    { grep -o " $MNT[^ ]*" /proc/self/mountinfo 2>/dev/null || true; } | while read -r mp; do umount "$mp"; done
    echo "Stopped. Hub data kept in $STATE (log: $log). Nothing is mounted."
  }
  trap cleanup EXIT
  trap 'exit 130' INT TERM
  "$HUB" --config "$STATE/hub.toml" > "$log" 2>&1 &
  HUB_PID=$!
  for _ in $(seq 1 50); do grep -q "listening" "$log" 2>/dev/null && break; sleep 0.2; done
  local host_ip
  host_ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo
  echo "  MagpieBox Phase 4 acceptance hub: https://${host_ip:-localhost}:$PORT/"
  [ -f "$STATE/data/setup-token" ] && echo "  First run. Setup token: $(cat "$STATE/data/setup-token")"
  cat <<EOF

  Time zone: ${TZ_NAME:-system ($(cat /etc/timezone 2>/dev/null || date +%Z))}; the scheduler checks every 15 s.
  Test data: $SRC
  Live log:  tail -f $log
  Ctrl-C here stops the hub; its data is kept for the next start.

EOF
  wait "$HUB_PID"
}

cmd_reset() {
  hub_running && { echo "Stop the acceptance hub first." >&2; exit 1; }
  rm -rf "$STATE"
  echo "Deleted $STATE. Test data in $SRC is kept (shared with Phase 3; delete it by hand if you like)."
}

case "${1:-start}" in
  start) cmd_start ;;
  reset) cmd_reset ;;
  *) echo "unknown command $1 (start, reset)" >&2; exit 2 ;;
esac
