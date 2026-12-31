#!/usr/bin/env bash
# MagpieBox installer: installs or upgrades the hub on Debian 13 or Ubuntu
# 24.04 (amd64, arm64), with everything it needs.
#
#   curl -fsSLO https://github.com/3rfanabedi/MagpieBox/releases/latest/download/install.sh
#   sudo bash install.sh
#
# Releases are downloaded from GitHub only, and only when their signature
# by the MagpieBox release key checks out.
#
# or, from an unpacked release folder (no internet needed for MagpieBox
# itself; packages still come from your distribution's mirrors):
#
#   sudo ./install.sh
#
# Options:
#   --version X.Y.Z      install this release (default: the newest)
#   --tarball FILE       install from this release tarball
#   --site-name NAME     the site's name on a new install (default: host name)
#   --keep-rpcbind       leave rpcbind running (it is turned off by default:
#                        it listens on port 111 on every interface)
#   --tools-only         install or repair only the programs the hub
#                        uses (packaging/hub-tools.txt), then stop
#   --restore-from WHERE rebuild a lost hub from its own backup instead of
#                        setting up a new one (a disk partition such as
#                        /dev/sdb1, a storage location or an .mbhub file;
#                        asks for the recovery code from the Recovery Kit)
#   --skip-signature     install a release whose signature cannot be checked
#                        (only for a build you made yourself)
#   --no-start           do not start the hub
#   --wait MINUTES       on an upgrade, wait this long for running backups,
#                        restores or a disk format to finish (default 120)
#   --force              upgrade now, cutting off running work
#   --allow-downgrade    install a release older than the installed one
#                        (--rollback is the usual way back)
#   --uninstall          remove the programs (keeps settings and data)
#   --purge              with --uninstall: also delete settings and data
#   -y, --yes            do not ask questions
#
# Every program a feature needs is installed with the hub, on a new
# install and on every upgrade: the list is share/hub-tools.txt (database
# clients, the newest PostgreSQL client from apt.postgresql.org, MongoDB
# and InfluxDB tools, rclone, SNMP, disk and network-share tools).
#
# Re-running it upgrades (ADR-013). Before anything is stopped it checks
# the new release, the configuration, free space and running work (it waits
# for that). Each release is unpacked into its own folder under
# /usr/local/lib/magpiebox/releases and switched in one step; the hub's
# database is copied aside; the hub is started and must answer, or the
# previous version comes back by itself. The previous version is kept
# complete (programs, services, agents) for a rollback:
#   sudo bash install.sh --rollback
# After a power cut during an upgrade, run the same command again.
set -euo pipefail

REPO="3rfanabedi/MagpieBox"
PREFIX=/usr/local
LIB="$PREFIX/lib/magpiebox"
ETC=/etc/magpiebox
DATA=/var/lib/magpiebox
UNIT=/etc/systemd/system/mb-hub.service
DISKD_UNIT=/etc/systemd/system/mb-diskd.service
SNMP_UNITS="magpiebox-snmp.path magpiebox-snmp.service"
# Pinned upstream tools, checksums verified (same pins as CI).
RCLONE_VERSION=1.76.1
RCLONE_SHA256_amd64=76e009a1d5d9325eeec3f9e0f6140c48f7b06a8cc66cec4d8ce8f1024ffa6c31
RCLONE_SHA256_arm64=3eef4b7ed3f71f9d8c37ab63939caafb35f61441819bb91c53b4ce5c1181c698
RESTIC_MIN=0.18.0
# Database tools that are not in Debian or Ubuntu (licences: Apache-2.0,
# Apache-2.0, MIT); checksums as their vendors publish them.
MONGO_TOOLS_VERSION=100.20.1
MONGO_TOOLS_SHA256_amd64=20f43dcaa37f5a4841ac5a91da685a488a5ebbd81113c018e25a6b544cc350ea
MONGO_TOOLS_SHA256_arm64=7644e12e351bceea542921e60769e3ed658fc770dc09eed07bc5cc2a1ca2ca41
MONGOSH_VERSION=2.14.4
MONGOSH_SHA256_amd64=1af802ab2bc0230487001d1920fd7ef36bce7088812958e24e84d2b42e36c81d
MONGOSH_SHA256_arm64=1709414191eee59c0066f8b343db25bc342978ba5bff141ce2d77f3d8e0a49bb
INFLUX_CLI_VERSION=2.9.1
INFLUX_CLI_SHA256_amd64=8501ea75d1d48e9c2574d5bf8d24efa4238f23dd1b6dce65ba60be850f2f4b63
INFLUX_CLI_SHA256_arm64=d75e864d3773fc6d8fdcb1b511405b333eb3f42ff76958006fe474b339173d4c
# PostgreSQL's apt repository: its signing key's fingerprint.
PGDG_KEY_FPR=B97B0AFCAA1A47F044F244A07FCC7D46ACCC4CF8
# Releases are signed: SHA256SUMS.sig is an SSH signature (namespace
# magpiebox-release) of SHA256SUMS by this key, checked with ssh-keygen
# before anything is unpacked. build-release.sh fills it in from
# packaging/release-signing-key.pub; empty in a development build.
RELEASE_KEY=""

VERSION="" TARBALL="" SITE_NAME="" KEEP_RPCBIND=0 TOOLS_ONLY=0 RESTORE_FROM=""
SKIP_SIGNATURE=0 START=1 UNINSTALL=0 PURGE=0 YES=0 ROLLBACK=0
WAIT_MIN=120 FORCE=0 ALLOW_DOWNGRADE=0
HOLD=/run/magpiebox/upgrade.hold

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="${2:?--version needs a value}"; VERSION="${VERSION#v}"; shift 2 ;;
    --tarball) TARBALL="${2:?--tarball needs a file}"; shift 2 ;;
    --site-name) SITE_NAME="${2:?--site-name needs a value}"; shift 2 ;;
    --minimal) warn "--minimal is gone: every hub gets every tool (ignored)"; shift ;;
    --keep-rpcbind) KEEP_RPCBIND=1; shift ;;
    --db-clients) shift ;;  # every hub has them now
    --tools-only) TOOLS_ONLY=1; shift ;;
    --restore-from) RESTORE_FROM="${2:?--restore-from needs a place}"; shift 2 ;;
    --skip-signature) SKIP_SIGNATURE=1; shift ;;
    --no-start) START=0; shift ;;
    --wait) WAIT_MIN="${2:?--wait needs minutes}"; shift 2
            case "$WAIT_MIN" in *[!0-9]*|'') die "--wait takes whole minutes" ;; esac ;;
    --force) FORCE=1; shift ;;
    --allow-downgrade) ALLOW_DOWNGRADE=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --purge) PURGE=1; shift ;;
    --rollback) ROLLBACK=1; shift ;;
    -y|--yes) YES=1; shift ;;
    -h|--help) sed -n '2,46p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash $0)"
# --tools-only also runs without systemd (CI checks the list in a container).
if [ "$TOOLS_ONLY" -eq 0 ] && { ! command -v systemctl >/dev/null || [ ! -d /run/systemd/system ]; }; then die "MagpieBox needs systemd"; fi

