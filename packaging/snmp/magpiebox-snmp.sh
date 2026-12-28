#!/usr/bin/env bash
# Applies SNMP polling settings asked for in the hub (Settings > Monitoring).
#
# The hub runs sandboxed and cannot change /etc or start services; it
# writes /var/lib/magpiebox/snmp/request instead, and magpiebox-snmp.path
# runs this script as root. Every value is checked here; nothing in the
# request is ever run. snmpd then runs with MagpieBox's own configuration
# only (-C -c /etc/snmp/magpiebox-snmpd.conf): SNMP v3 with
# authentication and privacy, the system group and the MagpieBox tree, and
# nothing of the distribution's defaults (community "public").
set -u
umask 077

DIR=/var/lib/magpiebox/snmp
REQ=$DIR/request
STATUS=$DIR/status
CONF=/etc/snmp/magpiebox-snmpd.conf
DROPIN=/etc/systemd/system/snmpd.service.d/magpiebox.conf
SESSION=/var/lib/snmp/magpiebox.json
CA_COPY=/var/lib/snmp/magpiebox-ca.crt
HUB_CA=/var/lib/magpiebox/tls/ca.crt
PERSIST=/var/lib/snmp/snmpd.conf
SNMP_USER=Debian-snmp

action="" listen="" user="" auth="" priv="" hub="" token="" base=""
status() { # STATE MESSAGE
  {
    printf 'state=%s\n' "$1"
    printf 'listen=%s\n' "$listen"
    printf 'user=%s\n' "$user"
    printf 'message=%s\n' "${2//$'\n'/ }"
    printf 'at=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  } > "$STATUS.new" && mv -f "$STATUS.new" "$STATUS"
}
fail() { status error "$1"; exit 0; }
# --validate FILE: check a request the way the hub writes it (tests), and
# change nothing.
VALIDATE=0
if [ "${1:-}" = --validate ]; then
  VALIDATE=1 REQ=${2:?--validate FILE}
  fail() { printf '%s\n' "$1" >&2; exit 1; }
else
  # The request is used once, whatever happens.
  trap 'rm -f "$REQ"' EXIT
fi

[ -f "$REQ" ] || exit 0
[ "$VALIDATE" = 1 ] || [ "$(stat -c %u "$REQ")" = 0 ] || fail "the request is not root's"
while IFS='=' read -r k v; do
  case "$k" in
    action) action=$v ;; listen) listen=$v ;; user) user=$v ;;
    auth) auth=$v ;; priv) priv=$v ;; hub) hub=$v ;; token) token=$v ;;
    base) base=$v ;;
  esac
done < "$REQ"
[ "$VALIDATE" = 1 ] || rm -f "$REQ"

case "$action" in
  off) ;;
  on)
    [[ $listen =~ ^(local|all)$ ]] || fail "listen must be local or all"
    [[ $user =~ ^[A-Za-z0-9_-]{1,32}$ ]] || fail "the user name may have letters, digits, - and _ (up to 32)"
    pw='^[A-Za-z0-9._~!@#%^*+=:,/-]{8,64}$'
    [[ $auth =~ $pw ]] || fail "the authentication password needs 8 to 64 characters (letters, digits, ._~!@#%^*+=:,/-)"
    [[ $priv =~ $pw ]] || fail "the privacy password needs 8 to 64 characters (letters, digits, ._~!@#%^*+=:,/-)"
    # (A ']' first in a bracket expression is literal; '\]' would end it.)
    hub_re='^https?://[][A-Za-z0-9.:-]+:[0-9]{1,5}$'
    [[ $hub =~ $hub_re ]] || fail "bad hub address"
    [[ $token =~ ^[A-Za-z0-9_-]{16,200}$ ]] || fail "bad token"
    [[ $base =~ ^(\.[0-9]{1,10}){4,30}$ ]] || fail "bad base OID"
    ;;
  *) fail "unknown action" ;;
esac
[ "$VALIDATE" = 0 ] || exit 0

