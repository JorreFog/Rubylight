"""Stream a packaged host end to end, isolated from the installed one.

Starts the package's host with its own profile and ports (48518-48544),
pairs the independent moonlight-common-c client through rust/tests/interop.py,
launches the Desktop app, streams and decodes video and audio, then unpairs
and stops. A narrow moving strip and a virtual-speaker tone exercise capture.
No display-mode, HDR or default-audio change; the installed host must be idle.

usage: e2e.py --package DIR --work DIR --client EXE --codec CODEC [--mode 1280x720x60] [--seconds 12]
              [--vrr] [--recovery N] [--motion-at-rate] [--name NAME] [--noise-height PIXELS] [--hw-decoder TYPE]
              [--launch-fps FPS] [--record] [--motion-script SCRIPT] [--skip-first SECONDS] [--port PORT]
Writes WORK/e2e-NAME/result.json, NAME defaulting to CODEC[-vrr][-recovery|-at-rate].
A mode faster than the captured display refreshes is recorded as skipped.

--recovery N: the receiver asks for a keyframe N times, every
RECOVERY_INTERVAL_MS, as a client losing packets does, while the moving
strip runs at the stream rate (a game held there by a frame limit) and the
minimum frame rate keeps its default of 20. Each request must ride the
next new frame instead of the unchanged picture being encoded again. The
strip is the foreground window for the stream, as a game is, and the case
fails with that reason when the strip was seen behind another window.

--record: the host writes its timing record to WORK/e2e-NAME/record
(BUTTERPOLLO_TIMING_RECORD) and the receiver its frames.csv; the joined stage
table (timing_report.py: median, p95, p99, join mode, bound) goes into
result.json as timing. A record that cannot be joined fails the case.

The host traces every claim (RUST_LOG=info,pacing=trace) and the stream
fails if it encoded an unchanged picture again; the receiver's count of
pictures seen twice or skipped is reported only, since the strip at the
stream rate repeats and skips some pictures by itself.

--motion-script SCRIPT: the strip's animation, in motion_probe's argument form (a rate in Hz, jitter:8,14,9,13 or
hitch:90:100), instead of twice the stream rate or the stream rate; the cadence of a game for the pacing matrix.
--skip-first SECONDS: the warm-up left out of the --record timing table.
--port PORT: the host's HTTP port (default 48523, inside the 48518-48544 block); another runner takes another block.

--content CLIP: a raw Y4M game clip (demo_content.py) instead of the strip, for repeatable A/Bs on real
content: ffplay shows it in a borderless window of the stream's size behind the user's windows, the host
captures only that window, and the clip plays from its start once the host's capture opens. The
mode defaults to the clip's. unique_fps, motion_coverage and picture age need the strip and are listed in
not_applicable, as are the long-interval and p99 gap limits (the player adds jitter: content runs compare
A/B arms, the gap numbers stay in the result); a gap over 200 ms still fails as a freeze. The tone check
stays (audio_probe is independent of the picture); result.json's content has the player's CPU and the share
of real time it kept, under 99 % failing the case. Needs a host that takes window targets in output_name
(after 3.0.0-rc.5).
--content-at X,Y: the clip window's corner (default 0,0); --ffplay: the player (default ffplay on PATH).

--motion-at-rate: the same strip, minimum frame rate and trace without
requests, the control for --recovery.
--strip-behind EVERY_MS:BURST:GAP_MS: with --motion-at-rate, a window repainted in bursts of BURST repaints GAP_MS
apart every EVERY_MS holds the foreground in front of the strip (a terminal printing); the case fails when that
window was seen behind another. The strip must stream as without it: the host once held each of its frames 50 ms
behind such a window. --beside HZ: a window beside the strip, repainted HZ times a second, never in front.
--on-top HZ: that window on top of a strip as high as the display (--noise-height), as a video on top of a
full-screen game; the host's log has each composition's rectangles and label (pacing: regions). BUTTERPOLLO_E2E_RUST_LOG replaces the
host's RUST_LOG; without pacing=trace in it the claim check is reported as
not measured (host_claims null) instead of failing.

The stream stops at the first sign of an AMD video-engine hang (gpu_hang.py)
and exits with EXIT_GPU_HANG, its result.json naming the evidence in gpu_hang.
"""
import argparse, json, os, pathlib, re, shutil, subprocess, sys, time
import xml.etree.ElementTree as ET
import requests
import demo_content
from e2e_result import completed_motion_log, evaluate, host_frames, not_in_front, strip_behind, virtual_display_refresh_hz
from e2e_host import installed_idle, prepare, receiver_environment, window_source_size
from gpu_hang import EXIT_GPU_HANG, Guard, exit_hang_process, hang_result
from machine_load import load_since, snapshot
from timing_report import case_report, wait_for_footer
import user_idle

