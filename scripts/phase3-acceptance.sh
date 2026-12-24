#!/usr/bin/env bash
# MagpieBox Phase 3 acceptance: backups with restic to a REAL disk.
#
# Run as root on the hub machine/VM. The hub's data is kept between runs in
# /var/tmp/mb-accept-p3 (so it can be stopped for the corruption test and
# started again); `reset` deletes it.
#
#   phase3-acceptance.sh                 start the hub (Ctrl-C stops it)
#   phase3-acceptance.sh change          change the test data (delete one
#                                        big file, edit and add small ones)
#   phase3-acceptance.sh verify-restore DIR
#                                        compare a restore with the test data
#   phase3-acceptance.sh check-catalog   compare the catalog file on the
#                                        mounted disk with the repository
#   phase3-acceptance.sh corrupt DEVICE  hub stopped: damage one data pack per
#                                        verification subset on DEVICE (a
#                                        MagpieBox partition, e.g. /dev/sdb1)
#   phase3-acceptance.sh reset           delete hub data, test data, restores
#
# Settings: LISTEN (default 0.0.0.0:18443).
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
  echo "Run as root (it mounts disks and reads /etc): su -c '$0 $*'" >&2
  exit 1
fi
REPO="$(cd "$(dirname "$0")/.." && pwd)"
LISTEN="${LISTEN:-0.0.0.0:18443}"
PORT="${LISTEN##*:}"
HUB="$REPO/target/release/mb-hub"
STATE=/var/tmp/mb-accept-p3
SRC=/var/tmp/mb-test-src
MNT=/run/mb-accept-p3/mnt
umask 077

hub_running() { pgrep -f "^$HUB --config $STATE/hub.toml" >/dev/null; }

make_test_data() {
  [ -d "$SRC" ] && return
  echo "Creating test data in $SRC (about 800 MB) ..."
  mkdir -p "$SRC/docs" "$SRC/media"
  head -c 400000000 /dev/urandom > "$SRC/media/big-1.bin"
  head -c 400000000 /dev/urandom > "$SRC/media/big-2.bin"
  for i in $(seq 1 200); do echo "document $i, version 1" > "$SRC/docs/doc-$i.txt"; done
  echo "version 1" > "$SRC/docs/note.txt"
  echo "a temporary file" > "$SRC/scratch.tmp"
}

cmd_start() {
  if [ ! -x "$HUB" ]; then
    echo "Build first: cargo build --release -p mb-hub" >&2
    exit 1
  fi
  if hub_running; then
    echo "The acceptance hub is already running." >&2
    exit 1
  fi
  make_test_data
  mkdir -p "$STATE"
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
  sleep 1
  local host_ip
  host_ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo
  echo "  MagpieBox Phase 3 acceptance hub: https://${host_ip:-localhost}:$PORT/"
  if [ -f "$STATE/data/setup-token" ]; then
    echo "  First run. Setup token: $(cat "$STATE/data/setup-token")"
  fi
  cat <<EOF

  Test data: $SRC (two 400 MB files, 200 small ones, one *.tmp to exclude)
  Live log:  tail -f $log
  Ctrl-C here stops the hub; its data is kept for the next start.

EOF
  wait "$HUB_PID"
}

cmd_change() {
  [ -d "$SRC" ] || { echo "No test data yet; start the hub once." >&2; exit 1; }
  rm -f "$SRC/media/big-2.bin"
  echo "version 2" > "$SRC/docs/note.txt"
  echo "added after the first backup" > "$SRC/docs/new.txt"
  echo "Changed: deleted media/big-2.bin (400 MB), edited docs/note.txt, added docs/new.txt."
}

cmd_verify_restore() {
  local dir="${1:?usage: verify-restore DIR}"
  local inner="$dir$SRC"
  [ -d "$inner" ] || { echo "$inner does not exist (restores keep the full path)." >&2; exit 1; }
  if diff -r --exclude='*.tmp' "$SRC" "$inner"; then
    echo "OK: $inner matches $SRC (excluding *.tmp)."
    [ ! -e "$inner/scratch.tmp" ] && echo "OK: the excluded *.tmp file was not backed up."
  else
    echo "DIFFERENT: see above." >&2
    exit 1
  fi
}

