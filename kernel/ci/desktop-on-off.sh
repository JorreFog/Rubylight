#!/bin/bash
# In the guest, with a compositor from compositor.sh running: how fast a display
# turns on and off, plugged in anew, reconnected at once, and from standby.
vdisplay=${1:-/mnt/share/k/vdisplay}
echo "== new monitor every time, 400 ms apart"
"$vdisplay" 1920x1080@120 --cycles ${2:-40} --off-ms 400
echo "== same client back after 5 ms"
"$vdisplay" 1920x1080@120 --cycles ${2:-40} --off-ms 5
echo "== out of standby"
"$vdisplay" 1920x1080@120 --cycles ${2:-40} --off-ms 400 --standby
sock=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* 2>/dev/null | head -1)
if [ -n "$sock" ]; then
	echo "== off, as sway sees it"
	SWAYSOCK=$sock python3 "$(dirname "${BASH_SOURCE[0]}")/sway-off.py" "$vdisplay" "${2:-40}"
fi