ELEVATED_REQUEST_DIR = pathlib.Path(r'C:\src\butterpollo-release\webrtc-e2e')
ELEVATED_STAGING = pathlib.Path(r'C:\tests\webrtc-host')
ELEVATED_TASK_NAME = 'RubylightWebrtcE2eHost'
ELEVATED_LAUNCHER = r'C:\ProgramData\ButterpolloRelease\system_launch.exe'
MAX_ELEVATED_TR_LEN = 261
# Mirrors rust/tests/webrtc_client/elevated_tasks.ps1 ($plain*$last).
_TR_PLAIN_ARG = re.compile(r"""^[^\s"'&|<>^%\x00-\x1f]*[^\s"'&|<>^%\x00-\x1f\\]$""")


def _join_host_path(base, *parts):
    base_str = str(base)
    sep = '\\' if ('\\' in base_str or (len(base_str) >= 2 and base_str[1] == ':')) else os.sep
    return sep.join([base_str.rstrip('\\/'), *parts])


def _parent_and_name(path_str):
    path_cls = (
        pathlib.PureWindowsPath
        if ('\\' in path_str or (len(path_str) >= 2 and path_str[1] == ':'))
        else pathlib.Path
    )
    parsed = path_cls(path_str)
    return str(parsed.parent), parsed.name


def _elevated_host_command(profile, record_dir=None, rust_log=''):
    prefix = f"{ELEVATED_LAUNCHER} {_join_host_path(ELEVATED_STAGING, 'butterpollo.exe')}"
    profile_str = str(profile)
    record_str = str(record_dir) if record_dir is not None else ''
    profile_parent, _ = _parent_and_name(profile_str)
    can_parent_record = False
    if record_str:
        rec_parent, rec_name = _parent_and_name(record_str)
        can_parent_record = rec_name == 'record' and rec_parent == profile_parent

    def build_args(include_assets, record_arg):
        cli = ['--config-dir', profile_str]
        if include_assets:
            cli += ['--assets', _join_host_path(ELEVATED_STAGING, 'assets', 'web')]
        cli += ['--bind', '127.0.0.1', '--no-tray']
        if record_arg:
            cli += ['--timing-record', record_arg]
        if rust_log:
            cli += ['--rust-log', rust_log]
        return cli

    candidates = [build_args(True, record_str), build_args(False, record_str)]
    if can_parent_record:
        candidates.append(build_args(False, '@parent'))

    for cli in candidates:
        for arg in cli:
            if not _TR_PLAIN_ARG.match(arg):
                raise ValueError(f'unsafe elevated host argument for schtasks /TR: {arg!r}')
        cmd = f"{prefix} {' '.join(cli)}"
        if len(cmd) <= MAX_ELEVATED_TR_LEN:
            return cmd

    shortest = f"{prefix} {' '.join(candidates[-1])}"
    raise ValueError(
        f'elevated host command exceeds {MAX_ELEVATED_TR_LEN} chars ({len(shortest)}): {shortest}'
    )


def _is_admin():
    if sys.platform != 'win32':
        return False
    import ctypes
    return bool(ctypes.windll.shell32.IsUserAnAdmin())


def _virtual_display_output(log_tail):
    for pattern in (
        r'stream display selection\b[^\r\n]*\bvirtual_display=true\b[^\r\n]*\boutput=("?\\\\\.\\DISPLAY\d+"?)',
        r'capture backend opened\b[^\r\n]*\boutput=("?\\\\\.\\DISPLAY\d+"?)',
    ):
        match = re.search(pattern, log_tail)
        if match:
            return match.group(1).strip('"')
    return None


