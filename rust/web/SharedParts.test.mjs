/** The parts several console pages share. */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();

const server = await createTestServer();
const { render } = await server.ssrLoadModule('svelte/server');
const { createRawSnippet } = await server.ssrLoadModule('svelte');
const load = async (path) => (await server.ssrLoadModule(`/src/components/${path}.svelte`)).default;
const Choices = await load('Choices');
const PlaceList = await load('PlaceList');
const SearchField = await load('SearchField');
const Table = await load('Table');
const GameLabel = await load('library/GameLabel');
const Topic = await load('maintenance/Topic');
const WorkCheck = await load('workstations/WorkCheck');
const covers = await server.ssrLoadModule('/src/components/library/cover-generator.ts');

const source = (path) => readFileSync(new URL(`./src/${path}`, import.meta.url), 'utf8');
/** The server's markup without its hydration comments. */
const html = (component, props) => render(component, { props }).body.replace(/<!--[\s\S]*?-->/g, '');
const snippet = (markup) => createRawSnippet(() => ({ render: () => markup }));
const buttons = (body) => body.match(/<button[\s\S]*?<\/button>/g) ?? [];

test('choices are one named group of radios, with the chosen and the unavailable ones marked', () => {
  const choices = [
    { id: 'a', label: 'Apps', hint: 'Only the programs.', tag: 'Default' },
    { id: 'b', label: 'Desktop', disabled: true },
  ];
  const props = { legend: 'What a device sees', choices, value: 'a', onchange() {} };
  const body = html(Choices, props);
  assert.match(body, /<fieldset[^>]*>\s*<legend[^>]*>What a device sees<\/legend>/);
  const radios = body.match(/<input[^>]*type="radio"[^>]*>/g);
  assert.equal(radios.length, 2);
  assert.equal(new Set(radios.map((radio) => radio.match(/name="([^"]+)"/)[1])).size, 1, 'one group');
  assert.match(radios[0], / checked/);
  assert.doesNotMatch(radios[0], / disabled/);
  assert.match(radios[1], / disabled/);
  assert.doesNotMatch(radios[1], / checked/);
  assert.match(body, /Apps <span class="tag[^"]*">Default<\/span>/);
  assert.match(body, /Only the programs\./);
  // Locked as a whole, and nothing chosen when the value is none of the ids.
  const locked = html(Choices, { ...props, value: 'other', disabled: true });
  assert.match(locked, /<fieldset[^>]* disabled/);
  assert.doesNotMatch(locked, / checked/);
  assert.match(source('components/Choices.svelte'), /onchange=\{\(\) => onchange\(choice\.id\)\}/);
});

test('each place is one whole-row link with its name and what is there', () => {
  const body = html(PlaceList, {
    places: [
      { href: '/logs', icon: 'logs', name: 'Logs', about: 'What the host wrote.' },
      { href: '/clips', icon: 'film', name: 'Clips', about: 'Saved recordings.' },
    ],
  });
  const links = body.match(/<a [\s\S]*?<\/a>/g);
  assert.equal(links.length, 2);
  assert.match(links[0], /href="\/logs"[\s\S]*<strong[^>]*>Logs<\/strong>\s*<span[^>]*>What the host wrote\.<\/span>/);
  assert.match(links[1], /href="\/clips"[\s\S]*Clips[\s\S]*Saved recordings\./);
});

test('a stacked table keeps its name and column heads, and labels its cells on a phone', () => {
  const props = { caption: 'Saved clips', children: snippet('<tbody><tr><td data-label="Size">1 GB</td></tr></tbody>') };
  const stacked = html(Table, { ...props, stack: true });
  assert.match(stacked, /<div class="scroll[^"]*\bstack\b[^"]*" role="region" aria-label="Saved clips" tabindex="0"/);
  assert.match(stacked, /<caption class="[^"]*visually-hidden[^"]*">Saved clips<\/caption>/);
  assert.doesNotMatch(html(Table, props), /class="scroll[^"]*\bstack\b/);
  const table = source('components/Table.svelte');
  // Screen readers keep the headings: they leave the screen, not the page.
  assert.match(table, /\.stack \.table :global\(thead\) \{\s*position: absolute;[^}]*clip-path: inset\(50%\);/);
  assert.match(table, /\.stack \.table :global\(td\[data-label\]\)::before \{\s*content: attr\(data-label\);/);
});

test('a game in a list shows its library cover, or the drawn one once it has left', () => {
  const line = snippet('<span>2 hours</span>');
  const apps = [{ name: 'Portal 2', uuid: 'abc', 'image-path': 'C:\\covers\\portal.png' }];
  const known = html(GameLabel, { name: 'Portal 2', apps, children: line });
  assert.match(known, /<img[^>]*src="[^"]*abc/);
  assert.match(known, /<strong[^>]*>Portal 2<\/strong>[\s\S]*2 hours/);
  for (const library of [apps, null]) {
    const gone = html(GameLabel, { name: 'Gwent', apps: library, children: line });
    assert.doesNotMatch(gone, /src="[^"]*abc/);
    assert.match(gone, /<strong[^>]*>Gwent<\/strong>/);
  }
});

