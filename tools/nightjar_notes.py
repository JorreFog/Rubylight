"""Assemble Nightjar's release notes from the fragments in client/notes.d.

Writes LF line endings on any platform.

usage: python tools/nightjar_notes.py --out FILE [--version-code N] [--force] [--keep]
                                     [--changelog-en FILE]

Each fragment (client/notes.d/<topic>.md, see the README there) has a "## en"
list of bullets, a "## desktop" list for what Android users never see (the GitHub
release text only, never the store changelog), or both. Release notes are English only: a "## de" section left in a
fragment written before that is ignored. In file name order the bullets
become the "What's new" draft in --out (the GitHub release text; add the
"Tested." paragraph) and the store changelog client/fastlane/metadata/
android/en-US/changelogs/<versionCode>.txt, versionCode from
client/app/build.gradle unless given. --changelog-en gives a hand-written
store changelog instead, for a release whose bullets are too long together.
The release also joins the version list software centers show for the Linux
app (its metainfo), dated today, unless it is a pre-release; add a sentence
there if one is worth it.
The fragments are deleted afterwards unless --keep. Nothing is written
when a fragment is malformed, a changelog would exceed Google Play's 500
characters, or a changelog for that versionCode exists (unless --force).
"""
import argparse, datetime, pathlib, re, sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
NOTES_D = 'client/notes.d'
CHANGELOGS = 'client/fastlane/metadata/android/{locale}/changelogs/{code}.txt'
METAINFO = 'client/protocol/desktop/packaging/linux/io.github.ramazankara.nightjar.metainfo.xml'
LANGUAGES = {'en': 'en-US'}
# German release notes were dropped; fragments from before still parse.
IGNORED = {'de'}
DESKTOP = 'desktop'
PLAY_LIMIT = 500


def read(directory):
    """{language or DESKTOP: [bullet, ...]} over every fragment in file name order, and the files."""
    files = sorted(p for p in pathlib.Path(directory).glob('*.md') if p.name.lower() != 'readme.md')
    bullets = {section: [] for section in (*LANGUAGES, DESKTOP)}
    for path in files:
        text = path.read_text(encoding='utf-8')
        # Only what stands inside the comment is held back; a comment above the bullets holds nothing.
        for comment in re.findall(r'(?s)<!--(.*?)-->', text):
            if 'held back' in comment.lower() and not re.search(r'(?m)^- ', comment):
                raise SystemExit(f'{path}: put the held back bullets inside the comment')
        text = re.sub(r'(?s)<!--.*?-->', '', text)
        sections = dict(re.findall(r'(?ms)^## (\w+)\s*\n(.*?)(?=^## |\Z)', text))
        unknown = set(sections) - set(LANGUAGES) - IGNORED - {DESKTOP}
        if unknown:
            raise SystemExit(f'{path}: unknown section {", ".join(sorted(unknown))}; use ## en or ## desktop')
        for language in (*LANGUAGES, DESKTOP):
            # A fragment needs bullets for the store unless it has only desktop ones.
            if language not in sections and (language == DESKTOP or DESKTOP in sections):
                continue
            lines = [line.rstrip() for line in sections.get(language, '').split('\n') if line.strip()]
            if not lines or any(not line.startswith('- ') and not line[:1].isspace() for line in lines):
                raise SystemExit(f'{path}: "## {language}" needs a list of "- " bullets')
            # Continuation lines join their bullet.
            for line in lines:
                if line.startswith('- '):
                    bullets[language].append(line[2:].strip())
                else:
                    bullets[language][-1] += ' ' + line.strip()
    return bullets, files


def plain(bullet):
    """Store changelogs are plain text: no links, bold or code marks."""
    text = re.sub(r'\[([^]]+)\]\([^)]+\)', r'\1', bullet)
    return re.sub(r'\*\*|__|`', '', text)


def version_code(root):
    gradle = (root / 'client/app/build.gradle').read_text(encoding='utf-8')
    match = re.search(r'(?m)^\s*versionCode\s*=?\s*(\d+)', gradle)
    if not match:
        raise SystemExit('no versionCode in client/app/build.gradle')
    return int(match[1])


def with_release(metainfo, version, date):
    """The metainfo with `version` first in its list of releases, unchanged where it is listed and
    for a pre-release such as 9.1.0-rc.1, which is not in the list of stable versions."""
    if '-' in version or f'<release version="{version}"' in metainfo:
        return metainfo
    before, start, after = metainfo.partition('  <releases>\n')
    if not start:
        raise SystemExit(f'no list of releases in {METAINFO}')
    return (f'{before}{start}    <release version="{version}" date="{date}">\n'
            f'      <url type="details">https://github.com/RamazanKara/nightjar/releases/tag/v{version}</url>\n'
            f'    </release>\n{after}')


def main(argv=None, root=ROOT):
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--out', required=True, type=pathlib.Path, help="the What's new draft")
    parser.add_argument('--version-code', type=int)
    parser.add_argument('--force', action='store_true', help='replace existing changelogs for the versionCode')
    parser.add_argument('--keep', action='store_true', help='keep the fragments')
    for language in LANGUAGES:
        parser.add_argument(f'--changelog-{language}', type=pathlib.Path, metavar='FILE',
                            help=f'a hand-written {language} store changelog instead of the bullets')
    args = parser.parse_args(argv)
    bullets, files = read(root / NOTES_D)
    if not files:
        raise SystemExit(f'no fragments in {NOTES_D}')
    code = args.version_code or version_code(root)
    changelogs = {}
    for language, locale in LANGUAGES.items():
        path = root / CHANGELOGS.format(locale=locale, code=code)
        given = getattr(args, f'changelog_{language}')
        if given:
            text = given.read_text(encoding='utf-8').replace('\r\n', '\n').strip('\n') + '\n'
            if not text.strip():
                raise SystemExit(f'{given} is empty')
        else:
            text = '\n'.join('• ' + plain(b) for b in bullets[language]) + '\n'
        if len(text.rstrip('\n')) > PLAY_LIMIT:
            raise SystemExit(f'{path.relative_to(root)} would have {len(text.rstrip())} characters, over Google '
                             f"Play's {PLAY_LIMIT}: shorten the fragments or write it by hand (--changelog-{language})")
        if path.exists() and not args.force:
            raise SystemExit(f'{path.relative_to(root)} exists; bump versionCode first or pass --force')
        changelogs[path] = text
    gradle = (root / 'client/app/build.gradle').read_text(encoding='utf-8')
    version = re.search(r'(?m)^\s*versionName\s*=?\s*"([^"]+)"', gradle)
    if not version:
        raise SystemExit('no versionName in client/app/build.gradle')
    metainfo = root / METAINFO
    before = metainfo.read_text(encoding='utf-8')
    listed = with_release(before, version[1], datetime.date.today().isoformat())
    draft = "## What's new\n\n" + '\n'.join(f'- {b}' for b in bullets['en'] + bullets[DESKTOP]) + '\n\n**Tested.** \n'
    args.out.write_text(draft, encoding='utf-8', newline='\n')
    for path, text in changelogs.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8', newline='\n')
    if listed != before:
        metainfo.write_text(listed, encoding='utf-8', newline='\n')
    if not args.keep:
        for path in files:
            path.unlink()
    print(f'{len(files)} fragments: {args.out} and the en-US {code}.txt changelog; '
          'add the "Tested." paragraph to the draft')
    return 0


if __name__ == '__main__':
    sys.exit(main())
