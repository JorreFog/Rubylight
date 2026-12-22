#!/bin/bash
# Puts all that stream.sh needs in one directory for the CachyOS guest of kernel/ci/run-guest.sh:
#
#   pack.sh OUT HOST_EXE CLIENT_EXE MODULE.ko ROOTFS
#   kernel/ci/run-guest.sh -t 420 -m 2560 -s OUT -o RESULTS -- bash /mnt/share/stream.sh
#
# CLIENT_EXE is what rust/tests/build-moonlight-client.sh makes. ROOTFS is the guest's: libraries it has are left out.
set -euo pipefail
[[ $# == 5 ]] || { sed -n 2,7p "$0" >&2; exit 2; }
out=$(mkdir -p "$1" && cd "$1" && pwd) root=$5; here=$(cd "$(dirname "$0")" && pwd); repo=$(cd "$here/../../.." && pwd)
mkdir -p "$out"/{lib,py,wheels,repo/rust/tests,repo/rust/web,repo/tests}
install -m 755 "$2" "$out/rubylight"; strip "$out/rubylight"; install -m 755 "$3" "$out/moonlight-client"; install -m 644 "$4" "$out/rubylight_vdisplay.ko"
install -m 755 "$here"/{stream.sh,check.py} "$repo/kernel/ci/compositor.sh" "$out"
"$here/../build-motion.sh" "$out/build"; install -m 755 "$out/build/motion" "$out/motion"
for tool in wev pw-cat; do install -m 755 "$(command -v $tool)" "$out/$tool"; done
for program in "$out"/{rubylight,moonlight-client,wev,pw-cat,motion}; do ldd "$program" | awk '/=> \//{print $3}'; done | sort -u |
	while read -r library; do
		[[ -e $root/usr/lib/$(basename "$library") ]] || cp -Lu "$library" "$out/lib/"
	done
version=$(ls "$root/usr/lib" | sed -n 's/^python\(3\.[0-9]*\)$/\1/p' | head -1)
[[ -d $out/py/requests ]] || {
	pip download -q --no-deps --only-binary=:all: --python-version "$version" --implementation cp --abi "cp${version/./}" --abi abi3 --abi none \
		--platform manylinux2014_x86_64 --platform manylinux_2_28_x86_64 -d "$out/wheels" cryptography cffi pycparser requests urllib3 idna certifi charset_normalizer
	for wheel in "$out"/wheels/*.whl; do python3 -I -m zipfile -e "$wheel" "$out/py"; done
}
rm -rf "$out/repo/tests/linux"; cp -r "$repo/tests/linux" "$out/repo/tests/"; cp "$repo"/rust/tests/*.py "$out/repo/rust/tests/"; cp -r "$repo/rust/web/dist" "$out/repo/rust/web/"
# An emulated processor takes many times as long for everything; only the patience of the copies changes.
sed -i -E 's/timeout=(3|5|10|15|20|30)\b/timeout=300/g; s/monotonic\(\)\+10\b/monotonic()+200/; s/max\(30,duration\+30\)/max(240,duration+240)/' "$out/repo/rust/tests/interop.py"
sed -i -E 's/monotonic\(\) \+ 20/monotonic() + 400/; s/timeout=2\)/timeout=30)/; s/args.seconds \+ 90/args.seconds + 500/' "$out/repo/tests/linux/e2e.py"
du -sh "$out"
