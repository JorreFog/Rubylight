#!/bin/bash
# In the guest: is what a real compositor shows what the consumer gets?
#
#   desktop-check.sh sway|weston|kwin VDISPLAY [mode]
#
# Shows a picture on the display, saves a frame through the crate's example and
# compares every pixel; then moves a uinput mouse and expects its movements in the
# cursor plane while the picture stays free of the pointer.
#
# CHECK_COLOR=RRGGBB shows a plain colour instead. Under TCG, KWin needs a guest
# without AVX2 (see run-guest.sh): its llvmpipe crashes, on the kernel's VKMS too.
here=$(cd "$(dirname "$0")" && pwd)
vdisplay=$2 mode=${3:-1280x720@60}
size=${mode%@*}
check=$here/desktop-check.py
python3 "$check" image /tmp/test.png "${size%x*}" "${size#*x}"
background=(-m fill -i /tmp/test.png)
[ -z "${CHECK_COLOR:-}" ] || background=(-c "#$CHECK_COLOR")
export WESTON_IMAGE=/tmp/test.png
. "$here/compositor.sh" "$1" || exit 1

"$vdisplay" "$mode" --cursor --seconds "${CHECK_SECONDS:-45}" --ppm /tmp/shot.ppm > /tmp/vdisplay.log 2>&1 &
consumer=$!
sleep "${CHECK_START:-15}"
if [ "$1" != weston ]; then swaybg "${background[@]}" > /tmp/swaybg.log 2>&1 & fi
sleep 3
python3 "$check" mouse 10
wait $consumer
grep -E '^(first frame|[0-9]+ frames|Stats|Error)' /tmp/vdisplay.log | cut -c1-420
grep '^cursor visible true' /tmp/vdisplay.log | uniq > /tmp/cursor.log
echo "$(wc -l < /tmp/cursor.log) cursor positions seen:"
sed -n '1p;$p' /tmp/cursor.log
python3 "$check" compare /tmp/shot.ppm ${CHECK_COLOR:-}
status=$?
kill $compositor
wait $compositor 2>/dev/null
exit $status
