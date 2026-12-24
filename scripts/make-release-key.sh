#!/usr/bin/env bash
# Create the MagpieBox release signing key. Run it ONCE, as the project
# owner, on a computer you trust (not a hub):
#
#   scripts/make-release-key.sh [FOLDER]     (default: ~/magpiebox-release-key)
#
# It writes the private key to FOLDER (keep it offline, e.g. on a USB stick
# in a drawer: losing it means a new key and a new install.sh for users),
# copies the public key to packaging/release-signing-key.pub, and, if the
# GitHub CLI is signed in, stores the private key as the repository secret
# RELEASE_SIGNING_KEY so the Release workflow can sign. Then commit and push
# packaging/release-signing-key.pub.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-$HOME/magpiebox-release-key}
PUB=packaging/release-signing-key.pub
[ ! -e "$PUB" ] || { echo "$PUB exists already: a key was made. Replacing it breaks every installed copy of install.sh." >&2; exit 1; }
[ ! -e "$OUT/magpiebox-release" ] || { echo "$OUT/magpiebox-release exists already" >&2; exit 1; }
umask 077
mkdir -p "$OUT"
ssh-keygen -q -t ed25519 -N "" -C magpiebox-release -f "$OUT/magpiebox-release"
install -m 0644 "$OUT/magpiebox-release.pub" "$PUB"
echo "Public key:  $PUB"
echo "Fingerprint: $(ssh-keygen -lf "$PUB" | awk '{print $2}')"
echo "Private key: $OUT/magpiebox-release  (keep it offline; never commit it)"
repo=$(git remote get-url origin 2>/dev/null | sed -E 's#(git@github.com:|https://github.com/)##; s#\.git$##')
if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1 && [ -n "$repo" ]; then
  gh secret set RELEASE_SIGNING_KEY --repo "$repo" < "$OUT/magpiebox-release"
  echo "Stored as the GitHub secret RELEASE_SIGNING_KEY of $repo."
else
  echo "Store it as the GitHub repository secret RELEASE_SIGNING_KEY (Settings > Secrets > Actions)."
fi
echo "Next: git add $PUB && git commit -m 'Release signing key' && git push"