# ------------------------------------------------------------------ system
# Read in a subshell: os-release sets VERSION (e.g. "13 (trixie)"), which
# would replace the release asked for with --version (release test,
# 2026-11-16: the installer tried to download "MagpieBox 13 (trixie)").
# shellcheck source=/dev/null
OS=$(. /etc/os-release; echo "${ID:-}:${VERSION_ID:-}")
# shellcheck source=/dev/null
OS_NAME=$(. /etc/os-release; echo "${PRETTY_NAME:-this system}")
case "$OS" in
  debian:13|ubuntu:24.04) ;;
  *) warn "$OS_NAME is not tested; supported are Debian 13 and Ubuntu 24.04"
     [ "$YES" -eq 1 ] || { read -r -p "Continue anyway? [y/N] " a; [ "$a" = y ] || exit 1; } ;;
esac
case "$(uname -m)" in
  x86_64) ARCH=amd64 ;;
  aarch64) ARCH=arm64 ;;
  *) die "unsupported processor $(uname -m) (amd64 and arm64 are)" ;;
esac

installed_version() {
  if [ -x "$PREFIX/bin/mb-hub" ]; then "$PREFIX/bin/mb-hub" --version 2>/dev/null | awk '{print $2}'; fi
}
ver_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" = "$2" ]; }
rel_version() { "$1/bin/mb-hub" --version 2>/dev/null | awk '{print $2}'; }
# Why a hub program refuses hub.toml, in one line (TOML errors span lines).
config_error() { # config_error MB-HUB
  "$1" --config "$ETC/hub.toml" check-config 2>&1 \
    | sed -n 's/^ *//; /unknown field\|invalid\|expected\|missing\|must /{p;q}; $p' | cut -c1-200
}

# Releases: $LIB/releases/<version>-<time>/{bin,agents,share}, complete
# when it holds .complete; $LIB/current and $LIB/previous point at one.
# /usr/local/bin/mb-hub, mbctl, $LIB/agents and /usr/local/share/magpiebox
# point into current. Every switch is a rename, so a power cut leaves the
# old or the new version, never half of each.
swap_link() { # swap_link TARGET LINK
  ln -sfn "$1" "$2.new.$$" && mv -Tf "$2.new.$$" "$2"
}
release_of() { # the release folder a link points at (empty if none)
  local r; r=$(readlink -f "$1" 2>/dev/null) || return 0
  if [ -f "$r/.complete" ]; then echo "$r"; fi
}
link_into_current() {
  swap_link "$LIB/current/bin/mb-hub" "$PREFIX/bin/mb-hub"
  if [ -x "$LIB/current/bin/mbctl" ]; then swap_link "$LIB/current/bin/mbctl" "$PREFIX/bin/mbctl"; else rm -f "$PREFIX/bin/mbctl"; fi
  swap_link "$LIB/current/agents" "$LIB/agents"
  install -d -m 0755 "$PREFIX/share"
  swap_link "$LIB/current/share" "$PREFIX/share/magpiebox"
}
# The services of the current release (an older one may have no mb-diskd).
install_units() {
  local sh="$LIB/current/share"
  sed "s#/usr/local/bin/mb-hub#$PREFIX/bin/mb-hub#" "$sh/mb-hub.service" > "$UNIT.new.$$"
  chmod 0644 "$UNIT.new.$$"; mv -f "$UNIT.new.$$" "$UNIT"
  if [ -f "$sh/mb-diskd.service" ]; then
    sed "s#/usr/local/bin/mb-hub#$PREFIX/bin/mb-hub#" "$sh/mb-diskd.service" > "$DISKD_UNIT.new.$$"
    chmod 0644 "$DISKD_UNIT.new.$$"; mv -f "$DISKD_UNIT.new.$$" "$DISKD_UNIT"
    systemctl daemon-reload
    systemctl enable mb-diskd >/dev/null 2>&1
  else
    if [ -f "$DISKD_UNIT" ]; then systemctl disable --now mb-diskd >/dev/null 2>&1 || true; rm -f "$DISKD_UNIT"; fi
    systemctl daemon-reload
  fi
  # SNMP polling settings asked for in the hub, applied as root.
  local u
  if [ -f "$sh/magpiebox-snmp.path" ]; then
    for u in $SNMP_UNITS; do install -m 0644 "$sh/$u" "/etc/systemd/system/$u"; done
    systemctl daemon-reload
    systemctl enable --now magpiebox-snmp.path >/dev/null 2>&1 || true
  fi
  systemctl enable mb-hub >/dev/null 2>&1
}
# Remove releases that are neither current nor previous (and unfinished
# ones from an interrupted run).
prune_releases() {
  local cur prev d
  cur=$(readlink -f "$LIB/current" 2>/dev/null || true); prev=$(readlink -f "$LIB/previous" 2>/dev/null || true)
  for d in "$LIB"/releases/*/; do
    d=${d%/}; [ -d "$d" ] || continue
    if [ "$d" != "$cur" ] && [ "$d" != "$prev" ]; then rm -rf "$d"; fi
  done
}
# The hub answers on its own address (`listen` of [server]).
hub_url() {
  local listen host port scheme=https
  listen=$(awk '/^\[/ { s = ($0 == "[server]") } s && /^listen *=/ { sub(/^listen *= *"?/, ""); sub(/".*/, ""); print; exit }' "$ETC/hub.toml" 2>/dev/null)
  port=${listen##*:}; port=${port//[!0-9]/}; port=${port:-8443}
  host=${listen%:*}; host=${host#[}; host=${host%]}
  case "$host" in ''|0.0.0.0|::|"$listen") host=127.0.0.1 ;; esac
  case "$host" in *:*) host="[$host]" ;; esac
  if awk '/^\[/ { s = ($0 == "[server]") } s && /^tls *= *"off"/ { f = 1 } END { exit !f }' "$ETC/hub.toml" 2>/dev/null; then scheme=http; fi
  echo "$scheme://$host:$port"
}
# Start (or restart) the services; a failed earlier attempt must not
# leave systemd's start limit in the way.
start_services() {
  systemctl reset-failed mb-hub mb-diskd >/dev/null 2>&1 || true
  if [ -f "$DISKD_UNIT" ]; then systemctl restart mb-diskd || true; fi
  systemctl restart mb-hub || true
}
hub_healthy() { # hub_healthy SECONDS
  local url i
  url=$(hub_url)
  for i in $(seq 1 "$1"); do
    # Without its disk helper the hub would run, but could not mount.
    if systemctl is-active -q mb-hub && { [ ! -f "$DISKD_UNIT" ] || systemctl is-active -q mb-diskd; } \
       && curl -fsk -o /dev/null --max-time 5 "$url/healthz"; then return 0; fi
    if [ "$i" -gt 15 ] && systemctl is-failed -q mb-hub; then return 1; fi
    sleep 1
  done
  return 1
}
# Go back to the previous release: programs, services, agents and the
# database copy taken when the current one was installed over it.
go_back() { # go_back REASON
  local cur prev db
  cur=$(release_of "$LIB/current"); prev=$(release_of "$LIB/previous")
  [ -n "$prev" ] || die "no previous version to go back to"
  say "Going back to MagpieBox $(rel_version "$prev") ($1)"
  systemctl stop mb-hub 2>/dev/null || true
  db=""; [ -n "$cur" ] && [ -f "$cur/db-before-upgrade" ] && db=$(cat "$cur/db-before-upgrade")
  swap_link "releases/$(basename "$prev")" "$LIB/current"
  link_into_current
  install_units
  if [ -n "$db" ] && [ -f "$db" ]; then
    # The newer version may have changed the database: the copy taken
    # before the upgrade goes back too (changes since then are lost).
    warn "the database goes back to its copy from before the upgrade ($(basename "$db"))"
    cp -p "$DATA/hub.db" "$DATA/pre-upgrade/hub-rolled-back-$(date -u +%Y%m%dT%H%M%SZ).db" 2>/dev/null || true
    rm -f "$DATA/hub.db-wal" "$DATA/hub.db-shm"
    install -m 0600 "$db" "$DATA/hub.db"
  fi
  # The newer release is removed: running install.sh again reinstalls it.
  rm -f "$LIB/previous"
  [ -n "$cur" ] && rm -rf "$cur"
  start_services
  if hub_healthy 90; then say "Back on MagpieBox $(installed_version), running"; else
    warn "the previous version does not answer either; see: journalctl -u mb-hub -n 50"; return 1; fi
}

