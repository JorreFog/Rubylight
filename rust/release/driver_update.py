"""Proves the update from the published 8.0.1 with its drivers, on a GitHub runner.

usage: driver_update.py update --candidate DIR --old rubylight-setup-8.0.1.exe [--signed]
       driver_update.py fresh --candidate DIR [--signed]
       driver_update.py needed

It installs drivers, certificates and an account, so it refuses to run anywhere but on a
GitHub-hosted runner, which is thrown away afterwards. `--candidate` holds what the windows job
of rust-windows.yml uploads: butterpollo-setup-<version>.exe, butterpollo-rust-release.zip and
installed_driver_probe.exe. Those drivers are unsigned; setup signs them on the PC, as it does for
every unsigned build. With `--signed` it holds a release's setup and zip instead: their signatures
must be valid, the drivers must keep the publisher 8.0.1's have, and nothing is signed on the PC.

update: installs 8.0.1 quietly, saves settings, a pairing and a gamepad choice, then runs the
    candidate's setup as the host does for an update from the console (as SYSTEM, `--quiet
    --update --install-dir`). Reads input back through the drivers, ends the gamepad driver's
    process while its devices are in use, removes both devices for `--repair-drivers`, repairs and
    uninstalls, keeping the settings.
fresh: runs the portable package as a standard user and as an administrator, installs the
    candidate on a PC that never had Rubylight, and uninstalls it with everything it brought.
needed: whether a push has to run this (see WATCHED), for the workflow.

What a runner cannot show, and this never claims:
- A graphics card. There is none, so one registry entry stands in for setup's check and nothing
  is captured or encoded. No stream runs.
- A monitor. The display driver must install, start and answer; a display it creates, HDR and
  refresh rates need a real PC.
- Windows 10 and 11 themselves. The runner is Windows Server 2025, the same build as Windows 11
  24H2, without Smart App Control.
- Setup's windows: every run is quiet, so what a person sees and answers is not covered.

INSTALLED_CHECKS run each time an installation should be whole: after installing, updating and
repairing. A further check of an installed Rubylight is one more function there.
"""
import argparse, contextlib, ctypes, hashlib, json, os, pathlib, queue, re, secrets, shutil, subprocess, sys, tempfile
import threading, time, traceback, urllib.request, zipfile
from datetime import datetime, timedelta, timezone

OLD_VERSION = '8.0.1'
OLD_SHA256 = '09c4ceee9674f5e9b90dae6b750123176e6fbe7849374fdaa0d28323205e8ae2'
PROFILE = pathlib.Path(os.environ.get('ProgramData', r'C:\ProgramData')) / 'Butterpollo' / 'config'
INSTALL = pathlib.Path(os.environ.get('ProgramFiles', r'C:\Program Files')) / 'Rubylight'
SERVICE = 'ApolloService'
HTTP, HTTPS, WEB = 47989, 47984, 47990
DEVICES = {'gamepad': r'Root\RubylightVirtualGamepad', 'display': r'Root\RubylightVDisplay'}
INFS = {'gamepad': r'drivers\rubylight-gamepad\rubylight_vgamepad.inf',
        'display': r'drivers\rubylight-display\rubylight_vdisplay.inf'}
# Saved through the console before the update. vhf_xbox is a choice, not the default.
SETTINGS = {'gamepad': 'vhf_xbox', 'fec_percentage': '33', 'mouse_mode': 'virtual_mouse', 'updates': 'off'}
# Log lines that only say what a runner lacks. Anything else fails the check.
EXPECTED_HOST_LOG = (
    r'no graphics adapter yet',
)
EXPECTED_SETUP_LOG = (
    # taskkill's own answer about a program that does not run.
    r'^ERROR: The process "[^"]+" not found\.$',
)
# A push runs this when one of these changed since the last push that passed it.
WATCHED = (
    'rust/setup/', 'rust/service/', 'rust/service.ps1', 'rust/drivers/', 'rust/windows/io/src/input.rs',
    'rust/windows/io/src/input/', 'rust/windows/pnp/', 'rust/host/stream/src/updater.rs',
    # Compiled into setup by #[path].
    'rust/core/session/src/acl.rs', 'rust/core/session/src/host_service.rs', 'rust/core/session/src/version.rs',
    'rust/core/src/update_files.rs', 'rust/core/media-policy/src/encoder_gpu.rs',
    'rust/windows/io/src/net_adapter.rs', 'rust/windows/io/src/wmi.rs',
    'rust/build.ps1', 'rust/release/package.ps1',
    'rust/probes/src/installed_driver_probe.rs', 'rust/release/driver_update.py',
    '.github/workflows/driver-update.yml',
)


# Reading versions, logs and changes. No Windows needed; test_driver_update.py covers these.

def version(text):
    """A dotted version as numbers, for comparing."""
    return tuple(int(part) for part in text.split('.'))


def inf_version(data):
    """The version in an INF's DriverVer line, whatever encoding stampinf left it in."""
    text = data.decode('utf-16' if data[:2] in (b'\xff\xfe', b'\xfe\xff') else 'utf-8-sig', errors='replace')
    return re.search(r'(?im)^\s*DriverVer\s*=\s*[\d/]+\s*,\s*([\d.]+)', text).group(1)


def locked_version(text):
    """The version the host was built as, from the package's Cargo.lock."""
    return re.search(r'(?m)^name = "butterpollo"\r?\nversion = "([^"]+)"', text).group(1)


def driver_publishers(text):
    """Who signed each installed Rubylight driver package, from `pnputil /enum-drivers`."""
    found = {}
    for block in re.split(r'\n\s*\n', text):
        name = re.search(r'Original Name:\s*rubylight_v(gamepad|display)\.inf', block)
        if name:
            found.setdefault(name[1], set()).add(re.search(r'Signer Name:[ \t]*(.*)', block)[1].strip())
    return found


