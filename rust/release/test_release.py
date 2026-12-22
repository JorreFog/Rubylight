import base64, contextlib, hashlib, importlib.util, io, json, os, pathlib, re, shutil, subprocess, sys, tempfile, textwrap, tomllib, unittest
import urllib.error, urllib.request, zipfile
import xml.etree.ElementTree as ET
from unittest import mock


ROOT = pathlib.Path(__file__).resolve().parents[2]
BASH = pathlib.Path(os.environ.get('ProgramFiles', ''), 'Git/bin/bash.exe') if os.name == 'nt' else shutil.which('bash')


class ReleaseVersions(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        for name in ('Cargo.toml', 'Cargo.lock', 'README.md', 'docs/README.md',
                     'docs/getting-started.md', 'rust/README.md', 'rust/RELEASE_NOTES.md',
                     'rust/release/bump.py', 'rust/release/notes.py', 'rust/release/body.md',
                     'rust/release/fragments.py', 'rust/release/notes.d/README.md',
                     'rust/web/package.json', 'rust/web/package-lock.json'):
            target = self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)
        ws = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['members']
        for rel in (*ws, 'rust/service'):
            source = ROOT / rel / 'Cargo.toml'
            target = self.root / rel / 'Cargo.toml'
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target)
        self.version = re.search(r'(?m)^version = "([^"]+)"', (self.root / 'Cargo.toml').read_text(encoding='utf-8'))[1]

    def run_tool(self, name, *args):
        return subprocess.run([sys.executable, str(self.root / 'rust/release' / name), *args],
                              capture_output=True, text=True, encoding='utf-8')

    def test_prefixed_tag_keeps_bare_asset_version_and_tagged_source_links(self):
        notes = self.root / 'rust/RELEASE_NOTES.md'
        # Only 2.0.0 release candidates are headed by their bare label; every later version keeps its full version.
        label = self.version.split('-')[-1] if self.version.startswith('2.0.0-rc.') else self.version
        notes.write_text(f'## New in {label}\n\nA [guide](../docs/api.md).\n\n## Earlier\n', encoding='utf-8')
        for tag in (f'v{self.version}', self.version):
            with self.subTest(tag=tag):
                out = self.root / 'body.md'
                result = self.run_tool('notes.py', tag, '--out', str(out))
                self.assertEqual(result.returncode, 0, result.stderr)
                body = out.read_text(encoding='utf-8')
                self.assertIn(f'/download/{tag}/rubylight-setup-{self.version}.exe', body)
                self.assertIn(f'/download/{tag}/rubylight-{self.version}-windows-x64.zip', body)
                self.assertIn(f'/blob/{tag}/rust/../docs/api.md', body)
                self.assertIn(f'/blob/{tag}/rust/RELEASE_NOTES.md', body)
                # The SignPath Foundation asks for the policy on every download page.
                self.assertIn('[Code signing policy](https://ramazankara.github.io/Rubylight/docs/code-signing-policy.html)', body)

    def test_wrong_tag_version_is_rejected(self):
        out = self.root / 'body.md'
        result = self.run_tool('notes.py', 'v9.9.9', '--out', str(out))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('Cargo.toml is at', result.stderr)
        self.assertFalse(out.exists())

    def test_bump_updates_stale_public_downloads_and_web_without_rewriting_history(self):
        readme = self.root / 'README.md'
        readme.write_text('[Download 2.1.0](https://github.com/RamazanKara/Rubylight/releases/tag/2.1.0)\n'
                          '`rubylight-setup-2.1.0.exe`\nMeasured in 2.1.0.\n', encoding='utf-8')
        major, minor, patch = map(int, self.version.split('-')[0].split('.'))
        new = f'{major}.{minor}.{patch + 1}'
        result = self.run_tool('bump.py', f'v{new}')
        self.assertEqual(result.returncode, 0, result.stderr)
        text = readme.read_text(encoding='utf-8')
        self.assertIn(f'[Download {new}]', text)
        self.assertIn(f'/tag/v{new})', text)
        self.assertIn(f'rubylight-setup-{new}.exe', text)
        self.assertIn('Measured in 2.1.0.', text)
        self.assertIn(f'version = "{new}"', (self.root / 'Cargo.toml').read_text(encoding='utf-8'))
        self.assertIn(f'## New in {new}', (self.root / 'rust/RELEASE_NOTES.md').read_text(encoding='utf-8'))
        package = json.loads((self.root / 'rust/web/package.json').read_text(encoding='utf-8'))
        lock = json.loads((self.root / 'rust/web/package-lock.json').read_text(encoding='utf-8'))
        self.assertEqual(package['version'], new)
        self.assertEqual(lock['version'], new)
        self.assertEqual(lock['packages']['']['version'], new)
        # The service keeps its own version (rust/service).
        service = self.root / 'rust/service/Cargo.toml'
        self.assertEqual(service.read_bytes(), (ROOT / 'rust/service/Cargo.toml').read_bytes())

    def test_bump_updates_all_workspace_crates_in_cargo_lock_and_keeps_fixed_versions(self):
        major, minor, patch = map(int, self.version.split('-')[0].split('.'))
        new = f'{major}.{minor}.{patch + 1}'
        result = self.run_tool('bump.py', f'v{new}')
        self.assertEqual(result.returncode, 0, result.stderr)
        lock = (self.root / 'Cargo.lock').read_text(encoding='utf-8')
        versions = dict(re.findall(r'(?m)^name = "([^"]+)"\nversion = "([^"]+)"$', lock))
        for crate in ('butterpollo', 'butterpollo-crypto', 'butterpollo-config',
                      'butterpollo-media-policy', 'butterpollo-input-policy', 'butterpollo-session',
                      'butterpollo-win-abi', 'butterpollo-win-graphics', 'butterpollo-win-display',
                      'butterpollo-win-io', 'butterpollo-stream', 'butterpollo-webrtc',
                      'butterpollo-web', 'butterpollo-probes', 'butterpollo-setup',
                      'butterpollo-vulkan-layer'):
            self.assertEqual(versions.get(crate), new, crate)
        self.assertEqual(versions.get('rubylight-vdisplay-proto'), '0.1.0')
        self.assertEqual(versions.get('rubylight-vgamepad-proto'), '0.1.0')
        self.assertEqual(versions.get('butterpollo-host-tests'), '0.0.0')
        self.assertEqual(versions.get('rubylight-interop'), '0.0.0')

    def test_prerelease_keeps_its_full_version_as_label(self):
        readme = self.root / 'README.md'
        readme.write_text(f'[Download {self.version}](https://github.com/RamazanKara/Rubylight/releases/tag/v{self.version})\n'
                          f'`rubylight-setup-{self.version}.exe`\n', encoding='utf-8')
        notes = self.root / 'rust/RELEASE_NOTES.md'
        # Pending notes would replace the empty bullet this test fills in.
        notes.write_text(re.sub(r'(?ms)^## Unreleased\n.*?(?=^## )', '', notes.read_text(encoding='utf-8')),
                         encoding='utf-8')
        # Ahead of whatever the repository is at, so the test survives the next prerelease bump.
        major, minor, patch = map(int, self.version.split('-')[0].split('.'))
        base = f'{major}.{minor}.{patch + 1}'
        for new in (f'{base}-alpha.1', f'{base}-alpha.2', f'{base}-beta.1', f'{base}-rc.1'):
            with self.subTest(new=new):
                result = self.run_tool('bump.py', f'v{new}')
                self.assertEqual(result.returncode, 0, result.stderr)
                text = readme.read_text(encoding='utf-8')
                self.assertIn(f'[Download {new}](https://github.com/RamazanKara/Rubylight/releases/tag/v{new})', text)
                self.assertIn(f'`rubylight-setup-{new}.exe`', text)
                history = notes.read_text(encoding='utf-8')
                anchor = '#new-in-' + new.replace('.', '')
                self.assertIn(f'[{new}]({anchor})', history)
                self.assertEqual(history.count(f'## New in {new}\n'), 1)
                notes.write_text(history.replace(f'## New in {new}\n\n- \n', f'## New in {new}\n\n- Change.\n', 1),
                                 encoding='utf-8')
                out = self.root / 'body.md'
                result = self.run_tool('notes.py', f'v{new}', '--out', str(out))
                self.assertEqual(result.returncode, 0, result.stderr)
                body = out.read_text(encoding='utf-8')
                self.assertIn(f'### New in {new}', body)
                self.assertIn('- Change.', body)

    def test_bump_rejects_unknown_prerelease_kinds(self):
        result = self.run_tool('bump.py', '3.0.0-preview.1')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f'version = "{self.version}"', (self.root / 'Cargo.toml').read_text(encoding='utf-8'))

    def test_bump_carries_pending_notes_into_the_next_release(self):
        notes = self.root / 'rust/RELEASE_NOTES.md'
        history = notes.read_text(encoding='utf-8')
        history = re.sub(r'(?ms)^## Unreleased\n.*?(?=^## )', '', history)
        heading = f'## New in {self.version}'
        pending = '- Bundled USB audio and haptics for Steam Deck and DualSense.'
        original = history.replace(heading, f'## Unreleased\n\n{pending}\n\n{heading}', 1)
        extra = self.root / 'extra.md'
        extra.write_text('- Another release change.', encoding='utf-8')
        major, minor, patch = map(int, self.version.split('-')[0].split('.'))
        for with_extra in (False, True):
            with self.subTest(with_extra=with_extra):
                notes.write_text(original, encoding='utf-8')
                new = f'{major}.{minor}.{patch + 1}'
                result = self.run_tool('bump.py', new, *(['--notes', str(extra)] if with_extra else []))
                self.assertEqual(result.returncode, 0, result.stderr)
                updated = notes.read_text(encoding='utf-8')
                section = updated.split(f'## New in {new}\n', 1)[1].split('\n## ', 1)[0]
                self.assertIn(pending, section)
                self.assertEqual(updated.count(pending), 1)
                self.assertNotIn('## Unreleased', updated)
                if with_extra:
                    self.assertIn('- Another release change.', section)
            # Restore the input version and manifests for the second case.
            for name in ('Cargo.toml', 'Cargo.lock', 'rust/web/package.json', 'rust/web/package-lock.json'):
                shutil.copyfile(ROOT / name, self.root / name)

    def test_bump_assembles_the_note_fragments_after_the_pending_notes(self):
        notes = self.root / 'rust/RELEASE_NOTES.md'
        history = re.sub(r'(?ms)^## Unreleased\n.*?(?=^## )', '', notes.read_text(encoding='utf-8'))
        notes.write_text(history.replace(f'## New in {self.version}',
                                         f'## Unreleased\n\n- Pending.\n\n## New in {self.version}', 1),
                         encoding='utf-8')
        fragments = self.root / 'rust/release/notes.d'
        (fragments / 'b-usb.md').write_text('# USB\n<!-- host side -->\n- USB forwarding.\n  Experimental.\n',
                                            encoding='utf-8')
        (fragments / 'a-hdr.md').write_text('- Dolby Vision.\n- HLG.\n', encoding='utf-8')
        major, minor, patch = map(int, self.version.split('-')[0].split('.'))
        new = f'{major}.{minor}.{patch + 1}'
        result = self.run_tool('bump.py', new)
        self.assertEqual(result.returncode, 0, result.stderr)
        updated = notes.read_text(encoding='utf-8')
        section = updated.split(f'## New in {new}\n', 1)[1].split('\n## ', 1)[0]
        self.assertEqual(section.strip(), '- Pending.\n- Dolby Vision.\n- HLG.\n- USB forwarding.\n  Experimental.')
        self.assertNotIn('## Unreleased', updated)
        self.assertNotIn('host side', section)
        self.assertEqual(sorted(p.name for p in fragments.iterdir()), ['README.md'])

    def test_a_malformed_fragment_stops_bump_before_it_writes(self):
        (self.root / 'rust/release/notes.d/x.md').write_text('Just a sentence.\n', encoding='utf-8')
        cargo = (self.root / 'Cargo.toml').read_text(encoding='utf-8')
        notes = (self.root / 'rust/RELEASE_NOTES.md').read_text(encoding='utf-8')
        result = self.run_tool('bump.py', '9.9.9')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('x.md', result.stderr)
        self.assertEqual((self.root / 'Cargo.toml').read_text(encoding='utf-8'), cargo)
        self.assertEqual((self.root / 'rust/RELEASE_NOTES.md').read_text(encoding='utf-8'), notes)
        self.assertTrue((self.root / 'rust/release/notes.d/x.md').exists())

    def test_broken_release_notes_stops_bump_before_writing_cargo_or_docs(self):
        notes = self.root / 'rust/RELEASE_NOTES.md'
        broken_notes = 'Missing header line\n'
        notes.write_text(broken_notes, encoding='utf-8')
        cargo = (self.root / 'Cargo.toml').read_text(encoding='utf-8')
        lock = (self.root / 'Cargo.lock').read_text(encoding='utf-8')
        pkg = (self.root / 'rust/web/package.json').read_text(encoding='utf-8')
        readme = (self.root / 'README.md').read_text(encoding='utf-8')
        result = self.run_tool('bump.py', '9.9.9')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((self.root / 'Cargo.toml').read_text(encoding='utf-8'), cargo)
        self.assertEqual((self.root / 'Cargo.lock').read_text(encoding='utf-8'), lock)
        self.assertEqual((self.root / 'rust/web/package.json').read_text(encoding='utf-8'), pkg)
        self.assertEqual((self.root / 'README.md').read_text(encoding='utf-8'), readme)
        self.assertEqual(notes.read_text(encoding='utf-8'), broken_notes)

    def test_fragments_collect_into_unreleased_between_releases(self):
        notes = self.root / 'rust/RELEASE_NOTES.md'
        history = re.sub(r'(?ms)^## Unreleased\n.*?(?=^## )', '', notes.read_text(encoding='utf-8'))
        fragment = self.root / 'rust/release/notes.d/roaming.md'
        for existing in ('', '- Already here.'):
            with self.subTest(existing=existing):
                start = history.replace(f'## New in {self.version}',
                                        f'## Unreleased\n\n{existing}\n\n## New in {self.version}', 1) \
                    if existing else history
                notes.write_text(start, encoding='utf-8')
                fragment.write_text('- Roaming.\n', encoding='utf-8')
                result = self.run_tool('fragments.py')
                self.assertEqual(result.returncode, 0, result.stderr)
                updated = notes.read_text(encoding='utf-8')
                pending = updated.split('## Unreleased\n', 1)[1].split('\n## ', 1)[0]
                self.assertEqual(pending.strip(), (existing + '\n' if existing else '') + '- Roaming.')
                self.assertLess(updated.index('## Unreleased'), updated.index(f'## New in {self.version}'))
                self.assertFalse(fragment.exists())
        result = self.run_tool('fragments.py')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('no fragments', result.stdout)

    def test_fragments_refuses_arguments_and_moves_nothing(self):
        # "fragments.py --help" once moved every fragment into the notes.
        notes = self.root / 'rust/RELEASE_NOTES.md'
        before = notes.read_text(encoding='utf-8')
        fragment = self.root / 'rust/release/notes.d/roaming.md'
        fragment.write_text('- Roaming.\n', encoding='utf-8')
        result = self.run_tool('fragments.py', '--help')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('takes no arguments', result.stderr)
        self.assertTrue(fragment.exists())
        self.assertEqual(notes.read_text(encoding='utf-8'), before)

    @unittest.skipUnless(BASH and pathlib.Path(BASH).is_file(), 'Bash is not installed')
    def test_reuse_requires_a_push_build_with_an_available_artifact(self):
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        script = textwrap.dedent(re.search(r'(?ms)^      - id: built\n.*?^        run: \|\n(.*?)(?=^  \S)', workflow)[1])
        stub = '''gh() {
          if [ "$1" = run ]; then
            [[ " $* " == *" --event push "* ]] || return 1
            printf '%s' "$MOCK_RUN"
          else
            [ "$MOCK_ARTIFACT" != error ] || return 1
            printf '%s' "$MOCK_ARTIFACT"
          fi
        }
        '''
        # A configured SignPath project signs the release, so it never reuses
        # main's unsigned build.
        for candidate, artifact, project, expected in [('', '', '', 'run=\n'), ('123', '456', '', 'run=123\n'),
                                                        ('123', '', '', 'run=\n'), ('123', 'error', '', 'run=\n'),
                                                        ('123', '456', 'rubylight', 'sign=true\n')]:
            with self.subTest(candidate=candidate, artifact=artifact, project=project):
                env = dict(os.environ, MOCK_RUN=candidate, MOCK_ARTIFACT=artifact, SIGNPATH_PROJECT=project,
                           GITHUB_OUTPUT='output.txt', GITHUB_REPOSITORY='owner/repo',
                           GITHUB_SHA='abc', GITHUB_SERVER_URL='https://github.com')
                out = self.root / 'output.txt'
                out.write_text('', encoding='utf-8')
                result = subprocess.run([str(BASH), '--noprofile', '--norc', '-ec', stub + script],
                                        cwd=self.root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(out.read_text(encoding='utf-8'), expected)

    @unittest.skipUnless(BASH and pathlib.Path(BASH).is_file(), 'Bash is not installed')
    def test_tag_job_refuses_failed_main_ci_run_and_workflow_covers_all_suites_and_v10(self):
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        self.assertIn("tags: ['v[0-9]*']", workflow)
        self.assertIn('python tools/dev.py test-suite rust/release', workflow)
        script = textwrap.dedent(re.search(
            r'(?ms)^      - name: Check main CI\n.*?^        run: \|\n(.*?)(?=^      - id: built\b)', workflow)[1])
        stub = 'gh() { printf \'%s\' "$MOCK_BAD"; }\n'
        for bad, rc in [('', 0), ('123 (failure)', 1), ('456 (timed_out)', 1)]:
            with self.subTest(bad=bad):
                env = dict(os.environ, MOCK_BAD=bad, GITHUB_REPOSITORY='owner/repo', GITHUB_SHA='abc')
                res = subprocess.run([str(BASH), '--noprofile', '--norc', '-ec', stub + script],
                                     cwd=self.root, env=env, capture_output=True, text=True)
                self.assertEqual(res.returncode, rc, res.stdout + res.stderr)


class NightjarNotes(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        self.metainfo = 'client/protocol/desktop/packaging/linux/io.github.ramazankara.nightjar.metainfo.xml'
        for name in ('tools/nightjar_notes.py', 'client/app/build.gradle', 'client/notes.d/README.md', self.metainfo):
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, self.root / name)
        self.code = int(re.search(r'versionCode\s*=?\s*(\d+)',
                                  (ROOT / 'client/app/build.gradle').read_text(encoding='utf-8'))[1])
        self.notes = self.root / 'client/notes.d'
        self.out = self.root / 'whats-new.md'

    def run_tool(self, *args):
        return subprocess.run([sys.executable, str(self.root / 'tools/nightjar_notes.py'), '--out', str(self.out),
                               *args], capture_output=True, text=True, encoding='utf-8')

    def changelog(self, locale, code=None):
        return self.root / f'client/fastlane/metadata/android/{locale}/changelogs/{code or self.code}.txt'

    def test_fragments_become_the_draft_and_the_english_changelog(self):
        (self.notes / 'b-menu.md').write_text('## en\n- The **stream menu** opens\n  with a long press.\n',
                                              encoding='utf-8')
        (self.notes / 'a-tv.md').write_text('<!-- nightjar#7 -->\n## en\n- A new [TV design](https://x.test).\n',
                                            encoding='utf-8')
        result = self.run_tool()
        self.assertEqual(result.returncode, 0, result.stderr)
        draft = self.out.read_text(encoding='utf-8')
        self.assertEqual(draft, "## What's new\n\n- A new [TV design](https://x.test).\n"
                                '- The **stream menu** opens with a long press.\n\n**Tested.** \n')
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'),
                         '• A new TV design.\n• The stream menu opens with a long press.\n')
        self.assertFalse(self.changelog('de').exists())
        self.assertEqual([p.name for p in self.notes.iterdir()], ['README.md'])

    def test_a_new_version_heads_the_list_of_the_linux_app_once(self):
        gradle, metainfo = self.root / 'client/app/build.gradle', self.root / self.metainfo
        gradle.write_text(re.sub(r'versionName "[^"]+"', 'versionName "99.0.1"', gradle.read_text(encoding='utf-8')),
                          encoding='utf-8')
        before = metainfo.read_text(encoding='utf-8')
        for _ in range(2):
            (self.notes / 'a.md').write_text('## en\n- Faster.\n', encoding='utf-8')
            result = self.run_tool('--force')
            self.assertEqual(result.returncode, 0, result.stderr)
        versions = re.findall(r'<release version="([^"]+)"', metainfo.read_text(encoding='utf-8'))
        self.assertEqual(versions, ['99.0.1', *re.findall(r'<release version="([^"]+)"', before)])

    def test_desktop_bullets_reach_the_release_text_and_not_the_store(self):
        notes = self.root / 'client/notes.d'
        (notes / 'a.md').write_text('## en\n- For phones.\n', encoding='utf-8')
        (notes / 'b.md').write_text('## desktop\n- ' + 'For Linux. ' * 60 + '\n', encoding='utf-8')
        result = self.run_tool()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('- For phones.', self.out.read_text(encoding='utf-8'))
        self.assertIn('For Linux.', self.out.read_text(encoding='utf-8'))
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'), '\u2022 For phones.\n')

    def test_notes_assemble_without_german_and_ignore_a_left_over_german_section(self):
        # Release notes are English only; fragments written before still carry "## de".
        (self.notes / 'a-old.md').write_text('## de\n- Neues TV-Design.\n## en\n- A new TV design.\n',
                                             encoding='utf-8')
        (self.notes / 'b-new.md').write_text('## en\n- Only English.\n', encoding='utf-8')
        result = self.run_tool()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'),
                         '• A new TV design.\n• Only English.\n')
        self.assertNotIn('Neues', self.out.read_text(encoding='utf-8'))
        self.assertFalse(self.changelog('de').exists())

    def test_mistakes_change_nothing(self):
        cases = {
            'needs a list': '## de\n- Nur Deutsch.\n',
            'unknown section': '## en\n- A.\n## fr\n- B.\n',
            'inside the comment': '<!-- Held back until the fix is in. -->\n## en\n- A.\n',
            "Google Play's 500": '## en\n' + '- A long sentence about streaming.\n' * 20,
        }
        for message, text in cases.items():
            with self.subTest(message=message):
                (self.notes / 'x.md').write_text(text, encoding='utf-8')
                result = self.run_tool()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertFalse(self.out.exists())
                self.assertFalse(self.changelog('en-US').exists())
                self.assertTrue((self.notes / 'x.md').exists())

    def test_a_hand_written_changelog_replaces_long_bullets(self):
        # 4.0.0-alpha.1: the bullets of 40 fragments made a 19,000-character changelog.
        (self.notes / 'x.md').write_text('## en\n' + '- A long sentence about streaming.\n' * 20, encoding='utf-8')
        short = self.root / 'play-en.txt'
        short.write_text('• Streaming, shorter.\r\n\r\n', encoding='utf-8')
        result = self.run_tool('--changelog-en', str(short))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'), '• Streaming, shorter.\n')
        self.assertEqual(self.out.read_text(encoding='utf-8').count('- A long sentence about streaming.'), 20)

    def test_a_hand_written_changelog_over_the_limit_changes_nothing(self):
        (self.notes / 'x.md').write_text('## en\n- A.\n', encoding='utf-8')
        long = self.root / 'play-en.txt'
        long.write_text('x' * 501 + '\n', encoding='utf-8')
        result = self.run_tool('--changelog-en', str(long))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Google Play's 500", result.stderr)
        self.assertIn('--changelog-en', result.stderr)
        self.assertFalse(self.out.exists())
        self.assertFalse(self.changelog('en-US').exists())
        self.assertTrue((self.notes / 'x.md').exists())

    def test_the_repository_fragments_are_well_formed(self):
        # A fragment with "## English" broke the release only at release time.
        spec = importlib.util.spec_from_file_location('nightjar_notes', ROOT / 'tools/nightjar_notes.py')
        notes = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(notes)
        bullets, files = notes.read(ROOT / 'client/notes.d')
        # Fragments with only desktop bullets are fine (no store changelog line).
        self.assertEqual(len(bullets['en']) + len(bullets['desktop']) > 0, len(files) > 0)

    def test_an_existing_changelog_needs_force_and_keep_keeps_the_fragments(self):
        (self.notes / 'x.md').write_text('## en\n- A.\n', encoding='utf-8')
        self.changelog('en-US').parent.mkdir(parents=True)
        self.changelog('en-US').write_text('published\n', encoding='utf-8')
        result = self.run_tool()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('exists', result.stderr)
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'), 'published\n')
        result = self.run_tool('--version-code', str(self.code + 1), '--keep')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.changelog('en-US', self.code + 1).read_text(encoding='utf-8'), '• A.\n')
        self.assertTrue((self.notes / 'x.md').exists())
        result = self.run_tool('--force')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.changelog('en-US').read_text(encoding='utf-8'), '• A.\n')
        self.assertFalse((self.notes / 'x.md').exists())


