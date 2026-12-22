#!/usr/bin/env python3
"""End-to-end streams on Linux: a private host in the session.sh desktop, driven by upstream's
rust/tests/interop.py (pairing, permissions, launch, a decoding client, cancel, unpair).

    session.sh DIR -- e2e.py --host-exe PATH --client PATH --work DIR [--codec h264] [--mode 1280x720x60] [--seconds 12]

Every case checks decoded pictures and the 440 Hz tone on the client's side, not just a connection.
The report says which encoder and capture backend the host used; nothing here is hardware-backed
unless they say so.
"""
import argparse, hashlib, json, os, pathlib, re, resource, signal, subprocess, sys, time
import requests, urllib3
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)
root = pathlib.Path(__file__).resolve().parents[2]
# requests lets these overrule a session's own setting for the host's self-made certificate.
for name in ('REQUESTS_CA_BUNDLE', 'CURL_CA_BUNDLE'): os.environ.pop(name, None)


def profile(path, port, lines):
    path.mkdir(parents=True, exist_ok=True)
    defaults = {'port': port, 'upnp': 'false', 'enable_discovery': 'false', 'system_tray': 'false', 'updates': 'off',
                'stream_audio': 'true', 'virtual_display_mode': 'disabled', 'dd_configuration_option': 'disabled',
                'frame_limiter_enable': 'false', 'minimum_fps_target': 0}
    for line in lines:
        key, value = line.split('=', 1); defaults[key.strip()] = value.strip()
    (path / 'sunshine.conf').write_text(''.join(f'{k} = {v}\n' for k, v in defaults.items()))
    (path / 'apps.json').write_text(json.dumps({'apps': [{'name': 'Desktop', 'cmd': '', 'virtual-display': False}]}))
    # interop.py's fixture account, in the format earlier hosts stored it.
    salt = os.urandom(8).hex()
    (path / 'sunshine_state.json').write_text(json.dumps({
        'username': 'test', 'salt': salt,
        'password': hashlib.sha256(('rust-smoke-only' + salt).encode()).digest()[::-1].hex().upper()}))


def wait_ready(host, url, log):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if host.poll() is not None:
            sys.exit(f'host exited {host.returncode} during start:\n' + tail(log))
        try:
            requests.get(url, verify=False, timeout=2); return
        except requests.RequestException:
            time.sleep(.1)
    sys.exit('host did not answer within 20 s:\n' + tail(log))


def tail(path, lines=40):
    return '\n'.join(path.read_text(errors='replace').splitlines()[-lines:])


def cpu(pid):
    fields = pathlib.Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK')


def status(pid):
    text = pathlib.Path(f'/proc/{pid}/status').read_text()
    return {k: int(re.search(rf'{k}:\s+(\d+)', text)[1]) for k in ('VmRSS', 'Threads')} | {'fds': len(os.listdir(f'/proc/{pid}/fd'))}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--host-exe', type=pathlib.Path, required=True); ap.add_argument('--client', type=pathlib.Path, required=True)
    ap.add_argument('--work', type=pathlib.Path, required=True); ap.add_argument('--codec', action='append')
    ap.add_argument('--mode', action='append'); ap.add_argument('--seconds', type=int, default=12)
    ap.add_argument('--port', type=int, default=48523); ap.add_argument('--bitrate', type=int, default=10000)
    ap.add_argument('--config', action='append', default=[]); ap.add_argument('--min-fps-share', type=float, default=.9)
    ap.add_argument('--no-tone', action='store_true'); ap.add_argument('--repeat', type=int, default=1)
    args = ap.parse_args()
    args.work.mkdir(parents=True, exist_ok=True); work = args.work.resolve()
    conf = work / 'config'; profile(conf, args.port, args.config)
    log = work / 'host.log'; timing = work / 'timing'; timing.mkdir(exist_ok=True)
    env = dict(os.environ, BUTTERPOLLO_TIMING_RECORD=str(timing))
    results = []; failed = 0
    with log.open('w') as out:
        host = subprocess.Popen([args.host_exe.resolve(), '--config-dir', str(conf), '--assets', str(root / 'rust/web/dist'), '--bind', '127.0.0.1', '--no-tray'], stdout=out, stderr=subprocess.STDOUT, env=env)
        try:
            wait_ready(host, f'https://127.0.0.1:{args.port + 1}/api/csrf-token', log)
            before = status(host.pid)
            for codec in args.codec or ['h264']:
                for mode in args.mode or ['1280x720x60']:
                    for turn in range(args.repeat):
                        w, h, fps = mode.split('x')
                        case = work / f'{codec}-{mode}-{turn}'; case.mkdir(exist_ok=True)
                        cenv = dict(env, BUTTERPOLLO_TEST_MATCH_DISPLAY='1', BUTTERPOLLO_TEST_PORT=str(args.port), BUTTERPOLLO_TEST_CLIENT_EXE=str(args.client.resolve()),
                                    BUTTERPOLLO_TEST_TIMING_CSV=str(case / 'frames.csv'), BUTTERPOLLO_TEST_MIN_FPS=str(round(int(fps) * args.min_fps_share)),
                                    BUTTERPOLLO_TEST_FIRST_FRAME=str(case / 'first.yuv'))
                        if not args.no_tone: cenv['BUTTERPOLLO_TEST_AUDIO_TONE'] = '1'
                        used, started = cpu(host.pid), time.monotonic()
                        run = subprocess.run([sys.executable, str(root / 'rust/tests/interop.py'), str(case), codec, w, h, fps, str(args.seconds), str(args.bitrate), '2'],
                                             env=cenv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=args.seconds + 90)
                        alive = host.poll() is None
                        load = round((cpu(host.pid) - used) / (time.monotonic() - started) * 100) if alive else None
                        (case / 'interop.log').write_text(run.stdout)
                        ok = run.returncode == 0 and alive; failed += not ok
                        print(f"{'PASS' if ok else 'FAIL'} {codec} {mode} #{turn} host CPU {load}% of one core", flush=True)
                        if not ok: print('\n'.join(run.stdout.splitlines()[-30:]) + '\n--- host\n' + tail(log), flush=True)
                        results.append(dict(codec=codec, mode=mode, turn=turn, passed=ok, host_cpu_percent=load))
                        if not alive: sys.exit(1)
            after = status(host.pid)
        finally:
            host.send_signal(signal.SIGTERM)
            try: code = host.wait(15)
            except subprocess.TimeoutExpired: host.kill(); code = 'killed after 15 s'
    print('resources', before, '->', after, 'exit', code)
    if code not in (0, -signal.SIGTERM): failed += 1; print('FAIL shutdown', code)
    (work / 'result.json').write_text(json.dumps(dict(cases=results, before=before, after=after, exit=code), indent=2))
    sys.exit(bool(failed))


if __name__ == '__main__': main()