def setup_problems(text, expected=EXPECTED_SETUP_LOG):
    """Setup's own warnings, errors and notes, less the expected ones."""
    lines = re.findall(r'(?im)^\[\s*[\d.]+\] ((?:warning|error|note)\b.*)$', text)
    return [line for line in lines if not any(re.search(known, line) for known in expected)]


def restart_reasons(text):
    return [line.strip() for line in text.splitlines() if re.search(r'restart|3010|reboot', line, re.I)]


def shape(message):
    """A log message without what differs from run to run."""
    return re.sub(r'\d+', '#', re.sub(r'\b[0-9a-f]{8,}\b|\{[0-9a-fA-F-]{36}\}', '#', message)).strip()


def host_problems(text, since='', known=(), levels=('WARN', 'ERROR'), expected=EXPECTED_HOST_LOG):
    """The host's warnings and errors from `since` on (an ISO time), less the expected ones and those in `known`,
    which an earlier version already logged on this PC."""
    known = {shape(message) for message in known}
    found = []
    for line in text.splitlines():
        match = re.match(r'(\d{4}-\d\d-\d\dT[\d:.]+)Z\s+([A-Z]+)\s+(.*)$', line)
        if not match or match[2] not in levels or match[1] < since:
            continue
        message = match[3]
        if shape(message) in known or any(re.search(pattern, message) for pattern in expected):
            continue
        found.append(f'{match[2]} {message}')
    return found


def leftovers(before, after):
    """What a PC has after uninstalling that it did not have before installing."""
    return [f'{kind}: {item}' for kind in after for item in sorted(set(after[kind]) - set(before.get(kind, ())))]


def watched(paths):
    return [path for path in paths if path.startswith(WATCHED)]


def tested(jobs):
    """Whether a run's jobs include this test, passed: every leg of it."""
    legs = [job for job in jobs if re.search(r'\bdriver-update / (update|fresh)\b', job['name'])]
    return len(legs) == 2 and all(job['conclusion'] == 'success' for job in legs)


# The report.

class Stop(Exception):
    """What follows needs what just failed."""


class Report:
    def __init__(self, folder):
        self.folder, self.rows = folder, []
        folder.mkdir(parents=True, exist_ok=True)

    def check(self, name, passed, detail=''):
        detail = '; '.join(map(str, detail)) if isinstance(detail, (list, tuple, set)) else str(detail)
        self.rows.append((name, bool(passed), detail))
        print(f"{'PASS' if passed else 'FAIL'} {name}{f': {detail}' if detail else ''}", flush=True)
        return bool(passed)

    @contextlib.contextmanager
    def step(self, name, needed=False):
        """Everything in it is one part of the run: an error there is one failed check, and the rest goes on
        unless the step is `needed`; a warning in a log never stops the run."""
        failures = lambda: sum(not passed and not name.endswith('log is clean') for name, passed, _ in self.rows)
        started, failed = time.monotonic(), failures()
        print(f'::group::{name}', flush=True)
        try:
            yield
        except Stop:
            raise
        except Exception as error:
            traceback.print_exc()
            self.check(name, False, f'{type(error).__name__}: {error}'[:1500])
        finally:
            print(f'::endgroup::\n{name}: {time.monotonic() - started:.0f} s', flush=True)
        if needed and failures() > failed:
            raise Stop(name)

    def finish(self):
        failed = [row for row in self.rows if not row[1]]
        cell = lambda text: text.replace('|', '\\|').replace('\n', ' ')
        table = ['| | Check | |', '|---|---|---|'] + [
            f"| {'✅' if passed else '❌'} | {cell(name)} | {cell(detail)} |" for name, passed, detail in self.rows]
        (self.folder / 'result.md').write_text('\n'.join(table) + '\n', encoding='utf-8')
        if summary := os.environ.get('GITHUB_STEP_SUMMARY'):
            with open(summary, 'a', encoding='utf-8') as out:
                out.write('\n'.join(table) + '\n')
        for name, _, detail in failed:
            print(f'::error::{name}: {detail}'.replace('\n', ' '), flush=True)
        return 1 if failed or not self.rows else 0


# Windows.

def run(command, timeout=300, ok=(0,), **options):
    # Files, not pipes: a program left running, such as the host, keeps a pipe open and the caller waiting.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        done = subprocess.run(command, timeout=timeout, stdout=out, stderr=err, stdin=subprocess.DEVNULL, **options)
        for name, file in (('stdout', out), ('stderr', err)):
            file.seek(0)
            setattr(done, name, file.read().decode('utf-8', 'replace').replace('\r\n', '\n'))
    if ok is not None and done.returncode not in ok:
        raise RuntimeError(f'{command} ended with {done.returncode}: {(done.stderr or done.stdout).strip()[-800:]}')
    return done


def powershell(script, timeout=180, **options):
    """Windows PowerShell, which setup's driver scripts use too."""
    head = "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; " \
           '[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); '
    return run(['powershell.exe', '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
                '-Command', head + script], timeout, **options).stdout


def as_system(command, timeout=600):
    """Runs a command as SYSTEM, as the service's children do, and returns its exit code."""
    folder = pathlib.Path(tempfile.mkdtemp(prefix='rubylight-system-', dir=r'C:\Windows\Temp'))
    code, script, task = folder / 'code.txt', folder / 'run.cmd', f'rubylight-test-{secrets.token_hex(4)}'
    # start /wait also waits for a program without a console, such as setup, and passes its exit code on.
    # Every word is quoted: list2cmdline leaves an & bare, where cmd starts a new command.
    line = ' '.join(f'"{word}"' for word in map(str, command))
    script.write_text(f'@echo off\r\nstart "" /b /wait {line}\r\n'
                      # The redirection comes first: "echo 0> file" would redirect handle 0 and write nothing.
                      f'> "{code}.tmp" echo %errorlevel%\r\nmove /y "{code}.tmp" "{code}" >nul\r\n', encoding='ascii')
    run(['schtasks', '/create', '/f', '/tn', task, '/ru', 'SYSTEM', '/rl', 'HIGHEST', '/sc', 'once', '/st', '00:00',
         '/tr', f'cmd.exe /d /c "{script}"'])
    try:
        run(['schtasks', '/run', '/tn', task])
        deadline = time.monotonic() + timeout
        while not code.is_file():
            if time.monotonic() > deadline:
                raise TimeoutError(f'{command} did not end in {timeout} s')
            time.sleep(.5)
        return int(code.read_text().strip())
    finally:
        run(['schtasks', '/delete', '/f', '/tn', task], ok=None)
        shutil.rmtree(folder, ignore_errors=True)