def _active_displays():
    if sys.platform != 'win32':
        return []
    import ctypes
    from ctypes import wintypes

    class DisplayDevice(ctypes.Structure):
        _fields_ = [('cb', wintypes.DWORD), ('DeviceName', wintypes.WCHAR * 32),
                    ('DeviceString', wintypes.WCHAR * 128), ('StateFlags', wintypes.DWORD),
                    ('DeviceID', wintypes.WCHAR * 128), ('DeviceKey', wintypes.WCHAR * 128)]

    user32 = ctypes.windll.user32
    found, i = [], 0
    while True:
        dd = DisplayDevice(); dd.cb = ctypes.sizeof(dd)
        if not user32.EnumDisplayDevicesW(None, i, ctypes.byref(dd), 0):
            break
        if dd.StateFlags & 0x1:
            found.append(dd.DeviceName)
        i += 1
    return found


def _find_motion_window(pid, timeout=10):
    import ctypes
    from ctypes import wintypes
    user32 = ctypes.windll.user32
    enum_cb = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        found = []

        def each(hwnd, _):
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
            if owner.value == pid and user32.IsWindowVisible(hwnd):
                cls = ctypes.create_unicode_buffer(256)
                user32.GetClassNameW(hwnd, cls, 256)
                if cls.value == 'ButterpolloMotionProbe':
                    found.append(hwnd)
            return True

        user32.EnumWindows(enum_cb(each), 0)
        if found:
            return int(found[0])
        time.sleep(.05)
    raise TimeoutError(f'motion_probe (pid {pid}) opened no window within {timeout} s')


def _run_elevated_steps(steps, timeout=30):
    req_id = f'e2e-{os.getpid()}-{time.monotonic_ns()}'
    req_file = ELEVATED_REQUEST_DIR / 'request.json'
    res_file = ELEVATED_REQUEST_DIR / 'result.json'
    req_file.write_text(json.dumps(dict(id=req_id, steps=steps)), encoding='utf-8')
    # schtasks writes localized console text in the Windows OEM code page.
    # On a German system even a successful launch can contain 0x81 (ü in CP850).
    run = subprocess.run(['schtasks.exe', '/Run', '/TN', ELEVATED_TASK_NAME.replace('RubylightWebrtcE2eHost', 'ButterpolloReleaseElevated')],
                         capture_output=True, encoding='oem', errors='replace', creationflags=subprocess.CREATE_NO_WINDOW)
    if run.returncode:
        raise RuntimeError(f'ButterpolloReleaseElevated launch failed: {run.stderr or run.stdout}')
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if res_file.exists():
            try:
                data = json.loads(res_file.read_text(encoding='utf-8-sig'))
                if data.get('id') == req_id:
                    return data['results']
            except (OSError, ValueError):
                pass
        time.sleep(.1)
    raise TimeoutError('ButterpolloReleaseElevated did not answer within timeout')


def _stage_elevated_host(package):
    _run_elevated_steps([{'kill': True}])
    ELEVATED_STAGING.mkdir(parents=True, exist_ok=True)
    shutil.copytree(package, ELEVATED_STAGING, dirs_exist_ok=True)


