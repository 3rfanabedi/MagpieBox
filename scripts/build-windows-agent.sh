#!/bin/sh
# Build the Windows agent on Linux: mb-agent.exe (cross-compiled with
# mingw-w64), restic.exe (official release, checksum verified) and
# magpiebox-agent.msi (wixl from msitools), into OUT (default
# dist/windows-x86_64). Copy that folder to the hub's agents/bin/ to offer
# the Windows installers.
#
# Needs: rustup target add x86_64-pc-windows-gnu;
#        apt install gcc-mingw-w64-x86-64-posix wixl msitools unzip
set -eu
cd "$(dirname "$0")/.."
OUT=${1:-dist/windows-x86_64}
RESTIC_VERSION=0.20.0
RESTIC_SHA256=bba9061c3dce081701ab353ec8cb73a78be73b71a538aad560f2d1067602b7fe

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
cargo build --release --locked -p mb-agent --target x86_64-pc-windows-gnu

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
f="restic_${RESTIC_VERSION}_windows_amd64.zip"
curl -sSfL -o "$TMP/$f" "https://github.com/restic/restic/releases/download/v${RESTIC_VERSION}/$f"
echo "${RESTIC_SHA256}  $TMP/$f" | sha256sum -c - >/dev/null
unzip -q -o "$TMP/$f" -d "$TMP/restic"
curl -sSfL -o "$TMP/restic-LICENSE.txt" "https://raw.githubusercontent.com/restic/restic/v${RESTIC_VERSION}/LICENSE"

mkdir -p "$OUT"
cp target/x86_64-pc-windows-gnu/release/mb-agent.exe "$TMP/mb-agent.exe"
cp "$TMP/restic/restic_${RESTIC_VERSION}_windows_amd64.exe" "$TMP/restic.exe"
cp LICENSE "$TMP/LICENSE.txt"
SIGNING=0
if [ -n "${WINDOWS_SIGNING_PFX:-}" ]; then
  SIGNING=1
  ( umask 077; printf '%s' "$WINDOWS_SIGNING_PFX" | base64 -d > "$TMP/sign.pfx"
    printf '%s' "${WINDOWS_SIGNING_PASSWORD:-}" > "$TMP/sign.pass" )
fi
# Authenticode: with a code-signing certificate (WINDOWS_SIGNING_PFX, the
# .pfx file base64-encoded, and WINDOWS_SIGNING_PASSWORD), mb-agent.exe is
# signed before it goes into the MSI and the MSI last (anything changed
# after signing would break the signature). Without one, both stay unsigned.
sign() {
  osslsigncode sign -pkcs12 "$TMP/sign.pfx" -readpass "$TMP/sign.pass" \
    -n "MagpieBox agent" -i "https://github.com/3rfanabedi/MagpieBox" -h sha256 \
    ${WINDOWS_SIGNING_TIMESTAMP:+-ts "$WINDOWS_SIGNING_TIMESTAMP"} \
    -in "$1" -out "$1.signed" >/dev/null
  mv "$1.signed" "$1"
  # The signature must cover the file intact. Whether its certificate chains
  # to a root Windows trusts is Windows' check: some code-signing roots are
  # not in Linux's bundle (WINDOWS_SIGNING_CAFILE can name one to check it
  # here too).
  v=$(osslsigncode verify -CAfile "${WINDOWS_SIGNING_CAFILE:-/etc/ssl/certs/ca-certificates.crt}" -in "$1" 2>&1 || true)
  if ! printf '%s\n' "$v" | grep -q 'Calculated message digest' || printf '%s\n' "$v" | grep -q 'MISMATCH'; then
    echo "the signature on $1 does not cover it intact" >&2; exit 1
  fi
  printf '%s\n' "$v" | grep -q 'Signature verification: ok' \
    || echo "note: the certificate chain of $1 is not checked here (not in this system's roots)"
}
if [ "$SIGNING" -eq 1 ]; then sign "$TMP/mb-agent.exe"; fi
sed "s/@VERSION@/$VERSION/" packaging/windows/magpiebox-agent.wxs > "$TMP/agent.wxs"
(cd "$TMP" && wixl -a x64 -o magpiebox-agent.msi agent.wxs)
# wixl ignores HideTarget: set msidbCustomActionTypeHideTarget (8192) on
# the enrol action itself, so the one-time token stays out of install logs.
msibuild "$TMP/magpiebox-agent.msi" -q "UPDATE \`CustomAction\` SET \`Type\` = 11282 WHERE \`Action\` = 'Enroll'"
msiinfo export "$TMP/magpiebox-agent.msi" CustomAction | grep -q "^Enroll	11282	" \
  || { echo "the enrol action is not hidden" >&2; exit 1; }
if [ "$SIGNING" -eq 1 ]; then
  sign "$TMP/magpiebox-agent.msi"
  rm -f "$TMP/sign.pfx" "$TMP/sign.pass"
  echo "mb-agent.exe and magpiebox-agent.msi are Authenticode-signed"
else
  echo "no WINDOWS_SIGNING_PFX: the Windows agent and MSI are unsigned"
fi
install -m 0644 "$TMP/mb-agent.exe" "$TMP/restic.exe" "$TMP/magpiebox-agent.msi" "$OUT/"
ls -l "$OUT"
