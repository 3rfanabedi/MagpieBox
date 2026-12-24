#!/usr/bin/env bash
# The release test inside one fresh machine (run by scripts/release-test.sh):
#
#   release-test-guest.sh SERVER OLD NEW
#
# 1. installs OLD from the release server with its published install.sh
#    and sets the hub up; a backup to a local folder;
# 2. the hub's update check offers NEW; `mbctl upgrade -y` installs it;
#    the job and its snapshots are still there; a backup;
# 3. `mbctl upgrade --rollback` goes back to OLD; a backup.
# Each backup must succeed. Ends with "RELEASE-TEST PASS" or exits non-zero.
# With OLD = NEW (the first release on a server) only step 1 runs.
# The passwords are random, made for this run, and never printed.
set -euo pipefail
SERVER=${1:?SERVER} OLD=${2:?OLD} NEW=${3:?NEW}
H=https://127.0.0.1:8443
step() { printf '\n=== %s\n' "$*"; }
fail() { printf 'RELEASE-TEST FAIL: %s\n' "$*"; exit 1; }
export DEBIAN_FRONTEND=noninteractive PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

step "tools"
# A fresh container may still be getting its address (seen on Debian 13).
for _ in $(seq 60); do ip -4 route | grep -q '^default' && break; sleep 2; done
ok=0
for _ in 1 2 3 4 5; do
  if apt-get update -qq >/dev/null && apt-get install -y -qq curl jq ca-certificates >/dev/null; then ok=1; break; fi
  sleep 10
done
[ "$ok" = 1 ] || fail "could not install curl and jq"

step "install $OLD from $SERVER"
cd /root
curl -fsSLO "$SERVER/install.sh"
bash install.sh --version "$OLD" --minimal -y
[ "$(mb-hub --version)" = "mb-hub $OLD" ] || fail "installed $(mb-hub --version), not $OLD"

step "first-run setup"
pw=$(head -c 24 /dev/urandom | base64 | tr -d '/+=')
pp=$(head -c 24 /dev/urandom | base64 | tr -d '/+=')
for _ in $(seq 60); do curl -skf -o /dev/null "$H/setup" && break; sleep 1; done
code=$(curl -sk -o /dev/null -w '%{http_code}' -X POST "$H/setup" \
  --data-urlencode "token=$(cat /var/lib/magpiebox/setup-token)" -d username=admin \
  --data-urlencode "password=$pw" --data-urlencode "password2=$pw" \
  --data-urlencode "passphrase=$pp" --data-urlencode "passphrase2=$pp" -d mode=auto_unlock)
[ "$code" = 303 ] || fail "setup answered $code"
login() {
  TOKEN=$(jq -n --arg p "$pw" '{username:"admin",password:$p,name:"release-test"}' \
    | curl -sk -H 'content-type: application/json' -d @- "$H/api/v1/auth/token" | jq -r .token)
  [ -n "$TOKEN" ] && [ "$TOKEN" != null ] || fail "no API token"
}
api() { curl -sk -m 60 -X "$1" -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' ${3:+-d "$3"} "$H/api/v1$2"; }
wait_hub() {
  for _ in $(seq 120); do
    [ "$(api GET /backup/status | jq -r .available 2>/dev/null)" = true ] && return 0
    sleep 1
  done
  fail "backups did not become available"
}
login; wait_hub

mkdir -p /srv/rt-src /srv/rt-dest
head -c 5000000 /dev/urandom > /srv/rt-src/a.bin
dest=$(api POST /destinations '{"kind":"local_path","name":"release-test","path":"/srv/rt-dest"}' | jq -r .id)
pol=$(api POST /policies '{"name":"release-test","keep_last":10}' | jq -r .id)
job=$(api POST /backup-jobs "{\"name\":\"release-test\",\"paths\":[\"/srv/rt-src\"],\"policy_id\":\"$pol\"}" | jq -r .id)
[ "$dest" != null ] && [ "$pol" != null ] && [ "$job" != null ] || fail "could not create the destination, policy or job"

backup() {
  date > /srv/rt-src/when.txt
  id=$(api POST "/backup-jobs/$job/backup" "{\"destination_id\":\"$dest\"}" | jq -r .id)
  [ "$id" != null ] || fail "backup $1 was not accepted"
  for _ in $(seq 300); do
    st=$(api GET "/jobs/$id" | jq -r .job.state)
    case "$st" in succeeded) echo "backup $1: succeeded"; return 0 ;; failed|partial|cancelled) fail "backup $1: $st" ;; esac
    sleep 1
  done
  fail "backup $1 did not finish"
}
snapshots() { api GET /snapshots | jq 'length'; }
backup "1 ($OLD)"
if [ "$OLD" = "$NEW" ]; then
  # The first release on a server: nothing to upgrade from yet.
  printf '\nRELEASE-TEST PASS (%s, first release %s: install, setup, backup)\n' "$(. /etc/os-release; echo "$PRETTY_NAME")" "$NEW"
  exit 0
fi

step "the hub offers $NEW"
api POST /updates/check >/dev/null
offer=$(api GET /updates | jq -r '.last.offer.version // empty')
[ "$offer" = "$NEW" ] || fail "the update check offered '${offer}', not $NEW: $(api GET /updates)"
echo "offered: $offer"

step "mbctl upgrade to $NEW"
mbctl upgrade --check
mbctl upgrade -y
[ "$(mb-hub --version)" = "mb-hub $NEW" ] || fail "after the upgrade: $(mb-hub --version)"
login; wait_hub
[ "$(api GET /backup-jobs | jq --arg j "$job" '[.[] | select(.id == $j)] | length')" = 1 ] || fail "the job is gone after the upgrade"
[ "$(snapshots)" -ge 1 ] || fail "the snapshot is gone after the upgrade"
backup "2 ($NEW)"

step "rollback to $OLD"
mbctl upgrade --rollback -- -y
[ "$(mb-hub --version)" = "mb-hub $OLD" ] || fail "after the rollback: $(mb-hub --version)"
login; wait_hub
backup "3 ($OLD again)"
n=$(snapshots)
[ "$n" -ge 3 ] || fail "expected 3 snapshots, found $n"
echo "snapshots: $n"
printf '\nRELEASE-TEST PASS (%s, %s -> %s -> %s)\n' "$(. /etc/os-release; echo "$PRETTY_NAME")" "$OLD" "$NEW" "$OLD"