parser = argparse.ArgumentParser()
parser.add_argument('--package', required=True, type=pathlib.Path)
parser.add_argument('--work', required=True, type=pathlib.Path)
parser.add_argument('--client', required=True, type=pathlib.Path)
parser.add_argument('--codec', required=True)
parser.add_argument('--mode', help='defaults to 720 pixels high at 60 FPS, matching the desktop aspect ratio')
parser.add_argument('--seconds', default='12')
parser.add_argument('--bitrate', default='20000')
parser.add_argument('--vrr', action='store_true', help='launch as a client asking for VRR')
parser.add_argument('--config', action='append', default=[], metavar='KEY=VALUE', help='an extra sunshine.conf line for the host, e.g. wgc_user_helper=true')
parser.add_argument('--recovery', type=int, default=0, metavar='N', help='keyframe requests during the stream, with the motion strip at the stream rate')
parser.add_argument('--motion-at-rate', action='store_true', help='the strip at the stream rate without requests: the control for --recovery')
parser.add_argument('--strip-behind', metavar='EVERY_MS:BURST:GAP_MS', help='a window repainted in bursts holds the foreground in front of the strip')
parser.add_argument('--beside', type=int, metavar='HZ', help='a window beside the strip repainted HZ times a second')
parser.add_argument('--on-top', type=int, metavar='HZ', help='the same window on top of a strip that covers the display (--noise-height)')
parser.add_argument('--name', help='the case name, e.g. hevc-120; defaults to the codec and options')
parser.add_argument('--hw-decoder', metavar='TYPE', help="the receiver decodes on the GPU, e.g. d3d11va; FFmpeg's software HEVC decoder takes about 14 ms a 1440p frame")
parser.add_argument('--launch-fps', metavar='FPS', help="launch at this rate and ask for the mode's in the stream request, as Artemis's Warp frame pacing does")
parser.add_argument('--record', action='store_true',
                    help='write the host timing record (BUTTERPOLLO_TIMING_RECORD) and the receiver frames.csv into the case, and the joined stage table into result.json as timing')
parser.add_argument('--motion-script', metavar='SCRIPT', help="the motion strip's animation: Hz, jitter:8,14,9,13 or hitch:90:100")
parser.add_argument('--port', type=int, default=48523, help="the host's HTTP port; its other ports follow from it")
parser.add_argument('--skip-first', type=float, default=0, metavar='SECONDS', help='warm-up left out of the --record timing table')
parser.add_argument('--noise-height', type=int, default=0, metavar='PIXELS',
                    help='a taller strip with fresh per-pixel noise above its bottom 128 rows, for high bitrates')
parser.add_argument('--window-capture', action='store_true',
                    help="capture only the motion strip's window (window:<hwnd>/<pid>@<display>) instead of the whole display")
parser.add_argument('--content', type=pathlib.Path, metavar='CLIP',
                    help="a raw Y4M game clip, looped in ffplay's window, as the picture instead of the motion strip (demo_content.py)")
parser.add_argument('--content-at', default='0,0', metavar='X,Y', help="the clip window's top-left corner on the desktop")
parser.add_argument('--ffplay', default='ffplay', help='the ffplay that plays --content')
parser.add_argument('--quiet-wait', type=pathlib.Path, metavar='JSON',
                    help="machine_load.py's verdict before this stream (check.ps1), recorded as quiet_wait")
parser.add_argument('--gpu-load', type=pathlib.Path, metavar='EXE',
                    help='run gpu_load.exe beside the stream to measure performance under 99%% 3D GPU load')
parser.add_argument('--gpu-load-args', default='1000:0:200', metavar='ITERS:FPS:DRAWS',
                    help='iterations:fps:draws arguments for --gpu-load (default 1000:0:200, uncapped 99%% GPU)')
args = parser.parse_args()
# The host's stream start resets Windows' last-input time: that is this run's, not the user's.
user_idle.mark_this_process()
# Absolute: the host and the receiver run with the case folder as their working folder.
args.package, args.work, args.client = args.package.resolve(), args.work.resolve(), args.client.resolve()
quiet_wait = json.loads(args.quiet_wait.read_text()) if args.quiet_wait else None
RECOVERY_INTERVAL_MS = 500
MOTION_SCRIPT_EXTRA = 30  # seconds the strip runs beyond the stream when a script is set
at_rate = bool(args.recovery) or args.motion_at_rate
assert at_rate or not (args.strip_behind or args.beside or args.on_top), '--strip-behind, --beside and --on-top need --motion-at-rate or --recovery'
assert sum(map(bool, (args.strip_behind, args.beside, args.on_top))) <= 1, 'one repainted window at a time'
assert not args.on_top or args.noise_height, '--on-top needs a strip as high as the display: --noise-height'
assert not (args.content and args.window_capture), '--content already uses window capture'
if at_rate:
    # The default an unconfigured host has; the release streams resend at the
    # full rate, which would add repeats of their own.
    args.config.insert(0, 'minimum_fps_target=20')
interop = pathlib.Path(__file__).resolve().parents[1] / 'tests' / 'interop.py'

