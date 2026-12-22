#!/bin/bash
# A disposable Linux desktop for host tests: D-Bus, PipeWire with a null sink and a headless sway
# with one output. No GPU, seat or real audio device is used; every picture is software-rendered.
#
#   session.sh <runtime dir> [-- command...]     run a command inside it, then tear it down
#
# RL_MODE (default 1920x1080@60Hz) and RL_OUTPUTS (default 1) shape the outputs. RL_SOURCE=1 plays
# a moving test picture and a 440 Hz tone, so capture always has something to see and hear.
set -euo pipefail
dir=$(mkdir -p "$1" && cd "$1" && pwd); shift
[[ ${1:-} == -- ]] && shift
[[ $# -gt 0 ]] || { echo "usage: session.sh <runtime dir> -- command..." >&2; exit 2; }
if [[ -z ${RL_INNER:-} ]]; then
	export RL_INNER=1
	exec dbus-run-session -- "$0" "$dir" -- "$@"
fi
export XDG_RUNTIME_DIR=$dir/run XDG_CONFIG_HOME=$dir/config XDG_STATE_HOME=$dir/state XDG_DATA_HOME=$dir/data
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=sway
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=${RL_OUTPUTS:-1}
export LIBGL_ALWAYS_SOFTWARE=1
unset DISPLAY WAYLAND_DISPLAY
mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_DATA_HOME"; chmod 700 "$XDG_RUNTIME_DIR"
pids=()
cleanup() { for ((i=${#pids[@]}-1; i>=0; i--)); do kill "${pids[i]}" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT
start() { local name=$1; shift; "$@" >"$dir/$name.log" 2>&1 & pids+=($!); }
wait_for() { for _ in $(seq 100); do eval "$1" >/dev/null 2>&1 && return 0; sleep .1; done; echo "session.sh: timed out: $1" >&2; tail -n 5 "$dir"/*.log >&2; return 1; }

# The sink is part of PipeWire's own configuration: it exists before any client asks for one.
mkdir -p "$XDG_CONFIG_HOME/pipewire/pipewire.conf.d"
cat >"$XDG_CONFIG_HOME/pipewire/pipewire.conf.d/10-rl-test-sink.conf" <<'CONF'
context.objects = [
  { factory = adapter
    args = {
      factory.name = support.null-audio-sink
      node.name = rl_test_sink
      node.description = "Rubylight test sink"
      media.class = Audio/Sink
      audio.position = [ FL FR ]
      monitor.channel-volumes = true
    } }
  # A client under test plays here, so the host does not capture its own stream again.
  { factory = adapter
    args = {
      factory.name = support.null-audio-sink
      node.name = rl_client_sink
      node.description = "Rubylight test client"
      media.class = Audio/Sink
      audio.position = [ FL FR ]
    } }
]
CONF
start pipewire pipewire
wait_for '[[ -S $XDG_RUNTIME_DIR/pipewire-0 ]]'
# WirePlumber's Bluetooth monitor needs logind, which a container has not got, and takes the whole
# session manager down with it. (0.4 reads Lua files, 0.5 reads .conf profiles.)
mkdir -p "$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d" "$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d"
echo 'bluez_monitor.enabled = false; bluez_monitor.properties["with-logind"] = false; bluez_midi_monitor.enabled = false' >"$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d/80-no-bluez.lua"
printf 'wireplumber.profiles = { main = { monitor.bluez = disabled, monitor.bluez.seat-monitoring = disabled, support.logind = disabled } }\n' >"$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/80-no-bluez.conf"
start wireplumber wireplumber
start pipewire-pulse pipewire-pulse
wait_for 'pactl info'
wait_for 'pactl list short sinks | grep -q rl_test_sink'
# The session manager publishes the default-device metadata a moment after it starts.
wait_for 'pactl set-default-sink rl_test_sink'

cat >"$dir/sway.conf" <<CONF
output * mode --custom ${RL_MODE:-1920x1080@60Hz} bg #203040 solid_color
default_border none
for_window [app_id=".*"] fullscreen enable
CONF
start sway sway -d -c "$dir/sway.conf"
wait_for 'compgen -G "$XDG_RUNTIME_DIR/wayland-?" && compgen -G "$XDG_RUNTIME_DIR/sway-ipc.*"'
export WAYLAND_DISPLAY=$(basename "$(compgen -G "$XDG_RUNTIME_DIR/wayland-?" | head -1)")
export SWAYSOCK=$(compgen -G "$XDG_RUNTIME_DIR/sway-ipc.*" | head -1)
if [[ ${RL_SOURCE:-0} == 1 ]]; then
	size=${RL_MODE:-1920x1080@60Hz}; rate=${size#*@}; rate=${rate%Hz}; size=${size%@*}
	start picture gst-launch-1.0 -q videotestsrc pattern=smpte horizontal-speed=8 is-live=true ! "video/x-raw,format=BGRx,width=${size%x*},height=${size#*x},framerate=${rate%.*}/1" ! waylandsink
	start tone gst-launch-1.0 -q audiotestsrc wave=sine freq=440 volume=0.4 ! audio/x-raw,rate=48000,channels=2 ! pulsesink buffer-time=400000
fi
set +e
"$@"
exit $?