# ------------------------------------------------------------------ uninstall
if [ "$UNINSTALL" -eq 1 ]; then
  v=$(installed_version); say "Removing MagpieBox${v:+ $v}"
  systemctl disable --now mb-hub 2>/dev/null || true
  systemctl disable --now mb-diskd 2>/dev/null || true
  systemctl disable --now magpiebox-snmp.path 2>/dev/null || true
  # SNMP polling asks the hub through mbctl: it stops with the hub.
  if [ -f /etc/systemd/system/snmpd.service.d/magpiebox.conf ]; then
    systemctl disable --now snmpd 2>/dev/null || true
    rm -f /etc/systemd/system/snmpd.service.d/magpiebox.conf /etc/snmp/magpiebox-snmpd.conf /var/lib/snmp/magpiebox.json /var/lib/snmp/magpiebox-ca.crt
  fi
  rm -f /etc/systemd/system/magpiebox-snmp.path /etc/systemd/system/magpiebox-snmp.service
  rm -f "$UNIT" "$DISKD_UNIT" "$PREFIX/bin/mb-hub" "$PREFIX/bin/mbctl"
  # The downloaded database tools (links into $LIB/tools) and the
  # PostgreSQL repository entry; distribution packages stay installed.
  for f in "$PREFIX"/bin/*; do
    [ -L "$f" ] && case "$(readlink "$f")" in "$LIB/tools/"*) rm -f "$f" ;; esac
  done
  rm -f /etc/apt/sources.list.d/magpiebox-pgdg.sources /etc/apt/preferences.d/magpiebox-pgdg /etc/apt/keyrings/magpiebox-pgdg.asc
  # systemd-ssh-generator back on, if this script turned it off.
  if [ -f "$LIB/ssh-generator-off" ] && [ "$(readlink /etc/systemd/system-generators/systemd-ssh-generator 2>/dev/null)" = /dev/null ]; then
    rm -f /etc/systemd/system-generators/systemd-ssh-generator
  fi
  rm -rf "$LIB" "$PREFIX/share/magpiebox"
  systemctl daemon-reload
  if [ "$PURGE" -eq 1 ]; then
    warn "--purge deletes $ETC and $DATA: the catalog, the vault and every repository password."
    warn "Backups on disks and storage stay, readable with the Recovery Kit."
    read -r -p "Type purge to delete them: " a
    [ "$a" = purge ] || die "not purged"
    rm -rf "$ETC" "$DATA"
    say "Settings and data deleted."
  else
    say "Settings ($ETC) and data ($DATA) were kept."
  fi
  exit 0
fi

# ------------------------------------------------------------------ rollback
if [ "$ROLLBACK" -eq 1 ]; then
  # Like an upgrade, a rollback does not cut off running work by itself.
  if [ "$FORCE" -eq 0 ] && systemctl is-active -q mb-hub && [ -f "$ETC/hub.toml" ]; then
    rc=0; "$PREFIX/bin/mb-hub" --config "$ETC/hub.toml" upgrade-check > /run/magpiebox-rollback-check 2>&1 || rc=$?
    if [ "$rc" -eq 3 ]; then
      grep '^running:' /run/magpiebox-rollback-check | sed 's/^running: /  - /' >&2
      rm -f /run/magpiebox-rollback-check
      die "the hub is busy (above); try again when it is done, or add --force"
    fi
    rm -f /run/magpiebox-rollback-check
  fi
  if [ -L "$LIB/current" ]; then
    # A setting only the newer version knows makes the previous one refuse
    # the configuration: say so before switching anything.
    prevrel=$(release_of "$LIB/previous")
    if [ -n "$prevrel" ] && [ -f "$ETC/hub.toml" ] \
       && ! "$prevrel/bin/mb-hub" --config "$ETC/hub.toml" check-config >/dev/null 2>&1; then
      die "MagpieBox $(rel_version "$prevrel") does not accept $ETC/hub.toml: $(config_error "$prevrel/bin/mb-hub"). Remove that setting, then roll back (nothing was changed)"
    fi
    go_back "asked for" || exit 1
    exit 0
  fi
  # Installed by an installer from before ADR-013: only the programs and
  # the database were kept.
  [ -x "$LIB/previous/mb-hub" ] || die "no previous version to go back to"
  prev=$("$LIB/previous/mb-hub" --version | awk '{print $2}')
  db=$(find "$DATA/pre-upgrade" -maxdepth 1 -name 'hub-*.db' ! -name 'hub-rolled-back-*' -printf '%T@ %p\n' 2>/dev/null \
    | sort -rn | head -n 1 | cut -d' ' -f2-)
  say "Going back to MagpieBox $prev"
  systemctl stop mb-hub || true
  install -m 0755 "$LIB/previous/mb-hub" "$PREFIX/bin/mb-hub"
  [ -x "$LIB/previous/mbctl" ] && install -m 0755 "$LIB/previous/mbctl" "$PREFIX/bin/mbctl"
  if [ -n "$db" ]; then
    warn "the database goes back to its copy from before the upgrade ($(basename "$db"))"
    cp "$DATA/hub.db" "$DATA/pre-upgrade/hub-rolled-back-$(date -u +%Y%m%dT%H%M%SZ).db" 2>/dev/null || true
    rm -f "$DATA/hub.db-wal" "$DATA/hub.db-shm"
    install -m 0600 "$db" "$DATA/hub.db"
  fi
  start_services
  say "Done: $("$PREFIX/bin/mb-hub" --version)"
  exit 0
fi

# ------------------------------------------------------------------ packages
# systemd 256+ runs systemd-ssh-generator at every boot and every
# `systemctl daemon-reload` (installing packages and services does several).
# On a VM without a vsock device (Proxmox, KVM, most clouds) it prints
# "Failed to query local AF_VSOCK CID: Cannot assign requested address" to
# the console each time. It only adds SSH over vsock and a local-only SSH
# socket, which a hub does not use; the normal SSH server is untouched. If
# the generator fails here, it is turned off (a link to /dev/null, the
# documented way), unless the admin already put something in its place.
# --uninstall puts it back.
SSH_GEN=/usr/lib/systemd/system-generators/systemd-ssh-generator
SSH_GEN_OFF=/etc/systemd/system-generators/systemd-ssh-generator
SSH_GEN_MARK="$LIB/ssh-generator-off"
quiet_ssh_generator() {
  [ -x "$SSH_GEN" ] && [ -d /run/systemd/system ] || return 0
  { [ -e "$SSH_GEN_OFF" ] || [ -L "$SSH_GEN_OFF" ]; } && return 0
  local t
  t=$(mktemp -d)
  if ! SYSTEMD_LOG_TARGET=console "$SSH_GEN" "$t/a" "$t/b" "$t/c" >"$t/out" 2>&1 \
     && grep -q 'AF_VSOCK' "$t/out"; then
    install -d -m 0755 "$(dirname "$SSH_GEN_OFF")" "$LIB"
    ln -s /dev/null "$SSH_GEN_OFF"
    : > "$SSH_GEN_MARK"
    systemctl daemon-reload
    say "systemd-ssh-generator turned off: no vsock here, it only printed AF_VSOCK errors (SSH is unchanged)"
  fi
  rm -rf "$t"
}

# What this script itself needs before it can fetch and check a release.
bootstrap_packages() {
  quiet_ssh_generator
  local need=() p
  for p in curl:curl ssh-keygen:openssh-client gpg:gpg tar:tar unzip:unzip bzip2:bzip2; do
    command -v "${p%%:*}" >/dev/null || need+=("${p#*:}")
  done
  [ -e /etc/ssl/certs/ca-certificates.crt ] || need+=(ca-certificates)
  [ ${#need[@]} -eq 0 ] && return 0
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends "${need[@]}" >/dev/null
}

# The programs the hub runs: share/hub-tools.txt lists each with where it
# comes from. Everything with an apt, pgdg or download source is installed
# (or brought up to date) on every install and upgrade.
TOOLS_LIST=""
find_tools_list() {
  local f
  for f in "${SRC:+$SRC/share/hub-tools.txt}" "$here/share/hub-tools.txt" "$here/hub-tools.txt"; do
    [ -n "$f" ] && [ -f "$f" ] && { TOOLS_LIST=$f; return 0; }
  done
  return 1
}
apt_has() { apt-cache policy "$1" 2>/dev/null | awk '/Candidate:/ {print $2}' | grep -qv '^(none)$'; }
installed() { dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q 'ok installed'; }
fetch_checked() { # URL SHA256 FILE
  curl -fsSL --retry 3 -o "$3" "$1" && echo "$2  $3" | sha256sum -c - >/dev/null 2>&1
}
# A tool in /usr/local/bin, unless someone put their own program there.
link_tool() { # TARGET NAME
  local dst="$PREFIX/bin/$2"
  if [ -e "$dst" ] && [ ! -L "$dst" ]; then warn "$dst is not MagpieBox's: left as it is"; return 0; fi
  ln -sfn "$1" "$dst"
}
# Keep only this version of a downloaded tool.
prune_tool() { # PREFIX KEEP
  find "$LIB/tools" -mindepth 1 -maxdepth 1 -name "$1-*" ! -name "$2" -exec rm -rf {} + 2>/dev/null || true
}
unpack_tool() { # TARBALL DIR MEMBER...
  local tb=$1 dir=$2; shift 2
  rm -rf "$dir.new"; mkdir -p "$dir.new"
  tar -xzf "$tb" -C "$dir.new" "$@" || { rm -rf "$dir.new"; return 1; }
  rm -rf "$dir"; mv "$dir.new" "$dir"
}

# PostgreSQL's own repository, for the newest pg_dump: a newer pg_dump
# backs up every older server, an older one refuses a newer server.
# Only its PostgreSQL client packages are taken from it (apt pinning).
setup_pgdg() {
  local codename key=/etc/apt/keyrings/magpiebox-pgdg.asc fpr
  # shellcheck source=/dev/null
  codename=$(. /etc/os-release; echo "${VERSION_CODENAME:-}")
  [ -n "$codename" ] || return 1
  if curl -fsSL --retry 3 -o "$WORK/pgdg.asc" https://www.postgresql.org/media/keys/ACCC4CF8.asc; then
    fpr=$(gpg --show-keys --with-colons "$WORK/pgdg.asc" 2>/dev/null | awk -F: '/^fpr:/ {print $10; exit}')
    if [ "$fpr" != "$PGDG_KEY_FPR" ]; then
      warn "the PostgreSQL repository key has another fingerprint ($fpr): not used"
      return 1
    fi
    install -D -m 0644 "$WORK/pgdg.asc" "$key"
  fi
  [ -s "$key" ] || return 1
  cat > /etc/apt/sources.list.d/magpiebox-pgdg.sources <<PGDG
# Added by MagpieBox (install.sh): the newest PostgreSQL client tools.
Types: deb
URIs: https://apt.postgresql.org/pub/repos/apt
Suites: ${codename}-pgdg
Components: main
Signed-By: $key
PGDG
  cat > /etc/apt/preferences.d/magpiebox-pgdg <<'PREF'
# Added by MagpieBox (install.sh): only the PostgreSQL client comes from
# apt.postgresql.org; everything else stays with the distribution.
Package: *
Pin: origin apt.postgresql.org
Pin-Priority: 100

Package: postgresql-client postgresql-client-* postgresql-client-common postgresql-common libpq5 pgdg-keyring
Pin: origin apt.postgresql.org
Pin-Priority: 500
PREF
  chmod 0644 /etc/apt/sources.list.d/magpiebox-pgdg.sources /etc/apt/preferences.d/magpiebox-pgdg
}
remove_pgdg() {
  rm -f /etc/apt/sources.list.d/magpiebox-pgdg.sources /etc/apt/preferences.d/magpiebox-pgdg /etc/apt/keyrings/magpiebox-pgdg.asc
}

download_rclone() {
  local have="" f sum
  if [ -x "$RCLONE" ]; then have=$("$RCLONE" version 2>/dev/null | awk 'NR==1 {print $2}' | tr -d v); fi
  if [ -n "$have" ] && ver_ge "$have" "$RCLONE_VERSION"; then return 0; fi
  f="rclone-v${RCLONE_VERSION}-linux-${ARCH}.zip"
  case "$ARCH" in amd64) sum=$RCLONE_SHA256_amd64 ;; *) sum=$RCLONE_SHA256_arm64 ;; esac
  fetch_checked "https://downloads.rclone.org/v${RCLONE_VERSION}/$f" "$sum" "$WORK/$f" || return 1
  unzip -q -j -o "$WORK/$f" "${f%.zip}/rclone" -d "$WORK" || return 1
  install -m 0755 "$WORK/rclone" "$RCLONE"
}
download_mongodb_database_tools() {
  local a=x86_64 sum=$MONGO_TOOLS_SHA256_amd64 name dir
  [ "$ARCH" = arm64 ] && { a=arm64; sum=$MONGO_TOOLS_SHA256_arm64; }
  # The Ubuntu 24.04 build: MongoDB has no Debian build for arm64, and it
  # runs on Debian 13 as well.
  name="mongodb-database-tools-ubuntu2404-$a-$MONGO_TOOLS_VERSION"; dir="$LIB/tools/$name"
  if [ ! -x "$dir/bin/mongodump" ]; then
    fetch_checked "https://fastdl.mongodb.org/tools/db/$name.tgz" "$sum" "$WORK/mongo-tools.tgz" || return 1
    unpack_tool "$WORK/mongo-tools.tgz" "$dir" --strip-components=1 \
      "$name/bin/mongodump" "$name/bin/mongorestore" "$name/LICENSE.md" "$name/THIRD-PARTY-NOTICES" || return 1
  fi
  link_tool "$dir/bin/mongodump" mongodump; link_tool "$dir/bin/mongorestore" mongorestore
  prune_tool mongodb-database-tools "$name"
}
download_mongosh() {
  local a=x64 sum=$MONGOSH_SHA256_amd64 name dir
  [ "$ARCH" = arm64 ] && { a=arm64; sum=$MONGOSH_SHA256_arm64; }
  name="mongosh-$MONGOSH_VERSION-linux-$a"; dir="$LIB/tools/$name"
  if [ ! -x "$dir/bin/mongosh" ]; then
    fetch_checked "https://github.com/mongodb-js/mongosh/releases/download/v$MONGOSH_VERSION/$name.tgz" "$sum" "$WORK/mongosh.tgz" || return 1
    # Without mongosh_crypt_v1.so (Queryable Encryption, under MongoDB's
    # commercial licence): MagpieBox never uses it.
    unpack_tool "$WORK/mongosh.tgz" "$dir" --strip-components=1 \
      "$name/bin/mongosh" "$name/LICENSE-mongosh" "$name/THIRD_PARTY_NOTICES" || return 1
  fi
  link_tool "$dir/bin/mongosh" mongosh
  prune_tool mongosh "$name"
}
download_influx_cli() {
  local sum=$INFLUX_CLI_SHA256_amd64 name dir
  [ "$ARCH" = arm64 ] && sum=$INFLUX_CLI_SHA256_arm64
  name="influx-cli-$INFLUX_CLI_VERSION"; dir="$LIB/tools/$name"
  if [ ! -x "$dir/influx" ]; then
    fetch_checked "https://dl.influxdata.com/influxdb/releases/influxdb2-client-$INFLUX_CLI_VERSION-linux-$ARCH.tar.gz" "$sum" "$WORK/influx.tgz" || return 1
    unpack_tool "$WORK/influx.tgz" "$dir" ./influx ./LICENSE || return 1
  fi
  link_tool "$dir/influx" influx
  prune_tool influx-cli "$name"
}

# Programs of the list that are not where the hub looks for them.
MISSING_TOOLS=()
check_tools() {
  local prog src rest
  MISSING_TOOLS=()
  while read -r prog src rest; do
    case "$prog" in ''|'#'*|-) continue ;; esac
    case "$src" in apt:*|pgdg:*|download:*) ;; *) continue ;; esac
    PATH="$PREFIX/bin:/usr/local/sbin:/usr/sbin:/usr/bin:/sbin:/bin" command -v "$prog" >/dev/null \
      || MISSING_TOOLS+=("$prog ($src)")
  done < "$TOOLS_LIST"
}

install_requirements() {
  find_tools_list || die "no hub-tools.txt next to install.sh or in the release"
  say "Installing the programs MagpieBox uses (share/hub-tools.txt)"
  export DEBIAN_FRONTEND=noninteractive
  local prog src rest pkgs=() pgdg=() downloads=() alt a had_snmpd=0 p
  installed snmpd && had_snmpd=1
  apt-get update -qq || die "apt-get update failed"
  while read -r prog src rest; do
    case "$prog" in ''|'#'*) continue ;; esac
    case "$src" in
      apt:*|lib:*)
        alt=${src#*:}; p=""
        IFS='|' read -r -a cands <<< "$alt"
        for a in "${cands[@]}"; do apt_has "$a" && { p=$a; break; }; done
        if [ -n "$p" ]; then pkgs+=("$p"); else warn "no package ${alt//|/ or } here (for $prog)"; fi ;;
      pgdg:*) pgdg+=("${src#pgdg:}") ;;
      download:*) downloads+=("${src#download:}") ;;
    esac
  done < "$TOOLS_LIST"
  if [ ${#pgdg[@]} -gt 0 ]; then
    if setup_pgdg && apt-get update -qq; then
      say "PostgreSQL client from apt.postgresql.org"
    else
      warn "apt.postgresql.org could not be used: the distribution's PostgreSQL client is installed (it cannot back up newer servers)"
      remove_pgdg; apt-get update -qq || true
    fi
    pkgs+=("${pgdg[@]}")
  fi
  mapfile -t pkgs < <(printf '%s\n' "${pkgs[@]}" | sort -u)
  apt-get install -y -qq --no-install-recommends "${pkgs[@]}" >/dev/null || die "the packages could not be installed (apt-get install ${pkgs[*]})"
  # nfs-common pulls in rpcbind, which listens on port 111 on every interface
  # (finding F-001). The hub needs none: NFSv4 locks inside the protocol and
  # the hub mounts NFSv3 with `nolock` (restic locks with its own files).
  if [ "$KEEP_RPCBIND" -eq 0 ] && installed rpcbind && [ -d /run/systemd/system ]; then
    systemctl disable --now rpcbind.socket rpcbind.service >/dev/null 2>&1 || true
    systemctl mask rpcbind.socket rpcbind.service >/dev/null 2>&1 || true
    say "rpcbind turned off (port 111); --keep-rpcbind keeps it"
  fi
  # snmpd stays off until an admin turns SNMP polling on (Settings >
  # Monitoring); a hub that already had it keeps its state.
  if [ "$had_snmpd" -eq 0 ] && installed snmpd && [ -d /run/systemd/system ]; then
    systemctl disable --now snmpd >/dev/null 2>&1 || true
  fi
  install -d -m 0755 "$LIB/tools"
  mapfile -t downloads < <(printf '%s\n' "${downloads[@]}" | sort -u)
  for p in "${downloads[@]}"; do
    "download_${p//-/_}" || warn "$p could not be downloaded; run this script again with --tools-only to retry"
  done
  check_tools
  if [ ${#MISSING_TOOLS[@]} -gt 0 ]; then
    warn "not installed: ${MISSING_TOOLS[*]}"
  else
    say "Every program in the list is installed"
  fi
}

# ------------------------------------------------------------------ tools only
if [ "$TOOLS_ONLY" -eq 1 ]; then
  here=$(cd "$(dirname "$0")" && pwd)
  WORK=$(mktemp -d /var/tmp/magpiebox-tools.XXXXXX)
  trap 'rm -rf "$WORK"' EXIT
  RCLONE="$PREFIX/bin/rclone"
  bootstrap_packages
  install_requirements
  [ ${#MISSING_TOOLS[@]} -eq 0 ] || exit 1
  exit 0
fi

bootstrap_packages

# The tarball must match SHA256SUMS next to it, and SHA256SUMS must carry
# the release key's signature (SHA256SUMS.sig). A development build of this
# script has no key and checks the checksum only.
verify_release() {
  local tb=$1 dir name
  dir=$(cd "$(dirname "$tb")" && pwd); name=$(basename "$tb")
  if [ "$SKIP_SIGNATURE" -eq 1 ]; then
    warn "--skip-signature: $name is NOT verified"
    return 0
  fi
  if [ -n "$RELEASE_KEY" ]; then
    if [ ! -f "$dir/SHA256SUMS" ] || [ ! -f "$dir/SHA256SUMS.sig" ]; then
      die "no signed checksums next to $name (SHA256SUMS and SHA256SUMS.sig from the same release); --skip-signature installs a build you made yourself"
    fi
    printf 'magpiebox-release %s\n' "$RELEASE_KEY" > "$WORK/allowed_signers"
    ssh-keygen -Y verify -f "$WORK/allowed_signers" -I magpiebox-release -n magpiebox-release \
      -s "$dir/SHA256SUMS.sig" < "$dir/SHA256SUMS" >/dev/null 2>&1 \
      || die "SHA256SUMS is not signed by the MagpieBox release key: not installing"
    say "Release signature verified"
  elif [ ! -f "$dir/SHA256SUMS" ]; then
    warn "development build of install.sh and no SHA256SUMS next to $name: not verified"
    return 0
  else
    warn "development build of install.sh: checksum checked, no signature"
  fi
  (cd "$dir" && grep " $name\$" SHA256SUMS | sha256sum -c - >/dev/null 2>&1) \
    || die "$name does not match its checksum in SHA256SUMS"
}

# ------------------------------------------------------------------ release
WORK=$(mktemp -d /var/tmp/magpiebox-install.XXXXXX)
# Whatever stops this script after the hub was stopped (an error, Ctrl-C)
# leaves a running hub: the previous version comes back on an upgrade, the
# hub is started again otherwise.
STOPPED=0 UPGRADING=0 DONE=0 STAGING=0 REL=""
on_exit() {
  local rc=$?
  trap - EXIT INT TERM
  rm -f "$HOLD"
  if [ "$STAGING" -eq 1 ] && [ -n "$REL" ]; then
    rm -rf "$REL"
    warn "the new release could not be unpacked (above); nothing was changed${OLD:+, MagpieBox $OLD keeps running}"
  fi
  if [ "$DONE" -eq 0 ] && [ "$UPGRADING" -eq 1 ]; then
    warn "the upgrade did not finish; going back to the previous version"
    go_back "the upgrade did not finish" || true
  elif [ "$DONE" -eq 0 ] && [ "$STOPPED" -eq 1 ] && [ "$START" -eq 1 ]; then
    start_services
  fi
  rm -rf "$WORK"
  exit "$rc"
}
trap on_exit EXIT
trap 'exit 130' INT TERM
here=$(cd "$(dirname "$0")" && pwd)
if [ -z "$TARBALL" ] && [ -x "$here/bin/mb-hub" ]; then
  SRC="$here"  # run from an unpacked release folder
else
  if [ -z "$TARBALL" ]; then
    if [ -z "$VERSION" ]; then
      VERSION=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
        | sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)
      [ -n "$VERSION" ] || die "could not find the newest release (use --version or --tarball)"
    fi
    name="magpiebox-${VERSION}-linux-${ARCH}.tar.gz"
    base="https://github.com/$REPO/releases/download/v${VERSION}"
    say "Downloading MagpieBox $VERSION ($ARCH)"
    curl -fsSL -o "$WORK/$name" "$base/$name" || die "download failed: $base/$name"
    curl -fsSL -o "$WORK/SHA256SUMS" "$base/SHA256SUMS" || die "download failed: $base/SHA256SUMS"
    curl -fsSL -o "$WORK/SHA256SUMS.sig" "$base/SHA256SUMS.sig" 2>/dev/null || rm -f "$WORK/SHA256SUMS.sig"
    TARBALL="$WORK/$name"
  fi
  verify_release "$TARBALL"
  mkdir -p "$WORK/release"
  tar -xzf "$TARBALL" -C "$WORK/release" --strip-components=1
  SRC="$WORK/release"
fi
[ -x "$SRC/bin/mb-hub" ] || die "no bin/mb-hub in the release"
NEW=$("$SRC/bin/mb-hub" --version | awk '{print $2}')
OLD=$(installed_version)

# ------------------------------------------------------------------ pre-flight
# Everything that can refuse an upgrade is checked before the hub stops.
if [ -n "$OLD" ]; then
  if [ "$OLD" != "$NEW" ] && ver_ge "$OLD" "$NEW" && [ "$ALLOW_DOWNGRADE" -eq 0 ]; then
    die "MagpieBox $NEW is older than the installed $OLD: not installing (sudo bash install.sh --rollback goes back to the previous version; --allow-downgrade forces it)"
  fi
  if [ -f "$ETC/hub.toml" ] && [ -z "$RESTORE_FROM" ]; then
    "$SRC/bin/mb-hub" --config "$ETC/hub.toml" check-config >/dev/null 2>&1 \
      || die "MagpieBox $NEW does not accept $ETC/hub.toml (nothing was changed): $(config_error "$SRC/bin/mb-hub")"
    rc=0; "$SRC/bin/mb-hub" --config "$ETC/hub.toml" upgrade-check >/dev/null 2>&1 || rc=$?
    [ "$rc" -ne 4 ] || die "the hub's database was made by a newer MagpieBox than $NEW (nothing was changed)"
  fi
fi
# Room for the new release next to the old one, and for the database copy
# (checked again after any wait: a running backup may fill the same disk).
free_kb() { df -Pk "$1" 2>/dev/null | awk 'NR == 2 { print $4 }'; }
check_space() {
  local need dbkb
  mkdir -p "$LIB" "$DATA"
  need=$(( $(du -sk "$SRC" | cut -f1) + 51200 ))
  dbkb=0; [ -f "$DATA/hub.db" ] && dbkb=$(du -sk "$DATA/hub.db" | cut -f1)
  if [ "$(df -P "$LIB" | awk 'NR == 2 { print $1 }')" = "$(df -P "$DATA" | awk 'NR == 2 { print $1 }')" ]; then
    need=$(( need + dbkb ))
  elif [ "$(free_kb "$DATA")" -lt $(( dbkb + 51200 )) ]; then
    die "not enough free space in $DATA for a copy of the database (nothing was changed)"
  fi
  [ "$(free_kb "$LIB")" -ge "$need" ] \
    || die "not enough free space in $LIB: $((need / 1024)) MB needed, $(( $(free_kb "$LIB") / 1024 )) MB free (nothing was changed)"
}
# The programs every feature needs, before anything is stopped (installing
# them changes nothing the running hub uses).
RCLONE="$PREFIX/bin/rclone"
install_requirements

check_space

# Running work: backups, restores, a disk being formatted. The hold makes
# the hub start nothing new while we wait (hubs from before 0.9.1 ignore it).
cleanup_hold() { rm -f "$HOLD"; }  # also on exit
if [ -n "$OLD" ] && [ "$FORCE" -eq 0 ] && systemctl is-active -q mb-hub && [ -f "$ETC/hub.toml" ]; then
  busy() { "$SRC/bin/mb-hub" --config "$ETC/hub.toml" upgrade-check >"$WORK/busy" 2>&1; [ $? -eq 3 ]; }
  if busy; then
    if [ -d "$(dirname "$HOLD")" ]; then : > "$HOLD"; fi
    say "The hub is busy; the upgrade waits for it (new jobs are held):"
    grep '^running:' "$WORK/busy" | sed 's/^running: /  - /'
    if [ "$YES" -eq 0 ] && [ -t 0 ]; then
      read -r -p "Wait up to $WAIT_MIN minutes [W], upgrade now and cut it off [n], or cancel [c]? " a
      case "$a" in
        n|N) FORCE=1 ;;
        c|C) cleanup_hold; die "cancelled (nothing was changed)" ;;
      esac
    fi
    if [ "$FORCE" -eq 0 ]; then
      end=$(( $(date +%s) + WAIT_MIN * 60 ))
      while busy; do
        if [ "$(date +%s)" -ge "$end" ]; then
          cleanup_hold
          die "the hub is still busy after $WAIT_MIN minutes (nothing was changed); try again later, or use --force"
        fi
        [ -f "$HOLD" ] && touch "$HOLD"
        sleep 15
      done
      say "The hub is idle"
    fi
  fi
  q=$(sed -n 's/^waiting to start: \([0-9]*\).*/\1/p' "$WORK/busy")
  [ -z "$q" ] || say "$q job(s) waiting to start will start after the upgrade"