installed_idle()
plain = requests.Session(); plain.trust_env = False
if args.content:
    assert not (at_rate or args.motion_script or args.noise_height), '--content replaces the motion strip'
    clip = demo_content.read_header(args.content)
    args.mode = args.mode or f"{clip['width']}x{clip['height']}x{round(clip['fps'])}"
    refused = demo_content.check_clip(clip, *map(int, args.mode.split('x')[:2]), float(args.mode.split('x')[2]))
    assert not refused, refused

name = args.name or (args.codec + ('-vrr' if args.vrr else '') + ('-win' if args.window_capture else '')
                     + ('-recovery' if args.recovery else '-at-rate' if args.motion_at_rate else ''))
case = args.work / f'e2e-{name}'
assert case.resolve().parent == args.work.resolve(), 'test output must stay inside the work directory'
if case.exists():
    shutil.rmtree(case)
# The keyframe-request stream is judged on the host's per-claim trace.
env, display, sink = prepare(args, case, args.port, rust_log='info,pacing=trace' if at_rate else 'info')
# A near-silent sink fails the tone check for a reason the result must show.
audio_sink = dict(audio_sink=sink, warnings=[sink['warning']] if sink['warning'] else [])
profile = case / 'config'
conf_path = profile / 'sunshine.conf'
config = dict(line.split('=', 1) for line in conf_path.read_text().splitlines() if '=' in line)
config = {key.strip(): value.strip() for key, value in config.items()}
virtual_display = config.get('virtual_display_mode', 'disabled').lower() not in ('', 'disabled', 'false', '0', 'off', 'no')
vdd_refresh = config.get('virtual_display_refresh', 'legacy')
host_exe = args.package / 'butterpollo.exe'
audio_probe = args.client.parent / 'audio_probe.exe'
motion_probe = args.client.parent / 'motion_probe.exe'
width, height, fps = args.mode.split('x')
# Fresh pictures cannot outpace the captured display: a faster stream case
# is recorded as skipped on a slower monitor instead of failing.
if not virtual_display and display['refresh_hz'] < float(fps) * .97:
    result = dict(case=name, codec=args.codec, mode=args.mode, vrr=args.vrr, passed=True,
                  skipped=f"the display refreshes at {display['refresh_hz']} Hz, below the requested {fps} FPS")
    (case / 'result.json').write_text(json.dumps(result, indent=2))
    print(json.dumps(result))
    sys.exit(0)

owned = []
def spawn(command, name, **kw):
    f = (case / name).open('w')
    p = subprocess.Popen(command, stdout=f, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW, **kw)
    owned.append((p, f)); return p
class Hang(Exception): pass
log = profile / 'logs' / 'butterpollo.log'
guard = Guard(log)
def watch():
    evidence = guard.check()
    if evidence: raise Hang(evidence)
