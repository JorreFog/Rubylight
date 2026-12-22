#!/usr/bin/env python3
"""Runs a command beside a private host: with-host.py HOST_EXE WORK PORT [key=value ...] -- command...
In the command, {web} is the console's address. The account is e2e.py's fixture."""
import os, pathlib, signal, subprocess, sys
from e2e import profile, root, tail, wait_ready
split = sys.argv.index('--'); exe, work, port, *lines = sys.argv[1:split]
work = pathlib.Path(work).resolve(); port = int(port); profile(work / 'config', port, lines)
web, log = f'https://127.0.0.1:{port + 1}', work / 'host.log'
with log.open('w') as out:
    host = subprocess.Popen([os.path.abspath(exe), '--config-dir', str(work / 'config'), '--assets', str(root / 'rust/web/dist'), '--bind', '127.0.0.1', '--no-tray'], stdout=out, stderr=subprocess.STDOUT)
    try:
        wait_ready(host, web + '/api/csrf-token', log)
        code = subprocess.call([part.replace('{web}', web) for part in sys.argv[split + 1:]])
        if host.poll() is not None: code = 1; print('the host ended:\n' + tail(log))
    finally:
        host.send_signal(signal.SIGTERM); ended = host.wait(15)
sys.exit(code or ended not in (0, -signal.SIGTERM))