fi


# ------------------------------------------------------------------ restic
restic_version() { "$1" version 2>/dev/null | awk '{print $2}'; }
RESTIC=""
# The restic in the release is checked with the release's signed checksums
# and is current; the hub uses it unless the system has a newer one (the
# distribution's can be far behind, without restic's own security fixes).
pf=linux-x86_64; [ "$ARCH" = arm64 ] && pf=linux-aarch64
if [ -x "$SRC/agents/$pf/restic" ]; then
  install -D -m 0755 "$SRC/agents/$pf/restic" "$LIB/bin/restic"
  RESTIC="$LIB/bin/restic"
  bundled=$(restic_version "$RESTIC")
  if [ -x /usr/bin/restic ]; then
    sys=$(restic_version /usr/bin/restic)
    if [ -n "$sys" ] && [ "$sys" != "$bundled" ] && ver_ge "$sys" "$bundled"; then RESTIC=/usr/bin/restic; fi
  fi
fi
if [ -z "$RESTIC" ] && [ -x /usr/bin/restic ] && ver_ge "$(restic_version /usr/bin/restic)" "$RESTIC_MIN"; then RESTIC=/usr/bin/restic; fi
if [ -z "$RESTIC" ]; then
  # Debian 13 has a new enough restic; Ubuntu 24.04's (0.16) is too old.
  cand=$(apt-cache policy restic 2>/dev/null | awk '/Candidate:/ {print $2}' | sed 's/^[0-9]*://; s/[-+~].*//')
  if [ -n "$cand" ] && [ "$cand" != "(none)" ] && ver_ge "$cand" "$RESTIC_MIN"; then
    apt-get install -y -qq --no-install-recommends restic >/dev/null
    RESTIC=/usr/bin/restic
  else
    die "no restic $RESTIC_MIN or newer available"
  fi