hang = None
stream_load = None
player = content = None
window_source = None
elevated_host = False
stream_motion = None
try:
    fixture_seconds = str(int(args.seconds) + (MOTION_SCRIPT_EXTRA if args.motion_script else 90))
    motion_rate = args.motion_script or (int(fps) if at_rate else int(fps) * 2)
    strip = [str(args.noise_height), 'noise'] if args.noise_height else ['128']
    motion_env = dict(env, BUTTERPOLLO_TEST_MOTION_FOREGROUND='1') if at_rate else env
    if args.strip_behind:
        motion_env['BUTTERPOLLO_TEST_MOTION_REPAINTER'] = args.strip_behind
    elif args.beside:
        motion_env['BUTTERPOLLO_TEST_MOTION_REPAINTER'] = f'beside:{args.beside}'
    elif args.on_top:
        motion_env['BUTTERPOLLO_TEST_MOTION_REPAINTER'] = f'on-top:{args.on_top}'

    motion = None
    if args.content:
        # The host captures only the clip's window (output_name = window:<hwnd>/<pid>@<display>),
        # which waits paused at the clip's start behind the user's windows.
        left, top = map(int, args.content_at.split(','))
        player = demo_content.Player(args.ffplay, args.content, int(width), int(height), left, top, case / 'player.log')
        lines = [line for line in conf_path.read_text().splitlines() if line.split('=', 1)[0].strip() != 'output_name']
        conf_path.write_text('\n'.join(lines + [f"output_name = {player.target(display['display_name'])}", '']))
    elif args.window_capture:
        motion = spawn([str(motion_probe), display['display_name'], fixture_seconds, str(case / 'motion.json'), str(motion_rate), *strip], 'motion.log', env=motion_env)
        hwnd = _find_motion_window(motion.pid)
        lines = [line for line in conf_path.read_text().splitlines() if line.split('=', 1)[0].strip() != 'output_name']
        conf_path.write_text('\n'.join(lines + [f"output_name = window:{hwnd}/{motion.pid}@{display['display_name']}", '']))
        window_source = dict(width=display['width'], height=args.noise_height or 128)
    elif config.get('output_name', '').startswith('window:'):
        window_source = window_source_size(config['output_name']) or dict(width=display['width'], height=args.noise_height or 128)

    log_offset = log.stat().st_size if (virtual_display and log.exists()) else 0
    record_dir = (case / 'record') if args.record else None
    host_env = dict(env, BUTTERPOLLO_TIMING_RECORD=str(record_dir)) if record_dir else env
    if record_dir:
        record_dir.mkdir()
    host = None
    if virtual_display and not _is_admin() and ELEVATED_REQUEST_DIR.is_dir():
        _stage_elevated_host(args.package)
        tr = _elevated_host_command(
            profile,
            record_dir=record_dir,
            rust_log=host_env.get('RUST_LOG', ''),
        )
        elevated_host = True
        res = _run_elevated_steps([
            {'args': ['/Create', '/TN', ELEVATED_TASK_NAME, '/TR', tr, '/SC', 'ONCE', '/ST', '23:59', '/RU', 'SYSTEM', '/RL', 'HIGHEST', '/F']},
            {'args': ['/Run', '/TN', ELEVATED_TASK_NAME]},
        ])
        if any(r.get('exit', 0) != 0 for r in res):
            raise RuntimeError(f'failed to start elevated VDD host: {res}')
    else:
        host = spawn([str(host_exe), '--config-dir', str(profile), '--assets', str(args.package / 'assets' / 'web'), '--bind', '127.0.0.1', '--no-tray'], 'host.stdout.log', cwd=case, env=host_env)
    deadline = time.monotonic() + 60
    while True:
        assert host is None or host.poll() is None, 'host exited'
        watch()
        if log.exists() and 'encoder capability probe completed' in log.read_text(errors='replace'):
            try:
                if plain.get(f'http://127.0.0.1:{args.port}/serverinfo', timeout=1).ok: break
            except requests.RequestException: pass
        assert time.monotonic() < deadline, 'host not ready'
        time.sleep(.2)
    tone = spawn([str(audio_probe), fixture_seconds, sink['id'], '--render-only'], 'tone.log', env=env)
    if not player and not virtual_display and motion is None:
        motion = spawn([str(motion_probe), display['display_name'], fixture_seconds, str(case / 'motion.json'), str(motion_rate), *strip], 'motion.log', env=motion_env)
    time.sleep(.5)
    assert tone.poll() is None and (motion is None or motion.poll() is None), 'audio or motion fixture exited'
    source_for_env = dict(width=int(width), height=int(height)) if (player or virtual_display) else window_source
    client_env = receiver_environment(env, display, args.mode, args.client, args.vrr, args.port, source=source_for_env)
    if player:
        # A game picture has no motion strip or barcode; the receiver still requires a detailed picture.
        for key in [key for key in client_env if key.startswith('BUTTERPOLLO_TEST_BARCODE')] + ['BUTTERPOLLO_TEST_REQUIRE_MOTION']:
            client_env.pop(key, None)
    if args.motion_script:
        # A script below the stream rate delivers fewer pictures by design; the matrix reads the timing table.
        client_env['BUTTERPOLLO_TEST_MIN_FPS'] = '1'
    if args.hw_decoder:
        client_env['BUTTERPOLLO_TEST_HW_DECODER'] = args.hw_decoder
    if args.launch_fps:
        client_env['BUTTERPOLLO_TEST_LAUNCH_FPS'] = args.launch_fps
    if args.record:
        client_env['BUTTERPOLLO_TEST_TIMING_CSV'] = str(case / 'frames.csv')
    if args.recovery:
        client_env.update(BUTTERPOLLO_TEST_IDR_PROBE=str(args.recovery),
                          BUTTERPOLLO_TEST_IDR_PROBE_INTERVAL_MS=str(RECOVERY_INTERVAL_MS))
    if args.gpu_load:
        # Local receiver decoding shares the GPU with gpu_load; record FPS without failing a strict floor.
        client_env.pop('BUTTERPOLLO_TEST_MIN_FPS', None)
    (case / 'receiver').mkdir()
    gpu_load_proc = None
    if args.gpu_load:
        gl_iters, gl_fps, gl_draws = args.gpu_load_args.split(':')
        gpu_load_proc = spawn([str(args.gpu_load.resolve()), str(int(args.seconds) + 4), gl_iters, gl_fps, gl_draws], 'gpu-load.log', env=env)
        time.sleep(.4)
        assert gpu_load_proc.poll() is None, 'gpu_load fixture exited immediately'
    # Other work on the machine starves the fixtures: a timing failure under
    # load is told apart by the CPU the stream ran beside (its own included).
    load_start = snapshot()
    # Every run streams the clip from its start: it plays once the stream's capture opens.
    opened = demo_content.stream_starts(log.read_text(errors='replace')) if player else 0
    # Files the receiver writes without a configured path (the keyframe probe's
    # idr-probe.csv) stay with the case, not in the folder the check started in.
    receiver = spawn([sys.executable, str(interop), str(case / 'receiver'), args.codec, width, height, fps, args.seconds, args.bitrate, '4'], 'client.log', cwd=case / 'receiver', env=client_env)
    deadline = time.monotonic() + int(args.seconds) + 120
    while receiver.poll() is None:
        watch()
        if time.monotonic() > deadline: raise subprocess.TimeoutExpired(receiver.args, int(args.seconds) + 120)
        if virtual_display and not player and motion is None and log.exists():
            vdd_output = _virtual_display_output(log.read_bytes()[log_offset:].decode(errors='replace'))
            if vdd_output and vdd_output in _active_displays():
                motion = spawn([str(motion_probe), vdd_output, fixture_seconds, str(case / 'motion.json'), str(motion_rate), *strip], 'motion.log', env=motion_env)
        if virtual_display and at_rate and motion is not None and stream_motion is None:
            stream_motion = completed_motion_log(case)
        if player and not player.started:
            if demo_content.stream_starts(log.read_text(errors='replace')) > opened:
                player.resume()
            time.sleep(.05)
            continue
        time.sleep(.25)
    rc = receiver.returncode
    stream_load = load_since(load_start)
    if gpu_load_proc is not None and gpu_load_proc.poll() is None:
        try: gpu_load_proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            gpu_load_proc.terminate()
            try: gpu_load_proc.wait(timeout=5)
            except subprocess.TimeoutExpired: gpu_load_proc.kill()
    if player:
        content = dict(clip=str(args.content), **player.verdict())
    if args.motion_script and motion is not None:
        motion.wait(timeout=MOTION_SCRIPT_EXTRA + 30)
    if args.record:
        # The host writes the record's footer at stream teardown, just after the receiver is gone.
        wait_for_footer(case / 'record', 2)
