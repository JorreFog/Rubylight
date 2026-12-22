#!/usr/bin/env python3
"""Compares Moonlight-compatible hosts on one PC: same picture, client, codec, bitrate and rounds.

    session.sh DIR -- bench.py --work DIR --client moonlight-client --motion motion \\
        --host rubylight=/path/butterpollo --host "sunshine=/path/run-sunshine" [--mode 1280x720x60] [--rounds 3]

What is measured, all outside the host under test:
  age_ms        the age of the picture a viewer gets, from a stamp in its pixels to the decoded frame
  new_fps       different pictures per second that reached the decoder; repeats do not count
  gap_ms        time between new pictures (p99 shows stutter)
  start_ms      from the launch request to the first decoded picture of the desktop
  cpu_percent   CPU time of the host and its children, 100 is one core
  mbps          what the video stream really used, so nobody wins by overspending
  psnr_db       luma PSNR of a decoded picture against the picture that was drawn
Hosts alternate within every round, so a busy PC hurts them alike. Both use their software encoder
unless --encoder says otherwise: the numbers compare hosts, they do not predict GPU encoders.
"""
import argparse, csv, hashlib, json, math, os, pathlib, re, signal, statistics, subprocess, sys, time
import requests
from gamestream import Client

here = pathlib.Path(__file__).resolve().parent; root = here.parents[1]
USER, PASSWORD = 'test', 'rust-smoke-only'


def tail(path, lines=25): return '\n'.join(path.read_text(errors='replace').splitlines()[-lines:])


class Host:
    """A host process with a fresh profile. Subclasses say how to configure it and how to enter a PIN."""
    def __init__(self, name, command, work, port, encoder):
        self.name, self.command, self.port, self.encoder = name, command, port, encoder
        self.dir = work / name; self.dir.mkdir(parents=True, exist_ok=True); self.log = self.dir / 'host.log'
        self.web = requests.Session(); self.web.verify = False; self.web.trust_env = False; self.url = f'https://127.0.0.1:{port + 1}'

    def start(self):
        begun = time.monotonic()
        self.process = subprocess.Popen(self.arguments(), stdout=self.log.open('w'), stderr=subprocess.STDOUT, cwd=self.dir, start_new_session=True)
        # The scheduler shares the CPU out between sessions; every host gets this script's share.
        try: pathlib.Path(f'/proc/{self.process.pid}/autogroup').write_text(re.search(r'nice (-?\d+)', pathlib.Path('/proc/self/autogroup').read_text())[1])
        except (OSError, TypeError): pass
        plain = requests.Session(); plain.trust_env = False
        while True:
            if self.process.poll() is not None: raise RuntimeError(f'{self.name} exited {self.process.returncode}\n{tail(self.log)}')
            try:
                if plain.get(f'http://127.0.0.1:{self.port}/serverinfo', timeout=1).ok: break
            except requests.RequestException: pass
            if time.monotonic() - begun > 40: raise RuntimeError(f'{self.name} is not ready\n{tail(self.log)}')
            time.sleep(.02)
        self.ready_ms = (time.monotonic() - begun) * 1000

    def pair(self):
        self.client = Client(self.dir / 'client', self.port); self.client.pair(self.enter_pin); self.paired()
        apps = self.client.apps(); self.app = apps['Desktop']

    def paired(self): pass

    def tree(self):
        parents = {}
        for p in pathlib.Path('/proc').iterdir():
            if p.name.isdigit():
                try: parents[int(p.name)] = int((p / 'stat').read_text().rsplit(')', 1)[1].split()[1])
                except (OSError, IndexError): pass
        out = {self.process.pid}
        while more := {p for p, parent in parents.items() if parent in out and p not in out}: out |= more
        return out

    def cpu(self):
        total = 0
        for pid in self.tree():
            try: f = pathlib.Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
            except OSError: continue
            total += sum(map(int, f[11:15]))
        return total / os.sysconf('SC_CLK_TCK')

    def rss_mb(self):
        total = 0
        for pid in self.tree():
            try: total += int(re.search(r'VmRSS:\s+(\d+)', pathlib.Path(f'/proc/{pid}/status').read_text())[1])
            except (OSError, TypeError): pass
        return round(total / 1024)

    def stop(self):
        if self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGTERM)
            try: self.process.wait(10)
            except subprocess.TimeoutExpired: os.killpg(self.process.pid, signal.SIGKILL); self.process.wait()


