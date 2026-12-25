#!/usr/bin/env bash
# Make a MagpieBox release on this machine and publish it on your own
# release server, without GitHub Actions (ADR-013 E, private use).
#
#   scripts/local-release.sh [--notes FILE] [--no-windows] [--iso]
#   scripts/local-release.sh --withdraw X.Y.Z "why"
#   scripts/local-release.sh --reindex
#
# Settings come from release.local.conf in the repository (git-ignored) or
# the environment:
#
#   MB_RELEASE_SERVER=http://releases.example.lan:8480   how hubs reach the server
#   RELEASE_DIR=/srv/magpiebox-releases                  what the server serves
#   RELEASE_KEY_FILE=/root/magpiebox-release-key         the release signing key
#
# A release: the version in Cargo.toml, built from a clean, pushed main.
# The hub, mbctl and the agents are built with MB_RELEASE_SERVER, so they
# look for updates there; install.sh carries it too. SHA256SUMS and the
# agents' checksums are signed with the release key and checked against
# packaging/release-signing-key.pub. The release appears on the server in
# one step (v<version>/), then the index is written (release-index.py) and
# the tag v<version> is pushed.
#
# Notes: --notes FILE, else the commit subjects since the previous tag
# (each after its short hash, so a subject such as "security: ..." is not
# taken for a mark). A
# line "Security: <what>" marks a security fix (hubs warn); --withdraw adds
# "Withdrawn: <why>" (hubs running it warn, nobody is offered it).
#
# Every release's notes end with "Upgrading": whether agents and linked
# hubs on the previous release keep working and what a rollback does,
# worked out from the code against the previous tag.
#
# Changing the release key: --next-key NEW.pub makes the handover release.
# It is signed with the current key (RELEASE_KEY_FILE), so every
# installation accepts it, but its hub, mbctl and agents trust NEW.pub
# from then on. Afterwards, commit NEW.pub as
# packaging/release-signing-key.pub and point RELEASE_KEY_FILE at the new
# private key. Hubs further behind upgrade to the handover release first.
#
# --iso also builds the installer ISO (about 800 MB; needs xorriso and the
# Debian netinst ISO, downloaded once and checked).
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f release.local.conf ] && . ./release.local.conf
RELEASE_DIR=${RELEASE_DIR:-/srv/magpiebox-releases}
RELEASE_KEY_FILE=${RELEASE_KEY_FILE:-/root/magpiebox-release-key}
RESTIC_VERSION=0.20.0
RESTIC_SHA256_amd64=0ccd9fa7885074a24603b051e01bf9bd8b5e45d6a1791e9d9887e9e9372107f7
DEBIAN_ISO=debian-13.7.0-amd64-netinst.iso
DEBIAN_ISO_SHA512=ef04d0276850d70e4aaec0b55003628660e9631b26e35215a70ab3c8c707294a4b12731bc73c75a932902f703a7c278310ca99df28d6b36fb06d5618d8d0f678

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
say() { printf '==> %s\n' "$*"; }

NOTES="" WINDOWS=1 ISO=0 WITHDRAW="" WHY="" REINDEX=0 TEST=0 NEXT_KEY=""
while [ $# -gt 0 ]; do
  case "$1" in
    --notes) NOTES=$(realpath "${2:?--notes needs a file}"); shift 2 ;;
    --no-windows) WINDOWS=0; shift ;;
    --iso) ISO=1; shift ;;
    --next-key) NEXT_KEY=$(realpath "${2:?--next-key needs a public key file}"); shift 2 ;;
    --withdraw) WITHDRAW="${2:?--withdraw needs a version}"; WHY="${3:?--withdraw needs a reason}"; shift 3 ;;
    --reindex) REINDEX=1; shift ;;
    # For release tests: build from a work tree with changes, never tag.
    --test-build) TEST=1; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) die "unknown option $1" ;;
  esac
done
[ -n "${MB_RELEASE_SERVER:-}" ] || die "set MB_RELEASE_SERVER (in release.local.conf), e.g. http://releases.example.lan:8480"
MB_RELEASE_SERVER=${MB_RELEASE_SERVER%/}
export MB_RELEASE_SERVER

index() {
  mkdir -p "$RELEASE_DIR"
  python3 -I scripts/release-index.py "$RELEASE_DIR" "$MB_RELEASE_SERVER"
}

