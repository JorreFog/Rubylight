#!/usr/bin/env python3
"""Streams with the real Nightjar desktop client: pairs it by PIN, streams, and checks its own log and timing.

    session.sh DIR -- nightjar.py --host-exe PATH --nightjar PATH --work DIR [--mode 1280x720x60] [--codec h264] [--seconds 20]

Nightjar runs on its own X server and plays to its own sink, so the host does not see or hear it.
Its pictures are decoded and presented in software unless its log says otherwise.
"""
import argparse, csv, json, os, pathlib, signal, statistics, subprocess, sys, threading, time
import requests
from e2e import cpu, profile, tail, wait_ready


def approve(port, pin, stop, seen):
    """What the PC's owner does: sign in to the console and enter the PIN Nightjar shows."""
    web = f'https://127.0.0.1:{port + 1}'; s = requests.Session(); s.verify = False
    s.headers['X-CSRF-Token'] = s.get(web + '/api/csrf-token', timeout=10).json()['csrf_token']
    r = s.post(web + '/api/auth/login', json={'username': 'test', 'password': 'rust-smoke-only'}, timeout=10); r.raise_for_status()
    s.headers['X-CSRF-Token'] = r.json()['csrf_token']
    while not stop.wait(.2):
        for request in s.get(web + '/api/clients/pending', timeout=5).json()['requests']:
            r = s.post(web + '/api/pin', json={'pin': pin, 'name': 'nightjar-test', 'uniqueid': request['uniqueid']}, timeout=10)
            seen.append(('pin', r.status_code)); r.raise_for_status(); return


def summary(path):
    rows = list(csv.DictReader(path.open()))
    out = {'pictures': len(rows)}
    for name in rows[0] if rows else []:
        if name.endswith(('_ms', '_us')):
            values = sorted(float(r[name]) for r in rows if r[name] not in ('', None))
            if values: out[name] = [round(statistics.median(values), 2), round(values[int(len(values) * .95)], 2)]
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--host-exe', type=pathlib.Path, required=True); ap.add_argument('--nightjar', type=pathlib.Path, required=True)
    ap.add_argument('--work', type=pathlib.Path, required=True); ap.add_argument('--mode', default='1280x720x60')
    ap.add_argument('--codec', default='h264'); ap.add_argument('--seconds', type=int, default=20)
    ap.add_argument('--port', type=int, default=48523); ap.add_argument('--config', action='append', default=[])
    ap.add_argument('--bitrate', type=int, default=10000); ap.add_argument('--display', default=':97', help='`here` shows Nightjar on the X display of the caller, whose SOURCE_DISPLAY the host captures (bench-viewer.sh)')
    ap.add_argument('--setting', action='append', default=[], metavar='KEY=JSON', help='a setting of Nightjar, e.g. vsync=false')
    args = ap.parse_args()
    args.work.mkdir(parents=True, exist_ok=True); work = args.work.resolve()
    profile(work / 'config', args.port, args.config)
    w, h, fps = args.mode.split('x'); log, njlog = work / 'host.log', work / 'nightjar.log'
    timing = work / 'timing.csv'; timing.unlink(missing_ok=True)
    (work / 'nj').mkdir(exist_ok=True); (work / 'record').mkdir(exist_ok=True)
    procs = []; stop = threading.Event(); seen = []
    try:
        host = subprocess.Popen([args.host_exe.resolve(), '--config-dir', str(work / 'config'), '--assets', str(pathlib.Path(__file__).resolve().parents[2] / 'rust/web/dist'),
                                 '--bind', '127.0.0.1', '--no-tray'], stdout=log.open('w'), stderr=subprocess.STDOUT, env=dict(os.environ, WAYLAND_DISPLAY=os.environ.get('SOURCE_DISPLAY') or os.environ.get('WAYLAND_DISPLAY', ''), BUTTERPOLLO_TIMING_RECORD=str(work / 'record')))
        procs.append(host); wait_ready(host, f'https://127.0.0.1:{args.port + 1}/api/csrf-token', log)
        if args.display == 'here': args.display = os.environ['DISPLAY']
        else: procs.append(subprocess.Popen(['Xvfb', args.display, '-screen', '0', f'{w}x{h}x24', '-nolisten', 'tcp'], stderr=subprocess.DEVNULL)); time.sleep(1)
        env = dict(os.environ, DISPLAY=args.display, SDL_VIDEODRIVER='x11', PULSE_SINK='rl_client_sink', NIGHTJAR_CONFIG_DIR=str(work / 'nj'),
                   NIGHTJAR_AUTOSTREAM=f'127.0.0.1:{args.port}', NIGHTJAR_AUTOSTREAM_SECONDS=str(args.seconds), NIGHTJAR_AUTOSTREAM_START_SECONDS='40', NIGHTJAR_TIMING_CSV=str(timing))
        env.pop('WAYLAND_DISPLAY', None)
        # Nightjar fills every setting this file leaves out with its default.
        (work / 'nj/settings.json').write_text(json.dumps({'width': int(w), 'height': int(h), 'fps': int(fps), 'bitrate_kbps': args.bitrate, 'codec': {'h264': 'H264', 'hevc': 'Hevc', 'av1': 'Av1', 'pyrowave': 'PyroWave', 'auto': 'Auto'}[args.codec], **{k: json.loads(v) for k, v in (x.split('=', 1) for x in args.setting)}}))
        threading.Thread(target=approve, args=(args.port, '1234', stop, seen), daemon=True).start()
        used, started = cpu(host.pid), time.monotonic()
        client = subprocess.Popen([args.nightjar.resolve()], stdout=njlog.open('w'), stderr=subprocess.STDOUT, env=env); procs.append(client)
        try: code = client.wait(args.seconds + 60)
        except subprocess.TimeoutExpired: code = 'timeout'
        alive = host.poll() is None
        load = round((cpu(host.pid) - used) / (time.monotonic() - started) * 100) if alive else None
        result = dict(mode=args.mode, codec=args.codec, exit=code, host_alive=alive, host_cpu_percent=load, pairing=seen, timing=summary(timing) if timing.exists() else None)
        (work / 'nightjar.json').write_text(json.dumps(result, indent=2)); print(json.dumps(result))
        shown = (result['timing'] or {}).get('pictures', 0)
        ok = code == 0 and alive and shown >= int(fps) * args.seconds * .85
        print('PASS' if ok else 'FAIL', f'Nightjar showed {shown} pictures in {args.seconds} s')
        if not ok: print('--- nightjar\n' + tail(njlog) + '\n--- host\n' + tail(log))
        return 0 if ok else 1
    finally:
        stop.set()
        for p in reversed(procs):
            if p.poll() is None: p.send_signal(signal.SIGTERM)
        for p in procs:
            try: p.wait(10)
            except subprocess.TimeoutExpired: p.kill()


if __name__ == '__main__': sys.exit(main())