class StandardUser:
    """A new account that is only in the Users group."""
    NAME = 'rubylight-test'

    def __init__(self):
        # By environment, so that no command line shows it.
        self.environment = {**os.environ, 'TEST_PASSWORD': secrets.token_urlsafe(18) + 'aA1!'}
        powershell(rf'''
            $password = ConvertTo-SecureString $env:TEST_PASSWORD -AsPlainText -Force
            New-LocalUser {self.NAME} -Password $password | Out-Null
            Add-LocalGroupMember -SID S-1-5-32-545 -Member {self.NAME}''', env=self.environment)

    def start(self, program, arguments, folder):
        """Starts a program as this account on the runner's desktop and returns its process ID."""
        return int(powershell(rf'''
            $password = ConvertTo-SecureString $env:TEST_PASSWORD -AsPlainText -Force
            (Start-Process '{program}' '{arguments}' -WorkingDirectory '{folder}' -LoadUserProfile -PassThru `
                -Credential ([pscredential]::new('{self.NAME}', $password))).Id''', env=self.environment))


def devices():
    """Rubylight's driver devices: {'gamepad': {instance, status, problem, version}, ...}."""
    found = json.loads(powershell(r'''
        $all = @(Get-PnpDevice -PresentOnly | Where-Object { $_.HardwareID -like 'Root\Rubylight*' } | ForEach-Object {
            $version = $_ | Get-PnpDeviceProperty -KeyName DEVPKEY_Device_DriverVersion
            [pscustomobject]@{ hardware = [string]@($_.HardwareID)[0]; instance = $_.InstanceId
                status = [string]$_.Status; problem = [string]$_.Problem; version = [string]$version.Data } })
        ConvertTo-Json -Compress -InputObject $all'''))
    names = {hardware.lower(): name for name, hardware in DEVICES.items()}
    result = {}
    for device in found:
        name = names.get(device['hardware'].lower(), device['hardware'])
        if name in result:
            raise RuntimeError(f'two {name} devices: {found}')
        result[name] = device
    return result


def driver_signers(folder, label):
    """Keeps who signed the drivers in use, and what setup's driver scripts recorded about it."""
    text = powershell(r'''
        foreach ($name in 'VirtualGamepad', 'VirtualDisplay') {
            "== $name"
            Get-ItemProperty "HKLM:\SOFTWARE\Rubylight\$name" -ErrorAction SilentlyContinue |
                Format-List Installed, LocalSigner, PublisherAdded, Problem | Out-String }
        Get-ChildItem Cert:\LocalMachine\TrustedPublisher, Cert:\LocalMachine\Root |
            Where-Object { $_.Subject -match 'Rubylight|Kara' } | Format-List PSParentPath, Subject, Issuer, Thumbprint | Out-String''')
    # pnputil, not Win32_PnPSignedDriver, which still names the old version after an update.
    text += '\n\n'.join(block for block in run(['pnputil', '/enum-drivers']).stdout.split('\n\n') if 'rubylight_' in block)
    (folder / f'signers-{label}.txt').write_text(text, encoding='utf-8')
    print(re.sub(r'\n\s*\n+', '\n', text), flush=True)


def publishers():
    return driver_publishers(run(['pnputil', '/enum-drivers']).stdout)


def signature_problems(files):
    """The files Windows finds no valid signature on."""
    listed = ', '.join(f"'{path}'" for path in files)
    found = json.loads(powershell(f'''
        ConvertTo-Json -Compress -InputObject @(foreach ($file in {listed}) {{
            $signature = Get-AuthenticodeSignature -LiteralPath $file
            "$(Split-Path -Leaf $file): $($signature.Status) $($signature.SignerCertificate.Subject)" }})'''))
    print('\n'.join(found), flush=True)
    return [line for line in found if ': Valid ' not in line]


def tree(folder):
    """The files under a folder, with their SHA-256."""
    return {str(path.relative_to(folder)): sha256(path) for path in folder.rglob('*') if path.is_file()}


def differences(before, after):
    return sorted(name for name in before.keys() | after.keys() if before.get(name) != after.get(name))


def host_version(port=HTTP):
    """The version of the host that answers, None if none does."""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(f'http://127.0.0.1:{port}/serverinfo', timeout=5) as answer:
            match = re.search(r'<RustHostVersion>([^<]+)<', answer.read().decode('utf-8', 'replace'))
            return match and match[1].strip()
    except OSError:
        return None


def wait_until(what, test, timeout=60, every=.5):
    deadline = time.monotonic() + timeout
    while not (result := test()):
        if time.monotonic() > deadline:
            raise TimeoutError(f'{what}: not within {timeout} s')
        time.sleep(every)
    return result


def service():
    return powershell(f"[string](Get-Service {SERVICE} -ErrorAction SilentlyContinue).Status").strip()