fi
say "restic $(restic_version "$RESTIC") at $RESTIC"

# ------------------------------------------------------------------ stage
# The new release goes into its own folder first; nothing running changes.
check_space
install -d -m 0755 "$LIB/releases"
prune_releases
REL="$LIB/releases/$NEW-$(date -u +%Y%m%dT%H%M%SZ)"
STAGING=1
mkdir -p "$REL/bin" "$REL/share"
install -m 0755 "$SRC/bin/mb-hub" "$REL/bin/mb-hub"
[ -x "$SRC/bin/mbctl" ] && install -m 0755 "$SRC/bin/mbctl" "$REL/bin/mbctl"
# Agents and their restic, offered to other machines by the hub.
if [ -d "$SRC/agents" ]; then cp -a "$SRC/agents" "$REL/agents"; else mkdir -p "$REL/agents"; fi
if [ -f "$SRC/share/hub.toml.example" ]; then install -m 0644 "$SRC/share/hub.toml.example" "$REL/share/"; fi
# The program list: `install.sh --tools-only` here repairs a hub.
if [ -f "$TOOLS_LIST" ]; then install -m 0644 "$TOOLS_LIST" "$REL/share/hub-tools.txt"; fi
for d in grafana prometheus snmp docs; do
  if [ -d "$SRC/share/$d" ]; then cp -a "$SRC/share/$d" "$REL/share/"; fi
