#!/usr/bin/env bash
# Make the screenshots of the help pages (docs/help/img) again, from a demo
# hub in headless Chromium (the help_screenshots UI test). Run it after a
# change to a page the help shows, then look at the images and commit them.
#
# The screenshots are public: a shot fails if the page shows this
# machine's host name or one of its addresses (MB_UI_FORBID).
#
# usage: scripts/help-shots.sh            (from the repository root)
set -euo pipefail
cd "$(dirname "$0")/.."
out=docs/help/img
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

forbid=$(hostname)
fqdn=$(hostname -f 2>/dev/null || true)
[ -n "$fqdn" ] && [ "$fqdn" != "$forbid" ] && forbid="$forbid,$fqdn"
for a in $(hostname -I 2>/dev/null || true); do forbid="$forbid,$a"; done
# A bare host name such as "backup" is also an ordinary word on the pages;
# only names with a dot or a dash, and addresses, are checked.
forbid=$(tr ',' '\n' <<<"$forbid" | grep -E '[.:-]' | paste -sd, -)

MB_UI_SHOTS="$work" MB_UI_FORBID="$forbid" \
  cargo test -p mb-hub --test ui help_screenshots -- --ignored --nocapture

mkdir -p "$out"
rm -f "$out"/*.webp
cp "$work"/*.webp "$out"/
echo "$(find "$out" -maxdepth 1 -name "*.webp" | wc -l) screenshots in $out ($(du -sh "$out" | cut -f1))"