def sha256(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def host_log(profile=PROFILE):
    logs = sorted((profile / 'logs').glob('butterpollo.log*'), key=lambda path: path.stat().st_mtime)
    return '\n'.join(path.read_text(encoding='utf-8', errors='replace') for path in logs)


def utc():
    return datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.%f')


def snapshot():
    """Everything an installation can leave on a PC, by kind."""
    return json.loads(powershell(r'''
        $keys = 'HKLM:\SOFTWARE', 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'
        $layers = 'HKLM:\SOFTWARE\Khronos\Vulkan\ImplicitLayers', 'HKLM:\SOFTWARE\WOW6432Node\Khronos\Vulkan\ImplicitLayers'
        $menu = "$env:ProgramData\Microsoft\Windows\Start Menu"
        ConvertTo-Json -Compress -Depth 3 -InputObject ([pscustomobject]@{
            services = @(Get-Service | ForEach-Object Name | Where-Object { $_ -notmatch '_[0-9a-f]{4,}$' })
            devices = @(Get-PnpDevice -PresentOnly | Where-Object InstanceId -like 'ROOT\*' | ForEach-Object { "$($_.InstanceId) $($_.FriendlyName)" })
            packages = @(Get-ChildItem "$env:SystemRoot\INF\oem*.inf" | ForEach-Object {
                "$($_.Name) $((Select-String -LiteralPath $_.FullName -Pattern '^\s*CatalogFile\S*\s*=.*' | Select-Object -First 1).Line)" })
            certificates = @(foreach ($store in 'Root', 'TrustedPublisher', 'My') {
                Get-ChildItem "Cert:\LocalMachine\$store" | ForEach-Object { "$store $($_.Subject) $($_.Thumbprint)" } })
            firewall = @((New-Object -ComObject HNetCfg.FwPolicy2).Rules | ForEach-Object Name)
            tasks = @(Get-ScheduledTask | ForEach-Object { $_.TaskPath + $_.TaskName })
            registry = @(Get-ChildItem $keys | ForEach-Object Name) + @(foreach ($key in $layers) {
                if (Test-Path $key) { (Get-Item $key).Property | ForEach-Object { "$key $_" } } })
            files = @(Get-ChildItem $env:ProgramFiles, $env:ProgramData -Force | ForEach-Object FullName) +
                @(Get-ChildItem $menu -Recurse -File | ForEach-Object FullName)
        })'''))


# The console and a paired device.

class Console:
    """Signed in to the web console, as protocol.py does."""
    def __init__(self, user, password, create=False):
        import requests, urllib3
        urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)
        self.session = requests.Session()
        self.session.verify, self.session.trust_env = False, False
        self.session.headers['X-CSRF-Token'] = self.get('/api/csrf-token')['csrf_token']
        if create:
            self.post('/api/password', {'newUsername': user, 'newPassword': password, 'confirmNewPassword': password})
        login = self.post('/api/auth/login', {'username': user, 'password': password})
        self.session.headers['X-CSRF-Token'] = login['csrf_token']

    def answer(self, response):
        response.raise_for_status()
        return response.json()

    def get(self, path):
        return self.answer(self.session.get(f'https://127.0.0.1:{WEB}{path}', timeout=20))

    def post(self, path, data):
        return self.answer(self.session.post(f'https://127.0.0.1:{WEB}{path}', json=data, timeout=20))

    def devices(self):
        return {client['uuid']: client for client in self.get('/api/clients/list')['clients']}


