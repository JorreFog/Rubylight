"""Run the smallest set of checks for what changed in this worktree.

usage: python tools/dev.py check [--base REF] [--dry-run] [--fast] [--log-dir DIR]
                                 [--target-dir DIR] [--paths PATH ...]
       python tools/dev.py cargo [--client] [--fast] [--label L] -- <cargo args...>   (tools/dev_cargo.py)

The changed files are those between the merge base of HEAD and --base
(default origin/main) and the working tree, plus untracked files. Each maps to
checks (see plan()):

- host workspace crates, and the crates that depend on them, to
  cargo fmt, clippy and nextest (or cargo test fallback) in a warm target slot;
- client/protocol crates, and their dependants, to `cargo nextest` / `cargo test`
  and `cargo clippy --all-targets -D warnings` in Nightjar's workspace,
  plus the interop tests once tests/interop exists;
- client/app sources to the Gradle unit tests of the touched classes;
- rust/service, the Windows service's own workspace, to its fmt, clippy and
  tests (and the release suites, which check its version rule);
- rust/web to the web console checks;
- rust/release scripts to their unittest suites, tools/ to its own.

Markdown is documentation and maps to nothing (in full check). Independent
lanes run concurrently via ThreadPoolExecutor; one PASS/FAIL table is printed
with <=40-line structured failure digests and each check's output in
<log dir>/<run>/<check>.log with summary.json.
Stops queueing new checks after failure unless --keep-going. Exits 1 if any check fails.
"""
import argparse, ast, concurrent.futures, dataclasses, datetime, hashlib, json, os, pathlib, re, shutil, subprocess, sys, tempfile, threading, time, tomllib, uuid
import build_lock, code_map, generated_docs, log_digest
from build_lock import StageLease, wait_child

ROOT = pathlib.Path(__file__).resolve().parents[1]


def default_log_root():
    return build_lock.default_directory() / 'unified' / 'dev-check'


DEFAULT_TOOLCHAIN_CHANNEL = '1.98.1'


def pinned_toolchain_channel(root=ROOT):
    """Pinned Rust toolchain channel from rust-toolchain.toml (e.g. '1.98.1')."""
    try:
        data = tomllib.loads((pathlib.Path(root) / 'rust-toolchain.toml').read_text(encoding='utf-8'))
        channel = data.get('toolchain', {}).get('channel')
        if isinstance(channel, str) and channel.strip():
            return channel.strip()
    except (OSError, ValueError):
        pass
    return DEFAULT_TOOLCHAIN_CHANNEL


_IMPORT_LOG_ROOT = default_log_root()
LOG_ROOT = _IMPORT_LOG_ROOT
HOST_TOOLCHAIN = f'{pinned_toolchain_channel()}-x86_64-pc-windows-gnu'
NEXTEST_CONFIG = '.config/nextest.toml'
DIGEST_MAX_LINES = log_digest.DIGEST_MAX_LINES
CLIENT_WORKSPACE = 'client/protocol'
ANDROID_DEV_ABI = 'arm64-v8a'
ANDROID_DEV_PROFILE = 'android-dev'
# Files that change how every host crate builds.
HOST_WIDE = ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'clippy.toml', '.cargo/',
             'rust/assets/version_info.rs')
# Host workspace members that depend on Windows APIs or Windows host crates and cannot run on Linux/macOS.
# Note: rust/vulkan-layer provides #[cfg(not(windows))] probe stubs and runs its unit tests on Linux.
WINDOWS_ONLY_HOST_PREFIXES = (
    'rust/windows/',
    'rust/host',
    'rust/setup',
    'rust/probes',
    'tests/host',
    'tests/interop',
)
# Cross-crate files compiled directly by rust/setup/src/main.rs via #[path = "../../..."].
# Because rust/setup does not declare a Cargo dependency on rust/windows/io, edits here must
# explicitly pull rust/setup into host_dirs so dev.py catches standalone-compilation breaks.
SETUP_PATH_INPUTS = (
    'rust/core/media-policy/src/encoder_gpu.rs',
    'rust/core/session/src/acl.rs',
    'rust/core/session/src/host_service.rs',
    'rust/core/session/src/version.rs',
    'rust/core/src/update_files.rs',
    'rust/windows/io/src/net_adapter.rs',
    'rust/windows/io/src/wmi.rs',
)
# The probes package also contains Windows-only binaries. Select just the
# portable workstation target when its fixtures or either contract changes.
WORKSTATION_INPUTS = (
    'rust/probes/Cargo.toml', 'rust/probes/src/workstation.rs', 'rust/probes/src/workstation/',
    'rust/core/session/src/session/registry.rs',
    'rust/core/session/src/workstation.rs', 'rust/core/session/src/workstation/',
    'rust/core/media-policy/src/workstation.rs', 'rust/core/media-policy/src/workstation/',
    'rust/host/stream/src/workstation.rs', 'rust/host/stream/src/workstation/',
    'rust/host/stream/src/runtime.rs', 'rust/host/stream/src/nvhttp/launch.rs',
    'rust/core/session/src/nucleus/mode.rs',
    'rust/windows/io/src/tray.rs', 'rust/windows/io/src/tray/status.rs',
    'rust/windows/graphics/src/capture/wgc/exact.rs',
    'rust/windows/io/src/workstation.rs', 'rust/windows/io/src/workstation/',
    'rust/windows/io/src/ipc/workstation.rs',
    'rust/windows/io/src/audio_route/workstation.rs', 'rust/windows/io/src/audio_route/workstation/',
    'rust/windows/io/src/process/spawn/workstation.rs', 'rust/windows/io/src/process/spawn/workstation/',
    'client/protocol/client/src/work_audio.rs',
    'client/protocol/client/src/work_input.rs',
    'client/protocol/client/src/work_video.rs',
    'client/protocol/client/src/work_files.rs',
    'client/protocol/client/src/work_clipboard.rs',
    'client/protocol/client/src/work_connection.rs',
    'client/protocol/wire/src/work_bind.rs', 'client/protocol/wire/src/work_bind/',
    'client/protocol/wire/src/work_audio.rs',
    'client/protocol/wire/src/work_input.rs',
    'client/protocol/wire/src/work_video.rs',
    'client/protocol/wire/src/work_files.rs',
    'client/protocol/wire/src/work_clipboard.rs', 'client/protocol/wire/src/work_clipboard/',
    'client/protocol/native-api/src/workspace.rs', 'client/protocol/native-api/src/workstation_workspaces.rs',
    'client/protocol/policy/src/workstation.rs', 'client/protocol/policy/src/workstation/',
    'client/protocol/client/src/workspaces.rs', 'client/protocol/client/src/http/native_workstation_workspaces.rs',
)
WINDOWS_ONLY_DRIVER_DIRS = (
    'rust/drivers/rubylight-vdisplay',
    'rust/drivers/rubylight-vgamepad',
)
# rust/release Python test suites that exercise Windows-only APIs or PowerShell scripts.
WINDOWS_ONLY_RELEASE_SUITES = frozenset({'test_release.py', 'test_linkspeed.py'})
# Locale tables and validator checked by tools/i18n.py check.
I18N_INPUTS = (
    'rust/assets/locale/',
    'client/protocol/desktop-config/src/strings/',
    'client/app/src/main/res/values',
    'tools/i18n.py',
    'tools/i18n_glossary.json',
)
# The Windows service's workspace and what else goes into its executable
# (rust/release/service_inputs.py), plus the toolchain and Cargo settings its
# tests and clippy run with here.
SERVICE_WORKSPACE = 'rust/service'
SERVICE_INPUTS = ('rust/service/', 'rust/core/src/update_recovery.rs', 'rust/core/src/update_files.rs',
                  'rust/core/src/state/file.rs', 'rust/assets/version_info.rs', 'rust/assets/butterpollo.ico',
                  'rust-toolchain.toml', '.cargo/')
# Fallback suites from rust/release when discovering against a synthetic test root.
RELEASE_SUITES = ('test_release.py', 'test_gpu_hang.py', 'test_timing_report.py', 'test_cadence_matrix.py',
                  'test_user_idle.py', 'test_e2e_result.py')
RELEASE_INPUTS = ('rust/release/', 'tools/nightjar_notes.py', '.github/workflows/rust-windows.yml') + SERVICE_INPUTS
# Edits to shared plumbing run the full unittest suite even in --local mode.
TOOLS_SHARED_PLUMBING = frozenset({
    'dev.py', 'dev_cargo.py', 'dev.ps1', 'build_lock.py', 'log_digest.py',
    'release_prep.py', 'requirements-test.txt',
})
RELEASE_SHARED_PLUMBING = frozenset({
    'e2e.py', 'e2e_host.py', 'service_inputs.py', 'requirements-test.txt',
})


def release_suites(root=ROOT):
    """Discover all test_*.py suites in rust/release/ (falling back to RELEASE_SUITES)."""
    found = tuple(sorted(p.name for p in (root / 'rust/release').glob('test_*.py')))
    return found or RELEASE_SUITES


def tool_suites(root=ROOT):
    """Discover all test_*.py suites in tools/."""
    return tuple(sorted(p.name for p in (root / 'tools').glob('test_*.py')))


