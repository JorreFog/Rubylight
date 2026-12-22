#!/bin/bash
# In the guest: KWin's own virtual display and its screen cast, without the host. Needs OUT/cast, the example of
# rust/linux/screencast, beside what pack.sh puts there.
#
#   MODE=1280x720@120 SECONDS_=10
share=/mnt/share
modprobe rubylight_vdisplay 2>/dev/null || insmod $share/rubylight_vdisplay.ko || exit 1
export XDG_RUNTIME_DIR=/run/user/0; export XDG_CONFIG_HOME=/tmp/xdg
mkdir -p $XDG_RUNTIME_DIR $XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d
printf 'wireplumber.profiles = { main = { monitor.bluez = disabled, monitor.bluez.seat-monitoring = disabled, support.logind = disabled } }\n' >$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/80.conf
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus; dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --fork
pipewire >/tmp/pipewire.log 2>&1 & sleep 2; wireplumber >/tmp/wireplumber.log 2>&1 &
sleep 2; . $share/compositor.sh kwin || exit 1; export XDG_CURRENT_DESKTOP=KDE
(while :; do env LD_LIBRARY_PATH=$share/lib $share/motion; sleep 2; done) >/tmp/motion.log 2>&1 &
sleep "${WAIT:-10}"
for run in 1 2; do env LD_LIBRARY_PATH=$share/lib $share/cast kwin "virtual:${MODE:-1280x720@120}" "${SECONDS_:-10}"; echo "exit $?"; done
cp /tmp/*.log /mnt/run/
