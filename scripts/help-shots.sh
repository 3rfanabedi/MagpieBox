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

# The demo should look like an installed hub, which has every program in
# packaging/hub-tools.txt. Programs this machine lacks get a stand-in that
# only fails, at the end of PATH, so no real program is hidden.
stubs="$work/tools"
mkdir -p "$stubs"
while read -r program source _; do
  case "$program" in ''|'#'*) continue ;; esac
  case "$source" in server|lib) continue ;; esac
  PATH="$PATH:/usr/local/sbin:/usr/sbin:/sbin" command -v "$program" >/dev/null 2>&1 && continue
  printf '#!/bin/sh\necho "%s: a stand-in for the help screenshots" >&2\nexit 1\n' "$program" > "$stubs/$program"
  chmod 0755 "$stubs/$program"
done < packaging/hub-tools.txt

# Build first, then run the demo hub the way a hub runs: in a control group
# of its own with the service's memory limit (MemoryHigh= of
# mb-hub.service), and Chromium outside it, so the memory figures on the
# pictures are the hub's own.
cargo test -p mb-hub --test ui --no-run
limit=$(sed -n 's/^MemoryHigh=//p' packaging/systemd/mb-hub.service)
PATH="$PATH:$stubs" MB_UI_SHOTS="$work" MB_UI_FORBID="$forbid" MB_UI_OWN_SCOPE=1 \
  systemd-run --scope --quiet --collect -p "MemoryHigh=$limit" -- \
  cargo test -p mb-hub --test ui help_screenshots -- --ignored --nocapture

mkdir -p "$out"
rm -f "$out"/*.webp
cp "$work"/*.webp "$out"/
echo "$(find "$out" -maxdepth 1 -name "*.webp" | wc -l) screenshots in $out ($(du -sh "$out" | cut -f1))"
