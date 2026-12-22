"""GitHub CI status and check lane: inspect main or watch a pushed wip/** branch, emit bounded digests.

python tools/ci.py [branch] [--dispatch host,android,macos,ios,webos,tools|all] [--timeout SECONDS] [--no-wait] [--json]

Pushes nothing: push the branch yourself (`git push origin HEAD:wip/<topic>`).
When `branch` is omitted, defaults to the currently checked-out git branch (`main` is read-only:
--dispatch is refused on `main`, while status and --json digests work for `main` as well as `wip/**`).
A push to wip/** runs the host (rust-windows.yml), Nightjar (nightjar-android.yml,
nightjar-macos.yml, nightjar-ios.yml, nightjar-webos.yml) and tools (developer-tools.yml) workflows whose path filter
matches what the push changed, as on main: docs-only pushes run nothing. GitHub
compares a push with the branch's previous head, so a later push that changed
only docs starts nothing even when the branch as a whole needs CI; --dispatch
starts the named workflows on the branch anyway (workflow_dispatch ignores path
filters). On failures, fetches failed job log tails and emits a bounded <=40-line
structured failure digest (and machine-readable JSON with --json). Exit codes:
0 all runs passed, 1 a run failed or was cancelled, 2 no run to watch, 3 timed out.
"""
import argparse, json, pathlib, re, subprocess, sys, time
import log_digest

ROOT = pathlib.Path(__file__).resolve().parents[1]
REPO = 'RamazanKara/Rubylight'
DIGEST_MAX_LINES = log_digest.DIGEST_MAX_LINES
WORKFLOWS = {
    'host': 'rust-windows.yml',
    'android': 'nightjar-android.yml',
    'macos': 'nightjar-macos.yml',
    'ios': 'nightjar-ios.yml',
    'webos': 'nightjar-webos.yml',
    'tools': 'developer-tools.yml',
}
WORKFLOW_NAMES = {
    'host': 'Rubylight Windows',
    'android': 'Nightjar Android',
    'macos': 'Nightjar macOS',
    'ios': 'Nightjar iOS',
    'webos': 'Nightjar webOS',
    'tools': 'Developer workflow checks',
}
_ANSI_RE = log_digest.ANSI_RE
_ISO_TS_RE = log_digest.ISO_TS_RE


def run(*command, check=True):
    out = subprocess.run(command, capture_output=True, text=True, encoding='utf-8', cwd=ROOT)
    if check and out.returncode:
        raise SystemExit(f'{" ".join(command)} failed: {(out.stderr or out.stdout).strip()}')
    return out.stdout


def gh(*args, check=True):
    return run('gh', '-R', REPO, *args, check=check)


def glob_regex(pattern):
    """GitHub's filter pattern syntax: ** crosses folders (**/ also matches none), * and ? do not."""
    out, i = '', 0
    while i < len(pattern):
        if pattern.startswith('**/', i):
            out += '(?:.*/)?'
            i += 3
        elif pattern.startswith('**', i):
            out += '.*'
            i += 2
        elif pattern[i] == '*':
            out += '[^/]*'
            i += 1
        elif pattern[i] == '?':
            out += '[^/]'
            i += 1
        else:
            out += re.escape(pattern[i])
            i += 1
    return re.compile(out + r'\Z')


def path_filter(workflow):
    """The push trigger's branch patterns and path patterns (None: every path)."""
    import yaml
    data = yaml.safe_load((ROOT / '.github/workflows' / workflow).read_text(encoding='utf-8'))
    on = data.get('on', data.get(True)) or {}
    push = on.get('push') or {}
    return push.get('branches') or [], push.get('paths')


def triggers(patterns, files):
    """Whether a push changing files runs a workflow with these path patterns (the last match wins)."""
    if patterns is None:
        return bool(files)
    compiled = [(p.startswith('!'), glob_regex(p.lstrip('!'))) for p in patterns]
    for name in files:
        included = False
        for negated, regex in compiled:
            if regex.match(name):
                included = not negated
        if included:
            return True
    return False


def branch_matches(patterns, branch):
    return any(glob_regex(p).match(branch) for p in patterns)