class ServiceInputs(unittest.TestCase):
    """service_inputs.py: a change to what goes into butterpollo-service.exe
    comes with a new version of the service."""

    def setUp(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import service_inputs
        self.tool = service_inputs
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        for name in ('rust/service/Cargo.toml', 'rust/service/src/main.rs', 'rust/core/src/update_recovery.rs',
                     'rust/assets/version_info.rs'):
            target = self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)

    def bump(self, version):
        manifest = self.root / 'rust/service/Cargo.toml'
        text = manifest.read_text(encoding='utf-8')
        manifest.write_text(re.sub(r'(?m)^version = "[^"]+"', f'version = "{version}"', text, count=1),
                            encoding='utf-8', newline='')

    def test_the_repository_records_the_service_as_it_is(self):
        self.assertEqual(self.tool.problems(), [])

    def test_a_change_needs_a_new_version(self):
        current = self.tool.version(self.root)
        self.assertIsNone(self.tool.update(self.root))
        self.assertEqual(self.tool.problems(self.root), [])
        with open(self.root / 'rust/service/src/main.rs', 'a', encoding='utf-8', newline='') as file:
            file.write('// changed\n')
        problem, = self.tool.problems(self.root)
        self.assertIn('its version did not', problem)
        self.assertIn('already recorded', self.tool.update(self.root))
        self.bump('9.0.0')
        self.assertIn('9.0.0 of the service is not recorded', self.tool.problems(self.root)[0])
        self.assertIsNone(self.tool.update(self.root))
        self.assertEqual(self.tool.problems(self.root), [])
        self.assertEqual([entry[0] for entry in self.tool.recorded(self.root)], [current, '9.0.0'])
        # Back to the old files under the old version is a version recorded twice.
        record = self.root / 'rust/service/inputs.txt'
        with open(record, 'a', encoding='utf-8', newline='') as file:
            file.write(' '.join(self.tool.recorded(self.root)[0]) + '\n')
        self.assertIn('more than once', self.tool.problems(self.root)[0])

    def test_shared_inputs_count_and_build_output_line_ends_and_docs_do_not(self):
        before = self.tool.digest(self.root)
        main = self.root / 'rust/service/src/main.rs'
        main.write_bytes(main.read_bytes().replace(b'\r\n', b'\n').replace(b'\n', b'\r\n'))
        for name in ('rust/service/target/release/butterpollo-service.exe', 'rust/service/README.md',
                     'rust/service/inputs.txt'):
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            (self.root / name).write_text('x', encoding='utf-8')
        self.assertEqual(self.tool.digest(self.root), before)
        with open(self.root / 'rust/assets/version_info.rs', 'a', encoding='utf-8') as file:
            file.write('// changed\n')
        self.assertNotEqual(self.tool.digest(self.root), before)

    def test_every_file_the_service_compiles_counts(self):
        # A core file the service includes with #[path] is the service's code.
        inputs = set(self.tool.files(ROOT))
        sources = (ROOT / 'rust/service/src').glob('*.rs')
        included = [(source.parent / path).resolve().relative_to(ROOT).as_posix()
                    for source in sources
                    for path in re.findall(r'#\[path = "([^"]+)"\]', source.read_text(encoding='utf-8'))]
        self.assertIn('rust/core/src/update_recovery.rs', included)
        self.assertLessEqual(set(included), inputs)
        with open(self.root / 'rust/core/src/update_recovery.rs', 'a', encoding='utf-8') as file:
            before = self.tool.digest(self.root)
            file.write('// changed\n')
        self.assertNotEqual(self.tool.digest(self.root), before)

    def test_the_release_build_and_the_rule_name_the_same_files(self):
        # rust/build.ps1 builds the service with its own script, and the
        # release README states the rule.
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertIn(r"rust\service\build.ps1", build)
        readme = (ROOT / 'rust/release/README.md').read_text(encoding='utf-8')
        self.assertIn('service_inputs.py --update', readme)

    def test_build_script_loops_never_reuse_a_parameter_name(self):
        # PowerShell names are case-insensitive: `foreach ($package ...)` in
        # rust/build.ps1 assigned to its [switch]$Package and stopped packaging.
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        param = re.search(r'^param\s*\((.*?)^\)', build, re.S | re.M | re.I)
        self.assertIsNotNone(param)
        names = {n.lower() for n in re.findall(r'\$(\w+)', param.group(1))}
        loops = {n.lower() for n in re.findall(r'foreach\s*\(\s*\$(\w+)\s+in\b', build, re.I)}
        self.assertIn('package', names)
        self.assertEqual(loops & names, set())

    def test_the_build_script_counts_and_the_toolchain_and_cargo_configuration_do_not(self):
        inputs = self.tool.files(ROOT)
        self.assertIn('rust/service/build.ps1', inputs)
        self.assertNotIn('rust-toolchain.toml', inputs)
        self.assertNotIn('.cargo/config.toml', inputs)
        # build.ps1 names the toolchain and sets the linker and every flag, which
        # override those files; a setting it does not override (a [profile], say)
        # would change the file unnoticed.
        script = (ROOT / 'rust/service/build.ps1').read_text(encoding='utf-8')
        self.assertIn('& cargo $Toolchain build', script)
        self.assertIn('$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = $linker', script)
        self.assertIn('$env:CARGO_ENCODED_RUSTFLAGS = ', script)
        config = (ROOT / '.cargo/config.toml').read_text(encoding='utf-8')
        self.assertLessEqual(self.tool.config_keys(config), self.tool.OVERRIDDEN_CONFIG)
        self.assertEqual(self.tool.config_keys('[profile.release]\nlto = false\n[target.x86_64-pc-windows-gnu]\n'
                                               'linker = "gcc"\n'),
                         {('profile', 'release', 'lto'), ('target', 'x86_64-pc-windows-gnu', 'linker')})
        self.assertFalse(list((ROOT / 'rust').glob('.cargo/config*')) + list((ROOT / 'rust/service').glob('.cargo/*')))

    def test_the_build_script_gives_the_callers_environment_back(self):
        # Run in the caller's shell, a failed build (a toolchain that does not
        # exist) leaves the flags it cleared as they were, and sets none.
        shell = shutil.which('pwsh') or shutil.which('powershell')
        if not shell:
            self.skipTest('no PowerShell')
        script = ROOT / 'rust/service/build.ps1'
        command = textwrap.dedent(f'''\
            $env:RUSTFLAGS = '-Clinker=lld'; $env:CARGO_PROFILE_RELEASE_LTO = 'false'
            Remove-Item Env:CARGO_ENCODED_RUSTFLAGS, Env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER -ErrorAction SilentlyContinue
            try {{ & '{script}' -TargetDirectory '{self.root}' -Toolchain '+rubylight-missing' *> $null }} catch {{ }}
            "$env:RUSTFLAGS|$env:CARGO_PROFILE_RELEASE_LTO|$env:CARGO_ENCODED_RUSTFLAGS|$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER|$((Get-Location).Path)"
            ''')
        result = subprocess.run([shell, '-NoProfile', '-NonInteractive', '-Command', command], cwd=self.root,
                                capture_output=True, text=True, timeout=120)
        # The location may come back as the long or the 8.3 form of the temp
        # folder (C:\Users\RUNNER~1 on GitHub's runners).
        flags, _, location = result.stdout.strip().rpartition('|')
        self.assertEqual(flags, '-Clinker=lld|false||', result.stderr)
        self.assertEqual(os.path.realpath(location), os.path.realpath(self.root), result.stderr)


def version_resource(version, padding=b''):
    """An executable's bytes with a version information String for
    ProductVersion, as the resource compiler lays it out."""
    key = 'ProductVersion\0'.encode('utf-16-le')
    value = f'{version}\0'.encode('utf-16-le')
    header = len(key) + 6
    pad = b'\0' * ((-header) % 4)
    string = (header + len(pad) + len(value)).to_bytes(2, 'little') + (len(value) // 2).to_bytes(2, 'little') + \
        (1).to_bytes(2, 'little') + key + pad + value
    return b'MZ' + b'\0' * 62 + padding + 'FileVersion\0'.encode('utf-16-le') + b'\0\0' + string + b'\0' * 16


class PreviousService(unittest.TestCase):
    """previous_service.py: a package ships the previous release's service
    while the service's version is unchanged."""

    def setUp(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import previous_service
        self.tool = previous_service
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)

    def previous(self, version, data=b'old'):
        return self.tool.Previous('v3.2.1', version, self.tool.sha256(data), data)

    def test_the_same_version_reuses_another_ships_the_fresh_build(self):
        fresh = self.tool.sha256(b'old')
        same = self.tool.choose('1.0.0', fresh, self.previous('1.0.0'))
        self.assertTrue(same.reuse)
        self.assertIsNone(same.warning)
        # A toolchain that changed a byte: the old file still ships, with both hashes said.
        drifted = self.tool.choose('1.0.0', self.tool.sha256(b'new'), self.previous('1.0.0'))
        self.assertTrue(drifted.reuse)
        self.assertIn(self.tool.sha256(b'new'), drifted.warning)
        self.assertIn(fresh, drifted.warning)
        self.assertFalse(self.tool.choose('1.1.0', fresh, self.previous('1.0.0')).reuse)
        # Releases before the service had its own version carry the release's.
        self.assertFalse(self.tool.choose('1.0.0', fresh, self.previous('3.2.1')).reuse)
        self.assertFalse(self.tool.choose('1.0.0', fresh, self.previous(None)).reuse)
        self.assertFalse(self.tool.choose('1.0.0', fresh, None).reuse)

    def test_the_previous_release_is_the_highest_version_below_this_one(self):
        releases = [{'tag_name': tag, 'draft': draft} for tag, draft in (
            ('v3.3.0', True), ('v2.6.9', False), ('v3.2.1', False), ('v3.3.0-rc.1', False), ('v3.3.0-beta.2', False),
            ('v3.2.0', False), ('nightjar-4.0.0', False))]
        tag = lambda current: (self.tool.previous_release(releases, current) or {}).get('tag_name')
        self.assertEqual(tag('3.3.0'), 'v3.3.0-rc.1')
        self.assertEqual(tag('3.3.0-rc.2'), 'v3.3.0-rc.1')
        self.assertEqual(tag('3.3.0-rc.1'), 'v3.3.0-beta.2')
        # A run again for a release already out takes the one before it.
        self.assertEqual(tag('3.2.1'), 'v3.2.0')
        self.assertEqual(tag('2.6.10'), 'v2.6.9')
        self.assertIsNone(tag('2.0.0'))
        # A release candidate from main's CI ships no windows-x64 zip and is passed over.
        releases.append({'tag_name': 'v3.3.0-rc.2', 'draft': False, 'prerelease': True,
                         'assets': [{'name': 'rubylight-rc-3.3.0-rc.2-x64.zip'}, {'name': 'SHA256SUMS'}]})
        self.assertEqual(tag('3.3.0'), 'v3.3.0-rc.1')
        self.assertEqual(self.tool.checksums('ab12  rubylight-3.2.1-windows-x64.zip\nCD34 *SHA\n'),
                         {'rubylight-3.2.1-windows-x64.zip': 'ab12', 'SHA': 'cd34'})

    def test_the_product_version_is_read_from_the_version_information(self):
        for padding in (b'', b'\0', b'\0\0', b'\0\0\0'):
            with self.subTest(padding=len(padding)):
                self.assertEqual(self.tool.product_version(version_resource('1.0.0', padding)), '1.0.0')
        self.assertEqual(self.tool.product_version(version_resource('3.3.0-rc.1')), '3.3.0-rc.1')
        self.assertIsNone(self.tool.product_version(b'MZ' + b'\0' * 100))

    def release(self, service=None, tamper=False):
        """A published release v3.2.1 in a folder, its zip holding `service`."""
        folder = self.root / 'published'
        folder.mkdir(exist_ok=True)
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, 'w') as package:
            package.writestr('butterpollo.exe', b'host')
            if service is not None:
                package.writestr('butterpollo-service.exe', service)
        data = archive.getvalue()
        name = 'rubylight-3.2.1-windows-x64.zip'
        (folder / name).write_bytes(data + (b'x' if tamper else b''))
        (folder / 'SHA256SUMS').write_text(f'{hashlib.sha256(data).hexdigest()}  {name}\n', encoding='utf-8')
        return [{'tag_name': 'v3.2.1', 'draft': False, 'assets': [
            {'name': file.name, 'browser_download_url': file.as_uri()} for file in folder.iterdir()]}]

    def run_tool(self, releases, *extra):
        exe = self.root / 'butterpollo-service.exe'
        exe.write_bytes(version_resource('1.0.0', b'fresh'))
        def fetch(repository):
            if isinstance(releases, Exception):
                raise releases
            return releases
        def download(url, path):
            shutil.copyfile(urllib.request.url2pathname(url.removeprefix('file:')), path)
        stderr = io.StringIO()
        with mock.patch.object(self.tool, 'fetch_releases', fetch), mock.patch.object(self.tool, 'download', download), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
            code = self.tool.main(['--exe', str(exe), '--cache', str(self.root / 'cache'), '--service-version', '1.0.0',
                                   '--release', '3.3.0', *extra])
        return code, exe.read_bytes(), stderr.getvalue()

    def test_a_package_takes_the_checked_service_of_the_previous_release(self):
        old = version_resource('1.0.0', b'old')
        code, shipped, warnings = self.run_tool(self.release(old))
        self.assertEqual((code, shipped), (0, old))
        self.assertIn(hashlib.sha256(old).hexdigest(), warnings)
        # Another version, no service in the zip, no earlier release: the fresh build.
        fresh = version_resource('1.0.0', b'fresh')
        for releases in (self.release(version_resource('3.2.1')), self.release(None), []):
            self.assertEqual(self.run_tool(releases)[:2], (0, fresh))
        # A zip that does not match SHA256SUMS fails the package.
        code, shipped, warnings = self.run_tool(self.release(old, tamper=True))
        self.assertEqual((code, shipped), (1, fresh))
        self.assertIn('SHA256SUMS says', warnings)
        # Without network, a local build keeps the fresh one; CI fails.
        offline = urllib.error.URLError('no network')
        self.assertEqual(self.run_tool(offline)[:2], (0, fresh))
        self.assertEqual(self.run_tool(offline, '--required')[:2], (1, fresh))

    def test_the_release_build_runs_it_and_ci_requires_it(self):
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertIn(r"rust\release\previous_service.py", build)
        self.assertIn("if ($env:GITHUB_ACTIONS -eq 'true') { $previousService += '--required' }", build)
        self.assertIn("$previousService += '--releases', $env:BUTTERPOLLO_RELEASES_JSON", build)
        # CI reads the release list with the run's token before the build,
        # which gets no token.
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        steps = dict(re.findall(r'(?ms)^      - name: ([^\n]+)\n(.*?)(?=^      - |\Z)', workflow))
        self.assertIn('GH_TOKEN: ${{ github.token }}', steps['List releases'])
        self.assertIn('BUTTERPOLLO_RELEASES_JSON=', steps['List releases'])
        self.assertNotIn('GH_TOKEN', steps['Build and package Rust'])
        self.assertLess(workflow.index('- name: List releases'), workflow.index('- name: Build and package Rust'))

    def test_a_release_list_read_before_is_used(self):
        old = version_resource('1.0.0', b'old')
        listing = self.root / 'releases.json'
        listing.write_text(json.dumps(self.release(old)), encoding='utf-8')
        self.assertEqual(self.run_tool(RuntimeError('fetched'), '--releases', str(listing))[:2], (0, old))

    def test_fetch_releases_paginates_past_100_and_required_fails_without_previous(self):
        pages = [
            [{'tag_name': f'v6.4.0-rc.{i}', 'prerelease': True} for i in range(100)],
            [{'tag_name': 'v6.3.9', 'draft': False}],
        ]
        seen_urls = []

        class Resp:
            def __init__(self, payload):
                self.payload = payload
            def __enter__(self):
                return self
            def __exit__(self, *_a):
                pass
            def read(self):
                return json.dumps(self.payload).encode()

        def fake_open(req, timeout=60):
            seen_urls.append(req.full_url)
            page = int(re.search(r'[?&]page=(\d+)', req.full_url)[1])
            return Resp(pages[page - 1])

        with mock.patch.object(urllib.request, 'urlopen', fake_open):
            got = self.tool.fetch_releases('owner/repo')
        self.assertEqual(len(got), 101)
        self.assertEqual(len(seen_urls), 2)

        fresh = version_resource('1.0.0', b'fresh')
        rc_only = [{'tag_name': 'v3.3.0-rc.1', 'draft': False, 'prerelease': True,
                    'assets': [{'name': 'rubylight-rc-3.3.0-rc.1-x64.zip'}]}]
        for empty in ([], rc_only):
            code, shipped, err = self.run_tool(empty, '--required')
            self.assertEqual((code, shipped), (1, fresh), err)
            self.assertIn('no earlier release', err)
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        steps = dict(re.findall(r'(?ms)^      - name: ([^\n]+)\n(.*?)(?=^      - |\Z)', workflow))
        self.assertIn('--paginate --slurp', steps['List releases'])
        self.assertNotIn('--jq', steps['List releases'])
        self.assertIn('-windows-x64', steps['List releases'])