if [ "$REINDEX" -eq 1 ]; then index; exit 0; fi
if [ -n "$WITHDRAW" ]; then
  d="$RELEASE_DIR/v${WITHDRAW#v}"
  [ -f "$d/SHA256SUMS" ] || die "no release ${WITHDRAW#v} in $RELEASE_DIR"
  grep -qi '^withdrawn:' "$d/NOTES.md" 2>/dev/null && die "${WITHDRAW#v} is already withdrawn"
  printf '\nWithdrawn: %s\n' "$WHY" >> "$d/NOTES.md"
  index
  say "withdrawn: hubs running ${WITHDRAW#v} warn at their next daily check"
  exit 0
fi

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
[ -n "$VERSION" ] || die "no version in Cargo.toml"
[ ! -e "$RELEASE_DIR/v$VERSION" ] || die "$VERSION is already published; raise the version in Cargo.toml"
[ -f "$RELEASE_KEY_FILE" ] || die "no release key at $RELEASE_KEY_FILE"
if [ "$TEST" -eq 0 ]; then
  [ -z "$(git status --porcelain)" ] || die "the work tree has changes: commit them first"
  git fetch -q origin
  [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "HEAD is not origin/main: push first"
  git rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null && die "tag v$VERSION exists already"
fi

if [ -n "$NEXT_KEY" ]; then
  next=$(awk 'NF>=2 {print $1" "$2; exit}' "$NEXT_KEY")
  case "$next" in ssh-ed25519\ *) ;; *) die "$NEXT_KEY is not an ssh-ed25519 public key" ;; esac
  cur=$(awk 'NF>=2 {print $1" "$2; exit}' "${MB_RELEASE_KEY_FILE:-packaging/release-signing-key.pub}")
  [ "$next" != "$cur" ] || die "$NEXT_KEY is the current key"
  # The programs of this release trust the next key; the release itself is
  # signed with the current one.
  export MB_RELEASE_KEY="$next"
fi

# No release with a known advisory in its Rust dependencies (finding F-012).
if [ "$TEST" -eq 0 ]; then
  command -v cargo-deny >/dev/null || die "cargo-deny is needed to check advisories: cargo install --locked cargo-deny"
  say "Checking dependencies against the RustSec advisories"
  cargo deny check advisories || die "dependencies have known advisories: run cargo update (see the list above)"
fi

W=$(mktemp -d "${TMPDIR:-/var/tmp}/magpiebox-release.XXXXXX")
trap 'rm -rf "$W"' EXIT
say "Building MagpieBox $VERSION for $MB_RELEASE_SERVER"
# A test build may carry a changed version (Cargo.lock follows it).
locked=--locked; [ "$TEST" -eq 1 ] && locked=
cargo build --release $locked -p mb-hub -p mbctl -p mb-agent
B="$W/bins/linux-x86_64"
mkdir -p "$B"
install -m 0755 target/release/mb-hub target/release/mbctl target/release/mb-agent "$B/"
"$B/mb-hub" --version | grep -qx "mb-hub $VERSION" || die "the build does not report $VERSION"
f="restic_${RESTIC_VERSION}_linux_amd64.bz2"
curl -fsSL -o "$W/$f" "https://github.com/restic/restic/releases/download/v${RESTIC_VERSION}/$f"
echo "${RESTIC_SHA256_amd64}  $W/$f" | sha256sum -c - >/dev/null || die "restic's checksum does not match"
bunzip2 -c "$W/$f" > "$B/restic" && chmod 0755 "$B/restic"
if [ "$WINDOWS" -eq 1 ]; then
  say "Windows agent"
  scripts/build-windows-agent.sh "$W/bins/windows-x86_64"
fi

# The key is read into the environment of the two signing steps only.
D="$W/dist"
say "Tarball and signatures"
RELEASE_SIGNING_KEY=$(cat "$RELEASE_KEY_FILE") scripts/build-release.sh "$W/bins" "$D"
RELEASE_SIGNING_KEY=$(cat "$RELEASE_KEY_FILE") scripts/sign-release.sh "$D"
if [ "$ISO" -eq 1 ]; then
  say "Installer ISO"
  cache=/var/tmp/magpiebox-iso-cache
  mkdir -p "$cache"
  if ! echo "${DEBIAN_ISO_SHA512}  $cache/$DEBIAN_ISO" | sha512sum -c - >/dev/null 2>&1; then
    curl -fsSL -o "$cache/$DEBIAN_ISO" "https://cdimage.debian.org/debian-cd/13.7.0/amd64/iso-cd/$DEBIAN_ISO" \
      || curl -fsSL -o "$cache/$DEBIAN_ISO" "https://cdimage.debian.org/cdimage/archive/13.7.0/amd64/iso-cd/$DEBIAN_ISO"
    echo "${DEBIAN_ISO_SHA512}  $cache/$DEBIAN_ISO" | sha512sum -c - >/dev/null || die "the Debian ISO's checksum does not match"
  fi
  packaging/iso/build-iso.sh "$cache/$DEBIAN_ISO" "$D/magpiebox-$VERSION-linux-amd64.tar.gz" "$D/magpiebox-$VERSION-amd64.iso"
  (cd "$D" && sha256sum "magpiebox-$VERSION-amd64.iso" >> SHA256SUMS)
  RELEASE_SIGNING_KEY=$(cat "$RELEASE_KEY_FILE") scripts/sign-release.sh "$D"
