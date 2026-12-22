#!/bin/bash
# In the guest: a whole stream of a Rubylight virtual display. The kernel driver's card is the only one, the
# compositor starts without any display, and the host makes one for the client. A test picture and a tone play, the
# client moves the mouse, types, touches and draws, and check.py says what came through. pack.sh prepares /mnt/share.
#
#   DESK=sway (or kwin, weston), MODE=640x360x30, CODEC=h264, SECONDS_=30, CONFIG="key=value key=value"
share=/mnt/share out=${OUT:-/mnt/run/stream}; mkdir -p "$out"; work=/tmp/stream; mkdir -p $work
export PYTHONPATH=$share/py PYTHONDONTWRITEBYTECODE=1 XDG_CONFIG_HOME=$work/xdg
ours="env LD_LIBRARY_PATH=$share/lib" # only for the programs from outside the guest
mkdir -p $XDG_CONFIG_HOME/{pipewire/pipewire.conf.d,wireplumber/wireplumber.conf.d}
for module in uinput uhid; do modprobe $module 2>/dev/null; done
modprobe rubylight_vdisplay 2>/dev/null || insmod $share/rubylight_vdisplay.ko || exit 1
. $share/compositor.sh "${DESK:-sway}" || exit 1
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=${DESK:-sway}; [ "$DESK" = kwin ] && XDG_CURRENT_DESKTOP=KDE
SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc* 2>/dev/null) && export SWAYSOCK
if [ -z "$DBUS_SESSION_BUS_ADDRESS" ]; then
	export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
	dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --fork
fi
sed -n "/^cat .*10-rl-test-sink.conf/,/^CONF$/p" $share/repo/tests/linux/session.sh | sed '1d;$d' >$XDG_CONFIG_HOME/pipewire/pipewire.conf.d/10-rl-test-sink.conf
printf 'wireplumber.profiles = { main = { monitor.bluez = disabled, monitor.bluez.seat-monitoring = disabled, support.logind = disabled } }\n' >$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/80.conf
pipewire >"$out/pipewire.log" 2>&1 & sleep 2; wireplumber >"$out/wireplumber.log" 2>&1 & sleep 3
python3 - <<'P'
import math, struct, wave
with wave.open('/tmp/stream/tone.wav', 'wb') as f:
    f.setnchannels(2); f.setsampwidth(2); f.setframerate(48000)
    f.writeframes(b''.join(struct.pack('<hh', *[int(13000 * math.sin(2 * math.pi * 440 * n / 48000))] * 2) for n in range(48000)) * 60)
P
# Programs that cannot run yet would only take the emulated processor from the host.
lit() { until grep -qx connected /sys/class/drm/*/status || [ "$DESK" = kwin ]; do sleep 1; done; }
(lit; while :; do $ours $share/pw-cat -p --target rl_test_sink $work/tone.wav; sleep 1; done) >"$out/tone.log" 2>&1 &
# Both windows wait for the display. The listener covers it once the picture has had its time.
picture=${PICTURE:-12} MODE=${MODE:-640x360x30}
(lit; while [ ! -e $work/listen ]; do $ours $share/motion; sleep 2; done) >"$out/motion.log" 2>&1 &
cp -r $share/repo $work/repo
(
	# The probes open encoders too, at 640x480.
	IFS=x read -r wide high _ <<<"$MODE"
	until cat $work/run/config/logs/*.log 2>/dev/null | grep -q "video encoder opened.* width=$wide height=$high "; do sleep 1; done; sleep "$picture"
	touch $work/listen; pkill -x motion; $ours stdbuf -oL $share/wev >"$out/wev.log" 2>&1 & sleep 3
	[ -n "$SWAYSOCK" ] && swaymsg '[title="wev"] fullscreen enable' >/dev/null; [ -n "$SWAYSOCK" ] && swaymsg -t get_tree >"$out/tree.json"
) &
echo "DESK=${DESK:-sway} MODE=$MODE CODEC=${CODEC:-h264}" >"$out/settings"
# A guest stopped at its time limit still leaves its logs.
keep() { cp $work/run/host.log $work/run/*/interop.log $work/run/*/frames.csv $work/run/config/logs/*.log /tmp/compositor.log "$out/" 2>/dev/null; }
(while sleep 20; do keep; done) &
# One HEVC picture takes the emulated processor over a minute, and a launch waits for the probes.
[ "${CODEC:-h264}" = h264 ] && CONFIG="hevc_mode=1 av1_mode=1 $CONFIG"
extra=(); for line in $CONFIG; do extra+=(--config "$line"); done
export BUTTERPOLLO_TEST_INPUT_AFTER=$((picture + 8))
$ours python3 $work/repo/tests/linux/e2e.py --host-exe $share/rubylight --client $share/moonlight-client --work $work/run --no-tone \
	--config "encoder = software" --config "virtual_display_mode = per_client" --config "dd_configuration_option = verify_only" --config "virtual_display_refresh = disabled" "${extra[@]}" \
	--codec "${CODEC:-h264}" --mode "$MODE" --min-fps-share 0.02 --seconds "${SECONDS_:-30}"
keep
python3 $share/check.py "$out"