class Signing(unittest.TestCase):
    """The workflow, rust/release/sign-artifacts.ps1 and .signpath/ agree."""

    def setUp(self):
        self.workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        self.configurations = {path.stem: ET.parse(path).getroot() for path in (ROOT / '.signpath').glob('*.xml')}

    def requests(self):
        """Each SignPath step's inputs, by artifact configuration slug."""
        steps = re.findall(r'(?ms)^        uses: SignPath/github-action-submit-signing-request@\w+\n(.*?)(?=^      - )', self.workflow)
        self.assertTrue(steps)
        return {re.search(r'artifact-configuration-slug: (\S+)', step)[1]: step for step in steps}

    def test_the_nvidia_component_is_never_signed(self):
        # NVIDIA's proprietary NGX library and runtime DLLs stay out of every
        # signed file (docs/code-signing-policy.md): their job never calls
        # SignPath, and neither sign-artifacts.ps1 nor .signpath names them.
        job = re.search(r'(?ms)^  nvidia:\n(.*?)(?=^  \S)', self.workflow)[1]
        self.assertIn('.\\rust\\build.ps1 -FetchDependencies -Nvidia -TargetDirectory', job)
        for word in ('SignPath', 'sign-artifacts', 'SIGNPATH', '-Package'):
            self.assertNotIn(word, job)
        script = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        self.assertIn("$distribution = Join-Path $TargetDirectory 'butterpollo-rust-release'", script)
        for name in ('nvngx', 'truehdr', 'nvidia'):
            self.assertNotIn(name, script.lower())
            for slug, root in self.configurations.items():
                for include in root.iter(f'{NS}include'):
                    self.assertNotIn(name, include.get('path').lower(), slug)
        # The signed host and installer carry none of it: -Nvidia builds only
        # the component's archive, and the package has no NVIDIA flavour.
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertNotIn('nvidia-proprietary', build)
        component = re.search(r'(?ms)^if \(\$Nvidia\) \{\n(.*?)^\}\n', build)[1]
        self.assertIn('rubylight-nvidia-component-$version.zip', component)
        self.assertIn('    return\n', component)
        host = build[build.index(component) + len(component):]
        for name in ('nvngx', 'truehdr', 'NVIDIA_RTX_Video_SDK_License'):
            self.assertNotIn(name, host)
        package = (ROOT / 'rust/release/package.ps1').read_text(encoding='utf-8')
        self.assertNotIn('nvidia', package.lower())
        # The archive holds NVIDIA's files exactly as the host pins them.
        self.assertIn("rust\\core\\media-policy\\src\\nvidia_component.rs", component)
        self.assertIn('is not the file nvidia_component.rs pins', component)

    def test_the_release_never_waits_on_the_nvidia_component(self):
        # An NGC outage or a failed NVIDIA job only delays its files: publish
        # neither needs nor downloads them, and nvidia-assets attaches them to
        # the release publish made, without signing anything.
        job = lambda name: re.search(rf'(?ms)^  {name}:\n(.*?)(?=^  \S)', self.workflow)[1]
        publish = job('publish')
        self.assertIn('    needs: [tag, test, lint, web-lint, windows, certum]\n', publish)
        self.assertNotIn('nvidia', publish)
        self.assertNotIn('nvidia', job('certum').split('steps:')[0])
        assets = job('nvidia-assets')
        self.assertIn('    needs: [tag, nvidia, publish]\n', assets)
        self.assertIn("needs.publish.result == 'success'", assets)
        # Nothing of NVIDIA's is published until the repository variable says
        # so; the nvidia job still builds and keeps its artifact.
        step = re.search(r'(?ms)- name: Attach the NVIDIA component\n(.*?)(?=^      - |\Z)', assets)[1]
        self.assertIn("if: ${{ vars.PUBLISH_NVIDIA_BUILD == 'true' && ", step)
        self.assertIn('-n butterpollo-rust-windows-x64-nvidia', step)
        self.assertIn('rubylight-nvidia-component-$VERSION.zip', step)
        nvidia = job('nvidia')
        self.assertNotIn('PUBLISH_NVIDIA_BUILD', nvidia)
        self.assertIn('name: butterpollo-rust-windows-x64-nvidia', nvidia)
        self.assertIn('rubylight-nvidia-component-*.zip', nvidia)
        for word in ('SignPath', 'sign-artifacts', 'SIGNPATH', 'gh release create'):
            self.assertNotIn(word, assets)

    def test_the_former_nvidia_installer_alias_is_gone(self):
        # The legacy rubylight-nvidia-setup alias for 4.3.2-4.4.0 hosts is no
        # longer built or uploaded, and the updater still accepts only current names.
        self.assertNotIn('rubylight-nvidia-setup', self.workflow)
        script = (ROOT / 'rust/release/sign-local.ps1').read_text(encoding='utf-8')
        self.assertNotIn('rubylight-nvidia-setup', script)
        updater = (ROOT / 'rust/host/stream/src/updater/release.rs').read_text(encoding='utf-8')
        self.assertIn('const INSTALLERS: &[&str] = &["rubylight-setup", "butterpollo-setup"];', updater)

    def test_local_signing_holds_the_release_as_a_draft(self):
        # With LOCAL_SIGNING the maintainer signs on their PC (sign-local.ps1),
        # so publish must never make the unsigned files public; SignPath wins.
        publish = re.search(r'(?ms)^  publish:\n(.*?)(?=^  \S)', self.workflow)[1]
        self.assertIn("LOCAL_SIGNING: ${{ vars.LOCAL_SIGNING == 'true' && vars.CERTUM_SIGNING != 'true' && needs.tag.outputs.sign != 'true' }}", publish)
        self.assertRegex(publish, r'if \[\[ \$LOCAL_SIGNING == true \]\]; then\n\s+flags\+=\(--draft\)')
        script = (ROOT / 'rust/release/sign-local.ps1').read_text(encoding='utf-8')
        # The SignPath order through the same phases: binaries, the catalog made
        # from the signed driver DLL, then the installer rebuilt from them.
        order = ["'CheckMetadata'", "'StageBinaries'", "'ApplyBinaries'", "'StageDriver'", "'ApplyDriver'",
                 "'package.ps1') -Distribution", "'ApplyInstaller'", 'gh release upload', '--draft=false']
        positions = [script.index(step) for step in order]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('if (!$release.isDraft -and !$NoUpload)', script)
        self.assertTrue(script.splitlines()[0].startswith('#Requires -Version 7'))

    def test_certum_signing_fails_closed_and_keeps_the_secrets_in_one_job(self):
        # CI signs with the Certum certificate in the certum job only; with
        # CERTUM_SIGNING on, publish never ships files certum did not sign.
        def job(name):
            return re.search(rf'(?ms)^  {name}:\n(.*?)(?=^  \S)', self.workflow)[1]
        certum = job('certum')
        self.assertIn("vars.CERTUM_SIGNING == 'true'", certum)
        self.assertIn("needs.tag.outputs.sign != 'true'", certum)
        self.assertIn('environment: release-signing', certum)
        self.assertIn('.\\client\\scripts\\certum-login.ps1', certum)
        self.assertIn('.\\rust\\release\\sign-local.ps1 -Tag "v$env:VERSION" -From unsigned -NoUpload', certum)
        self.assertIn('name: rubylight-signed', certum)
        for other in ('tag', 'test', 'lint', 'web-lint', 'windows', 'nvidia', 'publish', 'nvidia-assets'):
            self.assertNotIn('CERTUM_TOTP_SECRET', job(other), other)
        publish = job('publish')
        self.assertIn('needs: [tag, test, lint, web-lint, windows, certum]', publish)
        self.assertIn("(vars.CERTUM_SIGNING != 'true' || needs.tag.outputs.sign == 'true' || needs.certum.result == 'success')", publish)
        self.assertIn("CERTUM_SIGNED: ${{ needs.certum.result == 'success' }}", publish)
        self.assertIn('gh run download "$GITHUB_RUN_ID" -n rubylight-signed -D out', publish)
        self.assertIn("vars.CERTUM_SIGNING != 'true'", publish.split('LOCAL_SIGNING:')[1].split('\n')[0])
        check = (ROOT / '.github/workflows/signing-check.yml').read_text(encoding='utf-8')
        self.assertIn('workflow_dispatch', check)
        self.assertNotIn('gh release', check)
        login = (ROOT / 'client/scripts/certum-login.ps1').read_text(encoding='utf-8')
        self.assertIn("$attempt -le 2", login)
        self.assertNotIn('Write-Host $env:CERTUM_TOTP_SECRET', login)

    def test_certum_totp_matches_rfc_6238(self):
        if shutil.which('pwsh') is None and shutil.which('powershell') is None:
            self.skipTest('PowerShell is not installed')
        shell = shutil.which('pwsh') or shutil.which('powershell')
        result = subprocess.run([shell, '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
                                 str(ROOT / 'client/scripts/certum-login.ps1'), '-SelfTest'],
                                capture_output=True, text=True, timeout=120)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('TOTP self-test passed', result.stdout)

    def test_only_release_runs_sign(self):
        # Every SignPath request waits for a manual approval, so only the tag
        # job's release decision turns signing on.
        self.assertIn("SIGNPATH_ENABLED: ${{ needs.tag.outputs.sign == 'true' }}", self.workflow)
        self.assertIn("timeout-minutes: ${{ needs.tag.outputs.sign == 'true' && 240 || 120 }}", self.workflow)

    def test_each_request_names_a_configuration_and_the_version(self):
        requests = self.requests()
        self.assertEqual(set(requests), {'binaries', 'driver', 'installer'})
        for slug, step in requests.items():
            with self.subTest(slug=slug):
                self.assertIn(slug, self.configurations)
                self.assertIn('version: ${{ toJSON(env.RELEASE_VERSION) }}', step)
                self.assertEqual('service_version: ${{ toJSON(env.SERVICE_VERSION) }}' in step, slug == 'binaries')
                self.assertIn('wait-for-completion: true', step)
                # Long enough for an approver to answer the e-mail.
                timeout = int(re.search(r'wait-for-completion-timeout-in-seconds: (\d+)', step)[1])
                self.assertGreaterEqual(timeout, 1800)

    def test_signed_files_name_rubylight_and_the_release(self):
        # The SignPath Foundation's metadata restriction.
        for slug, root in self.configurations.items():
            with self.subTest(slug=slug):
                parameter = root.find(f'{NS}parameters/{NS}parameter[@name="version"]')
                self.assertIsNotNone(parameter)
                self.assertEqual(parameter.get('required'), 'true')
                for element in root.iter():
                    if element.tag in (f'{NS}pe-file', f'{NS}pe-file-set'):
                        self.assertEqual(element.get('product-name'), 'Rubylight')
                        # The service alone carries its own version (rust/service).
                        includes = [include.get('path') for include in element.iter(f'{NS}include')]
                        service = includes == ['butterpollo-service.exe']
                        self.assertEqual(element.get('product-version'),
                                         '${service_version}' if service else '${version}', includes)
        parameter = self.configurations['binaries'].find(f'{NS}parameters/{NS}parameter[@name="service_version"]')
        self.assertEqual(parameter.get('required'), 'true')
        # sign-artifacts.ps1 checks the service against its own version, the
        # one the workflow passes.
        script = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        self.assertIn("'butterpollo-service.exe') { $serviceVersion } else { $Version }", script)
        self.assertIn(r"Join-Path $PSScriptRoot '..\service\Cargo.toml'", script)
        self.assertIn(r"rust\service\Cargo.toml -Pattern '^version", self.workflow)

    def test_a_service_kept_from_the_previous_release_keeps_its_signature(self):
        # previous_service.py may ship the previous release's signed service:
        # it is neither sent nor replaced, and the request may go without it.
        script = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        kept = re.search(r'(?s)function Test-KeptSigned\(\[string\]\$Name\) \{(.*?)\n\}', script)[1]
        self.assertIn("if ($Name -ne 'butterpollo-service.exe') { return $false }", kept)
        self.assertIn('TimeStamperCertificate', kept)
        stage = script[script.index("'StageBinaries') {"):script.index("'ApplyBinaries') {")]
        self.assertIn('if (Test-KeptSigned $name) {', stage)
        apply = script[script.index("'ApplyBinaries') {"):script.index("'StageDriver') {")]
        self.assertIn('$names = @(Get-Release | Where-Object { !(Test-KeptSigned $_) })', apply)
        service, = [include for include in self.configurations['binaries'].iter(f'{NS}include')
                    if include.get('path') == 'butterpollo-service.exe']
        self.assertEqual((service.get('min-matches'), service.get('max-matches')), ('0', '1'))

    def test_binaries_configuration_lists_the_staged_binaries(self):
        script = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        staged = set(re.findall(r"'([^']+)'", re.search(r'(?s)\$binaries = @\((.*?)\)', script)[1]))
        includes = {element.get('path') for element in self.configurations['binaries'].iter(f'{NS}include')}
        self.assertEqual(includes - {'drivers/rubylight-display/*.dll', 'drivers/rubylight-gamepad/*.dll'}, staged)

    def test_the_ffmpeg_build_takes_the_checked_hash_instead_of_sha256sum(self):
        # MSYS sha256sum failed in the laptop gate's scheduled task (no
        # console), so build.ps1 hands the script the hash it already checked.
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        pinned = re.search(r"\$ffmpegSha256 = '([0-9a-f]{64})'", build)
        self.assertIsNotNone(pinned)
        self.assertIn("ffmpeg-8.1.3.tar.xz' $tarball $ffmpegSha256", build)
        self.assertIn('$env:FFMPEG_SOURCE_SHA256 = $ffmpegSha256', build)
        script = (ROOT / 'rust/tools/build_ffmpeg.sh').read_text(encoding='utf-8')
        self.assertIn('SOURCE_SHA256=${FFMPEG_SOURCE_SHA256:-', script)

    def test_scripts_ask_for_the_service_setup_recorded(self):
        # A side-by-side installation's service is not ApolloService, which may
        # be another host's there. The scripts read setup's record, whose
        # names live in one place; the service itself names nobody.
        names = (ROOT / 'rust/core/session/src/host_service.rs').read_text(encoding='utf-8')
        self.assertIn(r'KEY: &str = "SOFTWARE\\Rubylight"', names)
        self.assertIn('VALUE: &str = "ServiceName"', names)
        self.assertIn('DEFAULT: &str = "ApolloService"', names)
        self.assertIn('SIDE_BY_SIDE: &str = "RubylightService"', names)
        for script in ('rust/service.ps1', 'rust/release/elevated.ps1',
                       'rust/tests/collect_environment.ps1'):
            text = (ROOT / script).read_text(encoding='utf-8')
            self.assertIn(r"'HKLM:\SOFTWARE\Rubylight' -Name ServiceName", text, script)
            self.assertIn("-ne 'RubylightService')", text, script)
            # The default only as the fallback, assigned once.
            self.assertEqual(text.count('ApolloService'), 1, script)
        # The one that manages the service must not refuse over a lost record.
        script = (ROOT / 'rust/service.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$own.PathName -like '*\butterpollo-service.exe*'", script)
        # The service stays as it is released: Windows ignores the name an
        # own-process service gives, so it runs under either.
        supervisor = (ROOT / 'rust/service/src/supervisor.rs').read_text(encoding='utf-8')
        self.assertEqual(supervisor.count('NAME'), 4)  # Its comment, the constant and these:
        self.assertIn('SERVICE_WIN32_OWN_PROCESS', supervisor)
        self.assertIn('StartServiceCtrlDispatcherW(table.as_ptr())', supervisor)
        self.assertIn('RegisterServiceCtrlHandlerExW(PCWSTR(service_name.as_ptr()),', supervisor)

    def test_the_display_driver_is_packaged_where_setup_and_signing_look(self):
        # rust/build.ps1 lays the package out; setup and the signing steps
        # each name the same folder.
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$distribution 'drivers\rubylight-display'", build)
        self.assertIn("'install-local.ps1'", build)
        self.assertIn(r"'sunshine\nefconc.exe'", build)
        # Rubylight's own driver replaced libvirtualdisplay, which is no
        # longer packaged; setup removes it from earlier installations
        # itself, without a script.
        self.assertNotIn(r"'drivers\display'", build)
        self.assertNotIn('libvirtualdisplay v1.6.3', build)
        self.assertNotIn('remove-libvirtualdisplay', build)
        install = '\n'.join(
            (ROOT / path).read_text(encoding='utf-8')
            for path in ('rust/setup/src/install.rs', 'rust/setup/src/install/drivers.rs')
        )
        self.assertIn('crate::libvirtualdisplay::remove(', install)
        self.assertNotIn('remove-libvirtualdisplay', install)
        self.assertNotIn(r'"drivers\\display\\install.ps1"', install)
        # A default build number lost to an installed development build: the
        # packaged driver carries the release version.
        self.assertIn("'build-package.ps1') -Version $driverVersion", build)
        for folder, driver in (('displayDriver', 'vdisplay'), ('gamepadDriver', 'vgamepad')):
            self.assertIn(fr'Assert-DriverVersion "${folder}\rubylight_{driver}.inf" $driverVersion', build)
        script = r'drivers\\rubylight-display\\install-local.ps1'
        self.assertIn(f'"{script}"', install)
        # The service sets the driver up again only when it is missing
        # (--repair-drivers), never after a settings edit: an unattended
        # uninstall after one broke measurements on the development PC.
        service = '\n'.join(
            (ROOT / path).read_text(encoding='utf-8')
            for path in ('rust/service/src/supervisor.rs', 'rust/service/src/driver_watch.rs')
        )
        self.assertIn(r'"drivers\\rubylight-display\\install-local.ps1"', service)
        self.assertNotIn('--rubylight-display', service)
        self.assertNotIn('virtual_display_driver', service)
        # Its presence check runs as a host task (rust/host/src/service_tasks.rs).
        self.assertNotIn('virtual_display_driver', (ROOT / 'rust/host/src/service_tasks.rs').read_text(encoding='utf-8'))
        signing = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$distribution 'drivers\rubylight-display'", signing)
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        self.assertIn(r'butterpollo-rust-release\drivers\rubylight-display', workflow)
        # install-local.ps1 finds the package and nefconc.exe beside itself.
        installer = (ROOT / 'rust/drivers/rubylight-vdisplay/install-local.ps1').read_text(encoding='utf-8')
        self.assertIn("Join-Path $PSScriptRoot 'rubylight_vdisplay.inf'", installer)
        self.assertIn("Join-Path $PSScriptRoot 'nefconc.exe'", installer)
        # Removing a device the host still drives returns 3010: done at the
        # next restart, not a failure (setup's first removal on the
        # development PC failed on it).
        self.assertIn("Invoke-Restartable @('/remove-device'", installer)
        self.assertIn("Invoke-Restartable @('/delete-driver'", installer)
        self.assertNotRegex(installer, r"Invoke-Checked pnputil @\('/(remove-device|delete-driver)'")
        # A newer package in the driver store kept the device while its
        # signer lost its trust: the device must end on the package just
        # added, found by its INF's hash.
        self.assertIn('(Get-CurrentPackage) -ne $ours', installer)
        # Smart App Control, S mode and App Control (WDAC) refuse a driver
        # signed on the PC: setup says so instead of a generic failure, before
        # any certificate is made.
        for check in ('VerifiedAndReputablePolicyState -eq 1', 'SkuPolicyRequired -eq 1',
                      'UsermodeCodeIntegrityPolicyEnforcementStatus -eq 2', 'DRIVER_UNSUPPORTED: '):
            self.assertIn(check, installer)
        self.assertLess(installer.index('$refusal = if'), installer.index('Protect-Catalog (Join-Path $work'))
        self.assertIn("Get-Packages | Where-Object { $_ -ne $ours }", installer)
        # No half-installed device: a refusing PC loses an earlier install,
        # and a failed fresh install takes back what it added; both record
        # why for the console.
        refusal = installer[installer.index('$refusal = if'):installer.index('Protect-Catalog (Join-Path $work')]
        self.assertLess(refusal.index('Remove-Install $recorded'), refusal.index('Set-Problem $refusal'))
        rollback = installer[installer.index('    } catch {\n        $failure = $_'):]
        for step in ("pnputil /remove-device", "Where-Object { $_ -notin $before }", "Remove-Trust $signer.Thumbprint", "Set-Problem"):
            self.assertIn(step, rollback)

    def test_the_gamepad_driver_is_packaged_where_setup_and_signing_look(self):
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$distribution 'drivers\rubylight-gamepad'", build)
        self.assertIn(r"'sunshine\nefconc.exe'", build)
        self.assertNotIn(r"'drivers\gamepad'", build)
        self.assertNotIn('VibeshineVhfGamepad.cat', build)
        self.assertNotIn('libvirtualgamepad v0.1.0-beta.10', build)
        install = '\n'.join(
            (ROOT / path).read_text(encoding='utf-8')
            for path in ('rust/setup/src/install.rs', 'rust/setup/src/install/drivers.rs')
        )
        self.assertIn('crate::libvirtualgamepad::remove(', install)
        self.assertIn(r'"drivers\\rubylight-gamepad\\install-local.ps1"', install)
        self.assertNotIn(r'"drivers\\gamepad\\install.ps1"', install)
        signing = (ROOT / 'rust/release/sign-artifacts.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$distribution 'drivers\rubylight-gamepad'", signing)
        workflow = (ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8')
        self.assertIn(r'butterpollo-rust-release\drivers\rubylight-gamepad', workflow)
        installer = (ROOT / 'rust/drivers/rubylight-vgamepad/install-local.ps1').read_text(encoding='utf-8')
        self.assertIn("Join-Path $PSScriptRoot 'rubylight_vgamepad.inf'", installer)
        self.assertIn("Join-Path $PSScriptRoot 'nefconc.exe'", installer)
        self.assertIn("Invoke-Restartable @('/remove-device'", installer)
        self.assertIn("Invoke-Restartable @('/delete-driver'", installer)
        self.assertIn("pnputil /restart-device $device.InstanceId", installer)
        self.assertIn("'CM_PROB_DISABLED', 'CM_PROB_DISABLED_SERVICE'", installer)
        self.assertIn('(Get-CurrentPackage) -ne $ours', installer)
        for check in ('VerifiedAndReputablePolicyState -eq 1', 'SkuPolicyRequired -eq 1',
                      'UsermodeCodeIntegrityPolicyEnforcementStatus -eq 2', 'DRIVER_UNSUPPORTED: '):
            self.assertIn(check, installer)
        refusal = installer[installer.index('$refusal = if'):installer.index('Protect-Catalog (Join-Path $work')]
        self.assertLess(refusal.index('Remove-Install $recorded'), refusal.index('Set-Problem $refusal'))
        rollback = installer[installer.index('    } catch {\n        $failure = $_'):]
        for step in ("pnputil /remove-device", "Where-Object { $_ -notin $before }", "Remove-Trust $signer.Thumbprint", "Set-Problem"):
            self.assertIn(step, rollback)
        inx = (ROOT / 'rust/drivers/rubylight-vgamepad/rubylight_vgamepad.inx').read_text(encoding='utf-8')
        self.assertIn('$UMDFVERSION$', inx)
        self.assertNotIn('$UMDFCOINSTALLERVERSION$', inx)
        get_device = re.search(r'(?s)function Get-Device \{(.*?)\n\}', installer)[1]
        self.assertNotIn('-Class System', get_device)


@unittest.skipUnless(shutil.which('pwsh'), 'PowerShell 7')
class DriverPackageVersion(unittest.TestCase):
    def test_driver_version_survives_a_cold_or_warm_header_cache(self):
        # Exercise the actual environment handoff, without downloading a kit,
        # loading a driver or entering a Visual Studio developer shell.
        env = (ROOT / 'rust/drivers/rubylight-vdisplay/driver-env.ps1').read_text(encoding='utf-8')
        handoff = env[env.index('Remove-Item Env:CARGO_TARGET_DIR'):]
        build = (ROOT / 'rust/build.ps1').read_text(encoding='utf-8')
        start = build.index('function Assert-DriverVersion')
        guard = build[start:build.index('\n}\n', start) + 3]
        with tempfile.TemporaryDirectory() as work:
            path = pathlib.Path(work)
            (path / 'driver-env.ps1').write_text(handoff, encoding='utf-8')
            (path / 'fetch-iddcx.ps1').write_text(r"""
                $iddcxRoot = Join-Path $PSScriptRoot 'headers'
                if (!(Test-Path $iddcxRoot)) {
                    $version = '10.0.28000.2526'
                    $package = 'kit'
                    New-Item -ItemType Directory -Path $iddcxRoot | Out-Null
                }
            """, encoding='utf-8')
            (path / 'verify.ps1').write_text(guard + r"""
                $ErrorActionPreference = 'Stop'
                foreach ($phase in 'cold', 'warm') {
                    $Version = '7.9.5.8405'
                    $package = 'display'
                    . ./driver-env.ps1
                    if ($Version -ne '7.9.5.8405' -or $package -ne 'display' -or
                        $env:RLVD_IDDCX_ROOT -ne (Join-Path $PSScriptRoot 'headers')) {
                        throw "driver version changed during $phase fetch"
                    }
                }
                $good = "DriverVer = 12/17/2026,$Version"
                $good | Set-Content driver.inf -Encoding Unicode
                Assert-DriverVersion ./driver.inf $Version
                foreach ($bad in 'DriverVer=12/17/2026,10.0.28000.2526', "$good.1", "$good`n$good", 'DriverVer=', '[Version]') {
                    $bad | Set-Content driver.inf
                    try { Assert-DriverVersion ./driver.inf $Version }
                    catch {
                        if ($_.Exception.Message -like 'Expected DriverVer *') { continue }
                        throw
                    }
                    throw 'wrong or ambiguous version accepted'
                }
            """, encoding='utf-8')
            subprocess.run(['pwsh', '-NoProfile', '-NonInteractive', '-File', 'verify.ps1'],
                           cwd=work, check=True, timeout=30)


_DRIVER_POLICY_CASES = (
    ('sac_on', 1, 0, 0),
    ('sac_evaluating', 2, 0, 0),
    ('s_mode', 0, 1, 0),
    ('umci_enforced', 0, 0, 2),
    ('hvci_only', 0, 0, 0),
)


def _driver_policy_script(driver):
    installer = (ROOT / 'rust/drivers' / driver / 'install-local.ps1').read_text(encoding='utf-8')
    start = installer.index('function Get-Refusal {')
    function = installer[start:installer.index('\n}\n', start) + 3]
    rows = ',\n            '.join(
        f"@{{ name = '{name}'; sac = {sac}; sku = {sku}; umci = {umci} }}"
        for name, sac, sku, umci in _DRIVER_POLICY_CASES
    )
    return textwrap.dedent("""\
        $ErrorActionPreference = 'Stop'
        $ProgressPreference = 'SilentlyContinue'
        $script:mockPolicy = $null
        $script:mockGuard = $null
        function Get-ItemProperty { $script:mockPolicy }
        function Get-CimInstance { $script:mockGuard }
        """) + function + textwrap.dedent(f"""
        $cases = @(
            {rows}
        )
        $results = @{{}}
        foreach ($case in $cases) {{
            $script:mockPolicy = [pscustomobject]@{{ VerifiedAndReputablePolicyState = $case.sac; SkuPolicyRequired = $case.sku }}
            $script:mockGuard = [pscustomobject]@{{ UsermodeCodeIntegrityPolicyEnforcementStatus = $case.umci; CodeIntegrityPolicyEnforcementStatus = 2 }}
            $r = Get-Refusal
            $results[$case.name] = if ($r) {{ [string]$r }} else {{ 'NONE' }}
        }}
        $results | ConvertTo-Json -Compress
        """)


def _run_driver_policy_cases(driver):
    script = _driver_policy_script(driver)
    encoded = base64.b64encode(script.encode('utf-16le')).decode('ascii')
    result = subprocess.run(['powershell.exe', '-NoProfile', '-NonInteractive', '-EncodedCommand', encoded],
                            capture_output=True, text=True, timeout=60)
    if result.returncode != 0:
        raise AssertionError(f'{driver} Get-Refusal policy check failed: {result.stderr or result.stdout}')
    return json.loads(result.stdout.strip())


@unittest.skipUnless(os.name == 'nt', 'Windows PowerShell')
class DisplayDriverPolicy(unittest.TestCase):
    """install-local.ps1's Get-Refusal against the policies that refuse a
    driver signed on the PC, with the registry and WMI answers mocked."""

    @classmethod
    def setUpClass(cls):
        cls.results = _run_driver_policy_cases('rubylight-vdisplay')

    def test_smart_app_control_on_refuses_and_says_what_to_do(self):
        text = self.results['sac_on']
        self.assertTrue(text.startswith('Smart App Control is on'), text)
        self.assertIn('signed Rubylight release', text)
        self.assertIn('physical display', text)

    def test_smart_app_control_evaluating_does_not_refuse(self):
        self.assertEqual(self.results['sac_evaluating'], 'NONE')

    def test_s_mode_refuses(self):
        self.assertTrue(self.results['s_mode'].startswith('Windows runs in S mode'))

    def test_an_enforced_app_control_policy_refuses(self):
        self.assertTrue(self.results['umci_enforced'].startswith('An App Control policy'))

    def test_memory_integrity_alone_does_not_refuse(self):
        # Kernel-mode code integrity (HVCI) is on in the mock; the driver
        # installs there, as on the development PC.
        self.assertEqual(self.results['hvci_only'], 'NONE')


@unittest.skipUnless(os.name == 'nt', 'Windows PowerShell')
class GamepadDriverPolicy(unittest.TestCase):
    """install-local.ps1's Get-Refusal for the virtual gamepad driver against the
    policies that refuse a driver signed on the PC."""

    @classmethod
    def setUpClass(cls):
        cls.results = _run_driver_policy_cases('rubylight-vgamepad')

    def test_smart_app_control_on_refuses_and_says_what_to_do(self):
        text = self.results['sac_on']
        self.assertTrue(text.startswith('Smart App Control is on'), text)
        self.assertIn('signed Rubylight release', text)
        self.assertIn('controller input', text)

    def test_smart_app_control_evaluating_does_not_refuse(self):
        self.assertEqual(self.results['sac_evaluating'], 'NONE')

    def test_s_mode_refuses(self):
        self.assertTrue(self.results['s_mode'].startswith('Windows runs in S mode'))

    def test_an_enforced_app_control_policy_refuses(self):
        self.assertTrue(self.results['umci_enforced'].startswith('An App Control policy'))

    def test_memory_integrity_alone_does_not_refuse(self):
        self.assertEqual(self.results['hvci_only'], 'NONE')


class LinkCompare(unittest.TestCase):
    """The pure analysis of the link-speed harness (linkcompare.py): series, noise and the B8 verdicts."""

    @classmethod
    def setUpClass(cls):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import linkcompare
        cls.lc = linkcompare

    def run_dict(self, p50=13.0, p99=26.0, lost=0.0, kbps=(14988,), rate=1000, **extra):
        run = dict(rate=rate, e2e_ms=dict(p50=p50, p99=p99), lost_percent=lost, freezes=dict(count=0, total_ms=0, longest_ms=0),
                   encoder_kbps_seen=list(kbps), encoder_kbps_negotiated=kbps[0], encoder_kbps_last20_mean=float(kbps[-1]),
                   adaptive_changes=dict(adaptive_bitrate=0, link_rate=0), freeze_events=[], series={},
                   pacing_selected=['network pacing selected pacing_bps=800000000'], pacing_kbps_series=[[0, 0], [1, 800000], [2, 800000]])
        run.update(extra)
        return run

    def judge2(self, *args):
        return self.lc.judge(*args, repeats=2)

    def failed(self, row):
        return sorted(c['name'] for c in row['checks'] if not c['ok'])

    def test_healthy_arms_are_the_nine_rate_and_bitrate_pairs(self):
        names = self.lc.hz_arm_names()
        self.assertEqual(len(names), 9)
        self.assertIn('hz-r1000-hevc-20', names)
        self.assertIn('hz-r300-hevc-80', names)
        self.assertEqual(self.lc.base_name('hz-r500-hevc-40@2'), 'hz-r500-hevc-40')

    def test_every_hz_arm_is_judged_as_healthy(self):
        for name in self.lc.hz_arm_names():
            self.assertEqual(self.lc.group_of(name), 'healthy')
        self.assertEqual(self.lc.group_of('r1000-av1-def'), 'healthy')
        self.assertEqual(self.lc.group_of('r150-hevc-hi'), 'above')
        self.assertEqual(self.lc.group_of('step-80-10-80-40m'), 'steps')

    def test_identical_healthy_runs_pass(self):
        row = self.judge2('hz-r1000-hevc-20', [self.run_dict()] * 2, [self.run_dict(p50=13.2)] * 2)
        self.assertEqual(row['verdict'], 'PASS', row['checks'])
        self.assertTrue(row['bitrate_equal'] and row['pacing_equal'])

    def test_healthy_p50_bound_is_two_sided_and_p99_is_one_sided(self):
        a = [self.run_dict()] * 2
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [self.run_dict(p50=13.4)] * 2)), ['p50'])
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [self.run_dict(p50=12.6)] * 2)), ['p50'])
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [self.run_dict(p99=27.5)] * 2)), ['p99'])
        self.assertEqual(self.judge2('hz-r1000-hevc-20', a, [self.run_dict(p99=20.0)] * 2)['verdict'], 'PASS')

    def test_a_bitrate_change_or_different_pacing_fails_a_healthy_arm(self):
        a = [self.run_dict()] * 2
        changed = self.run_dict(kbps=(14988, 9000), adaptive_changes=dict(adaptive_bitrate=0, link_rate=2))
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [changed] * 2)), ['bitrate'])
        slower = self.run_dict(pacing_selected=['network pacing selected pacing_bps=30000000'])
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [slower] * 2)), ['pacing'])
        paced = self.run_dict(pacing_kbps_series=[[0, 0], [1, 30000]])
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', a, [paced] * 2)), ['pacing'])

    def test_a_baseline_from_before_the_pacing_series_matches_on_the_pacing_line_alone(self):
        old = self.run_dict()
        del old['pacing_kbps_series']
        row = self.judge2('hz-r1000-hevc-20', [old] * 2, [self.run_dict()] * 2)
        self.assertTrue(row['pacing_equal'])
        slower = self.run_dict(pacing_selected=['network pacing selected pacing_bps=30000000'])
        self.assertEqual(self.failed(self.judge2('hz-r1000-hevc-20', [old] * 2, [slower] * 2)), ['pacing'])

    def test_a_candidate_without_the_pacing_series_fails_against_a_baseline_with_it(self):
        lost = self.run_dict()
        del lost['pacing_kbps_series']
        a = [self.run_dict()] * 2
        row = self.judge2('hz-r1000-hevc-20', a, [lost] * 2)
        self.assertFalse(row['pacing_equal'])
        self.assertEqual(self.failed(row), ['pacing'])

    def test_a_field_new_on_one_side_of_the_pacing_line_is_not_a_difference(self):
        old = 'network pacing selected pacing_bps=800000000 wire_budget_bps=20173441 link_bps=2500000000 configured_kbps=0'
        new = 'network pacing selected pacing_bps=800000000 wire_budget_bps=20173441 link_bps=2500000000 client_link_mbps=0 configured_kbps=0'
        a = [self.run_dict(pacing_selected=[old])] * 2
        row = self.judge2('hz-r1000-hevc-20', a, [self.run_dict(pacing_selected=[new])] * 2)
        self.assertTrue(row['pacing_equal'])
        self.assertEqual(row['verdict'], 'PASS', row['checks'])
        # The pacing values themselves still count, and so does the number of lines.
        for text in (new.replace('pacing_bps=800000000', 'pacing_bps=30000000'),
                     new.replace('link_bps=2500000000', 'link_bps=1000000000'),
                     new.replace('wire_budget_bps=20173441', 'wire_budget_bps=1')):
            row = self.judge2('hz-r1000-hevc-20', a, [self.run_dict(pacing_selected=[text])] * 2)
            self.assertEqual(self.failed(row), ['pacing'], text)
        row = self.judge2('hz-r1000-hevc-20', a, [self.run_dict(pacing_selected=[new, new])] * 2)
        self.assertEqual(self.failed(row), ['pacing'])

    def test_loss_worse_than_the_baseline_fails(self):
        row = self.judge2('hz-r300-hevc-80', [self.run_dict(lost=0.0)] * 2, [self.run_dict(lost=0.2)] * 2)
        self.assertEqual(self.failed(row), ['loss'])

    def test_too_few_repeats_do_not_pass(self):
        row = self.lc.judge('hz-r1000-hevc-20', [self.run_dict()], [self.run_dict()], repeats=2)
        self.assertEqual((row['verdict'], self.failed(row)), ('FAIL', ['repeats']))
        self.assertEqual(self.lc.judge('hz-r1000-hevc-20', [self.run_dict()], [self.run_dict()], repeats=1)['verdict'], 'PASS')

    def test_median_over_repeats_absorbs_one_noisy_run(self):
        a = [self.run_dict(p50=13.0), self.run_dict(p50=13.1), self.run_dict(p50=13.0)]
        b = [self.run_dict(p50=13.1), self.run_dict(p50=14.5), self.run_dict(p50=13.2)]
        self.assertEqual(self.lc.judge('hz-r1000-hevc-20', a, b, repeats=3)['verdict'], 'PASS')

    def test_a_run_without_data_fails(self):
        row = self.lc.judge('hz-r1000-hevc-20', [self.run_dict()] * 2, [dict(error='no frames.csv')] * 2)
        self.assertEqual(row['verdict'], 'FAIL')

    def test_above_the_link_needs_low_late_loss_short_freezes_and_a_bitrate_near_the_fit(self):
        fit = self.lc.fit_encoder_kbps(150, 450000)
        good_series = {str(s): dict(sent=60, delivered=60) for s in range(10)}
        good = self.run_dict(rate=150, kbps=(450000, fit), series=good_series, lost=3.0, encoder_kbps_last20_mean=0.8 * fit)
        a = self.run_dict(rate=150, lost=99.0, kbps=(450000,))
        self.assertEqual(self.lc.judge('r150-hevc-hi', [a], [good], repeats=1)['verdict'], 'PASS')
        low = dict(good, encoder_kbps_last20_mean=0.5 * fit)
        self.assertEqual(self.failed(self.lc.judge('r150-hevc-hi', [a], [low], repeats=1)), ['bitrate'])
        late = {str(s): dict(sent=60, delivered=60 if s < 5 else 50) for s in range(10)}
        self.assertEqual(self.failed(self.lc.judge('r150-hevc-hi', [a], [dict(good, series=late)], repeats=1)), ['loss after 3 s'])
        frozen = dict(good, freeze_events=[[4.0, 5.5, 1500.0]])
        self.assertEqual(self.failed(self.lc.judge('r150-hevc-hi', [a], [frozen], repeats=1)), ['freeze after 3 s'])
        early = dict(good, freeze_events=[[0.5, 2.0, 1500.0]])
        self.assertEqual(self.lc.judge('r150-hevc-hi', [a], [early], repeats=1)['verdict'], 'PASS')

    def test_at_the_link_rate_limits_freezes_loss_and_bitrate(self):
        fit = self.lc.fit_encoder_kbps(20, 14988)
        ok = self.run_dict(rate=20, lost=1.0, kbps=(14988, fit), encoder_kbps_last20_mean=0.9 * fit,
                           freezes=dict(count=3, total_ms=900.0, longest_ms=400.0))
        a = self.run_dict(rate=20, lost=30.0)
        self.assertEqual(self.lc.judge('r20-hevc-def', [a], [ok], repeats=1)['verdict'], 'PASS')
        many = dict(ok, freezes=dict(count=4, total_ms=900.0, longest_ms=400.0))
        self.assertEqual(self.failed(self.lc.judge('r20-hevc-def', [a], [many], repeats=1)), ['freezes'])
        long = dict(ok, freezes=dict(count=2, total_ms=1200.0, longest_ms=700.0))
        self.assertEqual(self.failed(self.lc.judge('r20-hevc-def', [a], [long], repeats=1)), ['freezes'])
        self.assertEqual(self.failed(self.lc.judge('r20-hevc-def', [a], [dict(ok, lost_percent=2.5)], repeats=1)), ['loss'])

    def test_step_arm_needs_short_freezes_and_a_recovery_within_20_seconds(self):
        settle = lambda back: [dict(rate=10, at_s=20.0), dict(rate=80, at_s=40.0, encoder_recovered_90_s=back)]
        ok = self.run_dict(rate=80, lost=1.5, phase_freeze_ms=[0.0, 900.0, 0.0], step_settle=settle(12.0))
        a = self.run_dict(rate=80, lost=29.0)
        self.assertEqual(self.lc.judge('step-80-10-80', [a], [ok], repeats=1)['verdict'], 'PASS')
        self.assertEqual(self.failed(self.lc.judge('step-80-10-80', [a], [dict(ok, phase_freeze_ms=[0, 1600.0, 0])], repeats=1)), ['freeze per step'])
        self.assertEqual(self.failed(self.lc.judge('step-80-10-80', [a], [dict(ok, step_settle=settle(None))], repeats=1)), ['rate back'])
        self.assertEqual(self.failed(self.lc.judge('step-80-10-80', [a], [dict(ok, step_settle=settle(25.0))], repeats=1)), ['rate back'])
        self.assertEqual(self.failed(self.lc.judge('step-80-10-80', [a], [dict(ok, lost_percent=3.5)], repeats=1)), ['loss'])

    def test_arms_that_must_not_cut(self):
        a = self.run_dict(rate=150)
        self.assertEqual(self.lc.judge('wifi', [a], [self.run_dict(rate=150)], repeats=1)['verdict'], 'PASS')
        cut = self.run_dict(rate=150, adaptive_changes=dict(adaptive_bitrate=0, link_rate=1))
        self.assertEqual(self.failed(self.lc.judge('wifi', [a], [cut], repeats=1)), ['no change'])

    def test_unchanged_4k_arm_may_improve_but_not_regress(self):
        a = self.run_dict(p50=34.6, p99=91.4, lost=13.7)
        better = self.run_dict(p50=22.0, p99=40.0, lost=0.0)
        self.assertEqual(self.lc.judge('r1000-hevc-4k', [a], [better], repeats=1)['verdict'], 'PASS')
        worse = self.run_dict(p50=35.5, p99=91.4, lost=13.7)
        self.assertEqual(self.failed(self.lc.judge('r1000-hevc-4k', [a], [worse], repeats=1)), ['p50'])

    def test_fit_matches_the_design_numbers(self):
        # The design quotes a stream cut to about 13 Mbps on a 20 Mbit/s link.
        self.assertTrue(12500 <= self.lc.fit_encoder_kbps(20, 14988) <= 13500)
        self.assertEqual(self.lc.fit_encoder_kbps(1000, 14988), 14988)
        self.assertLess(self.lc.video_wire_bps(self.lc.fit_encoder_kbps(150, 450000)), 150e6 * 0.9)
        self.assertGreater(self.lc.fit_encoder_kbps(300, 450000), self.lc.fit_encoder_kbps(150, 450000))

    def test_fit_agrees_with_the_host_wire_budget(self):
        # Host log, 20 Mbps client: 14988 kbps of video is about 20.17 Mbps of wire (wire_budget_bps in "network pacing selected").
        self.assertAlmostEqual(self.lc.video_wire_bps(14988) / 20173441, 1.0, delta=0.02)

    def test_mean_of_the_last_twenty_seconds(self):
        series = [[t, 100.0] for t in range(0, 30)] + [[t, 10.0] for t in range(30, 51)]
        self.assertAlmostEqual(self.lc.mean_last(series), 10.0)
        self.assertAlmostEqual(self.lc.mean_last([[0, 5.0], [10, 15.0]]), 10.0)
        self.assertIsNone(self.lc.mean_last([]))

    def test_recovery_time_is_measured_from_the_link_returning(self):
        series = [[38, 3000], [40, 3400], [41, 4000], [45, 14000], [46, 14500]]
        self.assertEqual(self.lc.recovery_time(series, 40.0, 13489), 5.0)
        self.assertIsNone(self.lc.recovery_time(series, 40.0, 15000))
        self.assertEqual(self.lc.recovery_time(series, 40.0, 3000), 0.0)

    def test_a_freeze_across_a_step_belongs_to_the_phase_after_it(self):
        # Frames sent at 19.9 s and 40.0 s with 20.1 s between their display times, steps at 20 s and 40 s.
        events = self.lc.freeze_events([(0, 19.9), (20_100_000, 40.0), (20_116_000, 40.02)], 100.0)
        self.assertEqual(len(events), 1)
        longest = self.lc.phase_freezes(events, [20.0, 40.0], 60)
        self.assertLessEqual(longest[0], 100.5)
        self.assertGreater(longest[1], 19_900.0)
        self.assertEqual(longest[2], 0.0)

    def test_short_gaps_are_not_freezes(self):
        self.assertEqual(self.lc.freeze_events([(0, 0.0), (16_000, 0.016), (40_000, 0.04)], 100.0), [])

    def test_loss_after_a_second_counts_only_later_bins(self):
        series = {'0': dict(sent=60, delivered=0), '3': dict(sent=60, delivered=59), '4': dict(sent=60, delivered=60)}
        self.assertEqual(self.lc.loss_after(series, 3), round(100 / 120, 2))
        self.assertIsNone(self.lc.loss_after(series, 9))

    def test_noise_gives_the_repeats_a_bound_needs(self):
        runs = {'hz-r1000-hevc-20': [self.run_dict(p50=12.9), self.run_dict(p50=13.1)],
                'hz-r500-hevc-20': [self.run_dict(p50=13.0), self.run_dict(p50=13.3)], 'lone': [self.run_dict(p50=1.0)]}
        stats = self.lc.noise_stats(runs)
        self.assertEqual(sorted(stats['arms']), ['hz-r1000-hevc-20', 'hz-r500-hevc-20'])
        self.assertAlmostEqual(stats['max_range'], 0.3, places=3)
        self.assertAlmostEqual(stats['pooled_sigma'], ((0.2 ** 2 / 2 + 0.3 ** 2 / 2) / 2) ** 0.5, places=3)
        self.assertGreaterEqual(stats['repeats_worst'], stats['repeats_pooled'])

    def test_repeats_needed_grows_with_the_square_of_the_spread(self):
        self.assertEqual(self.lc.repeats_needed(0.0), 1)
        self.assertEqual(self.lc.repeats_needed(0.05), 1)
        self.assertEqual(self.lc.repeats_needed(0.2), 4)
        self.assertEqual(self.lc.repeats_needed(0.4), 14)

    def test_pooled_delta_over_healthy_arms(self):
        a = self.run_dict(p50=13.0)
        rows = [self.lc.judge('hz-r1000-hevc-20', [a], [self.run_dict(p50=13.2)], repeats=1),
                self.lc.judge('hz-r500-hevc-20', [a], [self.run_dict(p50=12.8)], repeats=1),
                self.lc.judge('wifi', [a], [self.run_dict(p50=20.0)], repeats=1)]
        self.assertEqual(self.lc.pooled_healthy_delta(rows), (0.0, 2))
        self.assertIn('mean delta p50 over 2 healthy arms', self.lc.format_rows(rows))
        self.assertGreaterEqual(self.lc.DEFAULT_REPEATS, self.lc.repeats_needed(0.5))

    def test_load_runs_groups_repeats_by_arm(self):
        with tempfile.TemporaryDirectory() as t:
            for folder, p50 in (('hz-r1000-hevc-20', 13.0), ('hz-r1000-hevc-20@2', 13.1), ('wifi', 16.0)):
                d = pathlib.Path(t, folder); d.mkdir()
                (d / 'result.json').write_text(json.dumps(self.run_dict(p50=p50)))
            pathlib.Path(t, 'motion.log').write_text('x')
            runs = self.lc.load_runs(t)
            self.assertEqual({k: len(v) for k, v in runs.items()}, {'hz-r1000-hevc-20': 2, 'wifi': 1})
            rows = self.lc.compare([t], [t], repeats=1)
            self.assertEqual([r['verdict'] for r in rows], ['PASS', 'PASS'])
            self.assertIn('hz-r1000-hevc-20', self.lc.format_rows(rows))