fi

if [ -n "$NOTES" ]; then
  cp "$NOTES" "$D/NOTES.md"
else
  prev=$(git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true)
  { echo "MagpieBox $VERSION"; echo; git log -n 200 --no-merges --format='- %h %s' ${prev:+"$prev..HEAD"}; } > "$D/NOTES.md"
fi
# What an upgrade from the previous release means, from the code.
const_in() { # REV FILE NAME -> the number in "pub const NAME: u32 = N;"
  git show "$1:$2" 2>/dev/null | sed -n "s/^pub const $3: u32 = \([0-9]*\);.*/\1/p" | head -n 1
}
prev=$(git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true)
{
  echo
  echo "## Upgrading"
  echo
  if [ -z "$prev" ]; then
    echo "- First release on this server."
  else
    a_min=$(const_in HEAD crates/mb-proto/src/agent.rs MIN_PROTOCOL); a_prev=$(const_in "$prev" crates/mb-proto/src/agent.rs PROTOCOL)
    l_min=$(const_in HEAD crates/mb-proto/src/peer.rs MIN_LINK_PROTOCOL); l_prev=$(const_in "$prev" crates/mb-proto/src/peer.rs LINK_PROTOCOL)
    if [ -n "$a_min" ] && [ -n "$a_prev" ] && [ "$a_min" -gt "$a_prev" ]; then
      echo "- Agents need upgrading: yes. Agents from ${prev#v} stop working with this hub until they are upgraded (Agents page, Upgrade)."
    else
      echo "- Agents need upgrading: no. Agents from ${prev#v} keep working; upgrade them when convenient."
    fi
    if [ -n "$l_min" ] && [ -n "$l_prev" ] && [ "$l_min" -gt "$l_prev" ]; then
      echo "- Linked hubs: a link with a hub on ${prev#v} pauses until that hub is upgraded too."
    else
      echo "- Linked hubs: hubs on ${prev#v} keep working with this one; upgrade them one at a time."
    fi
    if git diff --quiet "$prev" HEAD -- crates/mb-hub/migrations; then
      echo "- Rollback possible: yes (sudo mbctl upgrade --rollback); the database is unchanged."
    else
      echo "- Rollback possible: yes (sudo mbctl upgrade --rollback), but this release changes the database: a rollback puts back the copy taken before the upgrade, so changes made after the upgrade are lost."
    fi
  fi
  if [ -n "$NEXT_KEY" ]; then
    echo "- Release key: this release hands over to a new key ($(ssh-keygen -lf "$NEXT_KEY" | awk '{print $2}')). Later releases are signed with it; upgrade to this release before any later one."
  fi
} >> "$D/NOTES.md"
date -u +%Y-%m-%dT%H:%M:%SZ > "$D/.published"
chmod 0644 "$D"/* "$D/.published"

say "Publishing on $MB_RELEASE_SERVER"
mkdir -p "$RELEASE_DIR"
stage="$RELEASE_DIR/.v$VERSION.partial"
rm -rf "$stage"
mv "$D" "$stage"   # one copy at most (the ISO is large)
chmod 0755 "$stage"
mv -T "$stage" "$RELEASE_DIR/v$VERSION"
index
if [ "$TEST" -eq 0 ]; then
  git tag -a "v$VERSION" -m "MagpieBox $VERSION"
  git push -q origin "v$VERSION"
fi
say "MagpieBox $VERSION is published. New machines: curl -fsSLO $MB_RELEASE_SERVER/install.sh && sudo bash install.sh"
say "Hubs offer it at their next daily check; upgrade with: sudo mbctl upgrade"
