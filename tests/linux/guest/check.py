#!/usr/bin/env python3
"""Reads what stream.sh left: the receiver's words, the host's log and what wev, a window on the display, was sent."""
import pathlib, re, sys

out = pathlib.Path(sys.argv[1]); failed = []
read = lambda name: (out / name).read_text(errors='replace') if (out / name).exists() else ''
client, host, window = read('interop.log'), re.sub(r'\x1b\[[0-9;]*m', '', read('butterpollo.log')), read('wev.log')


def check(name, ok, detail=''):
    print('PASS' if ok else 'FAIL', name, detail)
    if not ok: failed.append(name)


def number(pattern, text, default=0.): m = re.findall(pattern, text); return float(m[-1]) if m else default


if 'DESK=kwin' in read('settings'): check("KWin's own display is captured", 'zkde_screencast' in host and re.search(r'output=Some\("Virtual-rubylight', host) is not None)
else: check("the driver's own frames are captured", 'backend="idd-push"' in host)
frames = number(r'RESULT frames=\d+ decoded_frames=(\d+)', client)
check('pictures are received and decoded', frames > 20 and number(r'failures=(\d+)', client, 1) == 0, f'{frames:.0f}')
check('they show something', number(r'frames_with_luma_contrast=(\d+)', client) > 20)
check('the tone is heard', number(r'AUDIO_SIGNAL.* rms=([\d.]+)', client) > .05, f"rms {number(r'AUDIO_SIGNAL.* rms=([0-9.]+)', client):.3f}")
check('the client sent its input', 'INPUT done' in client and 'INPUT step' not in client)
for name, pattern in {
    'mouse': r'wl_pointer\] motion', 'left button': r'button: 272 \(left\)', 'middle button': r'button: 274', 'right button': r'button: 273', 'wheel': r'axis: 0 \(vertical\)', 'sideways wheel': r'axis: 1 \(horizontal\)',
    'keys with Shift': r"utf8: 'R'", 'touch down': r'wl_touch\] down', 'touch move': r'wl_touch\] motion', 'touch up': r'wl_touch\] up',
}.items(): check('the window gets: ' + name, re.search(pattern, window) is not None)
for line in re.findall(r'virtual display is .*|launch step timing.*|first picture captured.*', host): print('    ' + line[:200])
sys.exit(bool(failed))