NS = '{http://signpath.io/artifact-configuration/v1}'


class PortedCredits(unittest.TestCase):
    """Code ported from Foundation Sunshine is credited by file in NOTICE, which AGENTS.md points to."""

    PORTED = ['rust/core/media-policy/src/hdr_dynamic.rs', 'rust/windows/abi/src/shaders/color.hlsl',
              'rust/windows/graphics/src/compute_hdr_stats.rs']

    def test_notice_names_every_ported_hdr_file(self):
        notice = ' '.join((ROOT / 'NOTICE').read_text(encoding='utf-8').split())
        agents = (ROOT / 'AGENTS.md').read_text(encoding='utf-8').split('\n## ')[0]
        for path in self.PORTED:
            self.assertIn('Foundation Sunshine', (ROOT / path).read_text(encoding='utf-8'), path)
            self.assertIn(path, notice)
        self.assertIn('hdr_luminance_analysis_cs.hlsl', notice)
        self.assertIn('hdr_stats_cs', notice)
        self.assertIn('[NOTICE](NOTICE) credits each port file by file', agents)
        # The earlier credits stay.
        self.assertIn('video_hdr_metadata.cpp and video_hdr_bitstream.cpp', notice)
        self.assertIn('commit 3340d28', notice)

    def test_release_notes_and_setting_text_carry_no_port_credits(self):
        # Credits live in the code, NOTICE, THIRD_PARTY.md and the README, not in what users read per release.
        texts = [*sorted((ROOT / 'rust/release/notes.d').glob('*.md')),
                 *sorted((ROOT / 'client/notes.d').glob('*.md')),
                 *sorted((ROOT / 'rust/web/src/lib/schema').glob('*.ts'))]
        self.assertTrue(texts)
        for path in texts:
            # Code comments may credit; what the console shows may not.
            text = '\n'.join(line for line in path.read_text(encoding='utf-8').splitlines()
                             if not line.lstrip().startswith(('//', '*', '/*')))
            for name in ('Foundation Sunshine', 'AlkaidLab', 'Annex'):
                self.assertNotIn(name, text, path)


