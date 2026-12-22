#!/bin/bash
# Build the CachyOS test guest: a root file system from the distribution's
# packages and an ext4 image of it. Needs root, pacman, mke2fs and network.
#
#   make-guest.sh [--image-only]
#
# RVD_VM is where it goes (default ~/vm); about 10 GB. pacman verifies the
# packages against the databases in $RVD_VM/pacman.conf.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
vm=${RVD_VM:-$HOME/vm}
root=$vm/rootfs
packages=(base pkgconf linux-cachyos linux-cachyos-headers clang llvm lld make gcc dkms
	mesa vulkan-swrast libdrm mesa-utils pixman weston sway swaybg foot kwin kscreen
	wlr-randr grim seatd python git fakeroot debugedit dbus-broker)

if [ "${1:-}" != --image-only ]; then
	[ -f "$vm/pacman.conf" ] || { echo "write $vm/pacman.conf first: see docs/linux-vdisplay.md" >&2; exit 1; }
	mkdir -p "$root/var/lib/pacman" "$vm/pkgcache"
	pacman --config "$vm/pacman.conf" --root "$root" --cachedir "$vm/pkgcache" \
		--noconfirm --needed -Sy "${packages[@]}"
fi
install -m755 "$here/guest-init" "$root/usr/bin/guest-init"
chroot "$root" id tester >/dev/null 2>&1 ||
	chroot "$root" useradd -m -u 1000 -G video,render,input,seat tester
rm -f "$vm/guest.img"
truncate -s 12G "$vm/guest.img"
umount "$root/proc" 2>/dev/null || true
mke2fs -q -t ext4 -O ^has_journal -E lazy_itable_init=1,root_owner=0:0 -d "$root" "$vm/guest.img"
kernel=$(ls -d "$root"/usr/lib/modules/7*-cachyos | head -1)
cp "$kernel/vmlinuz" "$vm/vmlinuz"
echo "$vm/guest.img"