except Hang as error:
    hang = str(error)
finally:
    try:
        if elevated_host:
            try:
                _run_elevated_steps([
                    {'kill': True},
                    {'args': ['/End', '/TN', ELEVATED_TASK_NAME]},
                    {'args': ['/Delete', '/TN', ELEVATED_TASK_NAME, '/F']},
                ])
            except Exception as cleanup_err:
                print(f'{name}: elevated cleanup failed: {cleanup_err}', file=sys.stderr)
        for p, f in reversed(owned):
            try:
                if p.poll() is None:
                    try:
                        p.terminate()
                    except OSError:
                        pass
                try:
                    p.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    try:
                        p.kill()
                    except OSError:
                        pass
                    # A host blocked in the driver exits only once the GPU reset returns its call.
                    try:
                        p.wait(timeout=120)
                    except subprocess.TimeoutExpired:
                        print(f'{name}: process {p.pid} did not exit', file=sys.stderr)
            finally:
                f.close()
        if player:
            player.stop()
    finally:
        # Even a timeout or cleanup error can coincide with a late watchdog report.
        hang = hang or guard.check()
        if hang:
            try:
                log_error = getattr(guard, 'log_error', None)
                result = dict(hang_result(name, args.codec, args.mode, args.vrr, hang,
                                          log_error=log_error if isinstance(log_error, str) else None),
                              machine_load=stream_load, quiet_wait=quiet_wait, **audio_sink)
                (case / 'result.json').write_text(json.dumps(result, indent=2))
                print(json.dumps(result))
            except Exception as error:
                try:
                    print(f'{name}: GPU hang: {hang}. Cannot save report: {error}', file=sys.stderr)
                except OSError:
                    pass
            finally:
                exit_hang_process(EXIT_GPU_HANG, hard_exit=(__name__ == '__main__'))