done
install -m 0644 "$SRC/share/mb-hub.service" "$REL/share/"
# This installer, kept with its release: `mbctl upgrade --rollback` runs it.
[ -f "$SRC/install.sh" ] && install -m 0755 "$SRC/install.sh" "$REL/share/install.sh"
# The disk helper (ADR-012): the hub itself has no mount rights.
[ -f "$SRC/share/mb-diskd.service" ] && install -m 0644 "$SRC/share/mb-diskd.service" "$REL/share/"
for u in $SNMP_UNITS; do [ -f "$SRC/share/$u" ] && install -m 0644 "$SRC/share/$u" "$REL/share/"; done
sync -f "$REL" 2>/dev/null || sync
: > "$REL/.complete"
STAGING=0

# An install from before ADR-013 (plain files): keep it as a complete
# release, so that --rollback has everything.
if [ -n "$OLD" ] && [ ! -L "$LIB/current" ]; then
  OLDREL="$LIB/releases/$OLD-installed"
  rm -rf "$OLDREL"; mkdir -p "$OLDREL/bin" "$OLDREL/share"
  cp -p "$PREFIX/bin/mb-hub" "$OLDREL/bin/"
  [ -x "$PREFIX/bin/mbctl" ] && cp -p "$PREFIX/bin/mbctl" "$OLDREL/bin/"
  if [ -d "$LIB/agents" ] && [ ! -L "$LIB/agents" ]; then cp -a "$LIB/agents" "$OLDREL/agents"; else mkdir -p "$OLDREL/agents"; fi
  if [ -d "$PREFIX/share/magpiebox" ] && [ ! -L "$PREFIX/share/magpiebox" ]; then cp -a "$PREFIX/share/magpiebox/." "$OLDREL/share/"; fi
  # Its services as installed (with this machine's paths).
  [ -f "$UNIT" ] && cp -p "$UNIT" "$OLDREL/share/mb-hub.service"
  [ -f "$DISKD_UNIT" ] && cp -p "$DISKD_UNIT" "$OLDREL/share/mb-diskd.service"
  : > "$OLDREL/.complete"
  swap_link "releases/$(basename "$OLDREL")" "$LIB/current"
