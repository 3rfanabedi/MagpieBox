#!/usr/bin/env bash
# Sign a release's checksums: DIST/SHA256SUMS -> DIST/SHA256SUMS.sig, an SSH
# signature (namespace magpiebox-release) that install.sh checks. The agent
# files' checksums inside a tarball (agents/SHA256SUMS, checked by agents
# before they upgrade themselves) are signed the same way:
#
#   RELEASE_SIGNING_KEY="$(cat private-key)" scripts/sign-release.sh DIST [FILE]
#
# The private key comes only from the environment (CI: the repository secret
# RELEASE_SIGNING_KEY), lives in a 0600 file for the one command and is
# removed. The signature is checked against packaging/release-signing-key.pub
# before this succeeds, so a key that is not the published one fails here.
set -euo pipefail
cd "$(dirname "$0")/.."
DIST=${1:?DIST folder}
FILE=${2:-SHA256SUMS}
PUB=${MB_RELEASE_KEY_FILE:-packaging/release-signing-key.pub}
[ -n "${RELEASE_SIGNING_KEY:-}" ] || { echo "RELEASE_SIGNING_KEY is not set" >&2; exit 1; }
[ -f "$PUB" ] || { echo "no $PUB: create the key with scripts/make-release-key.sh" >&2; exit 1; }
[ -f "$DIST/$FILE" ] || { echo "no $DIST/$FILE" >&2; exit 1; }
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
( umask 077; printf '%s\n' "$RELEASE_SIGNING_KEY" > "$tmp/key" )
rm -f "$DIST/$FILE.sig"
ssh-keygen -q -Y sign -f "$tmp/key" -n magpiebox-release "$DIST/$FILE"
printf 'magpiebox-release %s\n' "$(awk '{print $1" "$2; exit}' "$PUB")" > "$tmp/allowed"
ssh-keygen -Y verify -f "$tmp/allowed" -I magpiebox-release -n magpiebox-release \
  -s "$DIST/$FILE.sig" < "$DIST/$FILE" >/dev/null \
  || { echo "the signing key is not the one in $PUB" >&2; rm -f "$DIST/$FILE.sig"; exit 1; }
echo "signed $DIST/$FILE ($(ssh-keygen -lf "$PUB" | awk '{print $2}'))"
