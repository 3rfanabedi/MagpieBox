#!/usr/bin/env bash
# Serve your release folder to your hubs (ADR-013 E, private use): a small
# read-only web server as a systemd service on this machine.
#
#   sudo scripts/release-server.sh install [ADDRESS:PORT]   (default 0.0.0.0:8480)
#   sudo scripts/release-server.sh remove
#
# It serves RELEASE_DIR (release.local.conf; default /srv/magpiebox-releases)
# over plain HTTP: what it hands out is public anyway, and the installer, the
# hubs and the agents accept a release only with a valid release signature.
# It runs as a throwaway user that can read that folder and nothing else.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f release.local.conf ] && . ./release.local.conf
RELEASE_DIR=${RELEASE_DIR:-/srv/magpiebox-releases}
UNIT=/etc/systemd/system/magpiebox-releases.service
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }

case "${1:-}" in
  install)
    listen=${2:-0.0.0.0:8480}
    addr=${listen%:*} port=${listen##*:}
    case "$port" in ''|*[!0-9]*) echo "give ADDRESS:PORT, e.g. 0.0.0.0:8480" >&2; exit 1 ;; esac
    mkdir -p "$RELEASE_DIR"
    chmod 0755 "$RELEASE_DIR"
    cat > "$UNIT" <<EOF
[Unit]
Description=MagpieBox release server ($RELEASE_DIR, read-only)
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/bin/python3 -I -m http.server --bind $addr --directory $RELEASE_DIR $port
DynamicUser=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
NoNewPrivileges=yes
ReadOnlyPaths=$RELEASE_DIR
CapabilityBoundingSet=
RestrictAddressFamilies=AF_INET AF_INET6
MemoryMax=128M
Restart=on-failure

[Install]
WantedBy=multi-user.target
EOF
    systemctl daemon-reload
    systemctl enable --now magpiebox-releases.service
    systemctl restart magpiebox-releases.service
    echo "serving $RELEASE_DIR on $listen"
    ;;
  remove)
    systemctl disable --now magpiebox-releases.service 2>/dev/null || true
    rm -f "$UNIT"
    systemctl daemon-reload
    echo "removed (the release folder $RELEASE_DIR is kept)"
    ;;
  *) sed -n '2,11p' "$0"; exit 1 ;;
esac
