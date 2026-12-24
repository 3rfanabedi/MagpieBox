#!/usr/bin/env bash
# MagpieBox Phase 4b acceptance: back up the same source to a USB disk,
# a network destination (SFTP, rest-server) and a cloud destination
# (Nextcloud via WebDAV); restore from each; back up Nextcloud itself as a
# source; an unreachable destination fails cleanly with a notification.
#
# Run as root on the hub machine/VM.
#
#   phase4b-acceptance.sh          start the hub and a local rest-server
#                                  (Ctrl-C stops both)
#   phase4b-acceptance.sh reset    delete this hub's data
#
# The first start copies the Phase 4 acceptance hub (/var/tmp/mb-accept-p4)
# if it exists, so the registered disk, policy and source carry over and the
# database upgrade is exercised too. Hub data is kept in
# /var/tmp/mb-accept-p4b between runs.
#
# Settings: LISTEN (default 0.0.0.0:18443), REST_PORT (default 18000).
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
  echo "Run as root: su -c '$0 $*'" >&2
  exit 1
fi
REPO="$(cd "$(dirname "$0")/.." && pwd)"
LISTEN="${LISTEN:-0.0.0.0:18443}"
PORT="${LISTEN##*:}"
REST_PORT="${REST_PORT:-18000}"
HUB="$REPO/target/release/mb-hub"
REST_SERVER=/usr/bin/restic-rest-server
RCLONE=/usr/local/bin/rclone
STATE=/var/tmp/mb-accept-p4b
P4=/var/tmp/mb-accept-p4
SRC=/var/tmp/mb-test-src
MNT=/run/mb-accept-p4b/mnt
NET=/run/mb-accept-p4b/net
umask 077

hub_running() { pgrep -f "^$HUB --config $STATE/hub.toml" >/dev/null; }

cmd_start() {
  [ -x "$HUB" ] || { echo "Build first: cargo build --release -p mb-hub" >&2; exit 1; }
  hub_running && { echo "The acceptance hub is already running." >&2; exit 1; }
  for t in "$REST_SERVER" "$RCLONE" /usr/bin/htpasswd /usr/bin/ssh; do
    [ -x "$t" ] || { echo "Missing $t" >&2; exit 1; }
  done
  if [ ! -d "$STATE/data" ]; then
    mkdir -p "$STATE"
    if [ -d "$P4/data" ]; then
      echo "Starting from a copy of the Phase 4 acceptance hub ($P4)."
      cp -a "$P4/data" "$STATE/data"
    fi
  fi
  if [ ! -d "$SRC" ]; then
    echo "Creating test data in $SRC (about 200 MB) ..."
    mkdir -p "$SRC/docs" "$SRC/media"
    head -c 200000000 /dev/urandom > "$SRC/media/big-1.bin"
    for i in $(seq 1 100); do echo "document $i" > "$SRC/docs/doc-$i.txt"; done
  fi

  # rest-server on this VM, password-protected; the password is written to
  # a root-only file and never printed.
  mkdir -p "$STATE/rest"
  if [ ! -f "$STATE/rest-password" ]; then
    head -c 24 /dev/urandom | base64 | tr -d '/+=' > "$STATE/rest-password"
    htpasswd -B -i -c "$STATE/rest/.htpasswd" magpiebox < "$STATE/rest-password" 2>/dev/null
  fi

  cat > "$STATE/hub.toml" <<EOF
[server]
listen = "$LISTEN"
[storage]
data_dir = "$STATE/data"
[site]
name = "acceptance"
[disks]
mount_root = "$MNT"
[backup]
restic = "/usr/bin/restic"
[scheduler]
tick_seconds = 15
[connections]
rclone = "$RCLONE"
run_dir = "$NET"
probe_seconds = 30
EOF
  local stamp; stamp="$(date +%Y%m%d-%H%M%S)"
  local log="$STATE/hub-$stamp.log" rlog="$STATE/rest-server-$stamp.log"
  HUB_PID="" REST_PID=""
  cleanup() {
    set +e
    [ -n "$HUB_PID" ] && { kill -TERM "$HUB_PID" 2>/dev/null; wait "$HUB_PID" 2>/dev/null; }
    [ -n "$REST_PID" ] && { kill -TERM "$REST_PID" 2>/dev/null; wait "$REST_PID" 2>/dev/null; }
    { grep -oE " ($MNT|$NET)[^ ]*" /proc/self/mountinfo 2>/dev/null || true; } | while read -r mp; do umount -l "$mp"; done
    echo "Stopped. Data kept in $STATE (hub log: $log). Nothing is mounted."
  }
  trap cleanup EXIT
  trap 'exit 130' INT TERM
  "$REST_SERVER" --path "$STATE/rest" --listen "127.0.0.1:$REST_PORT" > "$rlog" 2>&1 &
  REST_PID=$!
  "$HUB" --config "$STATE/hub.toml" > "$log" 2>&1 &
  HUB_PID=$!
  for _ in $(seq 1 50); do grep -q "listening" "$log" 2>/dev/null && break; sleep 0.2; done
  local host_ip
  host_ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo
  echo "  MagpieBox Phase 4b acceptance hub: https://${host_ip:-localhost}:$PORT/"
  [ -f "$STATE/data/setup-token" ] && echo "  First run. Setup token: $(cat "$STATE/data/setup-token")"
  cat <<EOF

  rest-server on this VM: http://127.0.0.1:$REST_PORT  user: magpiebox
    password: in $STATE/rest-password (root only; paste it into the hub form)
  Nothing listens on http://127.0.0.1:18999 (for the unreachable test).
  Test data: $SRC
  Live log:  tail -f $log
  Ctrl-C here stops the hub and the rest-server; data is kept.

EOF
  wait "$HUB_PID"
}

cmd_reset() {
  hub_running && { echo "Stop the acceptance hub first." >&2; exit 1; }
  rm -rf "$STATE"
  echo "Deleted $STATE (the Phase 4 hub in $P4 is untouched)."
}

case "${1:-start}" in
  start) cmd_start ;;
  reset) cmd_reset ;;
  *) echo "unknown command $1 (start, reset)" >&2; exit 2 ;;
esac