[ -x /usr/sbin/snmpd ] || fail "snmpd is not installed: sudo bash /usr/local/share/magpiebox/install.sh --tools-only"

turn_off() {
  systemctl disable --now snmpd >/dev/null 2>&1 || true
  rm -f "$DROPIN" "$CONF" "$SESSION" "$CA_COPY"
  systemctl daemon-reload
}

case "$action" in
  off)
    turn_off
    user="" listen=""
    status off "SNMP polling is off"
    exit 0 ;;
  on) ;;
  *) fail "unknown action" ;;
esac

id "$SNMP_USER" >/dev/null 2>&1 || fail "the $SNMP_USER account is missing (reinstall snmpd)"

if [ "$listen" = all ]; then addr="udp:161,udp6:161"; else addr="udp:127.0.0.1:161,udp6:[::1]:161"; fi
cat > "$CONF.new" <<CONF
# Written by MagpieBox (Settings > Monitoring > SNMP polling); changes here
# are replaced the next time it is turned on. snmpd reads only this file.
agentaddress $addr
createUser $user SHA-256 "$auth" AES "$priv"
view magpiebox included .1.3.6.1.2.1.1
view magpiebox included $base
rouser -s usm $user authpriv -V magpiebox
pass_persist $base /usr/local/bin/mbctl --config $SESSION snmp-pass --base $base
CONF
chmod 0600 "$CONF.new"; mv -f "$CONF.new" "$CONF"

install -d -m 0755 "$(dirname "$DROPIN")"
exec_line=$(systemctl cat snmpd 2>/dev/null | sed -n 's/^ExecStart=\(\/usr\/sbin\/snmpd .*\)/\1/p' | grep -v -- ' -C ' | tail -n 1)
[ -n "$exec_line" ] || exec_line="/usr/sbin/snmpd -LOw -u $SNMP_USER -g $SNMP_USER -I -smux,mteTrigger,mteTriggerConf -f"
cat > "$DROPIN" <<UNIT
# Written by MagpieBox: snmpd reads only MagpieBox's configuration.
[Service]
ExecStart=
ExecStart=$exec_line -C -c $CONF
UNIT
chmod 0644 "$DROPIN"

# The login mbctl snmp-pass uses: a read-only token of the hub.
# The hub's own CA, when it made its certificate itself (tls = "auto").
ca=null
if [ -f "$HUB_CA" ]; then install -m 0644 "$HUB_CA" "$CA_COPY"; ca="\"$CA_COPY\""; else rm -f "$CA_COPY"; fi
printf '{"hub":"%s","token":"%s","cacert":%s}\n' "$hub" "$token" "$ca" > "$SESSION.new"
chown "$SNMP_USER:" "$SESSION.new"; chmod 0600 "$SESSION.new"; mv -f "$SESSION.new" "$SESSION"

systemctl stop snmpd >/dev/null 2>&1 || true
# A user saved before keeps its old keys: forget it, so the new passwords
# apply (snmpd saves the users it made from createUser here).
if [ -f "$PERSIST" ]; then
  hex=$(printf '%s' "$user" | od -An -tx1 | tr -d ' \n')
  grep -v -i "^usmUser .* 0x$hex 0x$hex " "$PERSIST" > "$PERSIST.new" || true
  chmod --reference="$PERSIST" "$PERSIST.new" 2>/dev/null; chown --reference="$PERSIST" "$PERSIST.new" 2>/dev/null
  mv -f "$PERSIST.new" "$PERSIST"
fi
systemctl daemon-reload
if ! systemctl enable --now snmpd >/dev/null 2>&1 || ! systemctl is-active -q snmpd; then
  msg=$(journalctl -u snmpd -n 3 --no-pager -o cat 2>/dev/null | tail -n 1)
  turn_off
  fail "snmpd did not start${msg:+: $msg}"
fi
where="this hub only (127.0.0.1 and ::1)"; [ "$listen" = all ] && where="every interface, UDP port 161"
status on "SNMP polling is on: $where, SNMP v3 user $user (SHA-256, AES)"