def expected(branch, files):
    """The workflows a push of these files to branch starts, by their push filters."""
    found = []
    for key, workflow in WORKFLOWS.items():
        branches, paths = path_filter(workflow)
        if branch_matches(branches, branch) and triggers(paths, files):
            found.append(key)
    return found


def current_branch():
    """Return the currently checked-out local branch name (or 'main' when detached)."""
    name = run('git', 'rev-parse', '--abbrev-ref', 'HEAD', check=False).strip()
    return name if name and name != 'HEAD' else 'main'


def remote_head(branch):
    line = run('git', 'ls-remote', 'origin', f'refs/heads/{branch}').strip()
    return line.split()[0] if line else None


def branch_files(sha):
    """Files the branch changes against main (a hint: GitHub filters each push on its own diff)."""
    run('git', 'fetch', '-q', 'origin', 'main', check=False)
    base = run('git', 'merge-base', 'origin/main', sha, check=False).strip()
    if not base:
        return None
    return [f for f in run('git', 'diff', '--name-only', '--no-renames', base, sha).splitlines() if f]


def runs_for(branch, sha):
    fields = 'databaseId,workflowName,headSha,status,conclusion,event,url,createdAt,updatedAt'
    data = json.loads(gh('run', 'list', '--branch', branch, '--limit', '50', '--json', fields) or '[]')
    return [r for r in data if r['headSha'] == sha]


def failed_jobs_detail(run_id):
    """Return failed jobs for a run with conclusion and failed step names."""
    data = json.loads(gh('run', 'view', str(run_id), '--json', 'jobs', check=False) or '{}')
    out = []
    for job in data.get('jobs', []):
        conclusion = job.get('conclusion')
        if conclusion not in ('success', 'skipped', None):
            steps = [
                s['name']
                for s in job.get('steps', [])
                if s.get('conclusion') not in ('success', 'skipped', None) and s.get('name')
            ]
            out.append({
                'name': job.get('name', ''),
                'conclusion': conclusion or '',
                'failed_steps': steps,
            })
    return out


def failed_jobs(run_id):
    return [j['name'] for j in failed_jobs_detail(run_id)]


def parse_failed_log(raw_text):
    """Parse `gh run view <id> --log-failed` output into {job_name: [clean_line, ...]}."""
    if not raw_text or not raw_text.strip():
        return {}
    stripped_whole = raw_text.strip()
    if stripped_whole.startswith('{') and stripped_whole.endswith('}'):
        try:
            parsed = json.loads(stripped_whole)
            if isinstance(parsed, dict) and set(parsed.keys()) <= {'jobs'}:
                return {}
        except ValueError:
            pass
    by_job = {}
    for raw in raw_text.splitlines():
        line = _ANSI_RE.sub('', raw).rstrip('\r')
        parts = line.split('\t', 2)
        if len(parts) == 3:
            job_name, _step_name, body = parts
        elif len(parts) == 2:
            job_name, body = parts
        else:
            job_name, body = '', line
        body = _ISO_TS_RE.sub('', body)
        by_job.setdefault(job_name.strip(), []).append(body)
    return by_job


def fetch_failed_logs(run_id):
    raw = gh('run', 'view', str(run_id), '--log-failed', check=False)
    return parse_failed_log(raw)


def extract_log_diagnostics(lines, tail_fallback=8):
    """Extract high-signal failure diagnostics (or a clean log tail) from CI job log lines."""
    return log_digest.extract_ci_diagnostics(lines, tail_fallback=tail_fallback)


def format_failure_digest(failed_entries, max_lines=DIGEST_MAX_LINES):
    """Build a bounded (<= max_lines) diagnostic digest across failed CI runs and jobs."""
    if not failed_entries or max_lines <= 0:
        return []
    blocks = []
    for workflow, url, jobs_detail, logs_by_job in failed_entries:
        if jobs_detail:
            for job in jobs_detail:
                jname = job['name']
                job_lines = logs_by_job.get(jname) or (logs_by_job.get('') if len(jobs_detail) == 1 else None) or []
                extracted = extract_log_diagnostics(job_lines)
                if not extracted and job.get('failed_steps'):
                    extracted = [f'failed step: {step}' for step in job['failed_steps']]
                header = f'FAIL {workflow} / {jname} ({url}):' if jname else f'FAIL {workflow} ({url}):'
                blocks.append((f'{workflow}/{jname}' if jname else workflow, header, extracted))
        elif logs_by_job:
            for jname, job_lines in logs_by_job.items():
                extracted = extract_log_diagnostics(job_lines)
                header = f'FAIL {workflow} / {jname} ({url}):' if jname else f'FAIL {workflow} ({url}):'
                blocks.append((f'{workflow}/{jname}' if jname else workflow, header, extracted))
        else:
            blocks.append((workflow, f'FAIL {workflow} ({url}):', []))
    return log_digest.format_bounded_digest(
        blocks,
        max_lines=max_lines,
        min_per_block=1,
        overflow_suffix='; see run URL',
    )


