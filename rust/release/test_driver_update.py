import json, os, pathlib, re, subprocess, sys, tempfile, types, unittest
from unittest.mock import patch
import yaml
import driver_update as du

ROOT = pathlib.Path(__file__).resolve().parents[2]
WORKFLOW = '.github/workflows/driver-update.yml'


def workflow(name):
    return yaml.safe_load((ROOT / name).read_text(encoding='utf-8'))


class Reading(unittest.TestCase):
    def test_driver_versions_compare_as_numbers(self):
        self.assertGreater(du.version('8.0.1.8500'), du.version('8.0.1.999'))
        self.assertGreater(du.version('8.0.2.1'), du.version('8.0.1.8500'))
        inf = '[Version]\r\nDriverVer = 12/22/2026,8.0.1.8523\r\n; DriverVer = 01/01/2026,1.0.0.0\r\n'
        for encoding in ('utf-8', 'utf-8-sig', 'utf-16'):
            self.assertEqual(du.inf_version(inf.encode(encoding)), '8.0.1.8523', encoding)

    def test_the_version_is_the_hosts_and_the_publishers_are_the_drivers_own(self):
        lock = '[[package]]\nname = "butterpollo-audio"\nversion = "1.0.0"\n\n[[package]]\nname = "butterpollo"\nversion = "8.0.2"\n'
        self.assertEqual(du.locked_version(lock), '8.0.2')
        self.assertEqual(du.locked_version(lock.replace('\n', '\r\n')), '8.0.2')
        listed = ('Microsoft PnP Utility\n\nPublished Name:     oem9.inf\nOriginal Name:      other.inf\nSigner Name:        Microsoft\n\n'
                  'Published Name:     oem12.inf\nOriginal Name:      rubylight_vgamepad.inf\nSigner Name:        Somebody\n\n'
                  'Published Name:     oem14.inf\nOriginal Name:      rubylight_vdisplay.inf\nSigner Name:        \nAttributes:         Legacy\n')
        self.assertEqual(du.driver_publishers(listed), {'gamepad': {'Somebody'}, 'display': {''}})

    def test_setup_log_problems_are_its_warnings_errors_and_notes(self):
        log = ('[   0.001] Rubylight setup 8.0.1 (unix time 1)\n[   0.410] warning: a device was skipped\n'
               '[  12.000] note: The service name could not be updated\n[  13.250] exit code 3010\n'
               '[  13.251] no warning: here\n')
        self.assertEqual(du.setup_problems(log), ['warning: a device was skipped', 'note: The service name could not be updated'])
        self.assertEqual(du.setup_problems(log, (r'device was skipped', r'^note: The service')), [])
        self.assertEqual(du.restart_reasons(log), ['[  13.250] exit code 3010'])

    def test_host_log_problems_leave_out_what_the_earlier_version_logged_too(self):
        old = '2026-12-22T01:00:00.000001Z  WARN butterpollo_x: sink 4 of 12 is gone\n'
        log = (old + '2026-12-22T02:00:00.000001Z  INFO butterpollo: started\n'
               '2026-12-22T02:00:01.000001Z  WARN butterpollo_x: sink 7 of 9 is gone\n'
               '2026-12-22T02:00:02.000001Z  WARN butterpollo: no graphics adapter yet; streams wait\n'
               '2026-12-22T02:00:03.000001Z ERROR butterpollo_y: driver lost\n  a second line\n')
        known = [line.split(' ', 1)[1] for line in du.host_problems(old, expected=())]
        self.assertEqual(du.host_problems(log, '2026-12-22T01:30:00.000000', known), ['ERROR butterpollo_y: driver lost'])
        self.assertEqual(len(du.host_problems(log)), 3)
        self.assertEqual(du.host_problems(log, levels=('ERROR',)), ['ERROR butterpollo_y: driver lost'])

    def test_leftovers_name_only_what_is_new(self):
        before = {'services': ['a', 'b'], 'files': ['x']}
        after = {'services': ['b', 'ApolloService'], 'files': ['x'], 'tasks': ['t']}
        self.assertEqual(du.leftovers(before, after), ['services: ApolloService', 'tasks: t'])


class Report(unittest.TestCase):
    def test_an_error_fails_its_step_and_only_a_needed_step_stops_the_run(self):
        with tempfile.TemporaryDirectory() as folder, patch.dict(os.environ), patch('builtins.print'), \
                patch('traceback.print_exc'):
            os.environ.pop('GITHUB_STEP_SUMMARY', None)
            report = du.Report(pathlib.Path(folder) / 'evidence')
            self.assertEqual(report.finish(), 1, 'a run that checked nothing')
            report.check('fine', True)
            self.assertEqual(report.finish(), 0)
            with report.step('first'):
                raise ValueError('broken')
            with self.assertRaises(du.Stop), report.step('second', needed=True):
                report.check('a | b', False)
            with report.step('third', needed=True):
                pass
            self.assertEqual([row[:2] for row in report.rows], [('fine', True), ('first', False), ('a | b', False)])
            self.assertEqual(report.finish(), 1)
            self.assertIn(r'a \| b', (report.folder / 'result.md').read_text(encoding='utf-8'))

    def test_it_refuses_every_pc_but_a_github_runner(self):
        env = {k: v for k, v in os.environ.items() if k not in ('GITHUB_ACTIONS', 'RUNNER_ENVIRONMENT')}
        for extra in ({}, {'GITHUB_ACTIONS': 'true', 'RUNNER_ENVIRONMENT': 'self-hosted'}):
            done = subprocess.run([sys.executable, str(ROOT / 'rust/release/driver_update.py'), 'fresh', '--candidate', '.'],
                                  env={**env, **extra}, capture_output=True, text=True)
            self.assertEqual(done.returncode, 2, done.stderr)
            self.assertIn('only a GitHub-hosted Windows runner', done.stderr)