class Device:
    """A Moonlight client with a certificate of its own."""
    UNIQUE_ID = '0123456789ABCDEF'  # Moonlight's fixed one

    def __init__(self, folder):
        from cryptography import x509
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import rsa
        from cryptography.x509.oid import NameOID
        import requests
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'Driver update test')])
        now = datetime.now(timezone.utc)
        self.certificate = (
            x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(self.key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(days=1))
            .not_valid_after(now + timedelta(days=30)).sign(self.key, hashes.SHA256()))
        self.pem = self.certificate.public_bytes(serialization.Encoding.PEM)
        (folder / 'client.pem').write_bytes(self.pem)
        (folder / 'client-key.pem').write_bytes(self.key.private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        self.session = requests.Session()
        self.session.verify, self.session.trust_env = False, False
        self.session.cert = (str(folder / 'client.pem'), str(folder / 'client-key.pem'))

    def pair(self, console, name):
        from cryptography.hazmat.primitives import hashes
        from cryptography.hazmat.primitives.asymmetric import padding
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
        import requests
        import xml.etree.ElementTree as ET
        plain = requests.Session()
        plain.trust_env = False
        salt, pin = os.urandom(16), f'{secrets.randbelow(10000):04d}'
        cipher = Cipher(algorithms.AES(hashlib.sha256(salt + pin.encode()).digest()[:16]), modes.ECB())

        def ecb(data, way):
            return way.update(data) + way.finalize()

        def step(**parameters):
            answer = plain.get(f'http://127.0.0.1:{HTTP}/pair', timeout=60,
                               params={'uniqueid': self.UNIQUE_ID, **parameters})
            root = ET.fromstring(answer.text)
            if root.attrib.get('status_code') != '200' or root.findtext('paired') != '1':
                raise RuntimeError(f'the host declined the pairing: {answer.text[:300]}')
            return root

        first = queue.Queue()

        def ask():
            try:
                first.put(step(phrase='getservercert', salt=salt.hex(), clientcert=self.pem.hex(), devicename=name))
            except Exception as error:
                first.put(error)

        threading.Thread(target=ask, daemon=True).start()
        request = wait_until('the pairing request', lambda: next(
            (r for r in console.get('/api/clients/pending')['requests'] if r['name'] == name), None), 30)
        console.post('/api/pin', {'pin': pin, 'name': name, 'uniqueid': request['uniqueid']})
        if isinstance(answer := first.get(timeout=60), Exception):
            raise answer
        challenge = step(clientchallenge=ecb(os.urandom(16), cipher.encryptor()).hex()).findtext('challengeresponse')
        response, secret = ecb(bytes.fromhex(challenge), cipher.decryptor()), os.urandom(16)
        proof = hashlib.sha256(response[32:] + self.certificate.signature + secret).digest()
        step(serverchallengeresp=ecb(proof, cipher.encryptor()).hex())
        step(clientpairingsecret=(secret + self.key.sign(secret, padding.PKCS1v15(), hashes.SHA256())).hex())

    def reads_apps(self):
        """Whether the host takes this device's certificate."""
        answer = self.session.get(f'https://127.0.0.1:{HTTPS}/applist', timeout=20)
        return answer.status_code == 200 and 'status_code="200"' in answer.text and '<AppTitle>' in answer.text


# What an installation must be.

class Test:
    def __init__(self, report, candidate, signed=False):
        self.report, self.check, self.step, self.signed = report, report.check, report.step, signed
        [self.setup], [package] = candidate.glob('*setup-*.exe'), candidate.glob('*.zip')
        with zipfile.ZipFile(package) as archive:
            archive.extractall(report.folder.parent / 'package')
        [self.package] = (report.folder.parent / 'package').iterdir()
        # Not from the file's name: a pre-release's says -rc.N, its programs may not.
        self.version = locked_version((self.package / 'licenses' / 'Cargo.lock').read_text(encoding='utf-8'))
        # Beside the package's DLLs, which it needs as the host does.
        self.probe = self.package / 'installed_driver_probe.exe'
        if (candidate / self.probe.name).is_file():
            shutil.copy2(candidate / self.probe.name, self.probe)
        else:
            self.probe = None
        self.driver_versions = {name: inf_version((self.package / inf).read_bytes()) for name, inf in INFS.items()}
        self.setup_logs = 0

    def run_setup(self, label, start, clean=True, ok=(0,)):
        """Runs setup through `start`, which returns its exit code, and reads the log it wrote."""
        folders = {pathlib.Path(tempfile.gettempdir()), pathlib.Path(r'C:\Windows\Temp'), pathlib.Path(r'C:\Windows\SystemTemp')}
        # A driver repair writes to the profile instead, over its last log.
        repair = PROFILE / 'logs' / 'driver-repair.log'
        logs = lambda: {(path, path.stat().st_mtime_ns) for path in
                        [path for folder in folders for path in folder.glob('butterpollo-setup-*.log')]
                        + [repair] * repair.is_file()}
        before, started = logs(), time.monotonic()
        code = start()
        took = time.monotonic() - started
        texts = []
        for path, _ in sorted(logs() - before):
            self.setup_logs += 1
            texts.append(path.read_text(encoding='utf-8', errors='replace'))
            shutil.copy2(path, self.report.folder / f'setup-{self.setup_logs:02}-{re.sub(r"[^a-z0-9]+", "-", label.lower())}.log')
        text = '\n'.join(texts)
        detail = f'exit code {code}, {took:.0f} s'
        if code == 3010:
            detail += '; a restart is demanded: ' + ' / '.join(restart_reasons(text)[:12])
        elif code not in ok:
            detail += '; ' + ' / '.join(text.splitlines()[-6:])
        self.check(f'{label}: setup succeeds without a restart', code in ok, detail)
        self.check(f'{label}: setup kept a log', bool(text))
        if clean:
            problems = setup_problems(text)
            self.check(f'{label}: setup log is clean', not problems, problems[:12])
        return text

    def installed(self, label):
        """An installation of the candidate is whole."""
        for check in INSTALLED_CHECKS:
            with self.step(f'{label}: {check.__name__.replace("_", " ")}'):
                check(self, label)

    def input(self, label, *options):
        """Reads the input of all four virtual devices back, as another program."""
        if not self.probe:
            print(f'::warning::{label}: NOT TESTED, there is no installed_driver_probe.exe for it')
            return
        # Without these two files Windows itself has no XInput for a HID controller.
        xinput = all(map(os.path.isfile, (r'C:\Windows\INF\xinputhid.inf', r'C:\Windows\System32\xinput1_4.dll')))
        if not xinput:
            print('::notice::this Windows has no XInput driver; the controller is read through raw input only')
        command = [str(self.probe), '--gamepad', SETTINGS['gamepad'], *(['--xinput'] if xinput else []), *options]
        lines, output = queue.Queue(), []
        errors = open(self.report.folder / f'probe-{re.sub(r"[^a-z0-9]+", "-", label.lower())}.log', 'w', encoding='utf-8')
        with errors, subprocess.Popen(command, cwd=self.package, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=errors, text=True, encoding='utf-8', errors='replace') as probe:
            def read():
                for line in probe.stdout:
                    lines.put(line.rstrip())
                lines.put(None)
            threading.Thread(target=read, daemon=True).start()
            deadline = time.monotonic() + 300
            try:
                while (line := lines.get(timeout=max(.1, deadline - time.monotonic()))) is not None:
                    print(f'  {line}', flush=True)
                    output.append(line)
                    if line == 'READY':
                        print(f'  the driver ran in process {end_driver_process()}', flush=True)
                        probe.stdin.write('GONE\n')
                        probe.stdin.flush()
                code = probe.wait(timeout=30)
            except BaseException:
                probe.kill()
                raise
        said = [line for line in output if line != 'READY']
        self.check(f'{label}: controller, keyboard, mouse and touchpad arrive', code == 0 and said[-1:] == ['PASSED'],
                   said[-6:] or f'exit code {code}')


def end_driver_process():
    """Ends the process the gamepad driver runs in, which is the driver's alone, and returns its ID."""
    return powershell(r'''
        [Diagnostics.Process]::EnterDebugMode()
        $own = @(Get-Process WUDFHost | Where-Object { $_.Modules.ModuleName -contains 'rubylight_vgamepad.dll' })
        if ($own.Count -ne 1) { throw "$($own.Count) processes hold the gamepad driver" }
        $own[0].Kill()
        if (!$own[0].WaitForExit(10000)) { throw 'the driver process did not end' }
        $own[0].Id''').strip()


def service_runs(test, label):
    test.check(f'{label}: the service runs', (state := service()) == 'Running', state or 'no service')


def host_answers(test, label):
    found = wait_until('an answer from the host', host_version, 90)
    test.check(f'{label}: the host answers', found == test.version, f'{found}, expected {test.version}')


def files_are_the_candidates(test, label):
    # The version alone would not tell: a candidate keeps 8.0.1 until the release.
    names = ['butterpollo.exe', 'butterpollo-service.exe', 'butterpollo-setup.exe', *INFS.values()]
    other = [name for name in names if sha256(INSTALL / name) != sha256(test.package / name)]
    test.check(f"{label}: the installed files are the candidate's", not other, other)


def both_devices_run(test, label):
    def settled():
        found = devices()
        return found if all(found.get(name, {}).get('status') == 'OK' for name in DEVICES) else None
    try:
        found = wait_until('both devices', settled, 60, 2)
    except TimeoutError:
        found = devices()
    for name, expected in test.driver_versions.items():
        device = found.get(name, {})
        test.check(f'{label}: the {name} device is started', device.get('status') == 'OK', device or 'no device')
        test.check(f"{label}: the {name} driver is the candidate's", device.get('version') == expected,
                   f"{device.get('version')}, expected {expected}")


def host_sees_the_display_driver(test, label):
    done = run([str(INSTALL / 'butterpollo.exe'), '--diagnostics'], cwd=INSTALL)
    found = json.loads(done.stdout)
    test.check(f'{label}: the host can use the display driver', found['virtual_display_driver'] is True,
               found['virtual_display_status'])


INSTALLED_CHECKS = [service_runs, host_answers, files_are_the_candidates, both_devices_run,
                    host_sees_the_display_driver]


# The two runs.

def stand_in_graphics_card():
    """Setup installs only where it finds a graphics card with a video encoder. A runner has none, so one entry among
    the display adapters stands in for it. It changes nothing in setup, and the host does not read it."""
    key = r'HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0099'
    for name, value in (('DriverDesc', 'Intel(R) UHD Graphics 770'), ('MatchingDeviceId', r'PCI\VEN_8086&DEV_4680')):
        if code := as_system(['reg.exe', 'add', key, '/v', name, '/t', 'REG_SZ', '/d', value, '/f'], 60):
            raise RuntimeError(f'reg add ended with {code}')


def update(test, old):
    check, step = test.check, test.step
    user, password = 'test', secrets.token_urlsafe(16)
    with step('Setup and its graphics card check', needed=True):
        check(f'{OLD_VERSION} setup is the published file', sha256(old) == OLD_SHA256, sha256(old))
        stand_in_graphics_card()
    with step(f'Install {OLD_VERSION}', needed=True):
        # A restart it asks for on a fresh PC is no fault of the update.
        test.run_setup(f'Install {OLD_VERSION}', lambda: run([str(old), '--quiet'], 420, ok=None).returncode,
                       clean=False, ok=(0, 3010))
        check(f'{OLD_VERSION} answers', wait_until('8.0.1', host_version, 90) == OLD_VERSION, host_version())
        before = wait_until('both drivers', lambda: (d := devices()).keys() == DEVICES.keys() and d, 60, 2)
        check(f'both {OLD_VERSION} devices are started', all(d['status'] == 'OK' for d in before.values()), before.values())
        driver_signers(test.report.folder, 'old')
        old_publishers = publishers()
    with step('Settings, a pairing and a gamepad choice', needed=True):
        # Where --creds saves on an installation without a sunshine.conf: said here, not judged.
        fresh = not (PROFILE / 'sunshine.conf').is_file()
        said = run([str(INSTALL / 'butterpollo.exe'), '--creds', user, password], cwd=INSTALL).stdout.strip()
        print(f'::notice::--creds on {OLD_VERSION}, no sunshine.conf {fresh}: {said}')
        # The first account, as a person creates it in the browser.
        console = Console(user, password, create=str(PROFILE).lower() not in said.lower())
        device = Device(test.report.folder.parent)
        console.post('/api/config', SETTINGS)
        device.pair(console, 'Update test phone')
        [paired] = [c for c in console.devices().values() if c['name'] == 'Update test phone']
        console.post('/api/clients/update', {'uuid': paired['uuid'], 'perm': 0x071f1f00})
        paired = console.devices()[paired['uuid']]
        check('the paired device reads the app list', device.reads_apps())
        console.post('/api/apps', {'name': 'Update test app', 'cmd': r'C:\Windows\System32\notepad.exe', 'index': -1})
        apps = [(app.get('name'), app.get('cmd')) for app in console.get('/api/apps')['apps']]
        check('the app of its own is listed', 'Update test app' in dict(apps), apps)
        identity = tree(PROFILE / 'credentials')
        config = console.get('/api/config')
        check(f'{OLD_VERSION} took the settings', all(str(config.get(k)) == v for k, v in SETTINGS.items()),
              {k: config.get(k) for k in SETTINGS})
        old_log = host_log()
    started = utc()
    with step('Update', needed=True):
        test.run_setup('Update', lambda: as_system([test.setup, '--quiet', '--update', '--install-dir', INSTALL]))
        record = json.loads((PROFILE / 'update-result.json').read_text(encoding='utf-8'))
        check('the update is recorded as installed', record.get('phase') == 'installed' and not record.get('error')
              and not record.get('warning'), record)
    test.installed('Update')
    with step('Both driver versions rose'):
        after = devices()
        for name in DEVICES:
            old_version, new_version = before[name]['version'], after[name]['version']
            check(f'the {name} driver rose', version(new_version) > version(old_version), f'{old_version} to {new_version}')
        if test.signed:
            check("both drivers keep 8.0.1's publisher", publishers() == old_publishers, f'{old_publishers} to {publishers()}')
    with step('What 8.0.1 saved is kept'):
        console = Console(user, password)
        config = console.get('/api/config')
        check('the settings are kept', all(str(config.get(k)) == v for k, v in SETTINGS.items()), {k: config.get(k) for k in SETTINGS})
        kept = console.devices().get(paired['uuid'], {})
        check('the pairing and its permissions are kept', all(kept.get(k) == paired[k] for k in ('name', 'perm')), kept or 'gone')
        check('the paired device still reads the app list', device.reads_apps())
        names = [(app.get('name'), app.get('cmd')) for app in console.get('/api/apps')['apps']]
        check('the apps are kept', names == apps, f'{apps} to {names}')
        now = tree(PROFILE / 'credentials')
        check("the host's own certificate and key are kept", {'cacert.pem', 'cakey.pem'} <= identity.keys()
              and all(now.get(name) == identity[name] for name in ('cacert.pem', 'cakey.pem')), sorted(now))
        driver_signers(test.report.folder, 'updated')
    with step('A second run of setup changes nothing'):
        state = lambda: (snapshot(), tree(INSTALL), devices(), config_files())
        # What a person or the host saved. The rest of the profile is logs, caches and records of the run itself.
        config_files = lambda: {name: digest for name, digest in tree(PROFILE).items()
                                if name in ('sunshine.conf', 'apps.json') or name.startswith('credentials')}
        first = state()
        test.run_setup('Second run', lambda: as_system([test.setup, '--quiet', '--update', '--install-dir', INSTALL]))
        host_answers(test, 'Second run')
        both_devices_run(test, 'Second run')
        second = state()
        # An unsigned package is signed on the PC with a new certificate at each run, so for these builds the
        # certificates and the package's own number may change. A release's drivers are signed already.
        resigned = () if test.signed else ('certificates', 'packages')
        kinds = {kind: [f'-{item}' for item in sorted(set(first[0][kind]) - set(second[0][kind]))]
                 + [f'+{item}' for item in sorted(set(second[0][kind]) - set(first[0][kind]))] for kind in first[0]}
        for kind in resigned:
            print(f'::notice::second run, {kind}: {kinds[kind] or "unchanged"}')
            check(f'the second run leaves as many {kind}', len(first[0][kind]) == len(second[0][kind]), kinds[kind])
        other = {kind: items for kind, items in kinds.items() if items and kind not in resigned}
        check('the second run changes nothing else on the PC', not other, other)
        check('the second run leaves the program files', first[1] == second[1], differences(first[1], second[1]))
        check('the second run leaves the devices', first[2] == second[2], f'{first[2]} to {second[2]}')
        check('the second run leaves settings, apps and certificates', first[3] == second[3], differences(first[3], second[3]))
        again = Console(user, password)
        check('the second run leaves the pairing', again.devices().get(paired['uuid'], {}).get('perm') == paired['perm']
              and device.reads_apps())
        driver_signers(test.report.folder, 'second')
    with step('Input arrives'):
        test.input('After the update')
    with step('The gamepad device restarts while in use'):
        test.input('Restart in use', '--restart')
        both_devices_run(test, 'After the restart in use')
    with step('--repair-drivers brings removed devices back'):
        for found in devices().values():
            run(['pnputil', '/remove-device', found['instance']])
        check('both devices are gone', not devices(), devices())
        # The service's own call, which it would make a minute later.
        test.run_setup('Repair drivers', lambda: as_system([INSTALL / 'uninstall.exe', '--repair-drivers']))
        test.installed('Repair drivers')
        test.input('After --repair-drivers')
    with step('--repair'):
        test.run_setup('Repair', lambda: run([str(INSTALL / 'uninstall.exe'), '--repair', '--quiet'], 420, ok=None).returncode)
        test.installed('Repair')
    with step('The host log is clean'):
        known = [line.split(' ', 1)[1] for line in host_problems(old_log, expected=())]
        problems = host_problems(host_log(), started, known)
        check('nothing new in the host log since the update', not problems, problems[:12])
    with step('Uninstall keeps settings and drivers'):
        entry = powershell(r"(Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Butterpollo').QuietUninstallString").strip()
        test.run_setup('Uninstall', lambda: run(entry, 420, ok=None).returncode, clean=False)
        # The running uninstaller cannot delete itself: Windows does at the next start.
        left = [path.name for path in INSTALL.rglob('*')] if INSTALL.exists() else []
        check('the program is gone', left in ([], ['uninstall.exe']), left)
        check('the service is gone', not service(), service())
        check('no host answers', host_version() is None)
        text = (PROFILE / 'sunshine.conf').read_text(encoding='utf-8')
        check('the settings stay', all(re.search(rf'(?m)^{k}\s*=\s*{v}\s*$', text) for k, v in SETTINGS.items()))
        check('the drivers stay', devices().keys() == DEVICES.keys(), list(devices()))


def portable(test, label, profile, start, stop):
    """The package runs from its folder: it answers, keeps to its own profile and installs nothing."""
    before = snapshot()
    start()
    try:
        found = wait_until('the portable host', host_version, 90)
        test.check(f'{label}: the host answers', found == test.version, found)
        test.check(f'{label}: it uses its own profile', (profile / 'logs' / 'butterpollo.log').is_file(), profile)
        problems = host_problems(host_log(profile), levels=('ERROR',))
        test.check(f'{label}: no errors in its log', not problems, problems[:12])
    finally:
        stop()
        with contextlib.suppress(OSError):
            shutil.copy2(profile / 'logs' / 'butterpollo.log', test.report.folder / f'host-{label.split()[-1]}.log')
    wait_until('the portable host to stop', lambda: host_version() is None, 30)
    left = [item for item in leftovers(before, snapshot()) if not item.startswith(('files', 'tasks'))]
    test.check(f'{label}: it installs nothing', not left, left)


def fresh(test):
    check, step = test.check, test.step
    stop = lambda: run(['taskkill', '/f', '/t', '/im', 'butterpollo.exe'], ok=None)
    with step('Portable as a standard user'):
        folder = pathlib.Path(r'C:\RubylightPortable')
        shutil.copytree(test.package, folder)
        user = StandardUser()
        portable(test, 'Portable as a standard-user',
                 pathlib.Path(rf'C:\Users\{user.NAME}\AppData\Local\ButterpolloRust\config'),
                 lambda: user.start(folder / 'butterpollo.exe', '--no-tray', folder), stop)
    with step('Portable as an administrator'):
        folder = pathlib.Path(r'C:\RubylightPortable')
        # A config folder beside the program keeps the profile there.
        (folder / 'config').mkdir()
        start = lambda: subprocess.Popen([str(folder / 'butterpollo.exe'), '--no-tray'], cwd=folder, stdin=subprocess.DEVNULL,
                                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        portable(test, 'Portable as an administrator', folder / 'config', start, stop)
    with step('Fresh installation', needed=True):
        stand_in_graphics_card()
        before = snapshot()
        test.run_setup('Install', lambda: run([str(test.setup), '--quiet'], 420, ok=None).returncode)
    test.installed('Install')
    with step('Input arrives'):
        test.input('After a fresh installation')
    with step('The host log has no errors'):
        problems = host_problems(host_log(), levels=('ERROR',))
        check('no errors in the host log', not problems, problems[:12])
        shutil.copy2(PROFILE / 'logs' / 'butterpollo.log', test.report.folder / 'host-installed.log')
    with step('Uninstall leaves nothing'):
        test.run_setup('Uninstall', lambda: run(
            [str(test.setup), '--uninstall', '--quiet', '--factory-reset', '--remove-drivers'], 420, ok=None).returncode)
        wait_until('the program folder to go', lambda: not INSTALL.exists(), 60)
        left = leftovers(before, snapshot())
        for key in (item.split(': ', 1)[1] for item in left if item.startswith('registry: ')):
            print(f'what {key} holds:', run(['reg', 'query', key, '/s'], ok=None).stdout.split() or 'nothing, it is empty')
        check('nothing is left of the installation', not left, left)


def collect(folder):
    """What a failure needs: the host's and setup's logs and what Windows says about the drivers. No pairing keys."""
    for path in (PROFILE / 'logs').glob('*.log*'):
        with contextlib.suppress(OSError):
            shutil.copy2(path, folder / f'profile-{path.name}')
    with contextlib.suppress(OSError):
        text = pathlib.Path(r'C:\Windows\INF\setupapi.dev.log').read_bytes()[-2_000_000:]
        (folder / 'setupapi.dev.log').write_bytes(text)
    for name, command in {
        'drivers.txt': ['pnputil', '/enum-drivers'],
        'devices.txt': ['pnputil', '/enum-devices', '/connected', '/ids', '/drivers'],
        'sessions.txt': ['query', 'session'],
        'driver-events.txt': ['wevtutil', 'qe', 'System', '/c:200', '/rd:true', '/f:text',
                              "/q:*[System[Provider[@Name='Microsoft-Windows-DriverFrameworks-UserMode' or "
                              "@Name='Microsoft-Windows-Kernel-PnP' or @Name='Service Control Manager']]]"],
    }.items():
        with contextlib.suppress(OSError, subprocess.TimeoutExpired):
            (folder / name).write_text(run(command, 60, ok=None).stdout, encoding='utf-8')


# Which commit needs it.

def needed():
    """For the workflow: whether anything in WATCHED changed since the last commit of this branch that passed."""
    repository, branch = os.environ['GITHUB_REPOSITORY'], os.environ['GITHUB_REF_NAME']

    def api(path, pick):
        done = run(['gh', 'api', '-X', 'GET', f'repos/{repository}/{path}', '--jq', pick, '-F', 'per_page=100'])
        return [json.loads(line) for line in done.stdout.splitlines() if line]

    runs = api(f'actions/workflows/rust-windows.yml/runs?branch={branch}&event=push&status=success',
               '.workflow_runs[] | {id, sha: .head_sha} | tojson')
    base = None
    for found in runs[:20]:
        if tested(api(f"actions/runs/{found['id']}/jobs", '.jobs[] | {name, conclusion} | tojson')):
            base = found['sha']
            break
    changed = base and run(['git', 'diff', '--name-only', '--no-renames', base, 'HEAD'], ok=None)
    if not base or changed.returncode:
        answer, why = True, 'no earlier commit of this branch passed it'
    else:
        files = watched(changed.stdout.splitlines())
        answer, why = bool(files), f"{len(files)} setup, service or driver files changed since {base[:10]}: {', '.join(files[:8])}"
    print(f"::notice::driver update test {'runs' if answer else 'is skipped'}: {why}")
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as out:
        out.write(f'needed={str(answer).lower()}\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('what', choices=['update', 'fresh', 'needed'])
    parser.add_argument('--candidate', type=pathlib.Path)
    parser.add_argument('--old', type=pathlib.Path)
    parser.add_argument('--signed', action='store_true')
    args = parser.parse_args()
    # A runner's pipe is not UTF-8, and a driver's or Windows' text must not end the run.
    sys.stdout.reconfigure(encoding='utf-8', errors='replace')
    if args.what == 'needed':
        needed()
        return 0
    if os.name != 'nt' or os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        parser.error('it installs drivers, certificates and an account: only a GitHub-hosted Windows runner may run it')
    if not args.candidate or (args.what == 'update') != bool(args.old):
        parser.error('it needs --candidate, and --old for the update')
    if not ctypes.windll.shell32.IsUserAnAdmin():
        parser.error('it needs an administrator')
    # PowerShell 7's module path, which a step's shell passes on, hides Windows PowerShell's own modules from
    # setup's driver scripts. A PC where setup starts from Explorer or the service does not have it.
    os.environ.pop('PSModulePath', None)
    report = Report(pathlib.Path(os.environ['RUNNER_TEMP']) / f'driver-update-{args.what}' / 'evidence')
    try:
        with report.step('This runner', needed=True):
            print(run(['cmd', '/c', 'ver']).stdout, run(['query', 'session'], ok=None).stdout)
            test = Test(report, args.candidate.resolve(), args.signed)
            print(f'candidate {test.version} in {test.setup.name}, drivers {test.driver_versions}')
            if args.signed:
                catalogs = [(test.package / inf).with_suffix('.cat') for inf in INFS.values()]
                unsigned = signature_problems([test.setup, *catalogs])
                report.check('setup and both drivers of this release are signed', not unsigned, unsigned)
        update(test, args.old.resolve()) if args.what == 'update' else fresh(test)
    except Stop as stopped:
        report.check(f'the rest of the run after "{stopped}"', False, 'not run')
    finally:
        collect(report.folder)
        code = report.finish()
    return code


if __name__ == '__main__':
    sys.exit(main())