test('a topic is a section named by its heading, with a link target and a read-out sentence', () => {
  const body = html(Topic, { id: 'usb', title: 'USB forwarding', level: 2, state: { status: 'ok', label: 'Ready' }, text: 'Checked just now.', live: true });
  const heading = body.match(/<h2 class="title[^"]*" id="([^"]+)">USB forwarding<\/h2>/);
  assert.ok(heading, 'level 2 heading');
  assert.match(body, new RegExp(`<section class="topic[^"]*" id="usb" aria-labelledby="${heading[1]}"`));
  assert.match(body, /Ready/);
  assert.match(body, /<p role="status"[^>]*>Checked just now\.<\/p>/);
  const quiet = html(Topic, { title: 'Crashes', text: 'None.' });
  assert.match(quiet, /<h3 [^>]*>Crashes<\/h3>/);
  assert.doesNotMatch(quiet, /role="status"/);
});

test('a PC check offers its repair only while fresh, and says what the repair needs', () => {
  const check = {
    id: 'encoder', state: 'blocked', title: 'Hardware encoding', detail: 'No encoder.',
    repair: { id: 'fix', label: 'Fix encoder', requires_restart: true },
  };
  const body = html(WorkCheck, { check, onrepair() {} });
  assert.match(body, /<h3[^>]*>Hardware encoding <span class="state[^"]*">Blocked<\/span><\/h3>/);
  assert.match(body, /No encoder\./);
  assert.match(body, /Needs a Windows restart\./);
  assert.match(body, /href="[^"]*setting=encoder"/);
  assert.equal(buttons(body).length, 1);
  assert.match(buttons(body)[0], /Fix encoder/);
  assert.doesNotMatch(buttons(body)[0], / disabled/);
  for (const lock of [{ disabled: true }, { repairing: true }]) {
    assert.match(buttons(html(WorkCheck, { check, onrepair() {}, ...lock }))[0], / disabled/, JSON.stringify(lock));
  }
  // An old report, or a page that offers it elsewhere, has nothing to press.
  const stale = html(WorkCheck, { check, stale: true, onrepair() {} });
  assert.deepEqual(buttons(stale), []);
  assert.doesNotMatch(stale, /setting=encoder|Needs a Windows restart/);
  assert.deepEqual(buttons(html(WorkCheck, { check })), []);
});

test('a search field is named, and Escape empties it before anything else hears the key', () => {
  const body = html(SearchField, { label: 'Search the log' });
  assert.match(body, /<input type="search" aria-label="Search the log" placeholder="Search the log"/);
  assert.match(html(SearchField, { label: 'Search games', placeholder: 'By name' }), /aria-label="Search games" placeholder="By name"/);
  assert.match(
    source('components/SearchField.svelte'),
    /if \(event\.key === 'Escape' && value\) \{\s*event\.preventDefault\(\);\s*value = '';\s*onsearch\?\.\(\);\s*return;\s*\}\s*onkeydown\?\.\(event\);/,
  );
});

test('a search field and the floating bars keep an edge in forced colours, which drop their fill and shadow', () => {
  const forced = source('styles/console.css').split('@media (forced-colors: active) {')[1];
  const [, selectors] = forced.match(/([^{}]*)\{\s*border: 1px solid CanvasText;\s*\}/);
  const lined = selectors.replace(/\/\*[\s\S]*?\*\//g, '').split(',').map((selector) => selector.trim());
  assert.deepEqual(lined, ['div.search-field > input', '.save-bar', '.selectbar', '.import-bar', 'footer.bar']);
  // The names the rule relies on.
  assert.match(html(SearchField, { label: 'Search the log' }), /<div class="search-field[^"]*">(?:(?!<div)[\s\S])*<input/);
  assert.match(source('components/settings/SaveBar.svelte'), /<div class="save-bar"/);
  assert.match(source('components/library/LibraryGrid.svelte'), /<div class="selectbar"/);
  assert.match(source('pages/LibraryImport.svelte'), /<div class="import-bar"/);
  assert.match(source('components/library/AppEditor.svelte'), /<footer class="bar"/);
});

test('a named hue colours a cover in place of the title’s own', () => {
  const draw = (hue) => covers.generateCoverSvg({ name: 'Portal 2', style: 'geometric', hue });
  assert.notEqual(draw('ruby'), draw('ocean'));
  assert.match(draw('ruby'), /#b3123c/);
  assert.equal(draw('no-such-hue'), draw(undefined), 'an unknown name keeps the title’s own');
});

test('“yesterday” is the calendar’s, not twenty-four hours', async () => {
  const { ago } = await server.ssrLoadModule('/src/lib/format.ts');
  const real = Date.now;
  const at = (day, hour) => new Date(2024, 4, day, hour).getTime();
  try {
    Date.now = () => at(22, 1);
    const said = (day, hour) => ago(at(day, hour) / 1000);
    assert.equal(said(21, 22), '3 h ago');
    assert.equal(said(20, 14), '2 days ago');
    Date.now = () => at(22, 23);
    assert.equal(said(21, 20), 'yesterday');
    assert.equal(said(21, 1), 'yesterday');
  } finally {
    Date.now = real;
  }
});

test('a wide character takes the room of two letters', async () => {
  const { textWidth } = await server.ssrLoadModule('/src/lib/format.ts');
  assert.equal(textWidth(' Blender '), 7);
  assert.equal(textWidth('設計ツール 2'), 12);
  assert.equal(textWidth('한글'), 4);
  assert.equal(textWidth('🎮'), 2);
});
