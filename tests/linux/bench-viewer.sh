#!/usr/bin/env bash
# Measures hosts of other protocols through their own viewer. Runs inside session.sh:
#   session.sh DIR -- bench-viewer.sh PROBE MOTION SECONDS "SERVER" "VIEWER"
# The viewer fills a second headless desktop, and wlcapture's probe reads the source's
# stamp from there. The age therefore includes the viewer's decoder, its drawing and one
# refresh of the second desktop, which the figures of bench.py do not.
# HOST_DESKTOP starts another compositor for servers that need their own; it must open the
# Wayland socket host-0. MOTION_LAST draws the
# source once the viewer is there, on the monitor the server made for it. WARM is the time a viewer gets before the measurement.
set -euo pipefail
probe=$1 motion=$2 seconds=$3 server=$4 viewer=$5
here=$(cd "$(dirname "$0")" && pwd)
mode=${VIEW_MODE:-${RL_MODE:-1920x1080@60Hz}}
# VIEW_MODE: another mode for the viewer's desktop; MOTION_RATE: pictures a second of the source.
rate=${MOTION_RATE:-${mode#*@}}; rate=${rate%Hz}
dir=$(mktemp -d "$XDG_RUNTIME_DIR/viewer.XXXX")
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null' EXIT
trap 'exit 143' TERM
cat >"$dir/sway.conf" <<CONF
output * mode --custom $mode
default_border none
xwayland enable
for_window [app_id=".*"] fullscreen enable
for_window [class=".*"] fullscreen enable
exec sh -c 'echo \$DISPLAY >$dir/x.new && mv $dir/x.new $dir/x'
CONF
if [[ ${HOST_DESKTOP:-} ]]; then
	env -u WAYLAND_DISPLAY bash -c "exec $HOST_DESKTOP" >"$dir/desktop.log" 2>&1 & pids+=($!)
	for _ in $(seq 150); do [[ -S $XDG_RUNTIME_DIR/host-0 ]] && break; sleep .1; done
	export WAYLAND_DISPLAY=host-0
	sleep 2
fi
start_motion() { "$motion" --fps "$rate" --seconds $((seconds + 60)) >"$dir/motion.log" 2>&1 & pids+=($!); }
[[ ${MOTION_LAST:-} ]] || start_motion
before=$(cd "$XDG_RUNTIME_DIR" && ls -d wayland-?)
env -u WAYLAND_DISPLAY -u SWAYSOCK sway -d -c "$dir/sway.conf" >"$dir/sway.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do
	view_display=$(cd "$XDG_RUNTIME_DIR" && ls -d wayland-? | grep -vxF "$before" || true)
	[[ $view_display ]] && break; sleep .1
done
x=$(for _ in $(seq 50); do cat "$dir/x" 2>/dev/null && break; sleep .1; done)
bash -c "exec $server" >"$dir/server.log" 2>&1 & pids+=($!); server_pid=$!
sleep 3
SOURCE_DISPLAY=$WAYLAND_DISPLAY WAYLAND_DISPLAY=$view_display DISPLAY=${x:-:0} bash -c "exec $viewer" >"$dir/viewer.log" 2>&1 & pids+=($!)
[[ ! ${MOTION_LAST:-} ]] || { sleep 3; start_motion; }
sleep "${WARM:-9}"
busy() { ps -eo pid=,ppid=,cputimes= | awk -v root="$1" '{p[$1]=$2;c[$1]=$3} END{for(i in p){j=i;while(j>1&&j!=root)j=p[j];if(j==root)s+=c[i]}print s+0}'; }
cpu=$(busy $server_pid)
WAYLAND_DISPLAY=$view_display "$probe" "$seconds" | grep -v outputs
echo "server CPU: $(( ($(busy $server_pid) - cpu) * 100 / seconds )) %"
if [[ ${KEEP_LOGS:-} ]]; then mkdir -p "$KEEP_LOGS"; cp "$dir"/*.log "$KEEP_LOGS"; fi
if [[ ${SHOT:-} ]]; then WAYLAND_DISPLAY=$view_display grim "$SHOT"; fi
