#!/bin/bash
# In the guest: start a real compositor on the virtual display device, with
# software rendering, and wait until it runs.
#
#   . compositor.sh sway|weston|kwin
#
# Its log is /tmp/compositor.log; $compositor is its process.
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/0}
if [ ! -S /run/seatd.sock ]; then
	SEATD_VTBOUND=0 seatd -g root > /tmp/seatd.log 2>&1 &
	for _ in $(seq 50); do [ -S /run/seatd.sock ] && break; sleep 0.1; done
fi
export LIBSEAT_BACKEND=${LIBSEAT_BACKEND:-seatd}
card=${CARD:-}   # another DRM device, for comparison
for dev in /sys/class/drm/card[0-9]*/device/driver/module; do
	[ -z "$card" ] || break
	case $(readlink "$dev") in *rubylight_vdisplay) card=/dev/dri/$(echo "$dev" | cut -d/ -f5) ;; esac
done
[ -n "$card" ] || { echo "no virtual display device"; return 1; }

case $1 in
sway)
	cat > /tmp/sway.conf <<-EOF
	output * bg #336699 solid_color
	bindsym Mod4+q kill
	seat * hide_cursor 0
	EOF
	export WLR_RENDERER=${WLR_RENDERER:-pixman} WLR_DRM_DEVICES=$card WLR_LIBINPUT_NO_DEVICES=1
	sway -c /tmp/sway.conf ${SWAY_ARGS:-} > /tmp/compositor.log 2>&1 &
	;;
weston)
	printf '[core]\nidle-time=0\nrequire-input=false\nrequire-outputs=none\n[shell]\nbackground-color=0xff336699\npanel-position=none\n%s\n' \
		"${WESTON_IMAGE:+background-image=$WESTON_IMAGE}" > /tmp/weston.ini
	weston --config=/tmp/weston.ini --backend=drm --drm-device="${card##*/}" \
		--renderer=pixman --continue-without-input > /tmp/compositor.log 2>&1 &
	;;
kwin)
	export KWIN_DRM_DEVICES=$card QT_QPA_PLATFORM= QT_FORCE_STDERR_LOGGING=1
	export QT_LOGGING_RULES=${QT_LOGGING_RULES:-kwin_*.debug=true}
	dbus-run-session kwin_wayland --drm --no-lockscreen > /tmp/compositor.log 2>&1 &
	;;
*)
	echo "sway, weston or kwin"
	return 1
	;;
esac
compositor=$!
for _ in $(seq 100); do
	socket=$(cd "$XDG_RUNTIME_DIR" && ls -d wayland-[0-9] 2>/dev/null | head -1)
	[ -n "$socket" ] && break
	kill -0 $compositor 2>/dev/null || break
	sleep 0.2
done
if [ -z "$socket" ]; then
	echo "$1 did not start:"
	tail -30 /tmp/compositor.log
	return 1
fi
export WAYLAND_DISPLAY=$socket
echo "$1 runs on $card as $WAYLAND_DISPLAY"
