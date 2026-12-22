#!/bin/bash
# Boot the test guest, run a command in it as root, and return its status.
#
#   run-guest.sh [options] -- command...
#
#   -s DIR           share DIR at /mnt/share (default: this repository)
#   -p HOST:GUEST    forward a TCP port of 127.0.0.1; repeatable
#   -u HOST:GUEST    forward a UDP port of 127.0.0.1; repeatable
#   -t SECONDS       kill the guest after that long (default 600)
#   -m MEGABYTES     memory (default 3072)
#   -c CPUS          processors (default 2)
#   -k VMLINUZ       another kernel, built with ext4 and virtio-blk
#   -a ARGS          more kernel arguments
#   -o DIR           keep output, dmesg and console there
#   -w               keep changes to the image
#
# RVD_DEVICES are more QEMU arguments, such as "-device virtio-gpu-pci" for a second,
# PCI graphics card.
#
# RVD_CPU is the processor model (default max). KWin on llvmpipe needs Nehalem
# under TCG: it crashes in AVX2 code otherwise.
#
# Without KVM the guest runs under TCG, 10 to 50 times slower than hardware.
set -euo pipefail
vm=${RVD_VM:-$HOME/vm}
share=$(cd "$(dirname "$0")/../.." && pwd)
limit=600 memory=3072 cpus=2 kernel=$vm/vmlinuz append= out= forwards= snapshot=on
while getopts s:p:u:t:m:c:k:a:o:w opt; do
	case $opt in
	s) share=$OPTARG ;;
	p) forwards+=",hostfwd=tcp:127.0.0.1:${OPTARG%:*}-:${OPTARG#*:}" ;;
	u) forwards+=",hostfwd=udp:127.0.0.1:${OPTARG%:*}-:${OPTARG#*:}" ;;
	t) limit=$OPTARG ;;
	m) memory=$OPTARG ;;
	c) cpus=$OPTARG ;;
	k) kernel=$OPTARG ;;
	a) append=$OPTARG ;;
	o) out=$OPTARG ;;
	w) snapshot=off ;;
	*) exit 2 ;;
	esac
done
shift $((OPTIND - 1))
[ $# -gt 0 ] || { echo "no command" >&2; exit 2; }

run=${out:-$(mktemp -d)}
mkdir -p "$run"
rm -f "$run"/{status,output,dmesg,console}
printf '%s\n' "$*" > "$run/command"
if [ -w /dev/kvm ]; then accel=(-accel kvm -cpu host); else accel=(-accel tcg,thread=multi -cpu "${RVD_CPU:-max}"); fi

timeout "$limit" qemu-system-x86_64 -machine q35 "${accel[@]}" -smp "$cpus" -m "$memory" \
	-nodefaults -display none -no-reboot -serial "file:$run/console" \
	-kernel "$kernel" \
	-append "root=/dev/vda rw init=/usr/bin/guest-init console=ttyS0 net.ifnames=0 quiet loglevel=4 panic=-1 oops=panic $append" \
	-drive "file=$vm/guest.img,format=raw,if=virtio,cache=unsafe,snapshot=$snapshot" \
	-virtfs "local,path=$run,mount_tag=run,security_model=none" \
	-virtfs "local,path=$share,mount_tag=share,security_model=none,readonly=on" \
	-nic "user,model=virtio-net-pci$forwards" -device virtio-rng-pci ${RVD_DEVICES:-} < /dev/null || true

cat "$run/output" 2>/dev/null || true
if [ ! -f "$run/status" ]; then
	echo "guest did not finish within $limit s; end of its console:" >&2
	tail -40 "$run/console" >&2
	status=125
else
	status=$(cat "$run/status")
fi
[ -n "$out" ] || rm -rf "$run"
exit "$status"
