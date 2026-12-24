#!/usr/bin/env bash
# MagpieBox Phase 1 demo: a throwaway hub with real notifications.
#
# Runs on the machine where you build MagpieBox (the hub VM). It starts a hub
# with its own temporary data directory, completes setup, uses mbctl, sends a
# test event and keeps the web UI running until you press Ctrl-C. Everything
# is deleted afterwards. Nothing touches /var/lib/magpiebox or any disk.
#
# Optional, to receive real notifications:
#   WEBHOOK_URL=https://ntfy.example/mb ./scripts/demo-phase1.sh
#   SMTP_HOST=smtp.example.org SMTP_PORT=587 SMTP_SECURITY=start_tls \
#   SMTP_USER=me@example.org SMTP_FROM='MagpieBox <me@example.org>' \
#   MAIL_TO=me@example.org ./scripts/demo-phase1.sh      # prompts for SMTP password
#
# Other settings: DEMO_LISTEN (default 0.0.0.0:18443).
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
LISTEN="${DEMO_LISTEN:-0.0.0.0:18443}"
PORT="${LISTEN##*:}"
WORK="$(mktemp -d -t mb-demo.XXXXXX)"
HUB_PID=""

cleanup() {
  set +e
  [ -n "$HUB_PID" ] && kill -TERM "$HUB_PID" 2>/dev/null && wait "$HUB_PID" 2>/dev/null || true
  rm -rf "$WORK"
  echo "Demo stopped; temporary data deleted."
}
trap cleanup EXIT
trap 'exit 130' INT TERM

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

