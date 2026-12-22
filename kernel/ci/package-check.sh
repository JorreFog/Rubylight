#!/bin/bash
# In the guest: install the DKMS package, use the driver as an ordinary user,
# load it signed, upgrade over it and remove it.
#
#   package-check.sh PACKAGE.pkg.tar.zst RVD_TEST
package=$1 rvd_test=$2
failed=0
check() {   # check WHAT COMMAND...
	local what=$1 out
	shift
	if out=$("$@" 2>&1); then echo "ok - $what"; else echo "not ok - $what: $out"; failed=1; fi
}
not() { ! "$@"; }
gone() { ! compgen -G "$1" > /dev/null; }
module=/usr/lib/modules/$(uname -r)/updates/dkms/rubylight_vdisplay.ko

pacman -U --noconfirm "$package" > /tmp/install.log 2>&1 || { cat /tmp/install.log; exit 1; }
check "built for this kernel" compgen -G "$module*"
modinfo -F signer rubylight_vdisplay | sed 's/^/# signed by: /'
echo "# Secure Boot key: $(ls /var/lib/dkms/mok.pub 2>&1)"
udevadm control --reload
check "modprobe" modprobe rubylight_vdisplay
udevadm settle
check "nothing connected" not grep -qx connected /sys/class/drm/card*-Virtual-*/status
ls -l /dev/rubylight-vdisplay | sed 's/^/# /'
usermod -aG rubylight tester
check "a member of the group can use it" su tester -c "$rvd_test info create-destroy frame cursor configure identity grace"
check "others cannot" not setpriv --reuid=65534 --regid=65534 --clear-groups "$rvd_test" info
check "reinstall while loaded" pacman -U --noconfirm "$package"
check "works after it" su tester -c "$rvd_test frame"
check "remove" pacman -R --noconfirm rubylight-vdisplay-dkms
check "module unloaded" not test -d /sys/module/rubylight_vdisplay
check "device gone" not test -e /dev/rubylight-vdisplay
check "no module left" gone "$module*"
check "no DKMS state left" not test -d /var/lib/dkms/rubylight-vdisplay
check "module not found" not modprobe rubylight_vdisplay
dmesg | grep -E 'WARNING|BUG|Oops' && failed=1
exit $failed
