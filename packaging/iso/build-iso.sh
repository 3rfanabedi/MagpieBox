#!/usr/bin/env bash
# Build the MagpieBox installer ISO from the official Debian 13 netinst ISO
# and a MagpieBox release tarball.
#
#   packaging/iso/build-iso.sh debian-13.x.y-amd64-netinst.iso \
#       magpiebox-X.Y.Z-linux-amd64.tar.gz magpiebox-X.Y.Z-amd64.iso
#
# The ISO boots (BIOS and UEFI) into "Install MagpieBox": Debian 13 with
# the answers in preseed.cfg, which asks only for the root password, the
# time zone, the disk and, before erasing it, a confirmation. At the first
# boot the hub is installed from the tarball on the ISO (install.sh) and
# the console shows where to set it up. The other entries of the Debian
# menu stay (a normal Debian installation, rescue mode).
#
# Needs xorriso. Check the netinst ISO against Debian's SHA512SUMS first.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
ISO=$(realpath "${1:?Debian netinst ISO}")
TARBALL=$(realpath "${2:?MagpieBox release tarball}")
OUT=$(realpath -m "${3:?output ISO}")
command -v xorriso >/dev/null || { echo "needs xorriso (apt install xorriso)" >&2; exit 1; }
version=$(basename "$TARBALL" | sed -n 's/^magpiebox-\(.*\)-linux-.*\.tar\.gz$/\1/p')
[ -n "$version" ] || { echo "not a MagpieBox release tarball: $TARBALL" >&2; exit 1; }

W=$(mktemp -d "${TMPDIR:-/var/tmp}/magpiebox-iso.XXXXXX")
trap 'chmod -R u+w "$W" 2>/dev/null; rm -rf "$W"' EXIT
cd="$W/cd"
xorriso -osirrox on -indev "$ISO" -extract / "$cd" >/dev/null 2>&1
chmod -R u+w "$cd"

# MagpieBox and its first-boot installer.
mkdir -p "$cd/magpiebox" "$cd/preseed"
cp "$TARBALL" "$cd/magpiebox/"
# The signed checksums travel with it: the first-boot install checks them.
for f in SHA256SUMS SHA256SUMS.sig; do
  if [ -f "$(dirname "$TARBALL")/$f" ]; then cp "$(dirname "$TARBALL")/$f" "$cd/magpiebox/"; fi
done
tar -xzf "$TARBALL" -O --wildcards '*/install.sh' > "$cd/magpiebox/install.sh"
install -m 0755 "$here/firstboot.sh" "$cd/magpiebox/firstboot.sh"
install -m 0644 "$here/magpiebox-firstboot.service" "$cd/magpiebox/"
install -m 0644 "$here/preseed.cfg" "$cd/preseed/magpiebox.cfg"

args="auto=true priority=high preseed/file=/cdrom/preseed/magpiebox.cfg"
label="Install MagpieBox $version (erases a disk)"

# BIOS menu: our entry first and selected, and nothing starts by itself.
# Debian's menu starts its speech-synthesis install after 30 seconds
# without a key; on this ISO that would leave someone who looked away in a
# plain Debian installation with a silent screen. The entry itself stays
# in the menu (key "s").
sed -i -e '/^timeout /d' -e '/^ontimeout /d' -e '/^menu autoboot /d' "$cd"/isolinux/spk*.cfg
cat > "$cd/isolinux/magpiebox.cfg" <<CFG
label magpiebox
	menu label ^$label
	menu default
	kernel /install.amd/vmlinuz
	append vga=788 initrd=/install.amd/initrd.gz $args --- quiet
CFG
sed -i -e 's/^\([[:space:]]*\)menu default$//' -e 's/^default installgui$/default magpiebox/' "$cd/isolinux/gtk.cfg"
sed -i 's/^include gtk.cfg$/include magpiebox.cfg\ninclude gtk.cfg/' "$cd/isolinux/menu.cfg"
sed -i 's/^menu title .*/menu title MagpieBox installer (Debian 13, BIOS mode)/' "$cd/isolinux/menu.cfg"

# UEFI menu (GRUB): the same entry first and selected.
python3 - "$cd/boot/grub/grub.cfg" "$label" "$args" <<'PY'
import sys
path, label, args = sys.argv[1:]
s = open(path).read()
entry = f"""set default=0
menuentry '{label}' {{
    set background_color=black
    linux    /install.amd/vmlinuz vga=788 {args} --- quiet
    initrd   /install.amd/initrd.gz
}}
"""
i = s.index("menuentry ")
open(path, "w").write(s[:i] + entry + s[i:])
PY

# The installer checks its files against md5sum.txt.
(cd "$cd" && find . -type f ! -name md5sum.txt ! -path './isolinux/*' -print0 \
  | sort -z | xargs -0 md5sum > "$W/md5sum.txt")
mv "$W/md5sum.txt" "$cd/md5sum.txt"

# Same boot layout as Debian's: hybrid MBR (USB sticks), El Torito BIOS
# and UEFI.
dd if="$ISO" bs=1 count=432 of="$W/mbr.bin" status=none
xorriso -as mkisofs -r -V "MAGPIEBOX ${version}" -o "$OUT" -J -joliet-long \
  -isohybrid-mbr "$W/mbr.bin" \
  -b isolinux/isolinux.bin -c isolinux/boot.cat -boot-load-size 4 -boot-info-table -no-emul-boot \
  -eltorito-alt-boot -e boot/grub/efi.img -no-emul-boot -isohybrid-gpt-basdat \
  "$cd" 2>&1 | grep -v "^xorriso : UPDATE" || true
[ -s "$OUT" ] || { echo "no ISO was written" >&2; exit 1; }
(cd "$(dirname "$OUT")" && sha256sum "$(basename "$OUT")")