@unittest.skipUnless(sys.platform == 'win32', 'the stream fixtures use Windows')
class StreamArguments(unittest.TestCase):
    def test_help_formats_gpu_load_without_starting_a_stream(self):
        import runpy
        tool = ROOT / 'rust/release/e2e.py'
        output = io.StringIO()
        with mock.patch.object(sys, 'path', [str(tool.parent), *sys.path]), \
                mock.patch.object(sys, 'argv', [str(tool), '--help']), \
                mock.patch.dict(sys.modules, requests=mock.Mock()), \
                contextlib.redirect_stdout(output), self.assertRaises(SystemExit) as stopped:
            runpy.run_path(str(tool), run_name='__main__')
        self.assertEqual(stopped.exception.code, 0)
        self.assertIn('99% 3D GPU load', ' '.join(output.getvalue().split()))


class ReceiverPath(unittest.TestCase):
    """The receiver finds the FFmpeg it was built with, not the package's minimal one."""

    def test_the_host_package_goes_last_on_the_receivers_path(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        # e2e_host needs requests only to talk to hosts; CI's Python may not have it.
        sys.modules.setdefault('requests', __import__('types').ModuleType('requests'))
        import e2e_host
        with tempfile.TemporaryDirectory() as temp:
            package, msys, system = (pathlib.Path(temp) / name for name in ('package', 'msys', 'system'))
            for folder in (package, msys, system):
                folder.mkdir()
            (package / 'butterpollo.exe').write_bytes(b'')
            path = os.pathsep.join([str(package), str(msys), '', str(system)])
            self.assertEqual(e2e_host.receiver_path(path), os.pathsep.join([str(msys), str(system), str(package)]))
            self.assertEqual(e2e_host.receiver_path(os.pathsep.join([str(msys), str(system)])),
                             os.pathsep.join([str(msys), str(system)]))


@unittest.skipUnless(sys.platform == 'win32', 'the clip player drives Windows windows')
class DemoContent(unittest.TestCase):
    """e2e.py --content: a looped game clip in one captured window instead of the motion strip."""

    def setUp(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import demo_content, e2e_result
        self.content, self.evaluate = demo_content, e2e_result.evaluate

    def test_the_clip_header_gives_size_rate_and_length(self):
        header = self.content.y4m_header(b'YUV4MPEG2 W1920 H1080 F60:1 Ip A1:1 C420jpeg XYSCSS=420JPEG\nFRAME\n')
        self.assertEqual(header, dict(width=1920, height=1080, fps=60.0, chroma='420jpeg'))
        # Xiph's Twitch GTAV.y4m: a 45-byte header and 3602 pictures.
        self.assertAlmostEqual(self.content.clip_seconds(header, 11203682457), 3602 / 60)
        self.assertEqual(self.content.y4m_header(b'YUV4MPEG2 W1280 H720 F30000:1001\n')['chroma'], '420jpeg')
        for broken in (b'RIFF....', b'YUV4MPEG2 W1920 F60:1\n'):
            with self.assertRaises(ValueError):
                self.content.y4m_header(broken)

    def test_a_clip_that_does_not_fit_the_stream_is_refused(self):
        clip = dict(width=1920, height=1080, fps=60.0, chroma='420jpeg')
        self.assertIsNone(self.content.check_clip(clip, 1920, 1080, 60))
        self.assertIn('1920x1080, the stream 2560x1440', self.content.check_clip(clip, 2560, 1440, 60))
        self.assertIn('below the stream', self.content.check_clip(clip, 1920, 1080, 120))
        self.assertIn('not 4:2:0', self.content.check_clip(dict(clip, chroma='444'), 1920, 1080, 60))

    def test_the_player_shows_every_picture_in_a_borderless_window_of_the_stream_size(self):
        command = self.content.player_command('ffplay', r'D:\clip.y4m', 1920, 1080, 0, 0)
        for flag in ('-noborder', '-an'):
            self.assertIn(flag, command)
        self.assertEqual(command[command.index('-x') + 1:command.index('-x') + 4], ['1920', '-y', '1080'])
        self.assertEqual(command[command.index('-sync') + 1], 'video')
        self.assertEqual(command[command.index('-loop') + 1], '0')
        self.assertNotIn('-framedrop', command)
        self.assertEqual(command[-2:], ['-i', r'D:\clip.y4m'])
        self.assertEqual(self.content.player_environment({'PATH': 'x'}),
                         {'PATH': 'x', 'SDL_RENDER_DRIVER': 'direct3d11', 'SDL_RENDER_VSYNC': '1',
                          'SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN': '1'})
        self.assertEqual(self.content.player_environment({'SDL_RENDER_VSYNC': '0'})['SDL_RENDER_VSYNC'], '0')

    def test_the_player_window_never_takes_focus_the_taskbar_or_clicks(self):
        content = self.content
        # SDL's own extended style for a normal window, with a taskbar button.
        style = content.out_of_the_way(content.WS_EX_APPWINDOW | 0x100)
        for flag in (content.WS_EX_NOACTIVATE, content.WS_EX_TOOLWINDOW, content.WS_EX_LAYERED, content.WS_EX_TRANSPARENT, 0x100):
            self.assertTrue(style & flag, hex(flag))
        self.assertFalse(style & content.WS_EX_APPWINDOW)

    def test_the_host_is_pointed_at_the_window_and_its_process(self):
        self.assertEqual(self.content.window_target(0x2056c, 812, r'\\.\DISPLAY1'), r'window:132460/812@\\.\DISPLAY1')
        log = 'x capture backend opened requested=wgc\ny\nz capture backend opened\n'
        self.assertEqual((self.content.stream_starts(''), self.content.stream_starts(log)), (0, 2))

    def test_the_player_ends_with_the_harness(self):
        # A child in a kill-on-close job dies when the job's last handle closes, as when the harness dies.
        child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])
        try:
            job = self.content.end_with_this_process(child.pid)
            self.assertIsNone(child.poll())
            self.content._kernel32.CloseHandle(job)
            self.assertIsNotNone(child.wait(timeout=10))
        finally:
            if child.poll() is None:
                child.kill()

    def test_the_players_status_line_is_read(self):
        log = 'Input #0, yuv4mpegpipe\n   0.05 M-V:  0.000 fd=   0 aq=    0KB vq=    0KB sq=    0B \r  19.95 fd=   2 aq=    0KB vq=15187KB \r'
        self.assertEqual(self.content.player_stats(log), dict(played_seconds=19.95, dropped=2))
        self.assertIsNone(self.content.player_stats('Input #0, yuv4mpegpipe\n'))

    def test_a_player_behind_the_clip_fails_and_a_looped_one_is_not_measured(self):
        verdict = self.content.content_verdict
        self.assertTrue(verdict(dict(played_seconds=30.05, dropped=0), 30.0, 30.0, 60.03, .05)['passed'])
        late = verdict(dict(played_seconds=28.9, dropped=0), 30.0, 30.0, 60.03, .05)
        self.assertFalse(late['passed'])
        self.assertAlmostEqual(late['realtime'], .9617, places=3)
        looped = verdict(dict(played_seconds=10.0, dropped=0), 30.0, 70.0, 60.03)
        self.assertTrue(looped['passed'])
        self.assertIsNone(looped['realtime'])
        self.assertFalse(verdict(None, 30.0, 30.0, 60.03)['passed'])

    def test_strip_measurements_are_not_applicable_with_a_clip(self):
        client = '\n'.join(line for line in (
            'RESULT frames=1800 decoded_frames=1800 audio_packets=6000 failures=0',
            'AUDIO_SIGNAL samples=2880000 peak=0.050000 rms=0.035000',
            'AUDIO_TONE blocks=11000 min_rms=0.034000 max_rms=0.036000 continuous=1',
            'STEADY warmup_seconds=3.000 seconds=27.000 frames=1621 fps=60.000 intervals_over_1_5_period=0',
            'STEADY_HOST samples=1621 mean_ms=1.500 p50_ms=1.500 p95_ms=1.700 p99_ms=2.000 max_ms=2.500',
            'ARRIVAL_INTERVAL samples=1621 mean_ms=16.667 p50_ms=16.667 p95_ms=17.000 p99_ms=18.000 max_ms=20.000',
            'PERFORMANCE seconds=30.000 received_fps=60.00 decoded_fps=60.00 host_mean_ms=1.500 decoder_mean_ms=4.000',
            'INTEROPERABILITY PASS')) + '\n'
        kept = dict(passed=True, realtime=1.0)
        result = self.evaluate(client, 0, 'hevc', '1920x1080x60', content=kept)
        self.assertTrue(result['passed'], result['failures'])
        self.assertEqual(result['not_applicable'], ['unique_fps', 'motion_coverage', 'picture_age', 'frame_gap_limits'])
        # The player's jitter: gaps the strip would fail on are reported, not judged.
        jittery = client.replace('intervals_over_1_5_period=0', 'intervals_over_1_5_period=31').replace('p99_ms=18.000', 'p99_ms=25.600')
        gaps = self.evaluate(jittery, 0, 'hevc', '1920x1080x60', content=kept)
        self.assertTrue(gaps['passed'], gaps['failures'])
        self.assertEqual((gaps['long_intervals'], gaps['interval_p99_ms']), (31, 25.6))
        # A freeze still fails: half a second without a picture.
        frozen = self.evaluate(client.replace('max_ms=20.000', 'max_ms=500.000'), 0, 'hevc', '1920x1080x60', content=kept)
        self.assertIn('frame delivery froze: a gap over 200 ms', frozen['failures'])
        self.assertTrue(self.evaluate(client.replace('max_ms=20.000', 'max_ms=199.000'), 0, 'hevc', '1920x1080x60', content=kept)['passed'])
        self.assertFalse(self.evaluate(jittery.replace('VISUAL', 'X') + 'VISUAL frames=1621 unique=1621 repeats=0 skipped_render_frames=0 unique_fps=60.000 coverage=1.000000\n',
                                       0, 'hevc', '1920x1080x60')['passed'])
        self.assertNotIn('unique_fps', result)
        self.assertEqual(result['content'], kept)
        # Without a clip the same receiver output lacks the strip's measurements.
        self.assertIn('missing measurements: unique_fps, motion_coverage', self.evaluate(client, 0, 'hevc', '1920x1080x60')['failures'])
        behind = self.evaluate(client, 0, 'hevc', '1920x1080x60', content=dict(passed=False, realtime=.95))
        self.assertFalse(behind['passed'])
        self.assertIn("the clip's player did not keep up", behind['failures'][0])
        # The rest still judges the stream: a slow one fails with a clip too.
        self.assertFalse(self.evaluate(client.replace('fps=60.000', 'fps=50.000'), 0, 'hevc', '1920x1080x60', content=kept)['passed'])
        self.assertFalse(self.evaluate(client, 0, 'pyrowave', '1920x1080x60', content=kept)['passed'])

    def test_player_closes_log_and_kills_stalled_process_on_failure_and_stop(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            clip = root / 'clip.y4m'
            clip.write_bytes(b'YUV4MPEG2 W1920 H1080 F60:1 C420jpeg\nFRAME\n' + b'\x00' * (1920 * 1080 * 3 // 2))
            log1 = root / 'spawn-fail.log'
            with mock.patch.object(self.content._user32, 'GetForegroundWindow', return_value=42), \
                    mock.patch.object(self.content.subprocess, 'Popen', side_effect=FileNotFoundError('no ffplay')):
                with self.assertRaises(FileNotFoundError):
                    self.content.Player('ffplay', clip, 1920, 1080, 0, 0, log1)
            # File must be unlocked/closed so another open/unlink succeeds.
            log1.unlink()

            log2 = root / 'stalled.log'
            proc = mock.Mock(pid=4321)
            proc.poll.return_value = None
            proc.wait.side_effect = [subprocess.TimeoutExpired('ffplay', 10), 0]
            with mock.patch.object(self.content._user32, 'GetForegroundWindow', return_value=42), \
                    mock.patch.object(self.content.subprocess, 'Popen', return_value=proc), \
                    mock.patch.object(self.content, 'end_with_this_process', return_value=99), \
                    mock.patch.object(self.content, 'keep_timer_resolution'), \
                    mock.patch.object(self.content, 'find_window', return_value=77), \
                    mock.patch.object(self.content, 'toggle_pause'), \
                    mock.patch.object(self.content, 'send_to_back'), \
                    mock.patch.object(self.content, 'give_focus_back'), \
                    mock.patch.object(self.content._kernel32, 'CloseHandle') as close_handle:
                player = self.content.Player('ffplay', clip, 1920, 1080, 0, 0, log2)
                player.stop()
            proc.terminate.assert_called_once_with()
            proc.kill.assert_called_once_with()
            close_handle.assert_called_once_with(99)
            self.assertTrue(player.log_file.closed)
            log2.unlink()


class SinkVolume(unittest.TestCase):
    """rc.4's tone checks ran into Steam Streaming Speakers at 2 % volume: the result says so, the check never changes it."""

    def setUp(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        sys.modules.setdefault('requests', __import__('types').ModuleType('requests'))
        import e2e_host
        self.host = e2e_host

    def test_a_quiet_or_muted_sink_is_a_warning(self):
        warning = self.host.sink_warning
        self.assertIn('at 2 % volume', warning('Steam Streaming Speakers', .02, False))
        self.assertIn('muted', warning('Steam Streaming Speakers', 1.0, True))
        self.assertIn('could not read', warning('Steam Streaming Speakers', None, None, 'Element not found'))
        self.assertIsNone(warning('Steam Streaming Speakers', .1, False))
        self.assertIsNone(warning('Steam Streaming Speakers', 1.0, False))

    def test_the_result_carries_the_warning(self):
        tools = pathlib.Path(__file__).resolve().parent
        self.assertEqual((tools / 'e2e.py').read_text().count('**audio_sink)'), 2)
        self.assertIn("audio_sink=sink, warnings=", (tools / 'soak.py').read_text())

    def test_the_volume_is_only_read(self):
        source = (pathlib.Path(__file__).resolve().parent / 'e2e_host.py').read_text()
        self.assertNotRegex(source, r'SetMasterVolume|SetMute|SetChannelVolume')

    @unittest.skipUnless(sys.platform == 'win32', 'Windows audio endpoints')
    def test_an_unknown_endpoint_is_an_error_not_a_volume(self):
        with self.assertRaises(OSError):
            self.host.endpoint_volume('{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}')

    def test_stopped_installed_host_counts_as_idle_when_log_has_no_stream(self):
        import types
        from unittest import mock

        class ConnectionError_(OSError):
            pass

        class DeadSession:
            def get(self, *_args, **_kwargs):
                raise ConnectionError_('connection refused')

        with tempfile.TemporaryDirectory() as tmp:
            log = pathlib.Path(tmp) / 'butterpollo.log'
            log.write_text('2026-12-01T07:51:55Z INFO host exiting reason="tray_quit" exit_code=0\n')
            fake_req = types.SimpleNamespace(Session=DeadSession, ConnectionError=ConnectionError_)
            with mock.patch.object(self.host, 'INSTALLED_LOG', log), mock.patch.object(self.host, 'requests', fake_req):
                self.host.installed_idle()


class MachineLoad(unittest.TestCase):
    """check.ps1 and soak.ps1 wait for a quiet CPU: rc.4's check failed twice under other lanes' builds."""

    def setUp(self):
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import machine_load
        self.load = machine_load

    def test_cpu_counts_kernel_and_user_time_less_idle(self):
        # GetSystemTimes' kernel time includes idle time.
        self.assertAlmostEqual(self.load.cpu_percent((100, 200, 50), (175, 300, 75)), 40.0)
        self.assertEqual(self.load.cpu_percent((1, 2, 3), (1, 2, 3)), 0.0)

    def test_only_working_or_new_build_tools_count(self):
        second = 10_000_000  # 100 ns units
        before = {1: ('java', 50 * second), 2: ('rustc', 0), 3: ('cargo', None), 5: ('java', None), 9: ('ninja', 0)}
        after = {1: ('java', 50 * second + 1000),   # an idle Gradle daemon: stays for hours
                 2: ('rustc', 2 * second),          # compiling
                 3: ('cargo', 5),                   # unreadable when first seen: idle from then on
                 4: ('gradle', 0),                  # started in the window
                 5: ('java', None),                 # another user's, never readable
                 6: ('ninja', None),                # new and unreadable: counts this once
                 9: ('java', 0)}                    # the pid was reused
        self.assertEqual(self.load.active_tools(before, after, 5), ['gradle', 'java', 'ninja', 'rustc'])
        self.assertEqual(self.load.active_tools(before, {1: after[1], 5: after[5]}, 5), [])
        self.assertEqual(self.load.active_tools(after, {6: after[6]}, 5), [])

    def wait(self, loads, timeout=60):
        loads, said, now = iter(loads), [], [0.0]
        def measure(window):
            now[0] += window
            return dict(next(loads), seconds=window)
        return self.load.wait_quiet(30, 5, timeout, measure=measure, clock=lambda: now[0], say=said.append), said

    def test_waits_for_a_quiet_window_without_build_tools(self):
        result, said = self.wait([dict(cpu_percent=95.0, busy_tools=['rustc']), dict(cpu_percent=12.0, busy_tools=['java']),
                                  dict(cpu_percent=12.0, busy_tools=[])])
        self.assertTrue(result['quiet'])
        self.assertEqual((result['cpu_percent'], result['waited_seconds']), (12.0, 15))
        self.assertEqual(len(said), 2)
        self.assertFalse(any('WARNING' in line for line in said))

    def test_a_machine_that_stays_busy_is_recorded_not_hidden(self):
        result, said = self.wait([dict(cpu_percent=80.0, busy_tools=[])] * 3, timeout=15)
        self.assertFalse(result['quiet'])
        self.assertEqual((result['cpu_percent'], result['waited_seconds']), (80.0, 15))
        self.assertIn('WARNING', said[-1])

    @unittest.skipUnless(os.name == 'nt', 'Windows CPU counters')
    def test_reads_this_machine(self):
        start = self.load.snapshot()
        load = self.load.load_since(start)
        self.assertTrue(0 <= load['cpu_percent'] <= 100, load)
        self.assertIsInstance(load['busy_tools'], list)

    @unittest.skipUnless(os.name == 'nt', 'Windows CPU counters')
    def test_the_verdict_is_written_for_e2e(self):
        with tempfile.TemporaryDirectory() as temp:
            out = pathlib.Path(temp) / 'quiet.json'
            run = subprocess.run([sys.executable, str(ROOT / 'rust/release/machine_load.py'), '--threshold', '101',
                                  '--window', '0.1', '--timeout', '0', '--out', str(out)],
                                 capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stderr)
            verdict = json.loads(out.read_text())
            self.assertEqual(json.loads(run.stdout), verdict)
            self.assertEqual(verdict['threshold_percent'], 101)
            self.assertIn('waited_seconds', verdict)


FAKE_QUIET = """import json, os, sys
args = sys.argv[1:]
timeout = float(args[args.index('--timeout') + 1])
with open(os.environ['FAKE_LOG'], 'a') as log:
    log.write(f'{timeout:g}\\n')
if os.environ.get('FAKE_QUIET_FAIL'):
    sys.exit(2)
waited = min(timeout, float(os.environ.get('FAKE_WAITED', '1')))
with open(args[args.index('--out') + 1], 'w') as out:
    json.dump(dict(quiet=waited < timeout, waited_seconds=waited, cpu_percent=5.0, busy_tools=[]), out)
"""
# Records the locks it streamed under, and steals BUILD-LOCK when asked, as
# a session breaking it as stale would.
FAKE_E2E = """import json, os, pathlib, sys
args = sys.argv[1:]
work = pathlib.Path(args[args.index('--work') + 1])
quiet = json.loads(pathlib.Path(args[args.index('--quiet-wait') + 1]).read_text())
locks = pathlib.Path(os.environ['FAKE_LOCKS'])
runs = work / 'runs.jsonl'
done = len(runs.read_text().splitlines()) if runs.exists() else 0
codes = os.environ['FAKE_CODES'].split(',')
code = int(codes[min(done, len(codes) - 1)])
held = {name: (locks / name).read_text() if (locks / name).exists() else None for name in ('GPU-LOCK', 'BUILD-LOCK')}
with open(runs, 'a') as out:
    out.write(json.dumps(held) + '\\n')
if os.environ.get('FAKE_STEAL'):
    (locks / 'BUILD-LOCK').write_text('thief 2026-10-29 pid=1')
case = work / 'e2e-hevc'
case.mkdir(exist_ok=True)
result = dict(passed=code == 0, failures=[] if code == 0 else ['frame delivery has excessive gaps'], quiet_wait=quiet)
if code == 3 and os.environ.get('FAKE_REPORT_FAILURE'):
    (case / 'result.json').write_text('{')
    sys.exit(code)
if code == 3:
    result['gpu_hang'] = 'slow encoder call call="AMF QueryOutput" elapsed_ms=3000'
(case / 'result.json').write_text(json.dumps(result))
sys.exit(code)
"""
DRIVER = """param([string]$Locks, [string]$Run, [switch]$GpuLockHeld)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$python = $env:FAKE_PYTHON
$tools = $env:FAKE_TOOLS
. $env:CHECK_STREAMS
Initialize-CheckLocks $Locks -GpuLockHeld:$GpuLockHeld
$CheckLockPause = 0; $CheckLockBackoff = if ($env:FAKE_LOCK_BACKOFF) { [double] $env:FAKE_LOCK_BACKOFF } else { 0.2 }; $CheckLockPoll = 0.1
if ($env:FAKE_GPU_DEADLINE) { $CheckGpuDeadline = [double] $env:FAKE_GPU_DEADLINE; $CheckGpuWarning = 0.3 }
if ($env:FAKE_BUILD_DEADLINE) { $CheckBuildDeadline = [double] $env:FAKE_BUILD_DEADLINE }
Invoke-StreamCase 'hevc' @('--work', $Run) $Run
'DONE'
"""
# Releases both locks while the test holds GPU-LOCK open, as a session reading it would.
RELEASE_DRIVER = """param([string]$Locks)
$ErrorActionPreference = 'Stop'
. $env:CHECK_STREAMS
Initialize-CheckLocks $Locks
$CheckLockPause = 0
Set-Content -LiteralPath (Join-Path $Locks 'ready') 'go'
Exit-CheckLocks @{ gpu = 'G'; build = 'B' }
'DONE'
"""
# Prints the ticket it wrote, the file while held, and the file after Exit.
PRIORITY_DRIVER = """param([string]$Locks)
$ErrorActionPreference = 'Stop'
. $env:CHECK_STREAMS
Initialize-CheckLocks $Locks 3>$null
$written = Enter-CheckPriority
"$written"
"$(Read-Lock (Join-Path $Locks 'PRIORITY'))"
Exit-CheckPriority $written
if (Test-Path -LiteralPath (Join-Path $Locks 'PRIORITY')) { 'left' } else { 'gone' }
"""


@unittest.skipUnless(shutil.which('pwsh'), 'PowerShell 7')
class CheckStreams(unittest.TestCase):
    """check.ps1's per-stream locks, quiet-CPU budget, retry and hang exit (check_streams.ps1)."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = pathlib.Path(temp.name)
        self.locks, self.tools, self.run = (self.root / name for name in ('locks', 'tools', 'run'))
        for folder in (self.locks, self.tools, self.run):
            folder.mkdir()
        (self.locks / 'build-lock.ps1').write_text('# marker: this machine shares locks\n')
        (self.tools / 'machine_load.py').write_text(FAKE_QUIET)
        (self.tools / 'e2e.py').write_text(FAKE_E2E)
        (self.root / 'driver.ps1').write_text(DRIVER)

    def stream(self, codes, *switches, **env):
        environment = dict(os.environ, FAKE_PYTHON=sys.executable, FAKE_TOOLS=str(self.tools),
                           FAKE_LOCKS=str(self.locks), FAKE_LOG=str(self.root / 'quiet.log'), FAKE_CODES=codes,
                           CHECK_STREAMS=str(ROOT / 'rust/release/check_streams.ps1'), **env)
        for key in ('RUBYLIGHT_TARGET_POOL', 'RUBYLIGHT_GRADLE_LANE', 'RUBYLIGHT_LOCK_DIRECTORY'):
            environment.pop(key, None)
        run = subprocess.run(['pwsh', '-NoProfile', '-File', str(self.root / 'driver.ps1'), '-Locks', str(self.locks),
                              '-Run', str(self.run), *switches], capture_output=True, text=True, env=environment, timeout=120)
        runs = self.run / 'runs.jsonl'
        held = [json.loads(line) for line in runs.read_text().splitlines()] if runs.exists() else []
        timeouts = (self.root / 'quiet.log').read_text().split() if (self.root / 'quiet.log').exists() else []
        return run, held, timeouts

    def assertReleased(self):
        self.assertEqual(sorted(p.name for p in self.locks.iterdir()), ['build-lock.ps1'])

    def test_a_stream_holds_both_locks_after_a_quiet_wait_and_releases_them(self):
        run, held, timeouts = self.stream('0')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertIn('DONE', run.stdout)
        self.assertEqual(len(held), 1)
        self.assertTrue(held[0]['GPU-LOCK'].startswith('release check.ps1 '), held)
        self.assertTrue(held[0]['BUILD-LOCK'].startswith('check '), held)
        self.assertEqual(timeouts, ['900'])
        self.assertEqual(json.loads((self.run / 'e2e-hevc/result.json').read_text())['quiet_wait']['waited_seconds'], 1)
        self.assertReleased()

    def test_one_quiet_budget_spans_the_retry(self):
        run, held, timeouts = self.stream('1,0', FAKE_WAITED='600')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(len(held), 2)
        self.assertEqual(timeouts, ['900', '300'])
        self.assertTrue((self.run / 'e2e-hevc-failed/result.json').exists())
        self.assertReleased()

    def test_a_second_failure_stops_the_check(self):
        run, held, _ = self.stream('1,1')
        self.assertEqual((run.returncode, len(held)), (1, 2), run.stdout + run.stderr)
        self.assertReleased()

    def test_an_encoder_hang_exits_3_without_a_retry(self):
        # tools/hw/run.py stops its batch only on exit code 3.
        for codes, streams in (('3', 1), ('1,3', 2)):
            with self.subTest(codes=codes):
                for leftover in self.run.iterdir():
                    shutil.rmtree(leftover) if leftover.is_dir() else leftover.unlink()
                run, held, _ = self.stream(codes)
                self.assertEqual((run.returncode, len(held)), (3, streams), run.stdout + run.stderr)
                self.assertIn('AMD video engine hang: slow encoder call', run.stdout)
                self.assertReleased()

    def test_unreadable_hang_report_with_lock_loss_still_exits_three_without_retry(self):
        run, held, _ = self.stream('3,0', FAKE_REPORT_FAILURE='1', FAKE_STEAL='1')
        self.assertEqual((run.returncode, len(held)), (3, 1), run.stdout + run.stderr)
        self.assertIn('result.json unavailable', run.stdout)

    def test_a_lock_held_by_a_parent_or_the_caller_is_used_not_waited_for(self):
        batch = f'tools/hw/run.py --batch desktop pid {os.getpid()} since 2026-10-29 02:00'
        (self.locks / 'GPU-LOCK').write_text(batch)
        run, held, _ = self.stream('0')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(held[0]['GPU-LOCK'], batch)
        self.assertEqual((self.locks / 'GPU-LOCK').read_text(), batch)
        (self.locks / 'GPU-LOCK').write_text('rc4 pass pc d8 4242 2026-10-29T02:00:00+01:00')
        run, held, _ = self.stream('0', '-GpuLockHeld')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertTrue(held[1]['GPU-LOCK'].startswith('rc4 pass pc'))
        self.assertTrue(held[1]['BUILD-LOCK'].startswith('check '))

    def test_a_busy_build_lock_gives_the_gpu_back_and_tries_again(self):
        import threading, time
        (self.locks / 'BUILD-LOCK').write_text('pacing2 narrow 2026-10-29T02:00:00 pid=4242')
        gpu = self.locks / 'GPU-LOCK'
        give_backs = []
        def builder():
            # Release BUILD-LOCK only after the check has given GPU-LOCK back three
            # times (held->free transitions), not after a fixed wall-clock window.
            # The old form sampled every 0.1 s for 2 s and required a majority free:
            # under heavy CPU load PowerShell's per-try work (process and file
            # queries between GPU-LOCK create and delete) stretches while the
            # backoff sleep does not, so the held duty cycle flips with load --
            # gate round 14 saw 15 of 20 samples held (5 free, threshold 10).
            # Transitions cannot be invented by load, a missed poll only waits for
            # a later retry, and every counted give-back happens while this thread
            # still holds BUILD-LOCK, so it cannot be the check's final release.
            # The 0.5 s test backoff (production: 20 s, check_streams.ps1) keeps
            # each free window far above the 10 ms poll interval.
            seen_held = False
            deadline = time.monotonic() + 60
            while len(give_backs) < 3 and time.monotonic() < deadline:
                if gpu.exists():
                    seen_held = True
                elif seen_held:
                    give_backs.append(True)
                    seen_held = False
                time.sleep(.01)
            (self.locks / 'BUILD-LOCK').unlink(missing_ok=True)
        thread = threading.Thread(target=builder)
        thread.start()
        run, held, _ = self.stream('0', FAKE_LOCK_BACKOFF='0.5')
        thread.join()
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertIn('waiting for the build lock', run.stdout)
        self.assertTrue(held[0]['GPU-LOCK'] and held[0]['BUILD-LOCK'].startswith('check '), held)
        self.assertGreaterEqual(len(give_backs), 3, f'GPU give-backs while BUILD-LOCK was busy: {len(give_backs)}')
        self.assertReleased()

    def test_a_lock_taken_over_by_another_session_is_left_alone_and_reported(self):
        run, _, _ = self.stream('0', FAKE_STEAL='1')
        self.assertNotEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual((self.locks / 'BUILD-LOCK').read_text(), 'thief 2026-10-29 pid=1')
        self.assertFalse((self.locks / 'GPU-LOCK').exists())
        self.assertIn('LOCK LOST: BUILD-LOCK', run.stdout)
        result = json.loads((self.run / 'e2e-hevc/result.json').read_text())
        self.assertEqual(len(result['lock_warnings']), 1, result)
        self.assertIn('taken over: thief 2026-10-29 pid=1', result['lock_warnings'][0])
        self.assertEqual(result['warnings'], result['lock_warnings'])
        self.assertFalse(result['passed'])
        self.assertEqual(result['failures'], result['lock_warnings'])

    def test_a_gpu_lock_held_too_long_fails_the_check_loudly(self):
        holder = 'rc4 pass tv t6 4242 2026-10-29T02:00:00+01:00'
        (self.locks / 'GPU-LOCK').write_text(holder)
        run, held, _ = self.stream('0', FAKE_GPU_DEADLINE='1')
        self.assertNotEqual(run.returncode, 0)
        self.assertNotIn('DONE', run.stdout)
        self.assertIn('GPU-LOCK still held after', run.stdout + run.stderr)
        self.assertIn('still waiting for the GPU lock', run.stdout + run.stderr)
        self.assertEqual(held, [])
        self.assertEqual((self.locks / 'GPU-LOCK').read_text(), holder)
        self.assertFalse((self.locks / 'BUILD-LOCK').exists())

    def test_waiting_for_the_build_lock_does_not_count_against_the_gpu_deadline(self):
        import threading, time
        (self.locks / 'BUILD-LOCK').write_text('pacing2 narrow 2026-10-29T02:00:00 pid=4242')
        gpu = self.locks / 'GPU-LOCK'
        def others():
            deadline = time.monotonic() + 60
            while not gpu.exists() and time.monotonic() < deadline:
                time.sleep(.01)
            # Past the 1 s GPU deadline in give-backs, a takelocks.sh waiter holds the GPU for 0.5 s.
            time.sleep(1.5)
            while time.monotonic() < deadline:
                try:
                    with open(gpu, 'x') as f:
                        f.write('rc4 pass tv t6 4242 2026-10-29T02:00:00+01:00')
                    break
                except (FileExistsError, PermissionError):
                    time.sleep(.01)
            time.sleep(.5)
            gpu.unlink()
            (self.locks / 'BUILD-LOCK').unlink()
        thread = threading.Thread(target=others)
        thread.start()
        run, held, _ = self.stream('0', FAKE_GPU_DEADLINE='1')
        thread.join()
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertIn('waiting for the GPU lock: rc4 pass tv', run.stdout)
        self.assertTrue(held[0]['GPU-LOCK'].startswith('release check.ps1 '), held)
        self.assertReleased()

    @unittest.skipUnless(os.name == 'nt', 'Windows file sharing')
    def test_a_lock_open_in_a_reader_is_still_released(self):
        import threading, time
        (self.root / 'release.ps1').write_text(RELEASE_DRIVER)
        env = dict(os.environ, CHECK_STREAMS=str(ROOT / 'rust/release/check_streams.ps1'))
        for hold, gpu_left in ((.3, False), (5, True)):
            with self.subTest(hold=hold):
                (self.locks / 'ready').unlink(missing_ok=True)
                (self.locks / 'GPU-LOCK').write_text('G')
                (self.locks / 'BUILD-LOCK').write_text('B')
                # Python opens files without delete sharing, as a reader's read_text does.
                reader = open(self.locks / 'GPU-LOCK', 'rb')
                def close():
                    deadline = time.monotonic() + 60
                    while not (self.locks / 'ready').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    time.sleep(hold)
                    reader.close()
                thread = threading.Thread(target=close)
                thread.start()
                run = subprocess.run(['pwsh', '-NoProfile', '-File', str(self.root / 'release.ps1'), '-Locks', str(self.locks)],
                                     capture_output=True, text=True, env=env, timeout=120)
                thread.join()
                self.assertIn('DONE', run.stdout, run.stdout + run.stderr)
                self.assertEqual((self.locks / 'GPU-LOCK').exists(), gpu_left, run.stdout)
                # The build lock goes either way.
                self.assertFalse((self.locks / 'BUILD-LOCK').exists(), run.stdout)
                if gpu_left:
                    self.assertIn('LOCK LEFT BEHIND: GPU-LOCK', run.stdout)
                    (self.locks / 'GPU-LOCK').unlink()

    def test_shared_locks_work_without_the_old_machine_helper(self):
        (self.locks / 'build-lock.ps1').unlink()
        run, held, timeouts = self.stream('0')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertTrue(held[0]['GPU-LOCK'] and held[0]['BUILD-LOCK'])
        self.assertEqual(timeouts, ['900'])

    def test_an_old_build_lock_times_out_without_being_removed(self):
        lock = self.locks / 'BUILD-LOCK'
        lock.write_text('old build pid=4242')
        os.utime(lock, (1, 1))
        run, held, _ = self.stream('0', FAKE_BUILD_DEADLINE='0.3')
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('BUILD-LOCK still held', run.stdout + run.stderr)
        self.assertEqual(held, [])
        self.assertEqual(lock.read_text(), 'old build pid=4242')
        self.assertFalse((self.locks / 'GPU-LOCK').exists())

    def test_release_staging_is_exclusive_and_cleans_up_on_failure(self):
        driver = self.root / 'release-lock.ps1'
        driver.write_text('''param([string]$Locks)
$ErrorActionPreference = 'Stop'
. $env:CHECK_STREAMS
Initialize-CheckLocks $Locks
$CheckBuildDeadline = 0.3
$written = Enter-CheckRunLock
try { throw 'synthetic check failure' } finally { Lock-Release $CheckRunLock $written }
''')
        env = dict(os.environ, CHECK_STREAMS=str(ROOT / 'rust/release/check_streams.ps1'))
        def run():
            return subprocess.run(['pwsh', '-NoProfile', '-File', str(driver), '-Locks', str(self.locks)],
                                  env=env, capture_output=True, text=True, timeout=15)
        first = run()
        self.assertIn('synthetic check failure', first.stderr)
        self.assertFalse((self.locks / 'RELEASE-LOCK').exists())
        (self.locks / 'RELEASE-LOCK').write_text('another release check')
        second = run()
        self.assertIn('RELEASE-LOCK still held', second.stderr)
        self.assertNotIn('synthetic check failure', second.stderr)
        self.assertEqual((self.locks / 'RELEASE-LOCK').read_text(), 'another release check')

    def test_a_failed_quiet_wait_stops_the_stream(self):
        run, held, _ = self.stream('0', FAKE_QUIET_FAIL='1')
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(held, [])
        self.assertReleased()

    def test_check_ps1_runs_every_stream_through_it(self):
        check = (ROOT / 'rust/release/check.ps1').read_text()
        self.assertIn('Invoke-StreamCase $case $stream $run', check)
        self.assertNotIn('$tools\\e2e.py', check)
        builds = check[check.index('$held = Enter-CheckBuildLock'):check.index('Exit-CheckLocks $held')]
        self.assertIn('cargo build', builds)
        # Other sessions' builds wait from the first fixture build to the last stream.
        streams = check[check.index('$priority = Enter-CheckPriority'):check.index('Exit-CheckPriority $priority')]
        self.assertIn('$held = Enter-CheckBuildLock', streams)
        self.assertIn('Invoke-StreamCase $case $stream $run', streams)
        self.assertIn('--exclude-pre-releases', check)
        streams_ps1 = (ROOT / 'rust/release/check_streams.ps1').read_text(encoding='utf-8')
        enter_stream = streams_ps1[streams_ps1.index('function Enter-StreamLocks'):streams_ps1.index('function Exit-CheckLocks')]
        self.assertIn('Wait-CheckStages', enter_stream)

    def test_elevated_rc_installer_and_validation_accept_plain_rc_version_only(self):
        task = (ROOT / 'rust/release/elevated-task.ps1').read_text(encoding='utf-8')
        elev = (ROOT / 'rust/release/elevated.ps1').read_text(encoding='utf-8')
        self.assertIn('rubylight-rc-setup-$version.exe', task)
        self.assertIn("rubylight-rc-setup-*", elev)
        work = self.root / 'rc-val'
        pkg = work / 'pkg'
        pkg.mkdir(parents=True)
        (pkg / 'butterpollo.exe').write_bytes(b'host')
        host_sha = hashlib.sha256(b'host').hexdigest()
        (work / 'e2e-1').mkdir()
        (work / 'e2e-2').mkdir()
        cases = [('h264', False, False, '1920x1080x60', 'h264'), ('hevc', False, False, '1920x1080x60', 'hevc'),
                 ('av1', False, False, '1920x1080x60', 'av1'), ('hevc', True, False, '1920x1080x60', 'hevc-vrr'),
                 ('hevc', False, True, '1920x1080x60', 'hevc-recovery'),
                 ('hevc', False, False, '2560x1440x120', 'hevc-120'),
                 ('hevc', False, False, '2560x1440x144', 'hevc-144'),
                 ('hevc', False, False, '2560x1440x120', 'hevc-warp'),
                 ('hevc', False, False, '1920x1080x60', 'hevc-behind'),
                 ('pyrowave', False, False, '1920x1080x60', 'pyrowave'),
                 ('pyrowave-hdr-444', False, False, '1920x1080x60', 'pyrowave-hdr-444')]
        for codec, vrr, rec, mode, case in cases:
            d = work / f'e2e-{case}'
            d.mkdir(exist_ok=True)
            (d / 'result.json').write_text(json.dumps({
                'passed': True, 'codec': codec, 'vrr': vrr, 'recovery_requests': rec,
                'mode': mode, 'case': case, 'audio_continuous': 1, 'motion_coverage': 1.0,
                'virtual_display': codec == 'pyrowave-hdr-444',
            }), encoding='utf-8')
        (work / 'protocol').mkdir()
        (work / 'protocol' / 'result.json').write_text(json.dumps({'passed': True, 'checks': {
            'pairing after an abandoned attempt': True, 're-pairing keeps one renamed entry': True,
            'odd size launch accepted': True, '/launch on the Resume tile replies gamesession': True,
        }}), encoding='utf-8')
        (work / 'elevated').mkdir()
        (work / 'elevated' / 'installed.json').write_text(json.dumps({
            'setup': 'rubylight-rc-setup-6.4.1-rc.5.exe --quiet over the running host',
            'setup_exit': 0, 'reported_version': '6.4.1', 'host_sha256': host_sha,
        }), encoding='utf-8')
        out = work / 'out.json'
        ok = subprocess.run([sys.executable, str(ROOT / 'rust/release/validation.py'),
                             '--version', '6.4.1-rc.5', '--package', str(pkg), '--work', str(work),
                             '--out', str(out), '--installed'], capture_output=True, text=True)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        scope = json.loads(out.read_text(encoding='utf-8'))['end_to_end']['scope']
        self.assertIn('virtual display for pyrowave-hdr-444', scope)
        self.assertIn('physical desktop', scope)
        (work / 'elevated' / 'installed.json').write_text(json.dumps({
            'setup': 'rubylight-setup-6.4.1-rc.5.exe --quiet over the running host',
            'setup_exit': 0, 'reported_version': '6.4.1', 'host_sha256': host_sha,
        }), encoding='utf-8')
        bad = subprocess.run([sys.executable, str(ROOT / 'rust/release/validation.py'),
                              '--version', '6.4.1-rc.5', '--package', str(pkg), '--work', str(work),
                              '--out', str(out), '--installed'], capture_output=True, text=True)
        self.assertNotEqual(bad.returncode, 0)

    def test_e2e_unjoinable_timing_record_adds_failure_reason(self):
        source = (ROOT / 'rust/release/e2e.py').read_text(encoding='utf-8')
        self.assertIn("result['failures'].append(f'timing: {error}')", source)

    def test_the_priority_ticket_names_this_run_and_replaces_only_a_dead_one(self):
        (self.root / 'priority.ps1').write_text(PRIORITY_DRIVER)
        ticket = self.locks / 'PRIORITY'
        def run(**env):
            return subprocess.run(['pwsh', '-NoProfile', '-File', str(self.root / 'priority.ps1'), '-Locks', str(self.locks)],
                                  capture_output=True, text=True, timeout=60,
                                  env=dict(os.environ, CHECK_STREAMS=str(ROOT / 'rust/release/check_streams.ps1'), **env))
        first = run()
        written, during, after = first.stdout.splitlines()[-3:]
        self.assertRegex(written, r'^release check\.ps1 \S+ pid=\d+ start=\S+$', first.stdout + first.stderr)
        self.assertEqual(during, written)
        self.assertEqual(after, 'gone')
        gone = subprocess.Popen([sys.executable, '-c', ''])
        gone.wait()
        # This test's process is alive but started at another time: its id was reused.
        for left, kept in ((f'release check.ps1 x pid={os.getpid()} start=2001-01-01T00:00:00.0000000Z', False),
                           (f'release check.ps1 x pid={os.getpid()}', True), (f'release check.ps1 x pid={gone.pid}', False)):
            with self.subTest(left=left):
                ticket.write_text(left)
                second = run()
                written = second.stdout.splitlines()[-3]
                self.assertEqual(written == '', kept, second.stdout + second.stderr)
                self.assertEqual(ticket.exists(), kept)
                ticket.unlink(missing_ok=True)
        (self.locks / 'build-lock.ps1').unlink()
        without_helper = run().stdout.splitlines()[-3:]
        self.assertTrue(without_helper[0].startswith('release check.ps1 '))
        self.assertEqual(without_helper[0], without_helper[1])
        self.assertEqual(without_helper[2], 'gone')

    @unittest.skipUnless(os.name == 'nt', 'a .cmd stand-in for Python')
    def test_soak_stops_when_the_quiet_wait_fails(self):
        log = self.root / 'python.log'
        fake = self.root / 'python.cmd'
        fake.write_text(f'@echo %* >> "{log}"\r\n@exit /b 2\r\n')
        run = subprocess.run(['pwsh', '-NoProfile', '-File', str(ROOT / 'rust/release/soak.ps1'), '-Package', 'p',
                              '-Client', 'c', '-GpuLoad', 'g'], capture_output=True, text=True, timeout=60,
                             env=dict(os.environ, BUTTERPOLLO_TEST_PYTHON=str(fake)))
        self.assertEqual(run.returncode, 2, run.stdout + run.stderr)
        calls = log.read_text().splitlines()
        self.assertEqual(len(calls), 1)
        self.assertIn('machine_load.py', calls[0])


class ValidationEvidence(unittest.TestCase):
    def test_only_selected_cases_and_current_retries_count_and_144_needs_evidence(self):
        from e2e_result import LAUNCH_CHECKS, PAIRING_CHECKS
        with tempfile.TemporaryDirectory() as td:
            work = pathlib.Path(td)
            output = work / 'VALIDATION.json'
            (work / 'butterpollo.exe').write_bytes(b'host')

            def save(folder, **result):
                path = work / folder
                path.mkdir(exist_ok=True)
                (path / 'result.json').write_text(json.dumps(result))

            save('protocol', passed=True, checks=dict.fromkeys(PAIRING_CHECKS | LAUNCH_CHECKS, True))
            save('e2e-hevc', passed=True, case='hevc', codec='hevc', mode='1920x1080x60',
                 audio_continuous=1, motion_coverage=1)
            save('e2e-hevc-failed', passed=False, case='hevc', failures=['prior attempt'])
            save('e2e-av1', passed=False, case='av1')
            save('e2e-unrelated', passed=False)
            cmd = [sys.executable, str(ROOT / 'rust/release/validation.py'), '--package', td, '--work', td,
                   '--version', '7.9.5', '--out', str(output), '--stream', 'hevc']
            for name in ('h264', 'av1', 'hevc-vrr', 'hevc-recovery', 'hevc-120', 'hevc-warp',
                         'hevc-behind', 'pyrowave', 'pyrowave-hdr-444'):
                cmd += ['--skipped', name]

            def validate(*args, missing=False):
                run = subprocess.run(cmd + list(args), capture_output=True, text=True)
                if missing:
                    self.assertNotEqual(run.returncode, 0)
                    self.assertIn('144 FPS', run.stderr)
                else:
                    self.assertEqual(run.returncode, 0, run.stderr)
                    return json.loads(output.read_text())['end_to_end']

            validate('--stream', 'hevc-144', missing=True)
            save('e2e-hevc-144', case='hevc-144', codec='hevc', mode='2560x1440x144',
                 passed=True, skipped='60 Hz display')
            validate(missing=True)  # stale evidence from a case outside the invocation
            evidence = validate('--skipped', 'hevc-144')
            self.assertEqual([s['case'] for s in evidence['streams']], ['hevc'])
            self.assertNotIn('first_attempt_failed', evidence['streams'][0])
            self.assertEqual(evidence['skipped_for_display'], [])
            self.assertIn('hevc-144', evidence['skipped_streams'])
            evidence = validate('--stream', 'hevc-144', '--retried', 'hevc')
            self.assertEqual(evidence['skipped_for_display'][0]['case'], 'hevc-144')
            self.assertEqual(evidence['streams'][0]['first_attempt_failed']['failures'], ['prior attempt'])

    def test_validation_fast_profile_records_profile_and_combines_skips(self):
        from e2e_result import LAUNCH_CHECKS, PAIRING_CHECKS
        with tempfile.TemporaryDirectory() as td:
            work = pathlib.Path(td)
            output = work / 'VALIDATION.json'
            (work / 'butterpollo.exe').write_bytes(b'host')

            def save(folder, **result):
                path = work / folder
                path.mkdir(exist_ok=True)
                (path / 'result.json').write_text(json.dumps(result), encoding='utf-8')

            save('protocol', passed=True, checks=dict.fromkeys(PAIRING_CHECKS | LAUNCH_CHECKS, True))
            core = (
                ('h264', 'h264', False),
                ('hevc', 'hevc', False),
                ('av1', 'av1', False),
                ('hevc-recovery', 'hevc', True),
                ('pyrowave', 'pyrowave', False),
            )
            for case, codec, rec in core:
                save(f'e2e-{case}', passed=True, case=case, codec=codec, vrr=False,
                     recovery_requests=rec, mode='1920x1080x60', audio_continuous=1, motion_coverage=1.0)
            # Stale failing extended case from an earlier run must be ignored under --profile fast.
            save('e2e-hevc-vrr', passed=False, case='hevc-vrr', codec='hevc', vrr=True)

            base = [sys.executable, str(ROOT / 'rust/release/validation.py'), '--package', td,
                    '--work', td, '--version', '7.9.5', '--out', str(output)]
            ok = subprocess.run(base + ['--profile', 'fast'], capture_output=True, text=True)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            doc = json.loads(output.read_text(encoding='utf-8'))
            self.assertEqual(doc['profile'], 'fast')
            self.assertEqual([s['case'] for s in doc['end_to_end']['streams']], [c[0] for c in core])
            expected_omitted = ['hevc-120', 'hevc-144', 'hevc-behind', 'hevc-vrr', 'hevc-warp', 'pyrowave-hdr-444']
            self.assertEqual(doc['end_to_end']['skipped_streams'], expected_omitted)

            # User --skipped combines cleanly with --profile fast.
            combo = subprocess.run(base + ['--profile', 'fast', '--skipped', 'PyroWave'], capture_output=True, text=True)
            self.assertEqual(combo.returncode, 0, combo.stderr)
            doc_combo = json.loads(output.read_text(encoding='utf-8'))
            self.assertEqual(doc_combo['profile'], 'fast')
            self.assertEqual(doc_combo['end_to_end']['skipped_streams'], sorted(expected_omitted + ['pyrowave']))
            self.assertEqual(len(doc_combo['end_to_end']['streams']), 4)

            # Missing core stream still fails under --profile fast.
            (work / 'e2e-hevc-recovery' / 'result.json').unlink()
            bad = subprocess.run(base + ['--profile', 'fast'], capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)

            # Default profile remains 'full' and still requires extended cases.
            full_bad = subprocess.run(base, capture_output=True, text=True)
            self.assertNotEqual(full_bad.returncode, 0)

    def test_check_ps1_fast_switch_selects_core_five_and_combines_skip_streams(self):
        script = (ROOT / 'rust/release/check.ps1').read_text(encoding='utf-8')
        params = re.search(r'(?ms)^param\((.*?)^\)', script)[1]
        self.assertIn('[switch] $Fast', params)
        self.assertIn("--profile', $(if ($Fast) { 'fast' } else { 'full' })", script)
        self.assertIn('foreach ($skip in $effectiveSkipStreams)', script)
        self.assertIn("$reportName = if ($Fast) { 'VALIDATION-FAST.json' } else { 'VALIDATION.json' }", script)
        # -Fast must write VALIDATION-FAST.json and return before gh release upload so it can
        # never clobber canonical VALIDATION.json on a published release.
        fast_return = script.index('if ($Fast) {\n    Step "done (fast profile')
        upload_idx = script.index('gh release upload $tag -R $repo --clobber $reportPath')
        self.assertLess(fast_return, upload_idx)
        block = script[script.index('$fullMatrix = @('):script.index('$reportName = if ($Fast)')]
        self.assertIn("'h264', 'hevc', 'av1', 'hevc-recovery', 'pyrowave'", block)
        if not shutil.which('pwsh'):
            return
        driver = (
            "function Run([bool] $Fast, [string[]] $SkipStreams, [bool] $VirtualHdr = $false) {\n"
            "  $script:warnings = @()\n"
            "  function Write-Warning([string] $m) { $script:warnings += $m }\n"
            + block +
            "  @{ skipped = @($effectiveSkipStreams | Sort-Object); warnings = @($script:warnings) }\n"
            "}\n"
            "$full = Run $false @()\n"
            "$fast = Run $true @() $true\n"
            "$combo = Run $true @('PyroWave', 'hevc-vrr')\n"
            "@{ full = $full; fast = $fast; combo = $combo } | ConvertTo-Json -Depth 4\n"
        )
        res = subprocess.run(['pwsh', '-NoProfile', '-NonInteractive', '-Command',
                              "$ErrorActionPreference = 'Stop'\n" + driver],
                             capture_output=True, text=True, timeout=30, check=True)
        parsed = json.loads(res.stdout)
        self.assertEqual(parsed['full']['skipped'], [])
        self.assertEqual(parsed['fast']['skipped'],
                         ['hevc-120', 'hevc-144', 'hevc-behind', 'hevc-vrr', 'hevc-warp', 'pyrowave-hdr-444'])
        self.assertTrue(any('-VirtualHdr has no effect with -Fast' in w for w in parsed['fast']['warnings']))
        self.assertEqual(parsed['combo']['skipped'],
                         ['hevc-120', 'hevc-144', 'hevc-behind', 'hevc-vrr', 'hevc-warp', 'pyrowave', 'pyrowave-hdr-444'])


@unittest.skipUnless(shutil.which('pwsh'), 'PowerShell 7')
class ReleasePowerShell(unittest.TestCase):
    def execute(self, script):
        run = subprocess.run(['pwsh', '-NoProfile', '-NonInteractive', '-Command',
                              "$ErrorActionPreference = 'Stop'\n" + script], capture_output=True, text=True, timeout=30)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_both_release_artifacts_require_one_valid_hash_each(self):
        script = (ROOT / 'rust/release/check.ps1').read_text(encoding='utf-8')
        check = script[script.index('function Assert-ReleaseHashes'):script.index('\nAssert-ReleaseHashes')]
        self.assertLess(script.index('\nAssert-ReleaseHashes'), script.index('Expand-Archive'))
        self.execute(check + r"""
function Get-Content { $script:lines }
function Get-FileHash { @{ Hash = 'a' * 64 } }
$exe = ('a' * 64) + '  setup.exe'
$zip = ('a' * 64) + ' *release.zip'
function Verify([bool] $pass, [string[]] $manifest) {
    $script:lines = $manifest
    $accepted = $true
    try { Assert-ReleaseHashes 'SHA256SUMS' @('setup.exe', 'release.zip') }
    catch { $accepted = $false }
    if ($accepted -ne $pass) { throw "unexpected hash verdict for [$manifest]" }
}
Verify $true @($exe, $zip)
Verify $false @()
Verify $false @($exe)
Verify $false @($zip)
Verify $false @($exe, $exe, $zip)
Verify $false @($exe, $zip, $zip)
Verify $false @($exe, 'bad  release.zip')
Verify $false @($exe, (('b' * 64) + '  release.zip'))
""")

    def test_smoke_rejects_early_exit_kill_and_nonzero_exit_even_with_good_stats(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        body = script[script.index('    $process = Start-Process $Moonlight'):script.index('    Write-Host ("[$codec] "')]
        self.execute(r"""
$Seconds = 60
$MinFps = 115
$MaxHostMs = 5
$started = Get-Date
function Start-Process { $script:fake }
function Get-ChildItem { [pscustomobject]@{ LastWriteTime = Get-Date; FullName = 'log' } }
function Get-Content { 'stats' }
function Read-Stats { @{ incoming_fps = 120; host_avg_ms = 1 } }
foreach ($scenario in 'early', 'kill', 'bad', 'clean') {
    $script:fake = [pscustomobject]@{ ExitCode = [int]($scenario -eq 'bad'); killed = $false }
    $fake | Add-Member ScriptMethod WaitForExit {
        if ($args.Count -eq 0) { return }
        if ($args[0] -eq 60000) { return $scenario -eq 'early' }
        return $scenario -ne 'kill'
    }
    $fake | Add-Member ScriptMethod Kill { $this.killed = $true }
    $fake | Add-Member ScriptMethod CloseMainWindow { return $true }
""" + body + r"""
    if ($run.passed -ne ($scenario -eq 'clean')) { throw "wrong verdict for $scenario" }
    if ([bool]$run.stats -ne $run.passed) { throw "wrong stats for $scenario" }
    if ($run.seconds -ge $Seconds) { throw 'reported the requested duration' }
    if ($fake.killed -ne ($scenario -eq 'kill')) { throw "wrong kill for $scenario" }
}
""")


class SmokeDefaults(unittest.TestCase):
    """The real-client smoke test's defaults: a 30 s session average missed 115 fps on every release check."""

    def test_runs_are_long_enough_for_the_startup_and_reach_the_host(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        params = re.search(r'(?ms)^param\((.*?)^\)', script)[1]
        default = lambda name: re.search(r'\$%s = (\S+?),?$' % name, params, re.M)[1]
        self.assertGreaterEqual(int(default('Seconds')), 60)
        self.assertEqual(default('Server'), "'192.168.4.69'")
        readme = (ROOT / 'rust/release/README.md').read_text(encoding='utf-8')
        self.assertIn('for %s seconds per codec' % default('Seconds'), readme)

    def test_a_run_over_ssh_moves_to_the_desktop_session(self):
        # 3.11.0: started over ssh, Moonlight ran in session 0 and could not open a decoder.
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        relaunch = script.index('(Get-Process -Id $PID).SessionId -eq 0')
        self.assertLess(relaunch, script.index('Start-Process $Moonlight'))
        block = script[relaunch:script.index('$tag = $Version')]
        self.assertIn('-LogonType Interactive', block)
        self.assertIn('Unregister-ScheduledTask', block)
        self.assertIn('exit [int](Get-Content $exitFile)', block)

    def test_the_smoke_test_and_the_laptop_host_rig_exclude_each_other(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        block = script[script.index('(Get-Process -Id $PID).SessionId -eq 0'):script.index('$tag = $Version')]
        rig = (ROOT / 'tools/hw/laptop-host/start.ps1').read_text(encoding='utf-8')
        self.assertIn(r"$laptopLock = 'C:\src\butterpollo-release\LAPTOP-LOCK'", block)
        self.assertIn(r"$lockDir = 'C:\src\butterpollo-release'", rig)
        self.assertIn(r'$lock = "$lockDir\LAPTOP-LOCK"', rig)
        for text in (block, rig):
            self.assertIn('[IO.FileMode]::CreateNew', text)
            self.assertIn(r'C:\tests\LAP-LOCK', text)
        finally_part = block[block.index('} finally {'):]
        self.assertIn('Remove-Item $laptopLock', finally_part)
        self.assertIn('-eq $laptopLockText', finally_part)

    @unittest.skipUnless(shutil.which('pwsh'), 'no pwsh')
    def test_session0_smoke_wrapper_writes_exit_file_on_throw(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        block = script[script.index('(Get-Process -Id $PID).SessionId -eq 0'):script.index('$tag = $Version')]
        self.assertIn('try {', block)
        self.assertIn('catch {', block)
        with tempfile.TemporaryDirectory() as td:
            d = pathlib.Path(td)
            child, out, exit_file = d / 'throw.ps1', d / 'out.log', d / 'code.exit'
            child.write_text("throw 'smoke boom'\n", encoding='utf-8')
            cmd = (f"$code = 1; try {{ & '{child}' *> '{out}'; $code = [int]$LASTEXITCODE }} "
                   f"catch {{ $_ | Out-String | Add-Content -LiteralPath '{out}' }}; "
                   f"Set-Content -LiteralPath '{exit_file}' $code")
            res = subprocess.run(['pwsh', '-NoProfile', '-Command', cmd], capture_output=True, text=True, timeout=30)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(exit_file.read_text(encoding='utf-8').strip(), '1')
            self.assertIn('smoke boom', out.read_text(encoding='utf-8'))

    def test_upload_verifies_remote_real_client_asset_and_supports_no_upload(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        params = re.search(r'(?ms)^param\((.*?)^\)', script)[1]
        self.assertIn('[switch] $NoUpload', params)
        # Session 0 forwarding must preserve switch parameters like -NoUpload.
        relaunch = script[script.index('(Get-Process -Id $PID).SessionId -eq 0'):script.index('$tag = $Version')]
        self.assertIn('$value -is [switch]', relaunch)
        # Upload section must fail non-zero rather than merely warning.
        tail = script[script.index('$uploadFailed = $false'):]
        self.assertNotIn('Write-Warning "not uploaded', tail)
        self.assertIn('if ($Version -and -not $NoUpload)', tail)
        self.assertIn('& gh release upload $tag -R RamazanKara/Rubylight --clobber $upload', tail)
        self.assertIn('& gh release view $tag -R RamazanKara/Rubylight --json assets', tail)
        self.assertIn("_.name -eq 'REAL-CLIENT.json'", tail)
        self.assertIn('if (-not $result.passed -or $uploadFailed) { exit 1 }', tail)

    @unittest.skipUnless(shutil.which('pwsh'), 'no pwsh')
    def test_upload_verification_block_exits_nonzero_on_missing_or_failed_asset(self):
        script = (ROOT / 'rust/release/smoke.ps1').read_text(encoding='utf-8')
        tail = script[script.index('$uploadFailed = $false'):]
        with tempfile.TemporaryDirectory() as td:
            d = pathlib.Path(td)
            out_json = d / 'smoke.json'
            out_json.write_text('{"passed": true}\n', encoding='utf-8')
            cases = [
                # (no_upload, upload_rc, view_rc, view_json, expected_rc)
                (False, 0, 0, '{"assets":[{"name":"REAL-CLIENT.json"}]}', 0),
                (False, 1, 0, '{"assets":[{"name":"REAL-CLIENT.json"}]}', 1),
                (False, 0, 1, '{}', 1),
                (False, 0, 0, '{"assets":[{"name":"VALIDATION.json"}]}', 1),
                (True, 1, 1, '{}', 0),
            ]
            for no_upload, upload_rc, view_rc, view_json, expected_rc in cases:
                with self.subTest(no_upload=no_upload, upload_rc=upload_rc, view_rc=view_rc, view_json=view_json):
                    driver = d / 'driver.ps1'
                    driver.write_text(
                        f"$Version = '7.8.9'\n"
                        f"$tag = 'v7.8.9'\n"
                        f"$Out = '{out_json}'\n"
                        f"$NoUpload = ${str(no_upload).lower()}\n"
                        f"$result = @{{ passed = $true }}\n"
                        "function gh {\n"
                        "    if ($args[1] -eq 'upload') {\n"
                        f"        $global:LASTEXITCODE = {upload_rc}\n"
                        "        return\n"
                        "    }\n"
                        "    if ($args[1] -eq 'view') {\n"
                        f"        $global:LASTEXITCODE = {view_rc}\n"
                        f"        Write-Output '{view_json}'\n"
                        "        return\n"
                        "    }\n"
                        "    $global:LASTEXITCODE = 1\n"
                        "}\n"
                        + tail,
                        encoding='utf-8',
                    )
                    res = subprocess.run(
                        ['pwsh', '-NoProfile', '-File', str(driver)],
                        capture_output=True, text=True, timeout=30,
                    )
                    self.assertEqual(res.returncode, expected_rc, res.stdout + res.stderr)

class CheckStreamsGpuHang(unittest.TestCase):
    def test_gpu_hang_exit_code_is_never_masked_by_lock_loss_in_finally(self):
        script = (ROOT / 'rust/release/check_streams.ps1').read_text(encoding='utf-8')
        stop = script[script.index('function Stop-AtHang'):script.index('function Invoke-StreamCase')]
        invoke = script[script.index('function Invoke-StreamCase'):]
        self.assertIn('$script:StoppedAtGpuHang = $true', stop)
        self.assertIn('exit $EXIT_GPU_HANG', stop)
        self.assertIn('$script:StoppedAtGpuHang = $false', invoke)
        finally_block = invoke[invoke.index('} finally {'):]
        self.assertIn('$script:CheckLockLost.Count -and -not $script:StoppedAtGpuHang', finally_block)


if __name__ == '__main__':
    unittest.main()