fi

# ------------------------------------------------------------------ switch
CUR=$(release_of "$LIB/current")
if [ -n "$OLD" ]; then
  if [ "$OLD" = "$NEW" ]; then say "MagpieBox $NEW is installed; reinstalling"; else say "Upgrading MagpieBox $OLD → $NEW"; fi
  STOPPED=1
  systemctl stop mb-hub 2>/dev/null || true
  if [ -f "$DATA/hub.db" ]; then
    # With the hub stopped, the database file is consistent.
    install -d -m 0700 "$DATA/pre-upgrade"
    dbcopy="$DATA/pre-upgrade/hub-$OLD-$(date -u +%Y%m%dT%H%M%SZ).db"
    cp -p "$DATA/hub.db" "$dbcopy"
    find "$DATA/pre-upgrade" -maxdepth 1 -name 'hub-*.db' -printf '%T@ %p\n' | sort -rn | tail -n +4 \
      | cut -d' ' -f2- | xargs -r -d '\n' rm -f
    if [ "$OLD" = "$NEW" ] && [ -n "$CUR" ] && [ -f "$CUR/db-before-upgrade" ]; then
      cp -p "$CUR/db-before-upgrade" "$REL/"   # a reinstall keeps the way back
    elif [ "$OLD" != "$NEW" ]; then
      echo "$dbcopy" > "$REL/db-before-upgrade"
    fi
  fi