HUB="$REPO/target/release/mb-hub"
MBCTL="$REPO/target/release/mbctl"
CARGO="$(command -v cargo || true)"
[ -z "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ] && CARGO="$HOME/.cargo/bin/cargo"
if [ -n "$CARGO" ] && [ -w "$REPO" ]; then
  step "Building mb-hub and mbctl"
  (cd "$REPO" && "$CARGO" build -q --release -p mb-hub -p mbctl)
elif [ -x "$HUB" ] && [ -x "$MBCTL" ]; then
  step "Using prebuilt binaries in $REPO/target/release (no cargo for $(id -un))"
else
  echo "No cargo for $(id -un) and no prebuilt binaries in $REPO/target/release." >&2
  echo "Build them first (as the user that has Rust): cargo build --release -p mb-hub -p mbctl" >&2
  exit 1
fi
# Everything the demo writes from here on is private to this user.
umask 077

cat > "$WORK/hub.toml" <<EOF
[server]
listen = "$LISTEN"
[storage]
data_dir = "$WORK/data"
[site]
name = "demo"
EOF

step "Starting the hub (data in $WORK/data)"
"$HUB" --config "$WORK/hub.toml" > "$WORK/hub.log" 2>&1 &
HUB_PID=$!
for _ in $(seq 1 50); do
  [ -f "$WORK/data/tls/ca.crt" ] && curl -fs --cacert "$WORK/data/tls/ca.crt" "https://localhost:$PORT/healthz" >/dev/null 2>&1 && break
  sleep 0.2
done
CA="$WORK/data/tls/ca.crt"
CURL=(curl -fsS --cacert "$CA")
echo "Health: $("${CURL[@]}" "https://localhost:$PORT/healthz")"

step "Completing setup (random admin password and vault passphrase)"
openssl rand -base64 18 | tr -d '\n' > "$WORK/admin-password"
openssl rand -base64 24 | tr -d '\n' > "$WORK/vault-passphrase"
"${CURL[@]}" -o /dev/null -c "$WORK/cookies" "https://localhost:$PORT/setup" \
  --data-urlencode "token@$WORK/data/setup-token" \
  --data-urlencode username=admin \
  --data-urlencode "password@$WORK/admin-password" --data-urlencode "password2@$WORK/admin-password" \
  --data-urlencode "passphrase@$WORK/vault-passphrase" --data-urlencode "passphrase2@$WORK/vault-passphrase" \
  -d mode=auto_unlock
echo "Admin user: admin   password file: $WORK/admin-password"
echo "Vault passphrase file: $WORK/vault-passphrase"

export MBCTL_CONFIG="$WORK/mbctl.json"
step "mbctl login"
"$MBCTL" login --hub "https://localhost:$PORT" -u admin --cacert "$CA" --password-stdin < "$WORK/admin-password"
"$MBCTL" status

TOKEN="$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["token"])' "$MBCTL_CONFIG")"
api() { "${CURL[@]}" -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' "$@"; }

if [ -n "${WEBHOOK_URL:-}" ]; then
  step "Adding webhook channel -> $WEBHOOK_URL"
  CH=$(api "https://localhost:$PORT/api/v1/notifications/channels" \
       -d "$(python3 -c 'import json,sys;print(json.dumps({"kind":"webhook","name":"demo-webhook","url":sys.argv[1]}))' "$WEBHOOK_URL")")
  CH_ID=$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["channel"]["id"])' "$CH")
  python3 -c 'import json,sys;print(json.loads(sys.argv[1])["generated_secret"])' "$CH" > "$WORK/webhook-secret"
  echo "Signing secret saved to $WORK/webhook-secret"
  api "https://localhost:$PORT/api/v1/notifications/routes" -d "{\"event_pattern\":\"*\",\"channel_id\":\"$CH_ID\"}" >/dev/null
fi

if [ -n "${SMTP_HOST:-}" ]; then
  step "Adding email channel via $SMTP_HOST"
  : "${MAIL_TO:?set MAIL_TO}" "${SMTP_FROM:?set SMTP_FROM}"
  SMTP_PASS=""
  if [ -n "${SMTP_USER:-}" ]; then read -rsp "SMTP password for $SMTP_USER: " SMTP_PASS; echo; fi
  BODY=$(python3 - "$SMTP_HOST" "${SMTP_PORT:-587}" "${SMTP_SECURITY:-start_tls}" "${SMTP_USER:-}" "$SMTP_PASS" "$SMTP_FROM" <<'PY'
import json, sys
h, p, sec, u, pw, frm = sys.argv[1:]
print(json.dumps({"kind": "email", "name": "demo-email", "host": h, "port": int(p), "security": sec,
                  "username": u or None, "password": pw or None, "from": frm}))
PY
)
  unset SMTP_PASS
  CH_ID=$(api "https://localhost:$PORT/api/v1/notifications/channels" -d "$BODY" | python3 -c 'import json,sys;print(json.load(sys.stdin)["channel"]["id"])')
  R_ID=$(api "https://localhost:$PORT/api/v1/notifications/recipients" \
         -d "$(python3 -c 'import json,sys;print(json.dumps({"name":"demo","email":sys.argv[1],"role":"admin"}))' "$MAIL_TO")" \
         | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])')
  api "https://localhost:$PORT/api/v1/notifications/routes" -d "{\"event_pattern\":\"*\",\"channel_id\":\"$CH_ID\",\"recipient_id\":\"$R_ID\"}" >/dev/null
fi

step "Sending a test event"
"$MBCTL" test-event --message "Hello from the MagpieBox Phase 1 demo"

step "Vault lock / unlock"
"$MBCTL" vault lock
"$MBCTL" vault unlock --passphrase-stdin < "$WORK/vault-passphrase"

sleep 3
step "Notification deliveries"
python3 - "$(api "https://localhost:$PORT/api/v1/notifications/deliveries")" <<'PY'
import json, sys
rows = json.loads(sys.argv[1])
if not rows:
    print("(no channels configured; set WEBHOOK_URL or SMTP_* to see deliveries)")
for d in rows:
    print(f"#{d['event_seq']:<3} {d['event_type']:<16} {d['channel_name']:<14} {d['status']:<8} "
          f"attempts={d['attempts']} {d['last_error'] or ''}")
PY

step "Recent events"
python3 - "$("$MBCTL" events --limit 10)" <<'PY'
import json, sys
for e in json.loads(sys.argv[1]):
    print(f"#{e['seq']:<3} {e['type']:<16} {e['title']}")
PY

step "Web UI"
HOST_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
echo "Open https://${HOST_IP:-localhost}:$PORT/ and log in as admin (password in $WORK/admin-password)."
echo "Your browser will warn about the certificate: this demo uses its own temporary CA ($CA)."
echo "Press Ctrl-C to stop the demo and delete its data."
wait "$HUB_PID"