client = (case / 'client.log').read_text(errors='replace')
config = dict(line.split('=', 1) for line in conf_path.read_text().splitlines() if '=' in line)
config = {key.strip(): value.strip() for key, value in config.items()}
if player:
    requested_source = dict(width=int(width), height=int(height),
                            refresh_hz=display['refresh_hz'], pixel='RgbaF16' if display['hdr'] else 'Bgra8')
elif virtual_display:
    requested_source = dict(width=int(width), height=int(height),
                            refresh_hz=virtual_display_refresh_hz(float(fps), vdd_refresh),
                            pixel='RgbaF16' if ('-hdr' in args.codec) else 'Bgra8')
elif window_source:
    requested_source = dict(width=window_source['width'], height=window_source['height'],
                            refresh_hz=display['refresh_hz'], pixel='RgbaF16' if display['hdr'] else 'Bgra8')
else:
    requested_source = dict(width=display['width'], height=display['height'],
                            refresh_hz=display['refresh_hz'], pixel='RgbaF16' if display['hdr'] else 'Bgra8')
result = evaluate(client, rc, args.codec, args.mode, args.vrr, recovery=args.recovery,
                  requested_capture=config['capture'], requested_source=requested_source,
                  host_log=log.read_text(errors='replace') if log.exists() else '',
                  tone_log=(case / 'tone.log').read_text(errors='replace'),
                  host_frames=host_frames(case / 'receiver'),
                  claim_trace='pacing=trace' in env.get('RUST_LOG', ''), content=content,
                  virtual_display=virtual_display,
                  virtual_display_refresh=vdd_refresh if virtual_display else None)
result = dict(case=name, **result, machine_load=stream_load, quiet_wait=quiet_wait, **audio_sink)
if at_rate:
    # Keep the full log as the conservative fallback if no exit was observed.
    motion_log = (
        stream_motion
        if stream_motion is not None
        else (case / 'motion.log').read_text(errors='replace')
        if (case / 'motion.log').exists()
        else ''
    )
    behind = not_in_front(motion_log, 'repainter', 'the repainted window') if args.strip_behind else strip_behind(motion_log)
    if args.strip_behind or args.beside or args.on_top:
        result['repainted'] = args.strip_behind or (f'beside:{args.beside}' if args.beside else f'on-top:{args.on_top}')
    if behind:
        result['failures'].append(behind)
        result['passed'] = False
if args.launch_fps:
    result['launch_fps'] = args.launch_fps
if args.record:
    # A record that cannot be joined fails the case: a missing measurement is not a pass.
    try:
        result['timing'] = case_report(case, args.skip_first)
    except (ValueError, OSError) as error:
        result['failures'].append(f'timing: {error}')
        result.update(timing=dict(error=str(error)), passed=False)
if args.gpu_load and (case / 'gpu-load.log').exists():
    for line in reversed((case / 'gpu-load.log').read_text(errors='replace').splitlines()):
        line = line.strip()
        if line.startswith('{') and line.endswith('}'):
            try:
                result['gpu_load'] = json.loads(line)
                break
            except ValueError:
                pass
(case / 'result.json').write_text(json.dumps(result, indent=2))
print(json.dumps(result))
sys.exit(0 if result['passed'] else 1)