cmd_check_catalog() {
  local found=0
  for disk in "$MNT"/*/; do
    [ -f "$disk/mb-catalog.json" ] || continue
    found=1
    python3 -I - "$disk" <<'PY'
import json, os, sys
disk = sys.argv[1]
cat = json.load(open(os.path.join(disk, "mb-catalog.json")))
ok = True
for r in cat.get("repositories", []):
    snapdir = os.path.join(disk, r["path"], "snapshots")
    on_disk = set(os.listdir(snapdir)) if os.path.isdir(snapdir) else set()
    listed = {s["id"] for s in r["snapshots"] if s["status"] != "forgotten"}
    same = on_disk == listed
    ok &= same
    print(f'{r.get("source_name")}: catalog {len(listed)} snapshot(s), repository {len(on_disk)}: '
          + ("match" if same else f"MISMATCH (only in catalog: {listed - on_disk}, only on disk: {on_disk - listed})"))
sys.exit(0 if ok else 1)
PY
  done
  [ "$found" = 1 ] || { echo "No mounted MagpieBox disk under $MNT (is the hub running with the disk plugged in?)." >&2; exit 1; }
}

cmd_corrupt() {
  local dev="${1:?usage: corrupt DEVICE (e.g. /dev/sdb1)}"
  if hub_running; then
    echo "Stop the acceptance hub first (Ctrl-C), so the disk is not mounted." >&2
    exit 1
  fi
  local label
  label="$(/usr/sbin/blkid -s PARTLABEL -o value "$dev" 2>/dev/null || true)"
  if [ "$label" != "magpiebox" ]; then
    echo "$dev is not a MagpieBox partition (PARTLABEL=$label); refusing." >&2
    exit 1
  fi
  if grep -q "^$dev " /proc/mounts; then
    echo "$dev is mounted; refusing." >&2
    exit 1
  fi
  local mp
  mp="$(mktemp -d /run/mb-corrupt.XXXXXX)"
  mount -o nosuid,nodev,noexec "$dev" "$mp"
  python3 -I - "$mp" <<'PY' || true
import os, sys
root = os.path.join(sys.argv[1], "magpiebox", "repos")
total = 0
for repo in sorted(os.listdir(root)) if os.path.isdir(root) else []:
    data = os.path.join(root, repo, "data")
    packs = [os.path.join(d, f) for d, _, fs in os.walk(data) for f in fs]
    done = set()
    for p in sorted(packs, key=os.path.getsize, reverse=True):
        bucket = int(os.path.basename(p)[:2], 16) % 12
        if bucket in done:
            continue
        os.chmod(p, 0o600)
        with open(p, "r+b") as f:
            size = os.path.getsize(p)
            f.seek(size // 2)
            chunk = f.read(32)
            f.seek(size // 2)
            f.write(bytes(b ^ 0xFF for b in chunk))
        os.chmod(p, 0o400)
        done.add(bucket)
        total += 1
    print(f"repository {repo}: damaged {len(done)} pack(s), one per verification subset")
print(f"{total} pack(s) damaged in total")
PY
  sync
  umount "$mp"
  rmdir "$mp"
  echo "Done. Start the hub again with the disk plugged in: its verification must fail and quarantine the disk."
}

cmd_reset() {
  if hub_running; then
    echo "Stop the acceptance hub first." >&2
    exit 1
  fi
  rm -rf "$STATE" "$SRC" /var/tmp/mb-restore-*
  echo "Deleted $STATE, $SRC and /var/tmp/mb-restore-*. Disks keep their MagpieBox filesystem."
}

case "${1:-start}" in
  start) cmd_start ;;
  change) cmd_change ;;
  verify-restore) shift; cmd_verify_restore "$@" ;;
  check-catalog) cmd_check_catalog ;;
  corrupt) shift; cmd_corrupt "$@" ;;
  reset) cmd_reset ;;
  *) echo "unknown command $1 (start, change, verify-restore, check-catalog, corrupt, reset)" >&2; exit 2 ;;
esac