else
  say "Installing MagpieBox $NEW"
fi
# The previous version stays complete; a reinstall of the same version
# keeps the one before it.
if [ -n "$CUR" ] && [ "$OLD" != "$NEW" ]; then
  [ -L "$LIB/previous" ] || rm -rf "$LIB/previous"   # programs kept by an old installer
  swap_link "releases/$(basename "$CUR")" "$LIB/previous"
  UPGRADING=1
fi
swap_link "releases/$(basename "$REL")" "$LIB/current"
# Old installers left plain folders where links now go.
[ -L "$LIB/agents" ] || rm -rf "$LIB/agents"
[ -L "$PREFIX/share/magpiebox" ] || rm -rf "$PREFIX/share/magpiebox"
link_into_current
install_units
prune_releases

# rclone mounts (online storage as a source) run as this unprivileged user,
# through fusermount3; --allow-other lets the hub read them.
if ! id magpiebox-fuse >/dev/null 2>&1; then
  /usr/sbin/useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin magpiebox-fuse
fi
if [ -f /etc/fuse.conf ] && ! grep -q '^[[:space:]]*user_allow_other' /etc/fuse.conf; then
  echo 'user_allow_other' >> /etc/fuse.conf
fi

# ------------------------------------------------------------------ config
install -d -m 0750 "$ETC"
if [ ! -f "$ETC/hub.toml" ] && [ -z "$RESTORE_FROM" ]; then
  [ -n "$SITE_NAME" ] || SITE_NAME=$(hostname -s)
  tz=$(timedatectl show -p Timezone --value 2>/dev/null || true)
  cat > "$ETC/hub.toml" <<CONF
# MagpieBox hub configuration (written by install.sh). Every key and its
# default is described in $PREFIX/share/magpiebox/hub.toml.example.

[site]
name = "${SITE_NAME//\"/}"
timezone = "${tz}"

[backup]
restic = "$RESTIC"

[connections]
rclone = "$RCLONE"

[agents]
bin_dir = "$LIB/agents"
CONF
  chmod 0640 "$ETC/hub.toml"
elif [ -f "$ETC/hub.toml" ]; then
  # Keep the admin's file; point it at the restic this script found.
  if grep -q '^restic *=' "$ETC/hub.toml"; then
    sed -i "s#^restic *=.*#restic = \"$RESTIC\"#" "$ETC/hub.toml"
  fi
fi
"$PREFIX/bin/mb-hub" --config "$ETC/hub.toml" check-config >/dev/null 2>&1 || [ -n "$RESTORE_FROM" ] \
  || die "$ETC/hub.toml is not valid: $(config_error "$PREFIX/bin/mb-hub")"

# ------------------------------------------------------------------ restore
if [ -n "$RESTORE_FROM" ]; then
  say "Rebuilding the hub from its own backup ($RESTORE_FROM)"
  systemctl stop mb-hub 2>/dev/null || true
  cfgarg=(); [ -f "$ETC/hub.toml" ] && cfgarg=(--config "$ETC/hub.toml")
  MB_RESTIC="$RESTIC" "$PREFIX/bin/mb-hub" "${cfgarg[@]}" restore --from "$RESTORE_FROM" || die "the restore did not finish (nothing was started)"
  # The copy's configuration may name another restic path.
  [ -f "$ETC/hub.toml" ] && grep -q '^restic *=' "$ETC/hub.toml" && sed -i "s#^restic *=.*#restic = \"$RESTIC\"#" "$ETC/hub.toml"
fi

# ------------------------------------------------------------------ start
if [ "$START" -eq 1 ]; then
  start_services
  if ! hub_healthy 90; then
    journalctl -u mb-hub -u mb-diskd -n 15 --no-pager 2>/dev/null | sed 's/^/  | /' >&2 || true
    [ "$UPGRADING" -eq 1 ] && warn "MagpieBox $NEW did not start (its log is above)"
    die "the hub did not start; see: journalctl -u mb-hub -n 50"
  fi
  url=$(hub_url); scheme=${url%%:*}; port=${url##*:}
  ip=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p')
  ip=${ip:-$(hostname -I 2>/dev/null | awk '{print $1}')}
  say "MagpieBox $NEW is running"
  if [ -f "$DATA/setup-token" ]; then
    echo
    echo "  Open   $scheme://${ip:-<this machine>}:$port/setup"
    echo "  Setup token (one use): $(cat "$DATA/setup-token")"
    echo
    echo "  The browser warns about the certificate until you trust"
    echo "  $DATA/tls/ca.crt (its fingerprint is shown on the setup page)."
  else
    echo "  Open   $scheme://${ip:-<this machine>}:$port/"
  fi
else
  say "MagpieBox $NEW is installed (not started: systemctl start mb-hub)"
fi
DONE=1