def _run_payload(workflow_name, run_info, failed_jobs_list=None):
    result = run_info['conclusion'] or run_info['status']
    return {
        'workflow': workflow_name,
        'database_id': run_info['databaseId'],
        'status': run_info['status'],
        'conclusion': run_info.get('conclusion') or '',
        'result': result,
        'event': run_info.get('event') or '',
        'seconds': seconds(run_info),
        'url': run_info['url'],
        'failed_jobs': failed_jobs_list if failed_jobs_list is not None else [],
    }


def _emit_json(payload):
    print(json.dumps(payload, indent=2))


def seconds(run_info):
    from datetime import datetime
    try:
        start = datetime.fromisoformat(run_info['createdAt'].replace('Z', '+00:00'))
        end = datetime.fromisoformat(run_info['updatedAt'].replace('Z', '+00:00'))
        return int((end - start).total_seconds())
    except (KeyError, ValueError):
        return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('branch', nargs='?', default=None,
                        help='branch on origin to inspect (defaults to the current git branch)')
    parser.add_argument('--dispatch', default='', help='start these workflows on the branch: ' + ','.join(WORKFLOWS) + ' or all')
    parser.add_argument('--timeout', type=float, default=5400, help='give up watching after this many seconds')
    parser.add_argument('--settle', type=float, default=90, help='how long to wait for expected runs to appear')
    parser.add_argument('--poll', type=float, default=30)
    parser.add_argument('--no-wait', action='store_true', help='print the runs found so far and exit')
    parser.add_argument('--json', action='store_true', dest='json_output',
                        help='emit machine-readable JSON summary with bounded failure digest')
    parser.add_argument('--digest-lines', type=int, default=DIGEST_MAX_LINES,
                        help=f'maximum lines in failure digest (default {DIGEST_MAX_LINES}, 0 disables log fetch)')
    args = parser.parse_args(argv)
    if args.digest_lines < 0:
        parser.error('--digest-lines must be nonnegative')
    raw_branch = args.branch if args.branch is not None else current_branch()
    branch = raw_branch.removeprefix('refs/heads/').removeprefix('origin/')
    if branch == 'main' and args.dispatch:
        parser.error('main has its own CI; --dispatch is only for wip/** branches')
    as_json = args.json_output

    def say(*a, **k):
        if not as_json:
            print(*a, **k)

    sha = remote_head(branch)
    if not sha:
        msg = f'origin has no branch {branch}; push it first (this tool pushes nothing).'
        if as_json:
            _emit_json({
                'branch': branch, 'sha': None, 'status': 'no_branch', 'exit_code': 2,
                'error': msg, 'expected': [], 'missing': [], 'runs': [], 'failure_digest': [],
            })
        else:
            print(msg)
        return 2
    say(f'{branch} at {sha[:9]} on origin')
    wanted = [w for w in (WORKFLOWS if args.dispatch == 'all' else args.dispatch.split(',')) if w]
    unknown = [w for w in wanted if w not in WORKFLOWS]
    if unknown:
        parser.error(f'unknown workflow {unknown[0]}; choose from {", ".join(WORKFLOWS)} or all')
    before = set()
    if wanted:
        # Runs of an earlier dispatch on the same head are not this one's.
        before = {r['databaseId'] for r in runs_for(branch, sha)}
        for key in wanted:
            gh('workflow', 'run', WORKFLOWS[key], '--ref', branch)
            say(f'started {WORKFLOWS[key]} on {branch}')
        hint = wanted
    else:
        if branch == 'main':
            hint = []
        else:
            files = branch_files(sha)
            hint = expected(branch, files) if files is not None else []
            if not branch_matches(path_filter(WORKFLOWS['host'])[0], branch):
                say(f'{branch} is not a wip/** branch: pushes to it start no CI here; use --dispatch.')
            say('expected by the path filters: ' + (', '.join(WORKFLOWS[k] for k in hint) or 'none (docs only)'))
    want_names = {WORKFLOW_NAMES[k] for k in hint}
    expected_names = sorted(want_names)
    started = time.monotonic()
    last = None
    while True:
        found = runs_for(branch, sha)
        if wanted:
            found = [r for r in found if r['event'] == 'workflow_dispatch' and r['databaseId'] not in before]
        # The newest run per workflow (a re-run or a later dispatch replaces it).
        latest = {}
        for r in sorted(found, key=lambda r: r['createdAt']):
            latest[r['workflowName']] = r
        state = sorted((n, r['status'], r['conclusion']) for n, r in latest.items())
        if state != last:
            for n, status, conclusion in state:
                say(f'  {n}: {conclusion or status}', flush=True)
            last = state
        missing = want_names - set(latest)
        settled = time.monotonic() - started >= args.settle
        done = all(r['status'] == 'completed' for r in latest.values())
        if args.no_wait or (latest and done and (not missing or settled)) or (not latest and settled):
            break
        if time.monotonic() - started >= args.timeout:
            msg = f'timed out after {args.timeout:g} s'
            if as_json:
                _emit_json({
                    'branch': branch, 'sha': sha, 'status': 'timeout', 'exit_code': 3,
                    'error': msg, 'expected': expected_names, 'missing': sorted(missing),
                    'runs': [_run_payload(n, r) for n, r in sorted(latest.items())],
                    'failure_digest': [],
                })
            else:
                print(msg)
            return 3
        time.sleep(args.poll)
    if not latest:
        msg = (f'No workflow ran for {sha[:9]}. GitHub filters each push by what that push changed: '
               f'use --dispatch {",".join(hint) or "all"} to run them anyway.')
        if as_json:
            _emit_json({
                'branch': branch, 'sha': sha, 'status': 'no_runs', 'exit_code': 2,
                'error': msg, 'expected': expected_names, 'missing': sorted(missing),
                'runs': [], 'failure_digest': [],
            })
        else:
            print(msg)
        return 2
    if missing and not args.no_wait:
        say('Not started: ' + ', '.join(sorted(missing)) + ' (the last push did not touch their paths; --dispatch runs them).')
    say()
    say(f'{"workflow":<28} {"result":<10} {"time":>6}  url')
    bad = False
    run_payloads = []
    failed_entries = []
    for name, r in sorted(latest.items()):
        result = r['conclusion'] or r['status']
        is_failed = r['status'] == 'completed' and result not in ('success', 'skipped', 'neutral')
        bad |= is_failed
        say(f'{name:<28} {result:<10} {seconds(r):>5}s  {r["url"]}')
        jobs_detail = []
        if is_failed:
            jobs_detail = failed_jobs_detail(r['databaseId'])
            for job in jobs_detail:
                say(f'    failed job: {job["name"]}')
            logs_by_job = fetch_failed_logs(r['databaseId']) if args.digest_lines > 0 else {}
            failed_entries.append((name, r['url'], jobs_detail, logs_by_job))
        run_payloads.append(_run_payload(name, r, jobs_detail))
    digest = format_failure_digest(failed_entries, max_lines=args.digest_lines) if failed_entries else []
    if digest and not as_json:
        print()
        for line in digest:
            print(line)
    in_progress = args.no_wait and not all(r['status'] == 'completed' for r in latest.values())
    if in_progress:
        exit_code = 0
        overall = 'in_progress'
    elif bad:
        exit_code = 1
        overall = 'failed'
    elif missing and not args.no_wait:
        exit_code = 2
        overall = 'missing'
    else:
        exit_code = 0
        overall = 'passed'
    if as_json:
        _emit_json({
            'branch': branch,
            'sha': sha,
            'status': overall,
            'exit_code': exit_code,
            'expected': expected_names,
            'missing': sorted(missing),
            'runs': run_payloads,
            'failure_digest': digest,
        })
    return exit_code


if __name__ == '__main__':
    sys.exit(main())