class Needed(unittest.TestCase):
    def jobs(self, update='success', fresh='success'):
        return [{'name': 'windows', 'conclusion': 'success'}, {'name': 'driver-update / find', 'conclusion': 'success'},
                {'name': 'driver-update / update', 'conclusion': update}, {'name': 'driver-update / fresh', 'conclusion': fresh}]

    def test_only_both_parts_passing_count_as_tested(self):
        self.assertTrue(du.tested(self.jobs()))
        self.assertFalse(du.tested(self.jobs(fresh='failure')))
        self.assertFalse(du.tested(self.jobs(update='skipped', fresh='skipped')))
        self.assertFalse(du.tested(self.jobs()[:2]))

    def answer(self, runs, jobs, changed, code=0):
        def run(command, **options):
            text = ' '.join(command)
            if command[0] == 'git':
                self.assertIn('bbb', command)
                return types.SimpleNamespace(returncode=code, stdout='\n'.join(changed))
            rows = runs if '/workflows/' in text else jobs[int(re.search(r'runs/(\d+)/jobs', text)[1])]
            return types.SimpleNamespace(returncode=0, stdout='\n'.join(map(json.dumps, rows)))

        with tempfile.TemporaryDirectory() as folder:
            output = pathlib.Path(folder) / 'output'
            environment = {'GITHUB_REPOSITORY': 'o/r', 'GITHUB_REF_NAME': 'wip/x', 'GITHUB_OUTPUT': str(output)}
            with patch.dict(os.environ, environment), patch.object(du, 'run', run), patch('builtins.print'):
                du.needed()
            return output.read_text(encoding='utf-8').strip()

    def test_a_push_compares_with_the_last_commit_that_passed(self):
        # The newest run skipped the test: changes since the older one that ran it still count.
        runs = [{'id': 2, 'sha': 'ccc'}, {'id': 1, 'sha': 'bbb'}]
        jobs = {2: self.jobs('skipped', 'skipped'), 1: self.jobs()}
        self.assertEqual(self.answer(runs, jobs, ['docs/x.md', 'rust/web/src/a.ts']), 'needed=false')
        self.assertEqual(self.answer(runs, jobs, ['docs/x.md', 'rust/setup/src/main.rs']), 'needed=true')
        self.assertEqual(self.answer(runs, jobs, [], code=128), 'needed=true', 'a base git does not have')
        self.assertEqual(self.answer([], {}, []), 'needed=true')

    def test_the_watched_files_exist_and_hold_everything_setup_compiles_in(self):
        for path in du.WATCHED:
            self.assertTrue((ROOT / path).exists(), path)
        main = ROOT / 'rust/setup/src/main.rs'
        shared = re.findall(r'#\[path = "([^"]+)"\]', main.read_text(encoding='utf-8'))
        self.assertGreater(len(shared), 5)
        for path in shared:
            path = (main.parent / path).resolve().relative_to(ROOT.resolve()).as_posix()
            self.assertEqual(du.watched([path]), [path])


class Workflows(unittest.TestCase):
    def test_it_can_only_read_and_holds_no_secret(self):
        flow = workflow(WORKFLOW)
        read = {'contents': 'read', 'actions': 'read'}
        self.assertEqual(flow['permissions'], read)
        self.assertNotIn('secrets', (ROOT / WORKFLOW).read_text(encoding='utf-8').replace('holds no secrets', ''))
        for job in flow['jobs'].values():
            self.assertNotIn('permissions', job)
        for step in flow['jobs']['test']['steps']:
            if 'GH_TOKEN' in step.get('env', {}):
                self.assertNotIn('driver_update.py', step['run'])
        call = workflow('.github/workflows/rust-windows.yml')['jobs']['driver-update']
        self.assertEqual(call['permissions'], read)
        self.assertEqual(call['uses'], f'./{WORKFLOW}')
        self.assertNotIn('secrets', call)

    def test_it_updates_the_pinned_release_on_a_windows_the_display_driver_supports(self):
        job = workflow(WORKFLOW)['jobs']['test']
        self.assertEqual(job['runs-on'], 'windows-2025')
        self.assertEqual(job['strategy']['matrix']['part'], ['update', 'fresh'])
        self.assertEqual(job['name'], '${{ matrix.part }}', 'tested() reads these names')
        runs = '\n'.join(step.get('run', '') for step in job['steps'])
        self.assertIn(f'gh release download v{du.OLD_VERSION} ', runs)
        self.assertRegex(du.OLD_SHA256, r'^[0-9a-f]{64}$')

    def test_the_probe_is_built_for_it_and_never_shipped(self):
        steps = workflow('.github/workflows/rust-windows.yml')['jobs']['windows']['steps']
        [upload] = [s for s in steps if s.get('with', {}).get('name') == 'butterpollo-driver-probe']
        self.assertEqual(upload['if'], "env.SIGNPATH_ENABLED != 'true'")
        [build] = [s for s in steps if s.get('name') == 'Build and package Rust']
        self.assertIn("-DriverProbe:($env:SIGNPATH_ENABLED -ne 'true')", build['run'])
        script = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertEqual(re.findall(r'.*installed_driver_probe\'.*', script),
                         ["    if ($DriverProbe) { $buildArgs += '--bin', 'installed_driver_probe' }"])


if __name__ == '__main__':
    unittest.main()