def _python_reverse_imports(directory):
    """Map sibling filename -> set of *.py filenames in directory that reference it.

    Scans AST imports (including level-1 relative imports) across all *.py files, and
    quoted sibling filename references in test_*.py files so non-AST couplings (such as
    `soak.ps1` or `runpy.run_path('e2e.py')`) are captured. Returns None on parse/read
    failure so callers fail closed to the full suite.
    """
    base = pathlib.Path(directory)
    try:
        siblings = {p.name for p in base.iterdir() if p.is_file()}
    except OSError:
        return None
    py_files = sorted(p for p in base.glob('*.py') if p.is_file())
    tests = {p.name for p in py_files if p.name.startswith('test_')}
    local_mods = {p.stem for p in py_files if not p.name.startswith('test_')}
    sib_re = (
        re.compile(r'(?<![A-Za-z0-9_.-])('
                   + '|'.join(re.escape(n) for n in sorted(siblings, key=len, reverse=True))
                   + r')(?![A-Za-z0-9_.-])')
        if siblings else None
    )
    reverse = {name: set() for name in siblings}
    for path in py_files:
        try:
            tree = ast.parse(path.read_text(encoding='utf-8'))
        except (OSError, SyntaxError, ValueError):
            return None
        is_test = path.name in tests
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                targets = [alias.name.split('.')[0] for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                if node.level == 0 and node.module:
                    targets = [node.module.split('.')[0]]
                elif node.level == 1:
                    targets = ([node.module.split('.')[0]] if node.module
                               else [alias.name for alias in node.names])
                else:
                    continue
            elif is_test and sib_re is not None and isinstance(node, ast.Constant) and isinstance(node.value, str):
                for match in sib_re.finditer(node.value):
                    ref = match.group(1)
                    if ref != path.name:
                        reverse[ref].add(path.name)
                continue
            else:
                continue
            for target in targets:
                target_file = f'{target}.py'
                if target in local_mods and target_file != path.name:
                    reverse[target_file].add(path.name)
    return reverse


def select_python_tests(root, suite_dir, edited_paths, all_suites, shared_files=(), local=False):
    """Return the unittest filenames to run for edited_paths under suite_dir.

    Non-local runs, shared-plumbing edits (or reverse-edge escalations into them),
    deleted/renamed files, parse errors, and unmapped files fall back to all_suites.
    """
    full = sorted(all_suites)
    if not local or not edited_paths or not full:
        return full
    root_path = pathlib.Path(root)
    suite_set = set(full)
    shared_set = set(shared_files)
    prefix = suite_dir.rstrip('/') + '/'
    reverse = None
    selected = set()
    for raw in edited_paths:
        path = posix(raw)
        if not path.startswith(prefix):
            return full
        if not (root_path / path).is_file():
            return full
        rel = path[len(prefix):]
        if rel in shared_set:
            return full
        if '/' in rel:
            subdir = rel.split('/', 1)[0].replace('-', '_')
            candidate = f'test_{subdir}.py'
            if candidate in suite_set:
                selected.add(candidate)
                continue
            return full
        if rel.startswith('test_') and rel.endswith('.py'):
            if rel in suite_set:
                selected.add(rel)
                continue
            return full
        if reverse is None:
            reverse = _python_reverse_imports(root_path / suite_dir)
            if reverse is None:
                return full
        hits = set()
        stem = pathlib.PurePosixPath(rel).stem.replace('-', '_')
        candidate = f'test_{stem}.py'
        if candidate in suite_set:
            hits.add(candidate)
        seen_files = {rel}
        stack = [rel]
        while stack:
            current = stack.pop()
            for dep in reverse.get(current, ()):
                if dep in shared_set:
                    return full
                if dep in suite_set:
                    hits.add(dep)
                elif dep not in seen_files:
                    seen_files.add(dep)
                    stack.append(dep)
        if not hits:
            return full
        selected.update(hits)
    return sorted(selected) if selected else full
GRADLE_WIDE = ('client/build.gradle', 'client/settings.gradle', 'client/gradle.properties', 'client/gradle/',
               'client/app/build.gradle', 'client/app/proguard-rules.pro', 'client/app/src/main/res/',
               'client/app/src/main/AndroidManifest.xml')
# Client workspace files outside its members that change every member's build.
CLIENT_WIDE = ('client/protocol/Cargo.toml', 'client/protocol/Cargo.lock', 'client/protocol/vendor/')
GRADLE_TASK = ':app:testDebugUnitTest'
GRADLE_LINT_TASK = ':app:lintDebug'


@dataclasses.dataclass
class Check:
    name: str
    kind: str
    items: list = dataclasses.field(default_factory=list)
    skip: str = ''
    check_only: list = dataclasses.field(default_factory=list)
    binary: str = ''
    features: list = dataclasses.field(default_factory=list)

    def describe(self):
        if self.skip:
            return self.skip
        base = ', '.join(self.items) if self.items else 'all'
        if self.binary:
            return f'{base} --bin {self.binary}'
        if self.features:
            base = f'{base} --features {",".join(self.features)}'
        if self.check_only:
            return f'{base} (+{len(self.check_only)} check-only)'
        return base


def posix(path):
    return str(path).replace('\\', '/')


def workspace(root, manifest_dir):
    """Package name, directory and path dependencies of each workspace member."""
    root = root.resolve()
    base = root / manifest_dir
    manifest = tomllib.loads((base / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']
    members, defaults = {}, set()
    for member in manifest['members']:
        directory = (base / member).resolve()
        package = tomllib.loads((directory / 'Cargo.toml').read_text(encoding='utf-8'))
        deps = set()
        tables = [package] + list(package.get('target', {}).values())
        for table in tables:
            for kind in ('dependencies', 'dev-dependencies', 'build-dependencies'):
                for spec in table.get(kind, {}).values():
                    if isinstance(spec, dict) and 'path' in spec:
                        deps.add(posix((directory / spec['path']).resolve().relative_to(root)))
        rel = posix(directory.relative_to(root))
        members[rel] = (package['package']['name'], deps)
        if member in manifest.get('default-members', manifest['members']):
            defaults.add(rel)
    return members, defaults


def dependants(members, dirs):
    """The members in dirs plus every member that depends on them, transitively."""
    found, todo = set(), list(dirs)
    while todo:
        current = todo.pop()
        for rel, (_, deps) in members.items():
            if rel not in found and (rel == current or current in deps):
                found.add(rel)
                todo.append(rel)
    return found


def owner(path, dirs):
    """The deepest of dirs containing path."""
    best = None
    for d in dirs:
        if (path == d or path.startswith(d + '/')) and (best is None or len(d) > len(best)):
            best = d
    return best


def under(path, entries):
    """Whether path is one of the files, or inside one of the directories (ending in /), in entries."""
    return any(path.startswith(e) if e.endswith('/') else path == e for e in entries)


def is_windows_only_host_dir(rel):
    """Whether a host workspace member directory requires Windows."""
    rel = posix(rel).rstrip('/')
    for prefix in WINDOWS_ONLY_HOST_PREFIXES:
        if prefix.endswith('/'):
            if rel.startswith(prefix):
                return True
        elif rel == prefix or rel.startswith(prefix + '/'):
            return True
    return False


def android_sdk_dir(root=ROOT, env=None):
    """Return an existing Android SDK root from env, client/local.properties, or ~/Android/Sdk."""
    env = os.environ if env is None else env
    for key in ('ANDROID_HOME', 'ANDROID_SDK_ROOT'):
        val = env.get(key, '').strip()
        if val and pathlib.Path(val).is_dir():
            return pathlib.Path(val).resolve()
    local_props = pathlib.Path(root) / 'client' / 'local.properties'
    if local_props.is_file():
        try:
            for line in local_props.read_text(encoding='utf-8', errors='replace').splitlines():
                stripped = line.strip()
                if stripped.startswith('sdk.dir='):
                    raw = stripped.split('=', 1)[1].strip().replace('\\:', ':').replace('\\\\', '\\')
                    if raw and pathlib.Path(raw).is_dir():
                        return pathlib.Path(raw).resolve()
        except OSError:
            pass
    default_sdk = pathlib.Path.home() / 'Android' / 'Sdk'
    if default_sdk.is_dir():
        return default_sdk.resolve()
    return None


def _is_i18n_input(path):
    return any(
        path.startswith(entry) if (entry.endswith('/') or entry.endswith('values')) else path == entry
        for entry in I18N_INPUTS
    )


def gradle_tests(root, sources):
    """Gradle --tests filters for the unit tests covering the changed app sources."""
    src = root / 'client/app/src'

    def qualified(path):
        parts = path.relative_to(src).parts
        # src/<set>/<java|kotlin>/<package...>/<Class>.<ext>
        return '.'.join(parts[2:-1] + (path.stem,))

    filters, classes = set(), set()
    for source in sources:
        path = root / posix(source)
        if path.relative_to(src).parts[0].startswith('test'):
            filters.add(qualified(path))
        else:
            classes.add(path.stem)
    if not classes:
        return sorted(filters), []

    # Prefer FooTest(s) over FooSomethingTest(s), independently for each edited class.
    exact, related, tests = {}, {}, []
    for path in src.glob('test*/**/*'):
        if path.suffix not in ('.java', '.kt'):
            continue
        match = re.fullmatch(r'(.*)Tests?', path.stem)
        if not match:
            continue
        name = match[1]
        if name in classes:
            exact.setdefault(name, []).append(path)
        for boundary in re.finditer(r'(?=[A-Z]\w*$)', name):
            prefix = name[:boundary.start()]
            if prefix in classes:
                related.setdefault(prefix, []).append(path)
        if re.fullmatch(r'\w*', name):
            tests.append(path)
    for cls in classes:
        filters.update(qualified(t) for t in exact.get(cls, related.get(cls, ())))

    # Fall back to whole-word references. Read each test at most once per plan, even
    # when hundreds of production classes changed. Keep finding *all* referring tests.
    pending = classes - exact.keys() - related.keys()
    uncovered = pending.copy()
    if pending:
        # A single literal search is cheaper than tokenizing the whole tree.
        words = {cls for cls in pending if re.fullmatch(r'\w+', cls)} if len(pending) > 1 else set()
        literals = {cls: re.compile(r'\b%s\b' % re.escape(cls)) for cls in pending - words}
        for test in tests:
            body = test.read_text(encoding='utf-8', errors='replace')
            found = words.intersection(re.findall(r'\w+', body)) if words else set()
            found.update(cls for cls, pattern in literals.items() if cls in body and pattern.search(body))
            if found:
                filters.add(qualified(test))
                uncovered.difference_update(found)
    return sorted(filters), sorted(uncovered)


def crate_check(name, kind, members, affected, edited=()):
    """Local runs test edits and compile their dependants. With no direct edit,
    e.g. a shared dependency outside this workspace, test every affected crate."""
    crates = {members[d][0] for d in affected}
    direct = {members[d][0] for d in edited if d in affected}
    tests = direct or crates
    return Check(name, kind, sorted(tests), check_only=sorted(crates - tests))


def plan(paths, root=ROOT, fast=False, local=False, platform=None):
    """The checks for a list of repository-relative paths, and the paths no check covers."""
    platform = sys.platform if platform is None else platform
    is_windows = platform == 'win32'
    paths = sorted({posix(p) for p in paths})
    # App, console, docs and tooling edits do not need either Cargo dependency graph.
    # The host also consumes Nightjar crates by path, so protocol edits need both.
    cargo_paths = [p for p in paths if not p.endswith('.md')
                   and not p.startswith(('client/app/', 'docs/', 'tools/', 'rust/web/', 'rust/release/'))]
    host = workspace(root, '.')[0] if cargo_paths else {}
    client, client_default = {}, set()
    if any(p.startswith(CLIENT_WORKSPACE + '/') for p in cargo_paths):
        client, client_default = workspace(root, CLIENT_WORKSPACE)
    host_paths = set(host).union(*(deps for _, deps in host.values()))
    interop = root / 'tests/interop'
    interop_in_host = 'tests/interop' in host

    host_dirs, client_dirs, wdk_drivers = set(), set(), set()
    app_sources, notes, release, release_paths, tools_paths = [], [], set(), [], []
    release_full = False
    client_all = service = gradle_all = web = tools = client_scripts = decky = interop_hit = arch_hit = i18n = code_map_hit = False
    for path in paths:
        hit = False
        if code_map.is_checked_doc(path):
            code_map_hit = True
            hit = True
            if path.startswith(code_map.SKILLS_DIR + '/'):
                tools = True
                tools_paths.append('tools/test_scaffold.py')
        if path.endswith('.md'):
            if not hit and not generated_docs.affected([path]):
                notes.append(path)
            continue
        if path.endswith(('.rs', '.java', '.kt', '.c', '.cpp', '.h', '.hpp', '.ts', '.svelte')):
            arch_hit = True
            hit = True
        if under(path, HOST_WIDE):
            host_dirs.update(host)
            hit = True
        d = owner(path, host_paths)
        if d:
            host_dirs.add(d)
            hit = True
            if d.startswith('rust/core') or d.startswith('rust/host'):
                interop_hit = True
        if path == 'rust/linux/limiter/src/file.rs' and 'rust/linux/io' in host:
            host_dirs.add('rust/linux/io')
        if path in SETUP_PATH_INPUTS and 'rust/setup' in host:
            host_dirs.add('rust/setup')
            hit = True
        for drv in WINDOWS_ONLY_DRIVER_DIRS:
            if path == drv or path.startswith(drv + '/'):
                wdk_drivers.add(pathlib.PurePosixPath(drv).name)
                hit = True
        if path in ('rust/core/src/update_recovery.rs', 'rust/core/src/update_files.rs', 'rust/core/src/state/file.rs') and 'rust/core/session' in host:
            host_dirs.add('rust/core/session')
            interop_hit = True
            hit = True
        d = owner(path, client)
        if d or under(path, CLIENT_WIDE):
            if d:
                client_dirs.add(d)
            else:
                client_all = True
            interop_hit = True
            hit = True
        if path.startswith('tests/interop/'):
            interop_hit = True
            hit = True
        if path.startswith('client/app/src/') and path.endswith(('.java', '.kt')):
            app_sources.append(path)
            hit = True
        elif under(path, GRADLE_WIDE):
            gradle_all = True
            hit = True
        if under(path, SERVICE_INPUTS):
            service = True
            hit = True
        if path.startswith('rust/web/'):
            web = True
            hit = True
        if under(path, RELEASE_INPUTS):
            if path.startswith('rust/release/'):
                release_paths.append(path)
            else:
                release_full = True
            hit = True
        if _is_i18n_input(path):
            i18n = True
            hit = True
        if path.startswith('tools/'):
            tools = True
            tools_paths.append(path)
            if path == 'tools/code_map.py':
                code_map_hit = True
            hit = True
        if (
            (path.startswith(('.github/workflows/', 'client/.github/workflows/')) and path.endswith(('.yml', '.yaml')))
            or path.startswith(('client/.github/scripts/', '.github/actions/'))
        ):
            tools = True
            tools_paths.append('tools/test_ci.py')
            hit = True
        # The metainfo's version list is tested against versionName there.
        if path.startswith('client/scripts/') or path == 'client/app/build.gradle' or path.endswith('.metainfo.xml'):
            client_scripts = True
            hit = True
        if path.startswith('client/decky/'):
            decky = True
            hit = True
        if not hit:
            if not generated_docs.affected([path]):
                notes.append(path)

    if release_full:
        release.update(release_suites(root))
    elif release_paths:
        release.update(select_python_tests(root, 'rust/release', release_paths, release_suites(root),
                                           RELEASE_SHARED_PLUMBING, local=local))
    tools_items = ['tools/test_*.py']
    if tools and local:
        all_tools = tool_suites(root)
        narrowed = select_python_tests(root, 'tools', tools_paths, all_tools,
                                       TOOLS_SHARED_PLUMBING, local=True)
        if narrowed and narrowed != sorted(all_tools):
            tools_items = narrowed
    checks = []
    local_tests = local and not fast
    if host_dirs:
        affected = dependants(host, host_dirs)
        # Windows host adapters call into the session crate alongside the
        # probe. Neither depends on the other, so include the portable
        # integration check even when only an adapter changed.
        workstation = not is_windows and 'rust/probes' in host and any(
            under(path, WORKSTATION_INPUTS + HOST_WIDE) for path in cargo_paths)
        if workstation:
            affected.add('rust/probes')
        if interop_in_host and interop_hit:
            affected.add('tests/interop')
        windows = {d for d in affected if not is_windows and is_windows_only_host_dir(d)}
        runnable = affected - windows
        if runnable:
            check = crate_check('host', 'host', host, runnable, host_dirs if local_tests else ())
            if 'rust/probes' in host_dirs and 'rust/probes' in runnable:
                check.features = ['butterpollo-probes/dev-probes']
            checks.append(check)
        if workstation:
            checks.append(Check('workstation', 'host', [host['rust/probes'][0]], binary='workstation_probe'))
        if windows:
            skipped = sorted(host[d][0] for d in windows)
            checks.append(Check('host-windows', 'host', skipped, skip='windows-only: ' + ', '.join(skipped)))
    if wdk_drivers:
        ordered_drivers = sorted(wdk_drivers)
        skip_reason = ('windows-only: ' if not is_windows else 'WDK build required (rust\\build.ps1): ') + ', '.join(ordered_drivers)
        checks.append(Check('drivers', 'driver', ordered_drivers, skip=skip_reason))
    if client_dirs or client_all:
        # A lock file change checks the default members; a crate changed with it still gets its own check.
        dirs = dependants(client, client_dirs) | (set(client_default) if client_all else set())
        edited = client_dirs if local_tests and not client_all else ()
        checks.append(crate_check('client-protocol', 'client', client, dirs, edited))
    if interop_hit and not interop_in_host:
        if (interop / 'Cargo.toml').is_file():
            if is_windows:
                checks.append(Check('interop', 'interop', ['tests/interop']))
            else:
                checks.append(Check('interop', 'interop', ['tests/interop'], skip='windows-only: tests/interop'))
        else:
            checks.append(Check('interop', 'interop', skip='tests/interop does not exist yet'))
    if service:
        if is_windows:
            checks.append(Check('service', 'service', ['butterpollo-service']))
        else:
            checks.append(Check('service', 'service', ['butterpollo-service'],
                                skip='windows-only: butterpollo-service'))
    if fast:
        if gradle_all or app_sources:
            checks.append(Check('app', 'gradle', skip='skipped in --fast'))
        if web:
            checks.append(Check('web', 'web', ['check']))
        if release:
            checks.append(Check('release-py', 'python', skip='skipped in --fast'))
        if tools:
            checks.append(Check('tools-py', 'tools', tools_items))
        if client_scripts:
            checks.append(Check('client-scripts', 'client_scripts', ['client/scripts/test_*.py', 'client/scripts/*.test.mjs']))
        if decky:
            checks.append(Check('decky', 'decky', ['client/decky/tests']))
        if i18n:
            checks.append(Check('i18n', 'i18n', ['tools/i18n.py check']))
        checks.append(Check('code-map', 'code_map',
                            [*code_map.MAPS, *code_map.AGENT_DOCS, f'{code_map.SKILLS_DIR}/*/SKILL.md']))
        checks.append(Check('arch-check', 'arch', ['tools/arch_check.py']))
        checks.append(Check('generated-docs', 'generated', [d.path for d in generated_docs.DOCS]))
        return checks, notes
    sdk_skip = ''
    if (gradle_all or app_sources) and not is_windows and android_sdk_dir(root) is None:
        sdk_skip = 'Android SDK unavailable (set ANDROID_HOME or ANDROID_SDK_ROOT)'
    if gradle_all:
        checks.append(Check('app', 'gradle', [], skip=sdk_skip))
    elif app_sources:
        filters, uncovered = gradle_tests(root, app_sources)
        if filters:
            checks.append(Check('app', 'gradle', filters, skip=sdk_skip))
        if uncovered:
            checks.append(Check('app-uncovered', 'gradle',
                                skip='no unit tests cover ' + ', '.join(uncovered)))
    if web:
        checks.append(Check('web', 'web', ['check', 'node --test', 'build']))
    if release:
        if is_windows:
            checks.append(Check('release-py', 'python', sorted(release)))
        else:
            portable_rel = [s for s in sorted(release) if s not in WINDOWS_ONLY_RELEASE_SUITES]
            win_rel = [s for s in sorted(release) if s in WINDOWS_ONLY_RELEASE_SUITES]
            if portable_rel:
                checks.append(Check('release-py', 'python', portable_rel))
            if win_rel:
                checks.append(Check('release-py-win', 'python', win_rel,
                                    skip='windows-only: ' + ', '.join(win_rel)))
    if tools:
        checks.append(Check('tools-py', 'tools', tools_items))
    if client_scripts:
        checks.append(Check('client-scripts', 'client_scripts', ['client/scripts/test_*.py', 'client/scripts/*.test.mjs']))
    if decky:
        checks.append(Check('decky', 'decky', ['client/decky/tests']))
    if i18n:
        checks.append(Check('i18n', 'i18n', ['tools/i18n.py check']))
    # A generated doc, its generator or its sources: is the doc still what they generate?
    generated = generated_docs.affected(paths)
    if generated:
        checks.append(Check('generated-docs', 'generated', [d.path for d in generated]))
    if code_map_hit:
        checks.append(Check('code-map', 'code_map',
                            [*code_map.MAPS, *code_map.AGENT_DOCS, f'{code_map.SKILLS_DIR}/*/SKILL.md']))
    if checks or arch_hit:
        checks.append(Check('arch-check', 'arch', ['tools/arch_check.py']))
    return checks, notes


def git(*args, root=ROOT):
    out = subprocess.run(['git', '-C', str(root), *args], capture_output=True, text=True, encoding='utf-8')
    if out.returncode:
        raise SystemExit(f'git {" ".join(args)} failed: {out.stderr.strip()}')
    return out.stdout


def changed(base, root=ROOT):
    merge_base = git('merge-base', 'HEAD', base, root=root).strip()
    files = git('diff', '--name-only', '--no-renames', '-z', merge_base, root=root)
    files += git('ls-files', '-z', '--others', '--exclude-standard', root=root)
    return merge_base, files.split('\0')[:-1]


def explicit_paths(paths, root=ROOT):
    """Expand directories like changed(): tracked files plus unignored new files.
    Preserve explicit filenames, including those deleted from the checkout."""
    files, directories = set(), set()
    for arg in paths:
        path = (root / posix(arg)).absolute()
        try:
            rel = pathlib.Path(os.path.normpath(path)).relative_to(root).as_posix()
        except ValueError:
            raise SystemExit(f'Path outside this checkout: {arg}') from None
        if path.is_dir():
            directories.add(rel)
        else:
            files.add(rel)
    if directories:
        listed = git('--literal-pathspecs', 'ls-files', '-z', '--cached', '--others',
                     '--exclude-standard', '--', *sorted(directories), root=root)
        files.update(listed.split('\0')[:-1])
    return sorted(files)


def worktree_name(root=ROOT):
    return root.resolve().name


STAMP = '.rubylight-checkout'


def _expand_short_path(text):
    if os.name != 'nt' or not text or '~' not in text:
        return text
    import ctypes
    buf = ctypes.create_unicode_buffer(32768)
    n = ctypes.windll.kernel32.GetLongPathNameW(text, buf, len(buf))
    if 0 < n < len(buf):
        return buf.value
    # Expand the deepest existing 8.3 ancestor when a leaf does not exist yet.
    p = pathlib.Path(text)
    tail = []
    for _ in range(len(p.parts)):
        parent = p.parent
        if parent == p:
            break
        tail.append(p.name)
        p = parent
        if p.exists():
            n = ctypes.windll.kernel32.GetLongPathNameW(str(p), buf, len(buf))
            if 0 < n < len(buf):
                return str(pathlib.Path(buf.value, *reversed(tail)))
            break
    return text


def path_key(path):
    raw = str(path).strip()
    text = _expand_short_path(os.path.normpath(raw) if raw else '')
    return os.path.normcase(os.path.normpath(text))


def same_path(a, b):
    return path_key(a) == path_key(b)


def local_packages(root=ROOT):
    """The names of every Cargo package in this checkout and its submodules: the ones Cargo
    builds from paths here and judges by modification time."""
    names = set()
    out = subprocess.run(['git', '-C', str(root), 'ls-files', '--recurse-submodules', '--', 'Cargo.toml', '*/Cargo.toml'],
                         capture_output=True, text=True, encoding='utf-8')
    for rel in out.stdout.splitlines():
        try:
            name = tomllib.loads((root / rel).read_text(encoding='utf-8')).get('package', {}).get('name')
        except (OSError, ValueError):
            continue
        if isinstance(name, str):
            names.add(name)
    return names


def fingerprint_dirs(target):
    """Where Cargo keeps its build records in a target dir, two layouts: the .fingerprint
    folders (<profile>, <triple>/<profile>, and the same below a nested target such as the
    service's <target>/service; entries <name>-<16 hex>) and, since Cargo 1.100, the build
    folders whose entries are <name>/<16 hex>, one folder per build with its fingerprint
    and outputs inside (the 2026-11-20 CI failure: no .fingerprint exists there)."""
    target = pathlib.Path(target)
    found = []
    for pattern in ('*/.fingerprint', '*/*/.fingerprint', '*/*/*/.fingerprint',
                    '*/build', '*/*/build', '*/*/*/build'):
        found += [p for p in target.glob(pattern) if p.is_dir()]
    return found


def stale_entries(directory, names):
    """The folders in one fingerprint_dirs entry that belong to the named packages."""
    pattern = re.compile('^(?:%s)-[0-9a-f]{16}$' % '|'.join(re.escape(n) for n in sorted(names)))
    if directory.name == '.fingerprint':
        return [e for e in directory.iterdir() if e.is_dir() and pattern.match(e.name)]
    # build/<name>/<16 hex>; the older layout's build/<name>-<16 hex> script folders match
    # neither part and stay (Cargo reruns them by their own fingerprints).
    return [unit for package in directory.iterdir() if package.is_dir() and package.name in names
            for unit in package.iterdir() if unit.is_dir() and re.fullmatch('[0-9a-f]{16}', unit.name)]


def invalidate(target, names):
    """Remove the builds of the named packages so Cargo rebuilds them, from either layout of
    fingerprint_dirs; the dependencies' (registry and git crates, keyed by version and
    source) stay warm."""
    if not names:
        return 0
    removed, left = 0, []
    for directory in fingerprint_dirs(target):
        for entry in stale_entries(directory, names):
            shutil.rmtree(entry, ignore_errors=True)
            if entry.exists():
                left.append(str(entry))
            else:
                removed += 1
    if left:
        raise RuntimeError(f'could not reset {len(left)} fingerprints in {target} (is another build using it?): {left[0]}')
    return removed


def claim_target(target, root=ROOT, previous_owner=None, owner_since=None):
    r"""Make a reused target dir safe for this checkout; returns how many fingerprints it removed.

    Cargo judges a path package fresh when none of its files is newer than its last build,
    with the files listed relative to the package root, and hashes the package's path
    relative to the workspace. Two checkouts of the same version therefore share artifact
    names in one target dir, and a checkout whose files are older than another checkout's
    last build there gets that build (2026-11-18 in C:\src\rl-target: `cannot find value
    MAX_BITRATE_KBPS` and `unresolved import rubylight_protocol::invite_uri`, both present
    in the checkout's source). So when the folder's last checkout was another one, or is
    unknown while it holds builds, this checkout's packages lose their fingerprints first.
    owner_since: when the slot's owner file was last written; C:\src\rl-quick.ps1 rewrites it
    without claiming the folder, so an owner file newer than the stamp means someone else
    may have built there since, whoever it names.
    """
    target = pathlib.Path(target)
    stamp = target / STAMP
    last = build_lock.read(stamp)
    mine = os.path.normpath(str(pathlib.Path(root).resolve()))
    others = [o for o in (last, previous_owner) if o and o.strip() and not same_path(o, mine)]
    if owner_since is not None and stamp.exists() and owner_since > stamp.stat().st_mtime + 1:
        others.append('another run since the last claim')
    unknown = last is None and target.is_dir() and bool(fingerprint_dirs(target))
    removed = invalidate(target, local_packages(root)) if others or unknown else 0
    target.mkdir(parents=True, exist_ok=True)
    stamp.write_text(mine, encoding='utf-8')
    return removed


def by_affinity(slots, root=ROOT):
    """This checkout's own slots first, then other checkouts' least recently used ones (their
    dependencies are warm), then never used ones."""
    def key(slot):
        owner_file = slot.path.with_suffix('.owner')
        owner = build_lock.read(owner_file) if owner_file.exists() else None
        if owner and same_path(owner, root):
            return (0, 0)
        if owner and owner.strip():
            return (1, owner_file.stat().st_mtime)
        return (2, 0)
    return sorted(slots, key=key)


def use_incremental(args=None, env=None):
    """Whether to use a checkout-pinned CARGO_INCREMENTAL=1 target slot instead of sccache."""
    env = os.environ if env is None else env
    raw = env.get('RUBYLIGHT_INCREMENTAL', '').strip()
    if raw == '0':
        return False
    if raw == '1':
        return True
    return bool(getattr(args, 'incremental', False))


def checkout_digest(root):
    resolved = path_key(pathlib.Path(root).resolve())
    return hashlib.sha256(resolved.encode('utf-8')).hexdigest()[:8]


def incremental_slot_name(root, kind):
    """Stable pool slot name pinned to one checkout so other worktrees never wipe its fingerprints."""
    slug = re.sub(r'[^A-Za-z0-9_-]+', '-', worktree_name(root)).strip('-') or 'checkout'
    bucket = 'client' if kind in ('client', 'interop') else 'host'
    return f'incr-{slug[:24]}-{checkout_digest(root)}-{bucket}'


def stage_groups(check, root, args):
    """The lanes a check takes, as (name, candidates) for StageLease."""
    lock_dir, pool = args.lock_directory, args.pool
    cargo = ('cargo', lambda: build_lock.cargo_lanes(lock_dir))
    if check.kind in ('host', 'service', 'client', 'interop'):
        if args.target_dir:
            # Two checks never build one folder at once: claiming and building are not atomic.
            folder = str(args.target_dir) + ('-client' if check.kind in ('client', 'interop') else '')
            return [cargo, ('target dir', lambda: [build_lock.HandleSlot(f'{folder}.lock')])]
        if use_incremental(args):
            pool_dir = pathlib.Path(pool) if pool else build_lock.pool_directory(lock_dir)
            slot_name = incremental_slot_name(root, check.kind)
            label = 'host target' if check.kind in ('host', 'service') else 'client target'
            return [cargo, (label, lambda: [build_lock.HandleSlot(pool_dir / f'{slot_name}.lock')])]
        if check.kind in ('host', 'service'):
            return [cargo, ('host target', lambda: by_affinity(build_lock.host_slots(lock_dir, pool), root))]
        return [cargo, ('client target', lambda: by_affinity(build_lock.client_slots(lock_dir, pool), root))]
    if check.kind == 'gradle':
        if args.target_dir:
            folder = f'{args.target_dir}-gradle'
            return [('gradle', lambda: build_lock.gradle_lanes(lock_dir)),
                    ('target dir', lambda: [build_lock.HandleSlot(f'{folder}.lock')])]
        pool_dir = pathlib.Path(pool) if pool else build_lock.pool_directory(lock_dir)
        return [('gradle', lambda: build_lock.gradle_lanes(lock_dir)),
                ('gradle target', lambda: [build_lock.HandleSlot(pool_dir / 'gradle-rust.lock')])]
    if check.kind == 'web':
        return [('web', lambda: build_lock.web_lanes(lock_dir))]
    return []


def stage_target(check, taken, root, target_dir=None):
    """The target dir of a Cargo or Gradle check, claimed for this checkout: its pool slot, else
    --target-dir (the client's and gradle's beside it, the service's inside it). None for other checks."""
    if check.kind not in ('host', 'service', 'client', 'interop', 'gradle'):
        return None
    slot = taken.get('host target') or taken.get('client target') or taken.get('gradle target')
    if slot is not None:
        return claim_slot(slot.path, root)
    if target_dir is None:
        return None
    target = pathlib.Path(target_dir)
    if check.kind in ('client', 'interop'):
        target = pathlib.Path(f'{target}-client')
    elif check.kind == 'gradle':
        target = pathlib.Path(f'{target}-gradle')
    claim_target(target, root)
    return target


def claim_slot(lock, root=ROOT):
    """Claim the pool slot of lock (<pool>\\<n>.lock, held by the caller) for this checkout and
    return its folder. C:\\src\\rl-env.ps1's Enter-RlSlot calls this too (`dev.py claim-slot`)."""
    lock = pathlib.Path(lock)
    owner_file = lock.with_suffix('.owner')
    previous = build_lock.read(owner_file) if owner_file.exists() else None
    since = owner_file.stat().st_mtime if owner_file.exists() else None
    target = lock.with_suffix('')
    owner_file.write_text(os.path.normpath(str(pathlib.Path(root).resolve())), encoding='utf-8')
    claim_target(target, root, previous, since)
    try:
        build_lock.prune_pool(lock.parent, keep=lock)
    except OSError:
        pass
    return target


def prepend_path(existing, dirs):
    seen, ordered = set(), []
    for entry in [*dirs, *(existing.split(os.pathsep) if existing else [])]:
        if not entry:
            continue
        text = str(entry)
        key = path_key(text)
        if key not in seen:
            seen.add(key)
            ordered.append(text)
    return os.pathsep.join(ordered)


def _is_msys_path(path):
    parts = [p.lower() for p in pathlib.Path(os.path.normpath(str(path))).parts]
    return 'msys64' in parts


def _is_windows_apps_path(path):
    return os.path.join('microsoft', 'windowsapps') in path_key(path)


def preferred_python(env=None):
    """Return a non-MSYS2 Windows Python when running under msys64, else sys.executable."""
    exe = sys.executable
    if os.name != 'nt' or not _is_msys_path(exe):
        return exe
    env = env or os.environ
    local = env.get('LOCALAPPDATA')
    if local:
        candidate = pathlib.Path(local) / 'Programs' / 'Python' / 'Python313' / 'python.exe'
        if candidate.is_file():
            return str(candidate)
    path_val = env.get('PATH', '')
    for entry in path_val.split(os.pathsep):
        if not entry or _is_msys_path(entry) or _is_windows_apps_path(entry):
            continue
        found = shutil.which('python', path=entry)
        if found and not _is_msys_path(found) and not _is_windows_apps_path(found):
            return found
    py_launcher = shutil.which('py', path=path_val)
    if py_launcher:
        try:
            res = subprocess.run([py_launcher, '-3.13', '-c', 'import sys; print(sys.executable)'],
                                 env=env, capture_output=True, text=True, timeout=5)
            resolved = res.stdout.strip().splitlines()[0].strip() if res.stdout.strip() else ''
            if res.returncode == 0 and resolved and pathlib.Path(resolved).is_file() and not _is_msys_path(resolved):
                return resolved
        except (OSError, subprocess.SubprocessError):
            pass
    return exe


def _python_dir(env):
    return str(pathlib.Path(preferred_python(env)).parent)


def tool_env(fast=False, lock_directory=None):
    env = build_lock.environ_copy()
    env['PATH'] = prepend_path(env.get('PATH', ''), [_python_dir(env)])
    if fast:
        env['NIGHTJAR_ALLOW_UNTRANSLATED'] = '1'
    else:
        env.pop('NIGHTJAR_ALLOW_UNTRANSLATED', None)
    if lock_directory is not None:
        env['RUBYLIGHT_LOCK_DIRECTORY'] = str(build_lock.lock_directory(lock_directory))
    return env


def apply_gnu_lld(env):
    if os.name != 'nt':
        return env
    if not shutil.which('ld.lld', path=env.get('PATH')):
        return env
    key = 'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS'
    current = env.get(key, '').strip()
    outer = env.pop('RUSTFLAGS', '').strip()
    env.pop('CARGO_ENCODED_RUSTFLAGS', None)
    if outer and not ('-fuse-ld=' in current and '-fuse-ld=' in outer):
        current = f'{current} {outer}'.strip()
    if '-fuse-ld=' not in current:
        current = f'{current} -Clink-arg=-fuse-ld=lld'.strip()
    env[key] = current
    return env


def _strip_target_dir_env(env):
    """Remove CARGO_TARGET_DIR and CARGO_BUILD_TARGET_DIR from env so sccache's Rust cache keys
    stay identical across target-pool slots. Callers pass `--target-dir` on Cargo's CLI instead."""
    for key in [k for k in env if k.upper() in ('CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR')]:
        env.pop(key, None)
    return env


def _ensure_sccache_server(wrapper, env):
    """Best-effort start of the sccache server detached from our process group / Windows job
    object so exiting this dev check never kills a shared sccache server used by concurrent builds."""
    server_env = dict(env)
    server_env.setdefault('SCCACHE_IDLE_TIMEOUT', '3600')
    if os.name != 'nt':
        if sys.platform.startswith('linux'):
            server_env.setdefault('SCCACHE_CACHE_SIZE', '40G')
        try:
            subprocess.run([wrapper, '--start-server'], env=server_env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           start_new_session=True, timeout=10)
        except (OSError, subprocess.SubprocessError):
            pass
        return
    flags = (
        getattr(subprocess, 'CREATE_BREAKAWAY_FROM_JOB', 0)
        | getattr(subprocess, 'CREATE_NO_WINDOW', 0)
        | getattr(subprocess, 'NORMAL_PRIORITY_CLASS', build_lock.NORMAL_PRIORITY_CLASS)
    )
    try:
        subprocess.run([wrapper, '--start-server'], env=server_env, stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       creationflags=flags, timeout=10)
    except (OSError, subprocess.SubprocessError):
        pass


def _is_sccache_wrapper(value):
    return bool(value) and pathlib.PureWindowsPath(value.replace('/', '\\')).stem.lower() == 'sccache'


def apply_sccache(env, start_server=False, incremental=False):
    """Enable sccache automatically when available on PATH, unless incremental or disabled."""
    if incremental or env.get('RUBYLIGHT_INCREMENTAL', '').strip() == '1':
        env['CARGO_INCREMENTAL'] = '1'
        for key in ('RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WRAPPER'):
            if _is_sccache_wrapper(env.get(key)):
                env.pop(key, None)
        return env
    if env.get('RUBYLIGHT_NO_SCCACHE', '').strip() == '1':
        return env
    if env.get('RUSTC_WRAPPER') or env.get('CARGO_BUILD_RUSTC_WRAPPER'):
        return env
    wrapper = shutil.which('sccache', path=env.get('PATH'))
    if not wrapper:
        return env
    env['RUSTC_WRAPPER'] = wrapper
    env['CARGO_INCREMENTAL'] = '0'
    if start_server:
        _ensure_sccache_server(wrapper, env)
    return env


def _msys_ucrt_dir(env):
    raw = env.get('RUBYLIGHT_MSYS_ROOT') or r'C:\msys64'
    root = pathlib.Path(raw)
    ucrt = root / 'ucrt64'
    if ucrt.is_dir():
        return ucrt
    if (root / 'bin' / 'gcc.exe').is_file():
        return root
    return ucrt


def _cargo_bin_dir(env):
    cargo_home = env.get('CARGO_HOME')
    base = pathlib.Path(cargo_home) if cargo_home else (pathlib.Path.home() / '.cargo')
    return base / 'bin'


def _pyrowave_dir(env):
    if env.get('BUTTERPOLLO_PYROWAVE_ROOT'):
        return pathlib.Path(env['BUTTERPOLLO_PYROWAVE_ROOT'])
    local = env.get('LOCALAPPDATA')
    base = pathlib.Path(local) if local else (pathlib.Path.home() / 'AppData' / 'Local')
    return base / 'ButterpolloRust' / 'sdk' / 'pyrowave-a32b05e0'


def host_env(target, lock_directory=None, fast=False, set_target_dir_env=False, incremental=False):
    env = _strip_target_dir_env(tool_env(fast=fast, lock_directory=lock_directory))
    sys_exe_dir = _python_dir(env)
    cargo_bin = _cargo_bin_dir(env)
    if os.name == 'nt':
        msys = _msys_ucrt_dir(env)
        pyrowave = _pyrowave_dir(env)
        required = (
            cargo_bin / 'cargo.exe',
            msys / 'bin' / 'gcc.exe',
            msys / 'include' / 'vulkan',
            pyrowave / 'share' / 'pyrowave-shared' / 'build-info.txt',
        )
        for need in required:
            if not need.exists():
                raise RuntimeError(f'rl-env: {need} is missing')
        env['RUSTUP_TOOLCHAIN'] = HOST_TOOLCHAIN
        env['PATH'] = prepend_path(env.get('PATH', ''), [sys_exe_dir, str(cargo_bin), str(msys / 'bin'), str(pyrowave / 'bin')])
        env['LIBCLANG_PATH'] = str(msys / 'bin')
        env['BUTTERPOLLO_VULKAN_INCLUDE'] = str(msys / 'include')
        env['BUTTERPOLLO_PYROWAVE_ROOT'] = str(pyrowave)
    else:
        env['RUSTUP_TOOLCHAIN'] = pinned_toolchain_channel()
        env['PATH'] = prepend_path(env.get('PATH', ''), [sys_exe_dir, str(cargo_bin)])
    shader_pool = (pathlib.Path(env[build_lock.POOL_ENV]).resolve()
                   if env.get(build_lock.POOL_ENV) else build_lock.pool_directory(lock_directory))
    env.setdefault('BUTTERPOLLO_SHADER_CACHE_DIR', str(shader_pool / 'shader-cache'))
    if set_target_dir_env and target is not None:
        env['CARGO_TARGET_DIR'] = str(target)
    env['CARGO_BUILD_JOBS'] = str(build_lock.cargo_jobs(lock_directory))
    threads = str(build_lock.nextest_threads())
    env.setdefault('NEXTEST_TEST_THREADS', threads)
    env.setdefault('RUST_TEST_THREADS', threads)
    env.setdefault('CARGO_PROFILE_DEV_DEBUG', '0')
    if lock_directory is not None or not env.get('RUBYLIGHT_LOCK_DIRECTORY'):
        env['RUBYLIGHT_LOCK_DIRECTORY'] = str(build_lock.lock_directory(lock_directory))
    return apply_sccache(apply_gnu_lld(env), start_server=True, incremental=incremental)


def client_env(target, fast=False, lock_directory=None, set_target_dir_env=False, incremental=False,
               start_server=True):
    env = _strip_target_dir_env(tool_env(fast=fast, lock_directory=lock_directory))
    sys_exe_dir = _python_dir(env)
    cargo_bin = _cargo_bin_dir(env)
    if os.name == 'nt':
        msys_bin = _msys_ucrt_dir(env) / 'bin'
        env['PATH'] = prepend_path(env.get('PATH', ''), [sys_exe_dir, str(cargo_bin), str(msys_bin)])
        env['LIBCLANG_PATH'] = str(msys_bin)
    else:
        env['RUSTUP_TOOLCHAIN'] = pinned_toolchain_channel()
        env['PATH'] = prepend_path(env.get('PATH', ''), [sys_exe_dir, str(cargo_bin)])
    if set_target_dir_env and target is not None:
        env['CARGO_TARGET_DIR'] = str(target)
    env['CARGO_BUILD_JOBS'] = str(build_lock.cargo_jobs(lock_directory))
    threads = str(build_lock.nextest_threads())
    env.setdefault('NEXTEST_TEST_THREADS', threads)
    env.setdefault('RUST_TEST_THREADS', threads)
    env.setdefault('CARGO_PROFILE_DEV_DEBUG', '0')
    return apply_sccache(apply_gnu_lld(env), start_server=start_server, incremental=incremental)


def interop_env(target, fast=False, lock_directory=None, set_target_dir_env=False, incremental=False):
    env = client_env(target, fast=fast, lock_directory=lock_directory,
                     set_target_dir_env=set_target_dir_env, incremental=incremental)
    if os.name == 'nt':
        msys = _msys_ucrt_dir(env)
        pyrowave = _pyrowave_dir(env)
        if (msys / 'include' / 'vulkan').is_dir():
            env.setdefault('BUTTERPOLLO_VULKAN_INCLUDE', str(msys / 'include'))
        if (pyrowave / 'bin').is_dir():
            env.setdefault('BUTTERPOLLO_PYROWAVE_ROOT', str(pyrowave))
            env['PATH'] = prepend_path(env.get('PATH', ''), [_python_dir(env), str(_cargo_bin_dir(env)), str(msys / 'bin'), str(pyrowave / 'bin')])
    return env


def service_env(target, fast=False, lock_directory=None, set_target_dir_env=False):
    env = client_env(pathlib.Path(target) / 'service', fast=fast, lock_directory=lock_directory,
                     set_target_dir_env=set_target_dir_env, start_server=False)
    for name in ('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS',
                 'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS',
                 'RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_INCREMENTAL',
                 'CARGO_PROFILE_DEV_DEBUG'):
        env.pop(name, None)
    return env


# Robolectric's native Windows SQLite opens <TEMP>\robolectric-<Class>_<Method><id>\...\computers4.db-wal;
# sandbox TEMP paths longer than ~45 chars push long test names past Win32 MAX_PATH (260).
GRADLE_TEMP_MAX_LEN = 45


def short_windows_temp(env):
    """Return a shorter existing Windows temp directory when TEMP/TMP exceeds GRADLE_TEMP_MAX_LEN."""
    if os.name != 'nt':
        return None
    temps = [v for k, v in env.items() if k.upper() in ('TEMP', 'TMP') and v]
    if not temps or max(len(v) for v in temps) <= GRADLE_TEMP_MAX_LEN:
        return None
    cur_max = max(len(v) for v in temps)
    candidates = []
    for var, suffix in (('LOCALAPPDATA', ('Temp',)), ('USERPROFILE', ('AppData', 'Local', 'Temp'))):
        val = next((v for k, v in env.items() if k.upper() == var and v), None)
        if val:
            candidates.append(pathlib.Path(val).joinpath(*suffix))
    for cand in candidates:
        text = str(cand)
        if len(text) < cur_max and cand.is_dir():
            return text
    return None


def gradle_env(fast=False, lock_directory=None, target=None):
    env = tool_env(fast=fast, lock_directory=lock_directory)
    env = {k: v for k, v in env.items() if k.upper() != 'CARGO_TARGET_DIR'}
    if target is not None:
        env['CARGO_TARGET_DIR'] = str(target)
    # Its Rust engine builds beside the Cargo stages: scale dynamically with active Cargo lanes.
    env['CARGO_BUILD_JOBS'] = str(build_lock.cargo_jobs(lock_directory))
    env.setdefault('CARGO_PROFILE_DEV_DEBUG', '0')
    if os.name == 'nt':
        extra = [str(p) for p in (_cargo_bin_dir(env), _msys_ucrt_dir(env) / 'bin') if p.is_dir()]
        if extra:
            env['PATH'] = prepend_path(env.get('PATH', ''), extra)
        apply_gnu_lld(env)
    else:
        extra = [str(p) for p in (_cargo_bin_dir(env),) if p.is_dir()]
        if extra:
            env['PATH'] = prepend_path(env.get('PATH', ''), extra)
        env.setdefault('RUSTUP_TOOLCHAIN', pinned_toolchain_channel())
        sdk = android_sdk_dir(env=env)
        if sdk is not None:
            env.setdefault('ANDROID_HOME', str(sdk))
            env.setdefault('ANDROID_SDK_ROOT', str(sdk))
    apply_sccache(env, start_server=True)
    short = short_windows_temp(env)
    if short:
        for key in [k for k in env if k.upper() in ('TEMP', 'TMP')]:
            env[key] = short
        env['TEMP'] = short
        env['TMP'] = short
    return env


# cmd takes at most 8191 characters on a command line ("Die Befehlszeile ist zu lang" with 170 test classes), and
# gradlew.bat hands the arguments on in a longer line: the JDK, JAVA_OPTS and GRADLE_OPTS come first.
CMD_LINE_LIMIT = 8191
# What else gradlew.bat's java line adds (java.exe, its default JVM options, the wrapper jar under the checkout, the
# main class) beyond the line here: about 140 characters, with room to spare.
GRADLEW_OVERHEAD = 400


def default_gradle_test_forks(cpus=None, memory_gb=None):
    """Parallel Robolectric test JVMs for local dev-check runs (each uses ~2 GB heap)."""
    override = os.environ.get('RUBYLIGHT_GRADLE_TEST_FORKS', '').strip()
    if override.isdigit() and int(override) > 0:
        return int(override)
    if os.environ.get('CI'):
        return None
    cpus = cpus or os.cpu_count() or 1
    memory_gb = build_lock.total_memory_gb() if memory_gb is None else memory_gb
    if cpus >= 12 and memory_gb >= 32:
        return 6
    if cpus >= 8 and memory_gb >= 24:
        return 4
    return None


def gradle_command(root, items, test_list_path=None, temp_dir=None, daemon=None, max_workers=None,
                   unit_test_forks=None, platform=None, app_build_dir=None):
    """The app tests for these classes (via --tests or -PrubylightTestList), or the whole suite + lint."""
    # By its full path: with NoDefaultCurrentDirectoryInExePath set, cmd
    # doesn't look in its working folder for a bare gradlew.bat.
    platform = sys.platform if platform is None else platform
    is_windows = platform == 'win32'
    if daemon is None:
        daemon = not (os.environ.get('CI') or os.environ.get('RUBYLIGHT_GRADLE_NO_DAEMON', '').strip() == '1')
    workers = max_workers if max_workers is not None else (2 if os.environ.get('CI') else 4)
    command = ['cmd', '/c', str(root / 'client' / 'gradlew.bat')] if is_windows else [str(root / 'client' / 'gradlew')]
    if not daemon:
        command.append('--no-daemon')
    command.append(f'--max-workers={workers}')
    forks = unit_test_forks if unit_test_forks is not None else default_gradle_test_forks()
    if forks and forks > 2:
        command.append(f'-PunitTestForks={forks}')
    if not is_windows and not os.environ.get('CI') and os.environ.get('RUBYLIGHT_ANDROID_ALL_ABIS', '').strip() != '1':
        command.append(f'-PabiFilters={ANDROID_DEV_ABI}')
        command.append(f'-PrustProfile={ANDROID_DEV_PROFILE}')
    if temp_dir:
        command.append(f'-Djava.io.tmpdir={temp_dir}')
    if app_build_dir is not None:
        command.append(f'-PrubylightAppBuildDir={app_build_dir}')
    command.append(GRADLE_TASK)
    if not items:
        return command + [GRADLE_LINT_TASK]
    filters = [a for t in items for a in ('--tests', t)]
    budget = CMD_LINE_LIMIT - GRADLEW_OVERHEAD - sum(len(os.environ.get(name, ''))
                                                     for name in ('JAVA_HOME', 'JAVA_OPTS', 'GRADLE_OPTS'))
    if test_list_path is None and len(subprocess.list2cmdline(command + filters)) <= budget:
        return command + filters
    if test_list_path is None:
        raise ValueError('test_list_path is required when Gradle test filters exceed command line budget')
    list_file = pathlib.Path(test_list_path)
    list_file.write_text('\n'.join(items) + '\n', encoding='utf-8')
    return command + [f'-PrubylightTestList={list_file}']


def parse_cargo_json_line(line):
    """Parse one line of `cargo --message-format=json`; returns (rendered_text, structured_line)."""
    stripped = line.lstrip()
    if not stripped.startswith('{'):
        return line, None
    try:
        data = json.loads(stripped)
    except ValueError:
        return line, None
    if not isinstance(data, dict) or 'reason' not in data:
        return line, None
    if data.get('reason') != 'compiler-message':
        return None, None
    msg = data.get('message') or {}
    rendered = msg.get('rendered') or ''
    level = msg.get('level') or ''
    summary = None
    if level in ('error', 'warning'):
        spans = msg.get('spans') or []
        primary = next((s for s in spans if s.get('is_primary')), None) or (spans[0] if spans else None)
        code = (msg.get('code') or {}).get('code')
        code_tag = f'[{code}]' if code else ''
        text = msg.get('message') or ''
        if primary:
            summary = (f"{primary.get('file_name', '<unknown>')}:{primary.get('line_start', 0)}:"
                       f"{primary.get('column_start', 0)}: {level}{code_tag}: {text}")
        else:
            summary = f'{level}{code_tag}: {text}'
    if rendered and not rendered.endswith('\n'):
        rendered += '\n'
    return rendered or None, summary


def _gradle_wrapper_version(root):
    props = root / 'client' / 'gradle' / 'wrapper' / 'gradle-wrapper.properties'
    try:
        m = re.search(r'gradle-([0-9][0-9A-Za-z.-]*)-(?:bin|all)\.zip', props.read_text(encoding='utf-8'))
        return m.group(1) if m else ''
    except OSError:
        return ''


def _has_compatible_gradle_daemon(root, temp_dir=None):
    """Return True if a GradleDaemon JVM matching this checkout's Gradle version and tmpdir is running."""
    if os.name != 'nt':
        return True
    version = _gradle_wrapper_version(root)
    ps = ("Get-CimInstance Win32_Process -Filter \"Name='java.exe'\" "
          "| ForEach-Object { $_.CommandLine }")
    shell = shutil.which('pwsh') or shutil.which('powershell')
    if not shell:
        return False
    try:
        probe = subprocess.run([shell, '-NoProfile', '-Command', ps],
                               capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=10)
    except (OSError, subprocess.SubprocessError):
        return False
    if probe.returncode != 0:
        return False
    want_tmp = f'-djava.io.tmpdir={temp_dir}'.lower() if temp_dir else None
    for line in probe.stdout.splitlines():
        low = line.lower()
        if 'org.gradle.launcher.daemon.bootstrap.gradledaemon' not in low:
            continue
        if version and version.lower() not in low:
            continue
        if '-xmx3072m' not in low:
            continue
        if want_tmp and want_tmp not in low:
            continue
        return True
    return False


def _ensure_gradle_daemon(root, env, temp_dir=None):
    """Ensure a compatible Gradle daemon exists outside our Windows job object so gradlew runs
    inside dev.py's job (cancelling active builds if dev.py is killed) while the warm daemon
    survives normal exits. Returns False if a breakaway daemon could not be confirmed/started,
    signalling the caller to fall back to --no-daemon so no shared daemon spawns inside our job."""
    if os.name != 'nt':
        return True
    if _has_compatible_gradle_daemon(root, temp_dir=temp_dir):
        return True
    cmd = ['cmd', '/c', str(root / 'client' / 'gradlew.bat'), '--daemon', '-q', 'help']
    if temp_dir:
        cmd.insert(-1, f'-Djava.io.tmpdir={temp_dir}')
    flags = (
        getattr(subprocess, 'CREATE_BREAKAWAY_FROM_JOB', 0)
        | getattr(subprocess, 'CREATE_NO_WINDOW', 0)
        | getattr(subprocess, 'NORMAL_PRIORITY_CLASS', build_lock.NORMAL_PRIORITY_CLASS)
    )
    try:
        res = subprocess.run(cmd, cwd=root / 'client', env=env, stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             creationflags=flags, timeout=60)
        return res.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def run(command, log, cwd, env=None, shell=False, json_messages=False):
    with open(log, 'a', encoding='utf-8', errors='replace') as f:
        f.write(f'\n== {command if isinstance(command, str) else " ".join(map(str, command))}\n')
        f.flush()
        if not shell:
            # Windows looks the program up on this process's PATH, not env's (client_env adds cargo).
            program = shutil.which(command[0], path=(env or os.environ).get('PATH'))
            if not program:
                f.write(f'{command[0]} is not on PATH\n')
                return 127
            command = [program, *command[1:]]
        try:
            if not json_messages:
                return wait_child(subprocess.Popen(command, cwd=cwd, env=env, shell=shell, stdout=f, stderr=subprocess.STDOUT))
            with subprocess.Popen(command, cwd=cwd, env=env, shell=shell,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                  text=True, encoding='utf-8', errors='replace') as proc:
                assert proc.stdout is not None
                for raw_line in proc.stdout:
                    rendered, _ = parse_cargo_json_line(raw_line)
                    if rendered:
                        f.write(rendered)
                return wait_child(proc)
        except OSError as error:
            f.write(f'{error}\n')
            return 127


def has_nextest(env=None):
    env = env or os.environ
    path = env.get('PATH')
    if shutil.which('cargo-nextest', path=path):
        return True
    cargo = shutil.which('cargo', path=path)
    if not cargo:
        return False
    try:
        res = subprocess.run([cargo, 'nextest', '--version'], env=env, capture_output=True, text=True, timeout=10)
        return res.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def nextest_args(root, profile=None):
    cfg = root / NEXTEST_CONFIG
    args = ['--config-file', str(cfg)] if cfg.is_file() else []
    selected = profile or os.environ.get('RUBYLIGHT_NEXTEST_PROFILE', '').strip()
    if selected and cfg.is_file():
        args += ['--profile', selected]
    return args


def doctest_crates(root, manifest_dir, crates):
    base = root / manifest_dir
    try:
        manifest = tomllib.loads((base / 'Cargo.toml').read_text(encoding='utf-8'))
    except (OSError, ValueError):
        return []
    members = manifest.get('workspace', {}).get('members')
    dirs = [base / m for m in members] if members is not None else [base]
    eligible = []
    by_name = {}
    for directory in dirs:
        try:
            pkg = tomllib.loads((directory / 'Cargo.toml').read_text(encoding='utf-8'))
        except (OSError, ValueError):
            continue
        name = pkg.get('package', {}).get('name')
        if not name:
            continue
        lib = pkg.get('lib') or {}
        if lib.get('doctest') is False:
            continue
        crate_types = lib.get('crate-type') or []
        if crate_types and all(ct in ('cdylib', 'staticlib') for ct in crate_types):
            continue
        lib_path = directory / (lib.get('path') or 'src/lib.rs')
        if lib_path.is_file():
            by_name[name] = True
    for crate in crates:
        if crate in by_name:
            eligible.append(crate)
    return eligible


def start_user_idle(root, env):
    if os.name != 'nt':
        return None
    idle = root / 'rust/release/user_idle.py'
    if not idle.is_file():
        return None
    try:
        out = subprocess.run([preferred_python(env), str(idle), 'begin'], cwd=root, env=env,
                             capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.SubprocessError):
        return None
    if out.returncode != 0:
        return None
    parts = out.stdout.strip().split()
    return (parts[0], parts[1]) if len(parts) >= 2 else None


def end_user_idle(root, env, mark):
    if not mark:
        return
    idle = root / 'rust/release/user_idle.py'
    if not idle.is_file():
        return
    try:
        subprocess.run([preferred_python(env), str(idle), 'end', *mark], cwd=root, env=env,
                       capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.SubprocessError):
        pass


def client_commands(root, crates, use_nextest=False, jobs=None, target=None, local=False, check_only=()):
    """cargo nextest/test and clippy for the changed client crates."""
    j = str(jobs if jobs is not None else build_lock.cargo_jobs())
    args = [a for crate in crates for a in ('-p', crate)]
    td = ['--target-dir', str(target)] if target is not None else []
    profile = 'local' if local else None
    if use_nextest:
        commands = [['cargo', 'nextest', 'run', *nextest_args(root, profile=profile), '--build-jobs', j, '--locked', *td, *args]]
        if not local:
            doc_crates = doctest_crates(root, CLIENT_WORKSPACE, crates)
            if doc_crates:
                doc_args = [a for crate in doc_crates for a in ('-p', crate)]
                commands.append(['cargo', 'test', '--doc', '-j', j, '--locked', *td, *doc_args])
    else:
        commands = [['cargo', 'test', '-j', j, '--locked', *td, *args]]
    commands.append(['cargo', 'clippy', '-j', j, '--all-targets', '--locked', *td,
                     '--message-format=json', *args, '--', '-D', 'warnings'])
    if check_only:
        dep_args = [a for crate in check_only for a in ('-p', crate)]
        commands.append(['cargo', 'check', '-j', j, '--tests', '--locked', *td,
                         '--message-format=json', *dep_args])
    return commands


_DISCOVER_SCRIPT = (
    'import collections, json, sys, unittest\n'
    'start, patterns = sys.argv[1], sys.argv[2:]\n'
    'loader = unittest.TestLoader()\n'
    'by_class, order = collections.defaultdict(list), []\n'
    'def walk(suite):\n'
    '    for item in suite:\n'
    '        if isinstance(item, unittest.TestSuite):\n'
    '            walk(item)\n'
    '        elif isinstance(item, unittest.TestCase):\n'
    '            cls = item.__class__\n'
    '            if cls.__module__ == "unittest.loader":\n'
    '                raise RuntimeError(item.id())\n'
    '            cid = f"{cls.__module__}.{cls.__qualname__}"\n'
    '            if cid not in by_class:\n'
    '                order.append(cid)\n'
    '            by_class[cid].append(item.id())\n'
    'for pat in patterns:\n'
    '    walk(loader.discover(start, pattern=pat))\n'
    'units = []\n'
    'for cid in order:\n'
    '    methods = by_class[cid]\n'
    '    if len(methods) <= 6:\n'
    '        units.append(cid)\n'
    '    else:\n'
    '        for i in range(0, len(methods), 5):\n'
    '            units.append(methods[i:i + 5])\n'
    'print(json.dumps(units))\n'
)


def _discover_unittest_targets(root, start_dir, patterns, env=None):
    """Discover runnable `module.TestCase` targets using unittest's own loader (exact handling of
    async tests, conditional classes, load_tests, imported bases, and 0-test helpers)."""
    py = preferred_python(env)
    child_env = dict(env or os.environ)
    child_env['PYTHONPATH'] = prepend_path(child_env.get('PYTHONPATH', ''), [str(root / start_dir)])
    try:
        res = subprocess.run([py, '-c', _DISCOVER_SCRIPT, str(root / start_dir), *patterns],
                             cwd=root, env=child_env, capture_output=True, text=True,
                             encoding='utf-8', errors='replace', timeout=30)
        if res.returncode == 0 and res.stdout.strip():
            data = json.loads(res.stdout.splitlines()[-1])
            if isinstance(data, list):
                return data
    except (OSError, subprocess.SubprocessError, ValueError):
        pass
    return None


def run_unittest_parallel(root, start_dir, patterns, log, env):
    """Run discovered unittest TestCase classes across parallel Python subprocesses."""
    py = preferred_python(env)
    targets = None if env.get('RUBYLIGHT_SERIAL_PYTEST', '').strip() == '1' else _discover_unittest_targets(root, start_dir, patterns, env)
    if targets is None or len(targets) <= 1:
        return all(run([py, '-m', 'unittest', 'discover', '-s', start_dir, '-p', pat],
                       log, root, env=env) == 0 for pat in patterns)
    workers = min(len(targets), max(2, min(4, (os.cpu_count() or 4) // 2)))
    child_env = dict(env)
    child_env['PYTHONPATH'] = prepend_path(child_env.get('PYTHONPATH', ''), [str(root / start_dir)])
    log_lock = threading.Lock()

    def run_target(target):
        names = [target] if isinstance(target, str) else list(target)
        cmd = [py, '-m', 'unittest', *names]
        proc = subprocess.Popen(cmd, cwd=root, env=child_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, encoding='utf-8', errors='replace')
        build_lock.lower_handle_priority(getattr(proc, '_handle', None))
        out, _ = proc.communicate()
        with log_lock, open(log, 'a', encoding='utf-8', errors='replace') as f:
            f.write(f'\n== {" ".join(cmd)}\n')
            if out:
                f.write(out)
                if not out.endswith('\n'):
                    f.write('\n')
        return proc.returncode == 0

    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(run_target, targets))
    return all(results)


def run_test_suite_cli(root, start_dir, pattern='test_*.py', jobs=None):
    """Run a unittest suite in parallel (for CI and local tooling runs), streaming a concise summary."""
    py = preferred_python(os.environ)
    env = dict(os.environ)
    targets = None if env.get('RUBYLIGHT_SERIAL_PYTEST', '').strip() == '1' else _discover_unittest_targets(root, start_dir, [pattern], env)
    if targets is None or len(targets) <= 1:
        res = subprocess.run([py, '-m', 'unittest', 'discover', '-s', start_dir, '-p', pattern, '-v'], cwd=root, env=env)
        return res.returncode
    workers = jobs if jobs and jobs > 0 else min(len(targets), max(2, min(8, os.cpu_count() or 4)))
    child_env = dict(env)
    child_env['PYTHONPATH'] = prepend_path(child_env.get('PYTHONPATH', ''), [str(root / start_dir)])
    started = time.monotonic()

    def run_target(target):
        names = [target] if isinstance(target, str) else list(target)
        cmd = [py, '-m', 'unittest', *names]
        t0 = time.monotonic()
        proc = subprocess.Popen(cmd, cwd=root, env=child_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, encoding='utf-8', errors='replace')
        build_lock.lower_handle_priority(getattr(proc, '_handle', None))
        out, _ = proc.communicate()
        label = target if isinstance(target, str) else f'{names[0].rsplit(".", 1)[0]}[{len(names)}]'
        return proc.returncode == 0, label, time.monotonic() - t0, out

    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(run_target, targets))
    failed = [r for r in results if not r[0]]
    for ok, label, took, out in results:
        if not ok:
            print(f'FAIL {label} ({took:.1f}s)\n{out}', flush=True)
    elapsed = time.monotonic() - started
    print(f'{start_dir}: {len(results) - len(failed)}/{len(results)} units passed in {elapsed:.1f}s ({workers} workers)', flush=True)
    return 1 if failed else 0


def web_dependencies(web, log, refresh=False, env=None):
    """Reuse only installs made successfully by this checker, for these inputs."""
    stamp = web / 'node_modules/.rubylight-dependencies.json'
    versions = {}
    for program in ('node', 'npm'):
        result = subprocess.run(f'{program} --version', cwd=web, env=env, shell=True, capture_output=True, text=True)
        if result.returncode:
            return False
        versions[program] = result.stdout.strip()
    inputs = {name: hashlib.sha256((web / name).read_bytes()).hexdigest()
              for name in ('package.json', 'package-lock.json')}
    environ = build_lock.environ_copy()
    config = {k: v for k, v in environ.items() if k.lower().startswith('npm_config_')}
    receipt = dict(inputs=inputs, versions=versions, platform=sys.platform,
                   node_env=environ.get('NODE_ENV'),
                   npm_config=hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest())
    configs = [web / '.npmrc', pathlib.Path.home() / '.npmrc']
    if environ.get('NPM_CONFIG_USERCONFIG'):
        configs.append(pathlib.Path(environ['NPM_CONFIG_USERCONFIG']))
    receipt['npmrc'] = [hashlib.sha256(p.read_bytes()).hexdigest() if p.exists() else None for p in configs]
    installed = web / 'node_modules/.package-lock.json'
    receipt['installed'] = hashlib.sha256(installed.read_bytes()).hexdigest() if installed.exists() else None
    try:
        if not refresh and receipt['installed'] and json.loads(stamp.read_text()) == receipt:
            return True
    except (OSError, ValueError):
        pass
    stamp.unlink(missing_ok=True)
    if run('npm ci --no-audit --no-fund', log, web, env=env, shell=True):
        return False
    receipt['installed'] = hashlib.sha256(installed.read_bytes()).hexdigest() if installed.exists() else None
    stamp.write_text(json.dumps(receipt, sort_keys=True), encoding='utf-8')
    return True


def execute(check, root, log, target, fresh_dependencies=False, fast=False, lock_directory=None,
            local=False, incremental=False):
    if not log.exists():
        log.write_text('', encoding='utf-8')
    incr = bool(incremental)
    profile = 'local' if local else None
    if check.kind == 'host':
        env = host_env(target, lock_directory=lock_directory, fast=fast, incremental=incr)
        jobs = str(build_lock.cargo_jobs(lock_directory))
        p_args = [a for c in check.items for a in ('-p', c)]
        features = ['--features', ','.join(check.features)] if check.features else []
        binary = ['--bin', check.binary] if check.binary else []
        if fast:
            cmd = ['cargo', 'check', *p_args, *features, *(binary or ['--tests']), '--locked', '-j', jobs,
                   '--target-dir', str(target), '--message-format=json']
            return run(cmd, log, root, env, json_messages=True) == 0
        if run(['cargo', 'fmt', *(p_args if local or binary else []), '--', '--check'], log, root, env) != 0:
            return False
        clippy_cmd = ['cargo', 'clippy', *p_args, *features, *(binary or ['--all-targets']), '--locked', '-j', jobs,
                      '--target-dir', str(target), '--message-format=json', '--', '-D', 'warnings']
        if run(clippy_cmd, log, root, env, json_messages=True) != 0:
            return False
        if check.check_only:
            dep_args = [a for c in check.check_only for a in ('-p', c)]
            dep_cmd = ['cargo', 'check', *dep_args, '--tests', '--locked', '-j', jobs,
                       '--target-dir', str(target), '--message-format=json']
            if run(dep_cmd, log, root, env, json_messages=True) != 0:
                return False
        use_nextest = has_nextest(env)
        if use_nextest:
            test_cmd = ['cargo', 'nextest', 'run', *nextest_args(root, profile=profile), *p_args, *features, *binary, '--locked',
                        '--build-jobs', jobs, '--target-dir', str(target)]
        else:
            test_cmd = ['cargo', 'test', *p_args, *features, *binary, '--locked', '-j', jobs, '--target-dir', str(target)]
        # Only the Windows idle monitor needs compilation outside the measured interval.
        if sys.platform == 'win32' and run([*test_cmd, '--no-run'], log, root, env) != 0:
            return False
        mark = start_user_idle(root, env)
        try:
            ok = run(test_cmd, log, root, env) == 0
            if ok and use_nextest and not local and not binary:
                doc_crates = doctest_crates(root, '.', check.items)
                if doc_crates:
                    doc_args = [a for c in doc_crates for a in ('-p', c)]
                    ok = run(['cargo', 'test', '--doc', *doc_args, '--locked', '-j', jobs,
                              '--target-dir', str(target)], log, root, env) == 0
            return ok
        finally:
            end_user_idle(root, env, mark)
    if check.kind == 'client':
        env = client_env(target, fast=fast, lock_directory=lock_directory, incremental=incr)
        jobs = str(build_lock.cargo_jobs(lock_directory))
        if fast:
            args = [a for crate in check.items for a in ('-p', crate)]
            cmd = ['cargo', 'check', '-j', jobs, '--tests', '--locked', '--target-dir', str(target),
                   '--message-format=json', *args]
            return run(cmd, log, root / CLIENT_WORKSPACE, env, json_messages=True) == 0
        for command in client_commands(root, check.items, use_nextest=has_nextest(env), jobs=int(jobs),
                                       target=target, local=local, check_only=check.check_only):
            if run(command, log, root / CLIENT_WORKSPACE, env,
                   json_messages='--message-format=json' in command) != 0:
                return False
        return True
    if check.kind == 'service':
        # Its own workspace, in a folder of this worktree's target dir; without a
        # developer's linker flags, as its release build (rust/service/build.ps1).
        env = service_env(target, fast=fast, lock_directory=lock_directory)
        service_target = pathlib.Path(target) / 'service'
        td = ['--target-dir', str(service_target)]
        jobs = str(build_lock.cargo_jobs(lock_directory))
        manifest = ['--manifest-path', str(root / SERVICE_WORKSPACE / 'Cargo.toml')]
        if fast:
            cmd = ['cargo', 'check', '-j', jobs, '--tests', '--locked', *td, '--message-format=json', *manifest]
            return run(cmd, log, root, env, json_messages=True) == 0
        use_nextest = has_nextest(env)
        test_cmd = (['cargo', 'nextest', 'run', *nextest_args(root), '--build-jobs', jobs, '--locked', *td, *manifest]
                    if use_nextest else ['cargo', 'test', '-j', jobs, '--locked', *td, *manifest])
        commands = [
            ['cargo', 'fmt', *manifest, '--', '--check'],
            ['cargo', 'clippy', '-j', jobs, '--all-targets', '--locked', *td, '--message-format=json',
             *manifest, '--', '-D', 'warnings'],
            test_cmd,
        ]
        if use_nextest and doctest_crates(root, SERVICE_WORKSPACE, ['butterpollo-service']):
            commands.append(['cargo', 'test', '--doc', '-j', jobs, '--locked', *td, *manifest])
        return all(run(command, log, root, env, json_messages='--message-format=json' in command) == 0
                   for command in commands)
    if check.kind == 'interop':
        env = interop_env(target, fast=fast, lock_directory=lock_directory, incremental=incr)
        td = ['--target-dir', str(target)]
        jobs = str(build_lock.cargo_jobs(lock_directory))
        manifest = ['--manifest-path', str(root / 'tests/interop/Cargo.toml')]
        if fast:
            cmd = ['cargo', 'check', '-j', jobs, '--tests', '--locked', *td, '--message-format=json', *manifest]
            return run(cmd, log, root, env, json_messages=True) == 0
        test_cmd = (['cargo', 'nextest', 'run', *nextest_args(root, profile=profile), '--build-jobs', jobs, '--locked', *td, *manifest]
                    if has_nextest(env) else ['cargo', 'test', '-j', jobs, '--locked', *td, *manifest])
        return run(test_cmd, log, root, env) == 0
    if check.kind == 'gradle':
        before = os.environ.get('TEMP'), os.environ.get('TMP')
        env = gradle_env(fast=fast, lock_directory=lock_directory, target=target)
        normalized = env.get('TEMP') if os.name == 'nt' and env.get('TEMP') and (env.get('TEMP'), env.get('TMP')) != before else None
        # Javac tracks incremental changes per checkout. A shared classes directory
        # can retain tests that only exist in the previous checkout, even under a lock.
        app_dir = None
        if local and target and not env.get('CI'):
            app_dir = pathlib.Path(target).resolve() / f'app-{checkout_digest(root)}'
        list_path = None
        try:
            try:
                command = gradle_command(root, check.items, temp_dir=normalized, app_build_dir=app_dir)
            except ValueError:
                fd, raw = tempfile.mkstemp(prefix='rubylight-tests-', suffix='.txt', dir=env.get('TEMP') or env.get('TMPDIR'))
                os.close(fd)
                list_path = pathlib.Path(raw)
                command = gradle_command(root, check.items, test_list_path=list_path,
                                         temp_dir=normalized, app_build_dir=app_dir)
            if '--no-daemon' not in command and not _ensure_gradle_daemon(root, env, temp_dir=normalized):
                prefix_len = 3 if sys.platform == 'win32' else 1
                command = [*command[:prefix_len], '--no-daemon', *command[prefix_len:]]
            return run(command, log, root / 'client', env) == 0
        finally:
            if list_path is not None:
                list_path.unlink(missing_ok=True)
    if check.kind == 'web':
        web = root / 'rust/web'
        env = tool_env(fast=fast, lock_directory=lock_directory)
        if not web_dependencies(web, log, fresh_dependencies, env=env):
            return False
        commands = ('npm run check',) if fast else ('npm run check', 'node --test "*.test.mjs"', 'npm run build')
        for command in commands:
            if run(command, log, web, env=env, shell=True):
                return False
        return True
    if check.kind == 'python':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        return run_unittest_parallel(root, 'rust/release', check.items, log, env)
    if check.kind == 'tools':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        patterns = ['test_*.py'] if check.items == ['tools/test_*.py'] else check.items
        return run_unittest_parallel(root, 'tools', patterns, log, env)
    if check.kind == 'client_scripts':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        if not run_unittest_parallel(root, 'client/scripts', ['test_*.py'], log, env):
            return False
        mjs_tests = sorted(p.relative_to(root).as_posix() for p in (root / 'client/scripts').glob('*.test.mjs'))
        if mjs_tests and shutil.which('node', path=env.get('PATH')):
            if run(['node', '--test', *mjs_tests], log, root, env=env) != 0:
                return False
        return True
    if check.kind == 'decky':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        if not run_unittest_parallel(root, 'client/decky/tests', ['test_*.py'], log, env):
            return False
        steam_test = root / 'client/decky/tests/steam.test.mjs'
        node_bin = shutil.which('node', path=env.get('PATH'))
        if steam_test.is_file() and node_bin:
            ver = subprocess.run([node_bin, '--version'], capture_output=True, text=True, env=env)
            m = re.match(r'^v(\d+)\.(\d+)', (ver.stdout or '').strip())
            node_ver = (int(m.group(1)), int(m.group(2))) if m else (0, 0)
            if (node_ver[0] == 22 and node_ver[1] >= 18) or node_ver >= (23, 6):
                node_cmd = [node_bin, '--test', str(steam_test)]
            elif (node_ver[0] == 22 and node_ver[1] >= 6) or (node_ver[0] == 23 and node_ver[1] < 6):
                node_cmd = [node_bin, '--experimental-strip-types', '--test', str(steam_test)]
            else:
                node_cmd = None
                log.write(f'== skipping {steam_test.name}: Node {ver.stdout.strip()} < 22.6 (needs native TS stripping)\n')
                log.flush()
            if node_cmd and run(node_cmd, log, root, env=env) != 0:
                return False
        return True
    if check.kind == 'generated':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        py = preferred_python(env)
        return run([py, str(root / 'tools/generated_docs.py'), '--check', *check.items],
                   log, root, env=env) == 0
    if check.kind == 'code_map':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        py = preferred_python(env)
        return run([py, str(root / 'tools/code_map.py'), 'check'], log, root, env=env) == 0
    if check.kind == 'arch':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        py = preferred_python(env)
        return run([py, str(root / 'tools/arch_check.py')], log, root, env=env) == 0
    if check.kind == 'i18n':
        env = tool_env(fast=fast, lock_directory=lock_directory)
        py = preferred_python(env)
        return run([py, str(root / 'tools/i18n.py'), 'check'], log, root, env=env) == 0
    raise ValueError(check.kind)


_ANSI_RE = log_digest.ANSI_RE


def extract_failure_lines(kind, log_text):
    """Extract structured `file:line:col` diagnostics and failing test names from a check log."""
    lines = [log_digest.strip_ansi(raw) for raw in log_text.splitlines()]
    out = []
    if kind in ('host', 'client', 'service', 'interop'):
        for i in range(len(lines)):
            if hit := log_digest.extract_rust_line(lines, i):
                out.append(hit)
    elif kind == 'gradle':
        for i in range(len(lines)):
            if hit := log_digest.extract_gradle_line(lines, i):
                out.append(hit)
    elif kind == 'web':
        for i in range(len(lines)):
            if hit := log_digest.extract_web_line(lines, i):
                out.append(hit)
    elif kind in ('python', 'tools', 'client_scripts', 'decky', 'code_map', 'arch', 'generated', 'i18n'):
        pending_test = None
        for line in lines:
            stripped = line.strip()
            if m := re.match(r'^(?:FAIL|ERROR):\s+(.+)$', stripped):
                pending_test = stripped
                out.append(stripped)
            elif m := re.match(r'^File "([^"]+)", line (\d+),', stripped):
                if pending_test:
                    out.append(f'{m.group(1)}:{m.group(2)}:1: {pending_test}')
                    pending_test = None
                else:
                    out.append(f'{m.group(1)}:{m.group(2)}:1')
            elif m := re.match(r'^((?:[A-Za-z]:)?[^\s:]+\.(?:md|py|rs|java|kt|ts|tsx|js|mjs|svelte|toml|gradle|c|cpp|cc|h|hpp|hh|json))(?::(\d+)(?::(\d+))?)?:\s*(.+)$', stripped):
                ln = m.group(2) or '1'
                col = m.group(3) or '1'
                out.append(f'{m.group(1)}:{ln}:{col}: {m.group(4)}')
            elif re.match(r'^(?:[✖✗]\s+|not ok \d+\s+-\s+)', stripped):
                out.append(stripped)
            elif stripped.startswith(('Stale:', 'AssertionError', 'RuntimeError:', 'SyntaxError:', 'ImportError:')):
                out.append(stripped)
    deduped = list(dict.fromkeys(out))
    if not deduped:
        tail = [line.strip() for line in lines if line.strip() and not line.startswith('== ')]
        deduped = tail[-10:]
    return deduped


def format_failure_digest(failed_items, max_lines=DIGEST_MAX_LINES):
    """Build a bounded (<= max_lines) diagnostic digest across failed checks."""
    if not failed_items or max_lines <= 0:
        return []
    blocks = []
    for check, log_path in failed_items:
        try:
            text = pathlib.Path(log_path).read_text(encoding='utf-8', errors='replace')
        except OSError:
            text = ''
        extracted = extract_failure_lines(check.kind, text)
        blocks.append((check.name, f'FAIL {check.name} ({log_path}):', extracted))
    return log_digest.format_bounded_digest(
        blocks,
        max_lines=max_lines,
        min_per_block=2,
        overflow_suffix=' in logs',
    )


def check_lane(check):
    if check.kind in ('host', 'client', 'service', 'interop'):
        return 'cargo'
    if check.kind in ('python', 'tools', 'client_scripts', 'decky'):
        return 'python'
    return check.kind


def main(argv=None):
    argv = sys.argv[1:] if argv is None else list(argv)
    if argv[:1] == ['cargo']:
        import dev_cargo  # it imports this module
        return dev_cargo.main(argv[1:])
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('command', choices=['check', 'claim-slot', 'test-suite'])
    parser.add_argument('suite_dir', nargs='?', help='test-suite: directory containing unittest files (e.g. tools, rust/release)')
    parser.add_argument('--pattern', default='test_*.py', help='test-suite: unittest filename glob (default: test_*.py)')
    parser.add_argument('--jobs', type=int, help='test-suite: parallel worker count')
    parser.add_argument('--slot', type=pathlib.Path, help="claim-slot: the slot's lock file, which the caller holds")
    parser.add_argument('--base', default='origin/main', help='compare against the merge base with this ref')
    parser.add_argument('--dry-run', action='store_true', help='print the plan only')
    parser.add_argument('--fast', action='store_true',
                        help='run static checks, cargo check --tests, and svelte-check only')
    parser.add_argument('--local', action='store_true',
                        help='fast inner-loop check: warm sccache target pool, nextest local profile, test edited crates + check dependants, narrow Python tests')
    parser.add_argument('--incremental', action='store_true',
                        help='use a checkout-pinned CARGO_INCREMENTAL=1 target slot instead of shared sccache slots')
    parser.add_argument('--log-dir', type=pathlib.Path)
    parser.add_argument('--target-dir', type=pathlib.Path)
    parser.add_argument('--paths', nargs='*', help='check these files or directories relative to the repository root')
    parser.add_argument('--keep-going', action='store_true', help='run remaining independent checks after a failure')
    parser.add_argument('--fresh-dependencies', action='store_true', help='force npm ci for web checks')
    parser.add_argument('--lock-directory', type=pathlib.Path, help='shared machine lock directory')
    parser.add_argument('--lock-timeout', type=float, default=1800, help='maximum build wait in seconds')
    parser.add_argument('--pool', type=pathlib.Path,
                        help='warm target pool (default: machine pool with the machine locks, else beside them)')
    args = parser.parse_args(argv)
    if args.lock_timeout < 0:
        parser.error('--lock-timeout must be nonnegative')
    root = ROOT
    if args.command == 'claim-slot':
        if not args.slot:
            parser.error('claim-slot needs --slot <pool>\\<n>.lock')
        print(claim_slot(args.slot, root))
        return 0
    if args.command == 'test-suite':
        if not args.suite_dir:
            parser.error('test-suite needs a directory (e.g. tools or rust/release)')
        build_lock.end_children_with_me()
        return run_test_suite_cli(root, args.suite_dir, pattern=args.pattern, jobs=args.jobs)
    if not args.dry_run:
        build_lock.end_children_with_me()
    if args.paths is None:
        merge_base, paths = changed(args.base, root)
        print(f'{len(paths)} changed files against {args.base} (merge base {merge_base[:9]})')
    else:
        paths = explicit_paths(args.paths, root)
    checks, unchecked = plan(paths, root, fast=args.fast, local=args.local)
    slot = 'a checkout-pinned incremental slot' if use_incremental(args) else 'a warm slot'
    where = str(args.target_dir) if args.target_dir else f'{slot} of {args.pool or build_lock.pool_directory(args.lock_directory)}'
    run_id = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ') + '-' + uuid.uuid4().hex[:8]
    base_log_root = (build_lock.lock_directory(args.lock_directory) / 'unified' / 'dev-check') if args.lock_directory else (
        LOG_ROOT if LOG_ROOT != _IMPORT_LOG_ROOT else default_log_root()
    )
    log_dir = (args.log_dir or base_log_root / worktree_name(root)) / run_id
    if unchecked:
        shown = ', '.join(unchecked[:8]) + (f' and {len(unchecked) - 8} more' if len(unchecked) > 8 else '')
        print(f'No check for {len(unchecked)} files (docs and the like): {shown}')
    if not checks:
        print('Nothing to check.')
        return 0
    if args.dry_run:
        print(f'Plan (Cargo target: {where}; logs in {log_dir}):')
        for check in checks:
            print(f'  {check.name:<16} {"SKIP" if check.skip else "run":<5} {check.describe()}')
            if check.check_only:
                print(f'  {"":<16} check {", ".join(check.check_only)}')
        return 0
    log_dir.mkdir(parents=True, exist_ok=True)
    rows = [None] * len(checks)
    targets = {}
    print_lock = threading.Lock()
    targets_lock = threading.Lock()
    stop_event = threading.Event()
    cargo_limit = max(1, build_lock.cargo_slots())
    cargo_sem = threading.Semaphore(cargo_limit)

    def safe_say(*a, **k):
        with print_lock:
            print(*a, **k)

    def run_one(idx, check):
        log = log_dir / f'{check.name}.log'
        if stop_event.is_set() and not args.keep_going:
            rows[idx] = (check.name, 'NOT RUN', '', '', 'earlier check failed')
            return False
        safe_say(f'-- {check.name}: {check.describe()}', flush=True)
        log.write_text('', encoding='utf-8')
        waited, start = 0.0, time.monotonic()
        try:
            # Each stage takes its own lanes; pure Python/static suites take none.
            groups = stage_groups(check, root, args)
            if groups:
                with StageLease(groups, args.lock_directory, f'dev {check.name} {root}',
                                args.lock_timeout, say=safe_say) as lease:
                    if stop_event.is_set() and not args.keep_going:
                        rows[idx] = (check.name, 'NOT RUN', '', '', 'earlier check failed')
                        return False
                    waited, start = lease.waited, time.monotonic()
                    target = stage_target(check, lease.taken, root, args.target_dir)
                    if target is not None:
                        with targets_lock:
                            targets[check.name] = str(target)
                        with log.open('a', encoding='utf-8') as out:
                            out.write(f'== target {target}\n')
                    ok = execute(check, root, log, target, args.fresh_dependencies,
                                 fast=args.fast, lock_directory=args.lock_directory,
                                 local=args.local, incremental=use_incremental(args))
            else:
                ok = execute(check, root, log, None, args.fresh_dependencies,
                             fast=args.fast, lock_directory=args.lock_directory,
                             local=args.local, incremental=use_incremental(args))
        except (OSError, RuntimeError) as error:
            with log.open('a', encoding='utf-8') as out:
                out.write(str(error) + '\n')
            ok = False
        if not ok and not args.keep_going:
            stop_event.set()
        rows[idx] = (check.name, 'PASS' if ok else 'FAIL', f'{time.monotonic() - start:.0f} s',
                     f'{waited:.0f} s' if waited >= 1 else '', check.describe() if ok else str(log))
        return ok

    def run_cargo(idx, check):
        if stop_event.is_set() and not args.keep_going:
            rows[idx] = (check.name, 'NOT RUN', '', '', 'earlier check failed')
            return False
        with cargo_sem:
            return run_one(idx, check)

    def run_lane(items):
        for idx, check in items:
            run_one(idx, check)

    cargo_items = []
    lane_queues = {}
    for idx, check in enumerate(checks):
        if check.skip:
            rows[idx] = (check.name, 'SKIP', '', '', check.describe())
            continue
        lane = check_lane(check)
        if lane == 'cargo':
            cargo_items.append((idx, check))
        else:
            lane_queues.setdefault(lane, []).append((idx, check))

    workers = max(1, len(lane_queues) + min(len(cargo_items), cargo_limit))
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(run_lane, items) for items in lane_queues.values()]
        futures += [pool.submit(run_cargo, idx, check) for idx, check in cargo_items]
        for future in futures:
            future.result()

    failed = any(row[1] == 'FAIL' for row in rows)
    print()
    print(f'{"check":<16} {"result":<7} {"time":>6} {"wait":>6}  detail')
    for name, result, took, wait, detail in rows:
        print(f'{name:<16} {result:<7} {took:>6} {wait:>6}  {detail}')
    if failed:
        failed_items = [(checks[idx], log_dir / f'{checks[idx].name}.log')
                        for idx, row in enumerate(rows) if row[1] == 'FAIL']
        digest = format_failure_digest(failed_items)
        if digest:
            print()
            for line in digest:
                print(line)
    print(f'Logs: {log_dir}')
    summary = dict(head=git('rev-parse', 'HEAD', root=root).strip(), worktree=str(root), paths=paths,
                   targets=targets, passed=not failed, checks=[dict(name=n, result=r, time=t, wait=w, detail=d)
                   for n, r, t, w, d in rows])
    (log_dir / 'summary.json').write_text(json.dumps(summary, indent=2) + '\n', encoding='utf-8')
    return 1 if failed else 0


if __name__ == '__main__':
    # A log redirected on Windows is cp1252: a test name or message outside it must not end the run.
    sys.stdout.reconfigure(errors='replace')
    sys.exit(main())
