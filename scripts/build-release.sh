#!/usr/bin/env bash
# Assemble the release tarballs from built binaries.
#
#   scripts/build-release.sh BINS OUT
#
# BINS holds one folder per platform, as CI's build jobs leave them:
#   BINS/linux-x86_64/{mb-hub,mbctl,mb-agent,restic}
#   BINS/linux-aarch64/{mb-hub,mbctl,mb-agent,restic}
#   BINS/windows-x86_64/{magpiebox-agent.msi,mb-agent.exe,restic.exe}  (optional)
# OUT gets magpiebox-<version>-linux-<arch>.tar.gz for each Linux
# platform found, install.sh and SHA256SUMS. Each tarball holds its hub
# programs and the agents for every platform (the hub offers them to the
# machines it backs up).
set -euo pipefail
cd "$(dirname "$0")/.."
BINS=$(cd "${1:?BINS folder}" && pwd)
OUT=${2:?OUT folder}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
RESTIC_VERSION=0.18.0

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# install.sh with the release key in it (packaging/release-signing-key.pub;
# without it, a development build that checks checksums only).
KEY_FILE=${MB_RELEASE_KEY_FILE:-packaging/release-signing-key.pub}
cp packaging/install.sh "$TMP/install.sh"
if [ -f "$KEY_FILE" ]; then
  key=$(awk 'NF>=2 {print $1" "$2; exit}' "$KEY_FILE")
  case "$key" in ssh-ed25519\ *) ;; *) echo "$KEY_FILE is not an ssh-ed25519 public key" >&2; exit 1 ;; esac
  sed -i "s|^RELEASE_KEY=\"\"\$|RELEASE_KEY=\"$key\"|" "$TMP/install.sh"
  grep -q "^RELEASE_KEY=\"ssh-ed25519 " "$TMP/install.sh" || { echo "could not put the key in install.sh" >&2; exit 1; }
  echo "install.sh carries the release key from $KEY_FILE"
else
  echo "no $KEY_FILE: install.sh is a development build (checksums only)"
fi
# The private release server it will be published on (local-release.sh).
if [ -n "${MB_RELEASE_SERVER:-}" ]; then
  srv=${MB_RELEASE_SERVER%/}
  case "$srv" in http://*|https://*) ;; *) echo "MB_RELEASE_SERVER must start with http:// or https://" >&2; exit 1 ;; esac
  sed -i "s|^RELEASE_SERVER=\"\"\$|RELEASE_SERVER=\"$srv\"|" "$TMP/install.sh"
  grep -q "^RELEASE_SERVER=\"$srv\"" "$TMP/install.sh" || { echo "could not put the release server in install.sh" >&2; exit 1; }
  echo "install.sh downloads from $srv"
fi

# restic's licence travels with its binaries.
if [ ! -f "$TMP/restic-LICENSE" ]; then
  curl -fsSL -o "$TMP/restic-LICENSE" "https://raw.githubusercontent.com/restic/restic/v${RESTIC_VERSION}/LICENSE"
fi

found=0
for plat in linux-x86_64 linux-aarch64; do
  [ -x "$BINS/$plat/mb-hub" ] || continue
  found=1
  arch=amd64; [ "$plat" = linux-aarch64 ] && arch=arm64
  name="magpiebox-${VERSION}-linux-${arch}"
  d="$TMP/$name"
  mkdir -p "$d/bin" "$d/agents" "$d/share/docs"
  install -m 0755 "$BINS/$plat/mb-hub" "$BINS/$plat/mbctl" "$d/bin/"
  for p in linux-x86_64 linux-aarch64 windows-x86_64; do
    [ -d "$BINS/$p" ] || continue
    mkdir -p "$d/agents/$p"
    for f in mb-agent restic mb-agent.exe restic.exe magpiebox-agent.msi; do
      if [ -f "$BINS/$p/$f" ]; then install -m 0755 "$BINS/$p/$f" "$d/agents/$p/"; fi
    done
  done
  # The agents' checksums, signed when the release key is at hand (CI):
  # agents check them before they upgrade themselves (ADR-013).
  (cd "$d/agents" && find . -type f ! -name 'SHA256SUMS*' | sed 's#^\./##' | sort | xargs -r sha256sum > SHA256SUMS)
  if [ -n "${RELEASE_SIGNING_KEY:-}" ]; then
    scripts/sign-release.sh "$d/agents" SHA256SUMS
  else
    echo "no RELEASE_SIGNING_KEY: agents/SHA256SUMS is not signed (agents cannot upgrade themselves from this build)"
  fi
  install -m 0755 "$TMP/install.sh" "$d/install.sh"
  install -m 0644 packaging/systemd/mb-hub.service packaging/systemd/mb-diskd.service packaging/hub.toml.example "$d/share/"
  cp -a packaging/grafana packaging/prometheus packaging/snmp "$d/share/"
  for f in docs/monitoring.md docs/guide; do
    if [ -e "$f" ]; then cp -a "$f" "$d/share/docs/"; fi
  done
  install -m 0644 LICENSE "$d/LICENSE"
  {
    echo "MagpieBox $VERSION is licensed under the AGPL-3.0 (LICENSE)."
    echo
    echo "agents/*/restic and restic.exe are restic $RESTIC_VERSION (https://restic.net),"
    echo "unchanged official release binaries, under the BSD 2-Clause licence:"
    echo
    cat "$TMP/restic-LICENSE"
  } > "$d/THIRD-PARTY-NOTICES"
  tar -C "$TMP" --owner=0 --group=0 -czf "$OUT/$name.tar.gz" "$name"
  echo "built $OUT/$name.tar.gz"
done
[ "$found" -eq 1 ] || { echo "no linux-*/mb-hub in $BINS" >&2; exit 1; }
install -m 0755 "$TMP/install.sh" "$OUT/install.sh"
(cd "$OUT" && sha256sum ./*.tar.gz install.sh | sed 's# \./# #' > SHA256SUMS)
cat "$OUT/SHA256SUMS"
