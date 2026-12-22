#!/usr/bin/env python3
"""Clients that pause, vanish, come back and share: every way a stream ends and starts again.

    session.sh DIR -- clients.py --host-exe PATH --client MOONLIGHT_CLIENT --work DIR [--mode 640x360x30] [--config key=value]

`--client` is what build-moonlight-client.sh makes. Each step must show pictures again without a restart of the host.
"""
import argparse, csv, json, os, pathlib, signal, subprocess, sys, threading, time
import requests
from e2e import profile, status, tail, wait_ready
from gamestream import Client


class Device(Client):
    def __init__(self, work, name, port, exe):
        super().__init__(work / name, port); self.name, self.work, self.exe, self.turn = name, work / name, exe, 0

    def resume(self): return self._get('/resume', rikey=bytes(range(16)).hex(), rikeyid='123', surroundAudioInfo='196610', corever='1').findtext('sessionUrl0')

    def stream(self, url, mode, seconds, codec='h264'):
        """Starts the receiver; `shown` tells what it got."""
        self.turn += 1; self.csv = self.work / f'{self.turn}.csv'; self.log = self.work / f'{self.turn}.log'
        w, h, fps = mode.split('x')
        env = dict(os.environ, BUTTERPOLLO_TEST_TIMING_CSV=str(self.csv), BUTTERPOLLO_TEST_MIN_FPS='1')
        self.started = time.monotonic()
        return subprocess.Popen([self.exe, url, codec, w, h, fps, str(seconds), '5000', '2'], env=env, stdout=self.log.open('w'), stderr=subprocess.STDOUT)

    def result(self):
        text = self.log.read_text(errors='replace')
        line = next((l for l in text.splitlines() if l.startswith('RESULT ')), 'RESULT frames=0')
        return int(line.split('frames=')[1].split()[0])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--host-exe', type=pathlib.Path, required=True); ap.add_argument('--client', type=pathlib.Path, required=True)
    ap.add_argument('--work', type=pathlib.Path, required=True); ap.add_argument('--mode', default='640x360x30')
    ap.add_argument('--port', type=int, default=48523); ap.add_argument('--config', action='append', default=[])
    args = ap.parse_args(); args.work.mkdir(parents=True, exist_ok=True); work = args.work.resolve()
    profile(work / 'config', args.port, args.config); log = work / 'host.log'; web = f'https://127.0.0.1:{args.port + 1}'
    fps = int(args.mode.split('x')[2]); failed = []

    def check(name, ok, detail=''):
        print('PASS' if ok else 'FAIL', name, detail, flush=True)
        if not ok: failed.append(name)

    with log.open('w') as out:
        host = subprocess.Popen([args.host_exe.resolve(), '--config-dir', str(work / 'config'), '--assets', str(pathlib.Path(__file__).resolve().parents[2] / 'rust/web/dist'), '--bind', '127.0.0.1', '--no-tray'], stdout=out, stderr=subprocess.STDOUT)
    try:
        wait_ready(host, web + '/api/csrf-token', log)
        owner = requests.Session(); owner.verify = False
        owner.headers['X-CSRF-Token'] = owner.get(web + '/api/csrf-token', timeout=10).json()['csrf_token']
        r = owner.post(web + '/api/auth/login', json={'username': 'test', 'password': 'rust-smoke-only'}, timeout=30); r.raise_for_status()
        owner.headers['X-CSRF-Token'] = r.json()['csrf_token']

        def pair(name):
            device = Device(work, name, args.port, str(args.client.resolve()))
            def pin(pin):
                waiting = owner.get(web + '/api/clients/pending', timeout=5).json()['requests']
                if not waiting: return False
                r = owner.post(web + '/api/pin', json={'pin': pin, 'name': name, 'uniqueid': waiting[0]['uniqueid']}, timeout=10); r.raise_for_status(); return True
            device.pair(pin); return device
        clients = lambda: {c['name']: c for c in owner.get(web + '/api/clients/list', timeout=10).json()['clients']}
        def allow(name, **fields):
            owner.post(web + '/api/clients/update', json={'uuid': clients()[name]['uuid'], **fields}, timeout=10).raise_for_status()

        one = pair('one'); allow('one', perm=0x07ff1f1f)
        app = one.apps()['Desktop']; size = [int(x) for x in args.mode.split('x')]
        before = status(host.pid)

        run = one.stream(one.launch(app, *size), args.mode, 4); run.wait(60); first = one.result()
        check('first stream', first > fps, f'{first} pictures')
        check('pause keeps the app', one.info().findtext('currentgame') == app, one.info().findtext('state'))

        run = one.stream(one.resume(), args.mode, 4); run.wait(60); again = one.result()
        check('resume', again > fps, f'{again} pictures')

        run = one.stream(one.resume(), args.mode, 30); time.sleep(3); run.kill(); run.wait(); killed = time.monotonic()
        run = one.stream(one.resume(), args.mode, 4); answered = time.monotonic() - killed; run.wait(60); back = one.result()
        check('back at once after the client vanished', back > fps, f'{back} pictures, resumed after {answered * 1000:.0f} ms')

        run = one.stream(one.resume(), args.mode, 30); time.sleep(3); run.send_signal(signal.SIGSTOP); time.sleep(12); quiet = one.info().findtext('state')
        run.kill(); run.wait(); run = one.stream(one.resume(), args.mode, 4); run.wait(60); back = one.result()
        check('back after the network was gone', back > fps, f'{back} pictures, meanwhile {quiet}')

        two = pair('two'); allow('two', perm=0x07ff1f1f)
        running = one.stream(one.resume(), args.mode, 14); time.sleep(3)
        joined = two.stream(two.resume(), args.mode, 5); joined.wait(60)
        check('second device joins', two.result() > fps, f'{two.result()} pictures'); check('first one goes on', running.poll() is None)
        running.wait(60); check('first one kept its pictures', one.result() > 10 * fps, f'{one.result()} pictures in 14 s')

        one.cancel(); check('end session', one.info().findtext('currentgame') == '0', one.info().findtext('state'))
        run = one.stream(one.launch(app, *size), args.mode, 4); run.wait(60); check('launch after the end', one.result() > fps, f'{one.result()} pictures'); one.cancel()
        check('the host lives', host.poll() is None, f'{before} -> {status(host.pid)}')
    except Exception as error: check('no error', False, repr(error))
    finally:
        host.send_signal(signal.SIGTERM); code = host.wait(20); check('clean end', code in (0, -signal.SIGTERM), str(code))
    if failed: print('--- host\n' + tail(log)); sys.exit(1)


if __name__ == '__main__': main()