class Rubylight(Host):
    def arguments(self):
        from e2e import profile
        profile(self.dir / 'config', self.port, [f'encoder = {self.encoder}', *self.extra])
        return [self.command, '--config-dir', str(self.dir / 'config'), '--assets', str(root / 'rust/web/dist'), '--bind', '127.0.0.1', '--no-tray']

    def sign_in(self):
        self.web.headers['X-CSRF-Token'] = self.web.get(self.url + '/api/csrf-token', timeout=10).json()['csrf_token']
        r = self.web.post(self.url + '/api/auth/login', json={'username': USER, 'password': PASSWORD}, timeout=10); r.raise_for_status()
        self.web.headers['X-CSRF-Token'] = r.json()['csrf_token']

    def enter_pin(self, pin):
        if 'X-CSRF-Token' not in self.web.headers: self.sign_in()
        waiting = self.web.get(self.url + '/api/clients/pending', timeout=5).json()['requests']
        if not waiting: return False
        self.web.post(self.url + '/api/pin', json={'pin': pin, 'name': 'bench', 'uniqueid': waiting[0]['uniqueid']}, timeout=10).raise_for_status(); return True


class Sunshine(Host):
    def arguments(self):
        lines = {'port': self.port, 'encoder': self.encoder, 'capture': 'wlr', 'upnp': 'disabled', 'min_log_level': 'info', 'origin_web_ui_allowed': 'pc',
                 'file_state': self.dir / 'state.json', 'credentials_file': self.dir / 'state.json', 'file_apps': self.dir / 'apps.json', 'log_path': self.dir / 'sunshine.log',
                 'pkey': self.dir / 'key.pem', 'cert': self.dir / 'cert.pem'}
        for line in self.extra: k, v = line.split('=', 1); lines[k.strip()] = v.strip()
        conf = self.dir / 'sunshine.conf'; conf.write_text(''.join(f'{k} = {v}\n' for k, v in lines.items()))
        (self.dir / 'apps.json').write_text(json.dumps({'env': {}, 'apps': [{'name': 'Desktop'}]}))
        subprocess.run([*self.command.split(), str(conf), '--creds', USER, PASSWORD], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
        return [*self.command.split(), str(conf)]

    def enter_pin(self, pin):
        self.web.auth = (USER, PASSWORD)
        token = self.web.get(self.url + '/api/csrf-token', timeout=5)
        if token.ok: self.web.headers['X-CSRF-Token'] = token.json().get('csrf_token', '')
        waiting = self.web.get(self.url + '/api/pin', timeout=5).json().get('pairings') or []
        if not waiting: return False
        r = self.web.post(self.url + '/api/pin', json={'pin': pin, 'name': 'bench', 'pairing_id': waiting[0]['id']}, timeout=10)
        return r.ok and str(r.json().get('status')).lower() == 'true'


KINDS = {'rubylight': Rubylight, 'sunshine': Sunshine}


def quantile(values, q):
    values = sorted(values); return round(values[min(len(values) - 1, int(len(values) * q))], 2) if values else None


def drawn(width, height, sequence):
    """Rows of luma of the picture motion.c drew as `sequence`, below its stamp strip (BT.709 limited)."""
    import numpy as np
    x = (np.arange(width) + ((sequence - 1) * 8) % width) % width; y = np.arange(128, height)[:, None]
    edge = ((x // 48) ^ (y // 48)) & 1
    grain = (((x * 2654435761) & 0xffffffff) ^ ((y * 40503) & 0xffffffff)) >> 28
    r, g, b = 40 + x * 150 // width + grain, 40 + y * 150 // height + grain, np.where(edge, 170, 60) + grain
    return r, g, b


def psnr(dump, sequence, noise):
    import numpy as np
    with open(dump, 'rb') as f:
        _, w, h, name, depth, full, matrix, _ = f.readline().split(); w, h, depth = int(w), int(h), int(depth)
        luma = np.frombuffer(f.read(w * h * (2 if depth > 8 else 1)), dtype='<u2' if depth > 8 else 'u1').reshape(h, w) / 2 ** (depth - 8)
    r, g, b = drawn(w, h, sequence)
    kr, kb = (.2126, .0722) if int(matrix) == 1 else (.299, .114)
    y = kr * r + (1 - kr - kb) * g + kb * b
    if int(full) != 2: y = 16 + y * 219 / 255
    return round(10 * math.log10(255 ** 2 / max(1e-9, float(((luma[128:h - noise] - y[:h - 128 - noise]) ** 2).mean()))), 2)


def measure(host, args, w, h, fps, case):
    case.mkdir(parents=True, exist_ok=True); frames = case / 'frames.csv'
    # Read back from the middle of the run; the picture's own number is in the CSV row of that frame.
    dump_at = max(30, fps * args.seconds // 2)
    env = dict(os.environ, BUTTERPOLLO_TEST_HOST='127.0.0.1', BUTTERPOLLO_TEST_PORT=str(host.port), BUTTERPOLLO_TEST_TIMING_CSV=str(frames),
               BUTTERPOLLO_TEST_FRAME_DUMP=str(case / 'picture.raw'), BUTTERPOLLO_TEST_FRAME_DUMP_AT=str(dump_at), BUTTERPOLLO_TEST_AUDIO_TONE='1')
    begun = time.monotonic(); url = host.client.launch(host.app, w, h, fps)
    launched = time.monotonic()
    process = subprocess.Popen([args.client, url, args.codec, str(w), str(h), str(fps), str(args.seconds), str(args.bitrate), '2'], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    time.sleep(2); used, since = host.cpu(), time.monotonic(); time.sleep(max(1, args.seconds - 3)); cpu = (host.cpu() - used) / (time.monotonic() - since) * 100
    rss = host.rss_mb()
    out = process.communicate(timeout=60)[0]; (case / 'client.log').write_text(out)
    host.client.cancel()
    rows = list(csv.DictReader(frames.open()))
    first = re.search(r'FIRST_MOTION decoded_ms=([\d.]+)', out); tone = re.search(r'AUDIO_TONE .*continuous=(\d)', out)
    if not rows or not first: return dict(host=host.name, error='no picture', log=out[-1500:])
    # The first two seconds are the encoder's and the client's start; start_ms covers them.
    base = float(rows[0]['arrival_ms']); steady = [r for r in rows if float(r['arrival_ms']) - base > 2000]
    new, seen = [], set()
    for r in steady:
        if r['render_frame'] != '0' and r['render_frame'] not in seen: seen.add(r['render_frame']); new.append(r)
    at = [float(r['arrival_ms']) for r in new]; gaps = [b - a for a, b in zip(at, at[1:])]; ages = [float(r['picture_age_ms']) for r in new]
    span = (float(steady[-1]['arrival_ms']) - float(steady[0]['arrival_ms'])) / 1000
    result = dict(host=host.name, age_p50=quantile(ages, .5), age_p95=quantile(ages, .95), age_p99=quantile(ages, .99), new_fps=round(len(new) / span, 2),
                  gap_p50=quantile(gaps, .5), gap_p99=quantile(gaps, .99), start_ms=round(float(first[1]) - begun * 1000, 1), launch_ms=round((launched - begun) * 1000, 1),
                  cpu_percent=round(cpu, 1), rss_mb=rss, mbps=round(sum(int(r['bytes']) for r in steady) * 8 / span / 1e6, 2),
                  host_reported_ms=quantile([float(r['host_ms']) for r in steady], .5), tone_continuous=tone and tone[1] == '1', client_exit=process.returncode)
    if (case / 'picture.raw').exists() and len(rows) >= dump_at:
        number = int(rows[dump_at - 1]['render_frame'])
        if number: result['psnr_db'] = psnr(case / 'picture.raw', number, args.noise * h // 100)
        (case / 'picture.raw').unlink()
    return result


BETTER = dict(age_p50=-1, age_p95=-1, age_p99=-1, new_fps=1, gap_p99=-1, start_ms=-1, cpu_percent=-1, rss_mb=-1, mbps=0, psnr_db=1)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--work', type=pathlib.Path, required=True); ap.add_argument('--client', required=True); ap.add_argument('--motion', required=True)
    ap.add_argument('--host', action='append', required=True, metavar='KIND=COMMAND', help='KIND-anything=COMMAND measures one host with several settings'); ap.add_argument('--config', action='append', default=[], metavar='KIND:KEY=VALUE')
    ap.add_argument('--mode', default='1280x720x60'); ap.add_argument('--codec', default='h264'); ap.add_argument('--encoder', default='software')
    ap.add_argument('--bitrate', type=int, default=10000); ap.add_argument('--seconds', type=int, default=12); ap.add_argument('--rounds', type=int, default=3)
    ap.add_argument('--noise', type=int, default=15, help='share of the picture, in percent, that is new noise every frame')
    ap.add_argument('--source-fps', type=float, default=0); ap.add_argument('--port', type=int, default=48600)
    args = ap.parse_args(); work = args.work.resolve(); work.mkdir(parents=True, exist_ok=True)
    w, h, fps = map(int, args.mode.split('x')); hosts, results = [], []
    motion = subprocess.Popen([args.motion, '--noise', str(args.noise * h // 100), *(['--fps', str(args.source_fps)] if args.source_fps else [])], stdout=subprocess.DEVNULL)
    tone = subprocess.Popen('exec gst-launch-1.0 -q audiotestsrc wave=sine freq=440 volume=0.4 ! audio/x-raw,rate=48000,channels=2 ! pulsesink buffer-time=400000', shell=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for i, spec in enumerate(args.host):
            kind, command = spec.split('=', 1); host = KINDS[kind.split('-')[0]](kind, command, work, args.port + i * 100, args.encoder)
            host.extra = [c.split(':', 1)[1] for c in args.config if c.split(':', 1)[0] in (kind, kind.split('-')[0])]; hosts.append(host); host.start(); host.pair()
        time.sleep(1); idle = {}
        for host in hosts: used = host.cpu(); time.sleep(3); idle[host.name] = round((host.cpu() - used) / 3 * 100, 1)
        for round_ in range(args.rounds):
            for host in hosts if round_ % 2 == 0 else reversed(hosts):
                r = measure(host, args, w, h, fps, work / f'{host.name}-{round_}'); r['round'] = round_; r['load'] = os.getloadavg()[0]; results.append(r); print(json.dumps(r), flush=True); time.sleep(1)
    finally:
        for host in hosts:
            if hasattr(host, 'process'): host.stop()
        for p in (motion, tone): p.terminate(); p.wait()
    table = {}
    for host in hosts:
        good = [r for r in results if r['host'] == host.name and 'error' not in r]
        table[host.name] = {k: round(statistics.median(v), 2) for k in BETTER if (v := [r[k] for r in good if r.get(k) is not None])} | dict(runs=len(good), idle_cpu=idle.get(host.name), ready_ms=round(host.ready_ms), tone_ok=sum(bool(r['tone_continuous']) for r in good))
    names = list(table); print('\n| median of runs | ' + ' | '.join(names) + ' |\n| --- |' + ' ---: |' * len(names))
    for key in [*BETTER, 'idle_cpu', 'ready_ms', 'tone_ok', 'runs']: print(f'| {key} | ' + ' | '.join(str(table[n].get(key, '-')) for n in names) + ' |')
    (work / 'bench.json').write_text(json.dumps(dict(arguments={k: str(v) for k, v in vars(args).items()}, results=results, medians=table), indent=2))
    if any('error' in r for r in results): sys.exit(1)


if __name__ == '__main__': main()
