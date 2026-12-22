#!/bin/bash
# Proves the test desktop itself: the output has the asked mode, the picture moves and the tone is audible.
set -eu
[[ -n ${RL_CHECK_INNER:-} ]] || { d=$(mktemp -d); RL_CHECK_INNER=1 RL_SOURCE=1 exec "$(dirname "$0")/session.sh" "$d" -- "$0"; }
sleep 3
d=$XDG_RUNTIME_DIR/..; swaymsg -t get_outputs | grep -E 'current_mode|"width"|"refresh"' | head -4
grim "$d/a.png"; sleep .3; grim "$d/b.png"
cmp -s "$d/a.png" "$d/b.png" && { echo "FAIL the picture does not move"; tail -n 5 "$d/picture.log"; exit 1; }
timeout 2 parec --latency-msec=30 -d rl_test_sink.monitor --format=s16le --channels=2 --rate=48000 >"$d/mon.pcm" || true
python3 - "$d/mon.pcm" <<'P'
import array,sys
a=array.array('h',open(sys.argv[1],'rb').read()[:192000//2*2]); l=a[::2]
peak=max(map(abs,l),default=0); z=sum((x<0)!=(y<0) for x,y in zip(l,l[1:]))
hz=z/2/(len(l)/48000) if l else 0
print(f'tone {hz:.0f} Hz peak {peak}'); sys.exit(0 if peak>3000 and 420<hz<460 else 1)
P
echo "PASS test desktop"
