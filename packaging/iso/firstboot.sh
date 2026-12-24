#!/bin/bash
# First boot of a machine installed from the MagpieBox ISO: install the hub
# from the copy on the ISO, then tell the console where to set it up.
set -uo pipefail
dir=/opt/magpiebox-installer
issue=/etc/issue.d/magpiebox.issue
mkdir -p /etc/issue.d
tarball=$(find "$dir" -maxdepth 1 -name 'magpiebox-*-linux-*.tar.gz' | head -n 1)
echo "MagpieBox: installing (this takes a few minutes)…"
if bash "$dir/install.sh" --tarball "$tarball" -y > /var/log/magpiebox-install.log 2>&1; then
  port=8443
  {
    echo
    echo "  MagpieBox is installed. Open in a browser:"
    # agetty shows \4 as this machine's IPv4 address.
    printf '      https://\\4:%s/setup\n' "$port"
    if [ -f /var/lib/magpiebox/setup-token ]; then
      echo "  Setup token (valid until the setup is done): $(cat /var/lib/magpiebox/setup-token)"
    fi
    echo "  To rebuild a lost hub instead: sign in as root and run"
    echo "      systemctl stop mb-hub; mb-hub restore --from /dev/sdX1"
    echo
  } > "$issue"
  systemctl disable magpiebox-firstboot.service
  rm -rf "$dir"
  systemctl restart getty@tty1.service 2>/dev/null || true
else
  {
    echo
    echo "  MagpieBox could not be installed (no network?). Details:"
    echo "  /var/log/magpiebox-install.log. It is tried again at the next boot,"
    echo "  or run: bash $dir/firstboot.sh"
    echo
  } > "$issue"
  exit 1
fi
