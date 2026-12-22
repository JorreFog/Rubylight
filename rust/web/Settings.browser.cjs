// Uses the optional Playwright runtime from PathPicker.browser.cjs, without a host process.
const assert = require('node:assert/strict');
const { before, after, test } = require('node:test');
const { startViteServer, warmUp } = require('./browser-warmup.cjs');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const path = require('node:path');

let server, browser, base;
before(async () => {
  ({ server, base } = await startViteServer(__dirname));
  browser = await chromium.launch({ headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  await warmUp(browser, base, ['/settings/picture']);
});
after(async () => { await browser?.close(); await server?.close(); });

async function fixture(t, initial = {}, metadata = {}) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  let config = { ...initial };
  page.on('pageerror', error => errors.push(error.message));
  page.on('console', message => { if (['error', 'warning'].includes(message.type())) errors.push(message.text()); });
  t.after(async () => {
    assert.match(await page.title(), /Rubylight$/);
    assert.equal(await page.locator('vite-error-overlay').count(), 0);
    await page.close();
    assert.deepEqual(errors, []);
  });
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url());
    assert.equal(url.origin, base, 'the fixture must not contact a real host');
    if (!url.pathname.startsWith('/api/')) return route.continue();
    const reply = body => route.fulfill({ json: body });
    if (url.pathname === '/api/auth/status') return reply({ credentials_configured: true, authenticated: true });
    if (url.pathname === '/api/csrf-token') return reply({ csrf_token: 'fixture-token' });
    if (url.pathname === '/api/session/status') return reply({ activeSessions: 0, appRunning: false });
    if (url.pathname === '/api/internet-play') return reply({ status: true, enabled: false, portMapping: false, externalIp: null, notes: [], rendezvous: null,
      mapping: { enabled: false, method: null, externalIpv4: null, mapped: [], failed: [], error: null, ipv6Method: null, ipv6Pinholes: 0, ipv6Error: null } });
    if (url.pathname === '/api/wake-relay') return reply({ enabled: false, relays: [] });
    if (url.pathname === '/api/clients/pending') return reply({ requests: [] });
    if (url.pathname === '/api/metadata') return reply({
      version: 'test', host_name: 'Settings fixture', pc_address: '127.0.0.1',
      capture_status: { displays: [], error: null }, audio_sinks: [], gpus: [], ...metadata,
    });
    if (url.pathname === '/api/config') {
      if (request.method() === 'GET') return reply(config);
      assert.equal(request.method(), 'PATCH');
      assert.equal(request.headers()['x-csrf-token'], 'fixture-token');
      const body = request.postDataJSON();
      writes.push(body);
      for (const [key, value] of Object.entries(body)) {
        if (value === null) delete config[key];
        else config[key] = value;
      }
      return reply({ status: true, restart_required: false });
    }
    // Status panels the tabs read: This PC (updates, wake), Picture (integrations) and Advanced (sign-in).
    if (url.pathname === '/api/updates') return reply({ releases: [], checked_at: 0, auto_update: true, update_check_interval: 0,
      install_supported: true, update_available: false, phase: 'idle' });
    if (url.pathname === '/api/power') return reply({ status: true,
      wake: { revision: 1, primary: null, targets: [],
        system: { sleep: 's3', modern_standby: false, hibernate: false, fast_startup: 'off', shutdown_wake: 'unknown' } },
      idle_sleep: { state: 'off', minutes: 0, reason: null, remaining_seconds: null }, last_sleep: null,
      fix: { running: false, changes: [], skipped: [], error: null, fast_startup_off_offered: false, last: null } });
    if (url.pathname === '/api/auth/sessions') return reply({ sessions: [
      { id: 'this', current: true, username: 'fixture-user', created_at: 0, expires_at: 0, refresh_expires_at: 0, last_seen: 0,
        remember_me: true, user_agent: 'Chrome', remote_address: '127.0.0.1', device_label: 'Chrome on Windows' },
    ] });
    if (url.pathname === '/api/health/vulkan-hdr-layer') return reply({ status: true, installed: false, enabled: false, available: true, active: false });
    if (url.pathname === '/api/frame-limiter/status') return reply({ status: true, enabled: false, configured_provider: 'none', active_provider: 'none',
      rtss_available: false, resolved_path: '', path_exists: false, process_running: false, message: '' });
    assert.fail(`unexpected API request: ${url.pathname}`);
  });
  return { page, writes };
}

// A category shows every setting it has; only the long groups (FOLDED_GROUPS) fold.
async function showAdvanced(page) {
  await page.locator('[data-setting]').first().waitFor();
}
const fold = (page, name) => page.locator('details.disclosure', { has: page.locator(':scope > summary', { hasText: name }) });
/** The (i) beside a setting's label, which opens its finer points. */
const about = row => row.getByRole('button', { name: /^About / });

async function openGroup(page, name) {
  const section = fold(page, name);
  if (!await section.evaluate(node => node.open)) await section.locator(':scope > summary').click();
}
const setting = (page, key) => page.locator(`[data-setting="${key}"]`);
const search = (page, text) => page.getByRole('searchbox', { name: 'Search settings' }).fill(text);
async function save(page) {
  const response = page.waitForResponse(response => response.url().endsWith('/api/config') && response.request().method() === 'PATCH');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await response;
}

test('direct driver push can be selected, saved, reloaded and reset to Automatic', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/pc');
  await page.getByRole('navigation', { name: 'Settings tabs' }).getByRole('link', { name: 'Picture' }).click();
  await page.waitForURL(base + '/settings/picture');
  await showAdvanced(page);
  await openGroup(page, 'Capture');
  const row = setting(page, 'capture');
  const control = row.getByRole('combobox');
  assert.equal(await control.inputValue(), 'auto');
  await control.selectOption({ label: 'Direct driver push' });
  await about(row).click();
  // Let focus update the section list and deliver any scroll it caused.
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  const tip = row.getByRole('note', { name: 'About Capture method' });
  assert(await tip.isVisible());
  const explanation = await tip.innerText();
  assert.match(explanation, /Direct driver push on Rubylight virtual displays/);
  assert.match(explanation, /Windows Graphics Capture on physical displays, and falls back to Desktop Duplication/);
  await save(page);
  assert.deepEqual(writes, [{ capture: 'idd-push' }]);
  await page.reload();
  await showAdvanced(page);
  await openGroup(page, 'Capture');
  await row.waitFor();
  assert.equal(await control.inputValue(), 'idd-push');
  assert.doesNotMatch(await row.innerText(), /Saved custom choice/);
  assert.equal(await page.getByRole('button', { name: 'Save changes', exact: true }).count(), 0);
  await about(row).click();
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'capture-option-desktop.png') });
    await page.setViewportSize({ width: 390, height: 844 });
    await row.scrollIntoViewIfNeeded();
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'capture-option-mobile.png') });
  }
  // The finer points close like any popover, out of the way of the row's own buttons.
  await page.keyboard.press('Escape');
  await row.getByRole('button', { name: 'Reset to default for Capture method', exact: true }).click();
  await save(page);
  assert.deepEqual(writes, [{ capture: 'idd-push' }, { capture: null }]);
  await page.reload();
  await showAdvanced(page);
  await openGroup(page, 'Capture');
  await row.waitFor();
  assert.equal(await control.inputValue(), 'auto');
});

test('numeric errors block saves, survive categories, and can be corrected without losing focus', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/network');
  await fold(page, 'Ports and addresses').locator(':scope > summary').click();
  await setting(page, 'port').getByRole('spinbutton').fill('70000');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await page.getByRole('link', { name: /^This PC/ }).click();
  await page.getByRole('button', { name: 'Review errors', exact: true }).click();
  const input = setting(page, 'port').getByRole('spinbutton');
  assert.equal(await input.inputValue(), '70000');
  assert.equal(await input.getAttribute('aria-invalid'), 'true');
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'settings-errors-desktop.png') });
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'settings-errors-mobile.png'), fullPage: true });
  }
  await input.fill('47999.5');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await page.getByText('Enter a whole number.', { exact: true }).waitFor();
  await input.fill('47999');
  assert.equal(await input.evaluate(node => node === document.activeElement), true);
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isEnabled(), true);
  assert.deepEqual(writes, []);
  await save(page);
  assert.deepEqual(writes, [{ port: 47999 }]);
});

test('an incomplete number cannot silently reset a setting and undo restores its saved value', async t => {
  const { page, writes } = await fixture(t, { port: 48123 });
  await page.goto(base + '/settings/network');
  await showAdvanced(page);
  const input = setting(page, 'port').getByRole('spinbutton');
  await input.fill('');
  await input.pressSequentially('1e');
  assert.equal(await input.getAttribute('aria-invalid'), 'true');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await page.getByRole('link', { name: /^This PC/ }).click();
  await page.getByRole('button', { name: 'Review errors', exact: true }).click();
  assert.equal(await input.getAttribute('aria-invalid'), 'true');
  await setting(page, 'port').getByRole('button', { name: /^Undo/ }).click();
  assert.equal(await input.inputValue(), '48123');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).count(), 0);
  assert.deepEqual(writes, []);
  await input.fill('');
  await save(page);
  assert.deepEqual(writes, [{ port: null }]);
});

test('JSON errors remain recoverable when an advanced setting is no longer on screen', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/picture');
  await search(page, 'keybindings');
  const input = setting(page, 'keybindings').getByRole('textbox');
  await input.fill('[broken');
  await page.getByRole('link', { name: /^This PC/ }).click();
  await page.getByRole('button', { name: 'Review errors', exact: true }).click();
  assert.equal(await input.inputValue(), '[broken');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await input.fill('[16, 160]');
  assert.equal(await input.evaluate(node => node === document.activeElement), true);
  await save(page);
  assert.deepEqual(writes, [{ keybindings: [16, 160] }]);
});

test('search finds menu choices and category context, and explains hidden dependencies', async t => {
  const { page } = await fixture(t, { controller: false, adapter_name: 'Unavailable GPU' });
  await page.goto(base + '/settings/pc');
  await search(page, 'input DualShock 4');
  await setting(page, 'gamepad').waitFor();
  assert.match(await setting(page, 'gamepad').innerText(), /Enable Controller input/);
  assert.equal(await setting(page, 'gamepad').getByRole('combobox').locator('option', { hasText: /^DualShock 4$/ }).count(), 1);
  await search(page, 'adapter_name');
  assert.match(await setting(page, 'adapter_name').getByRole('combobox').innerText(), /Saved custom choice: Unavailable GPU/);
  await search(page, 'amd quality');
  await setting(page, 'amd_quality').waitFor();
  assert.equal(await setting(page, 'amd_quality').locator('.dependency').count(), 0, 'AMF settings are in effect, not conditional');
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await search(page, 'AMD quality preset');
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'settings-search-desktop.png'), fullPage: true });
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'settings-search-mobile.png'), fullPage: true });
  }
});

test('rows show the default only when it differs, and config keys only on request', async t => {
  const { page, writes } = await fixture(t, { fec_percentage: 30, bitrate_adaptation: 'on' });
  await page.goto(base + '/settings/picture');
  await showAdvanced(page);
  const fec = setting(page, 'fec_percentage');
  assert.match(await fec.innerText(), /Default: 20%/);
  await fec.getByRole('button', { name: 'Reset to default for Error correction (FEC)', exact: true }).waitFor();
  // Stored, but the same as the default: nothing to reset.
  assert.doesNotMatch(await setting(page, 'bitrate_adaptation').innerText(), /Default|Reset/);
  assert.doesNotMatch(await setting(page, 'max_bitrate').innerText(), /Default|Reset/);
  // No developer noise by default; the key is in the label's tooltip.
  assert.equal(await page.locator('[data-setting] code').count(), 0);
  assert.equal(await page.getByText('Leave blank to use the default.').count(), 0);
  assert.equal(await fec.locator('[title="Config key: fec_percentage"]').count(), 1);
  await openGroup(page, 'Codecs');
  await openGroup(page, 'Frame pacing');
  assert.match(await setting(page, 'hevc_mode').innerText(), /Applies after a restart/);
  assert.doesNotMatch(await setting(page, 'frame_pacing').innerText(), /Applies after a restart/);
  // An empty number field uses the default, and says so.
  const input = fec.getByRole('spinbutton');
  await input.fill('');
  assert.equal(await input.getAttribute('placeholder'), 'Default: 20');
  await save(page);
  assert.deepEqual(writes, [{ fec_percentage: null }]);
  assert.equal(await input.inputValue(), '20');
  assert.doesNotMatch(await fec.innerText(), /Default|Reset/);
  // The keys switch shows every key and is remembered in this browser.
  await page.getByRole('switch', { name: 'Show config keys', exact: true }).check();
  await fec.locator('code', { hasText: 'fec_percentage' }).waitFor();
  await page.reload();
  await showAdvanced(page);
  // The group folds again once the last customized value has been reset.
  await openGroup(page, 'Bitrate and network');
  await setting(page, 'fec_percentage').locator('code', { hasText: 'fec_percentage' }).waitFor();
  assert.equal(await page.getByRole('switch', { name: 'Show config keys', exact: true }).isChecked(), true);
  await page.getByRole('switch', { name: 'Show config keys', exact: true }).uncheck();
  assert.equal(await page.locator('[data-setting] code').count(), 0);
});

test('search shows the key it matched and finds facts behind the (i)', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/pc');
  await search(page, 'fec_percentage');
  await setting(page, 'fec_percentage').locator('code', { hasText: 'fec_percentage' }).waitFor();
  await search(page, 'PyroWave included');
  const fecRow = setting(page, 'fec_percentage');
  await fecRow.waitFor();
  const fact = fecRow.getByText(/PyroWave included/);
  assert.equal(await fact.isVisible(), false);
  await about(fecRow).click();
  assert.equal(await fact.isVisible(), true);
  await page.keyboard.press('Escape');
  assert.equal(await fact.isVisible(), false);
});

test('controls share a right-hand column on wide screens and stack under the text on phones', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/picture');
  await showAdvanced(page);
  const box = (row, locator) => setting(page, row).locator(locator).first().boundingBox();
  const label = await box('capture', 'label');
  const select = await box('capture', 'select');
  const number = await box('fec_percentage', 'input');
  const toggle = await box('phase_lock', '.switch');
  assert(select.x > label.x + 300, 'the select sits to the right of its label');
  assert(select.width >= 320 && Math.abs(number.width - select.width) <= 1, 'selects and numbers share one width');
  assert(Math.abs(select.x - number.x) <= 1, 'selects and numbers line up');
  assert(Math.abs(toggle.x + toggle.width - (select.x + select.width)) <= 1, 'switches are right-aligned in the column');
  await page.setViewportSize({ width: 390, height: 844 });
  const narrowLabel = await box('capture', 'label');
  const narrowSelect = await box('capture', 'select');
  assert(narrowSelect.y > narrowLabel.y + narrowLabel.height, 'the select moves under its label');
  const switchLabel = await box('phase_lock', 'label');
  const narrowToggle = await box('phase_lock', '.switch');
  assert(narrowToggle.y < switchLabel.y + switchLabel.height, 'a switch stays beside its label');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
});

test('discarding asks first, and the save bar stays in view on a phone', async t => {
  const { page, writes } = await fixture(t);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/settings/pc');
  const name = page.getByLabel('PC name', { exact: true });
  await name.fill('Draft name');
  await page.evaluate(() => scrollTo(0, 0));
  const bar = await page.getByRole('button', { name: 'Save changes', exact: true }).boundingBox();
  assert(bar && bar.y + bar.height <= 844, 'the save bar is visible without scrolling');
  await page.getByText('1 unsaved change', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Discard', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText(/1 unsaved change is lost/).waitFor();
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await name.inputValue(), 'Draft name');
  await page.getByRole('button', { name: 'Discard', exact: true }).click();
  await dialog.getByRole('button', { name: 'Discard', exact: true }).click();
  assert.equal(await name.inputValue(), '');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).count(), 0);
  assert.deepEqual(writes, []);
});

test('a malformed fixed resolution blocks saving and an empty one warns', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/picture');
  await openGroup(page, 'Resolution and refresh rate');
  const resolution = setting(page, 'dd_resolution_option');
  await resolution.getByRole('combobox').selectOption('manual');
  const row = resolution.locator('[data-fixed="dd_manual_resolution"]');
  await row.getByText(/Required: streams fail until this has a value/).waitFor();
  // Common sizes are menu choices; Custom opens a field for any other.
  assert.equal(await row.getByRole('textbox').count(), 0);
  await row.getByRole('combobox').selectOption({ label: 'Custom' });
  const input = row.getByRole('textbox');
  assert.equal(await input.evaluate(node => node === document.activeElement), true);
  await input.fill('2560*1440');
  assert.equal(await input.getAttribute('aria-invalid'), 'true');
  await resolution.getByText('Enter WIDTHxHEIGHT, for example 2560x1440.', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await input.fill('2560x1440');
  assert.equal(await row.getByText(/Required/).count(), 0);
  await save(page);
  assert.deepEqual(writes, [{ dd_resolution_option: 'manual', dd_manual_resolution: '2560x1440' }]);
});

test("with Automatic, the encoder settings of this PC's GPU are shown", async t => {
  const gpu = (name, vendor) => ({ name, vendor, dedicated_memory: 0, luid: [1, 0], pnp_id: null });
  const { page } = await fixture(t, {}, { gpus: [gpu('NVIDIA GeForce RTX 4090', 0x10de)] });
  await page.goto(base + '/settings/picture');
  // NVIDIA NVENC is a folded group: closed until opened.
  await fold(page, 'NVIDIA NVENC').locator(':scope > summary').click();
  const preset = setting(page, 'nvenc_preset');
  await preset.waitFor();
  assert.equal(await preset.locator('.dependency').count(), 0, 'NVENC settings are in effect, not conditional');
  assert.equal(await setting(page, 'amd_quality').count(), 0);
  assert.equal(await setting(page, 'qsv_preset').count(), 0);
  assert.equal(await setting(page, 'sw_preset').count(), 0);
  await openGroup(page, /^Encoder\b/);
  assert.deepEqual(await setting(page, 'encoder').getByRole('combobox').locator('option').allInnerTexts(),
    ['Automatic', 'AMD AMF', 'NVIDIA NVENC', 'Intel Quick Sync', 'PyroWave (auto for other codecs)']);
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'settings-encoders-nvenc-desktop.png'), fullPage: true });
  }
  assert.equal(await setting(page, 'nvenc_target_quality').count(), 0);
  await setting(page, 'nvenc_rate_control').getByRole('combobox').selectOption('vbr');
  await setting(page, 'nvenc_target_quality').waitFor();
  await setting(page, 'nvenc_peak_bitrate_ratio').waitFor();
  assert.equal(await setting(page, 'nvenc_insert_filler_data').count(), 0);
  await setting(page, 'nvenc_rate_control').getByRole('combobox').selectOption('cbr');
  // Choosing AMF swaps the groups.
  await setting(page, 'encoder').getByRole('combobox').selectOption('amf');
  await fold(page, 'AMD AMF').locator(':scope > summary').click();
  await setting(page, 'amd_quality').waitFor();
  await setting(page, 'amd_usage').waitFor();
  assert.equal(await setting(page, 'amd_qvbr_quality_level').count(), 0);
  await setting(page, 'amd_rc').getByRole('combobox').selectOption('qvbr');
  await setting(page, 'amd_qvbr_quality_level').waitFor();
  assert.equal(await setting(page, 'nvenc_preset').count(), 0);
});

for (const [encoder, group, edits] of [
  ['amf', 'AMD AMF', { amd_rc: 'qvbr', amd_qvbr_quality_level: 27, amd_ltr_frames: 0 }],
  ['nvenc', 'NVIDIA NVENC', { nvenc_rate_control: 'vbr', nvenc_peak_bitrate_ratio: '1.25', nvenc_target_quality: 37 }],
]) {
  test(group + ' controls save and reload with the selected rate control', async t => {
    const { page, writes } = await fixture(t, { encoder });
    const input = (key, value) => setting(page, key).getByRole(typeof value === 'string' ? 'combobox' : 'spinbutton');
    await page.goto(base + '/settings/picture');
    await showAdvanced(page);
    await openGroup(page, group);
    for (const [key, value] of Object.entries(edits)) {
      if (typeof value === 'string') await input(key, value).selectOption(value);
      else await input(key, value).fill(String(value));
    }
    await save(page);
    assert.deepEqual(writes, [edits]);
    await page.reload();
    await showAdvanced(page);
    await openGroup(page, group);
    for (const [key, value] of Object.entries(edits)) {
      assert.equal(await input(key, value).inputValue(), String(value), key);
    }
  });
}

test('undoing a change in a folded group keeps the group open', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/picture');
  const advanced = fold(page, 'Frame pacing');
  await advanced.locator(':scope > summary').click();
  const row = setting(page, 'phase_lock');
  await row.getByRole('switch').press('Space');
  await row.getByRole('button', { name: /^Undo/ }).click();
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).count(), 0);
  assert.equal(await advanced.evaluate(node => node.open), true, 'the section the user is working in must not collapse');
  await row.getByRole('switch').waitFor();
});

test('editing a dependency does not hide unsaved child settings and review keeps them reachable', async t => {
  const { page } = await fixture(t, { hardware_metrics: false });
  await page.goto(base + '/settings/pc');
  await showAdvanced(page);
  await openGroup(page, 'Hardware metrics');
  const toggle = setting(page, 'hardware_metrics').getByRole('switch');
  await toggle.press('Space');
  // Named intervals are menu choices; Custom opens the field for any other.
  await setting(page, 'hardware_metrics_interval').getByRole('combobox').selectOption({ label: 'Custom' });
  const interval = setting(page, 'hardware_metrics_interval').getByRole('spinbutton');
  await interval.fill('750');
  await toggle.press('Space');
  assert.equal(await interval.inputValue(), '750');
  assert.match(await setting(page, 'hardware_metrics_interval').innerText(), /Enable Hardware metrics/);
  await page.getByRole('button', { name: 'Review changes', exact: true }).click();
  assert.equal(await interval.inputValue(), '750');
  await setting(page, 'hardware_metrics_interval').getByRole('button', { name: /^Undo/ }).click();
  // Back to the saved value, which is a named choice again.
  assert.equal(await setting(page, 'hardware_metrics_interval').getByRole('combobox').inputValue(), '1000');
  assert.equal(await interval.count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).count(), 0);
});


test('Essentials and six tabs show every setting, fold the long groups, and keep customized counts visible', async t => {
  const { page, writes } = await fixture(t, { fec_percentage: 30, amd_quality: 'quality', custom_setting: 'keep' });
  await page.goto(base + '/settings/video');
  await page.waitForURL(base + '/settings/picture');
  const groups = page.getByRole('navigation', { name: 'Settings tabs' });
  assert.deepEqual((await groups.getByRole('link').allInnerTexts()).map(text => text.trim()), ['Essentials', 'This PC', 'Picture', 'Sound & controls', 'Games', 'Network', 'Advanced']);
  // A customized folded group opens by itself; the others stay folded.
  const amf = fold(page, 'AMD AMF');
  assert.equal(await amf.evaluate(node => node.open), true);
  assert.match(await amf.locator(':scope > summary').innerText(), /1 customized/);
  assert.equal(await fold(page, 'Frame pacing').evaluate(node => node.open), false);
  // No second fold: every other setting is on the page.
  assert.equal(await page.locator('main details.advanced').count(), 0);
  assert.equal(await setting(page, 'max_bitrate').isVisible(), true);
  assert.equal(await setting(page, 'fec_percentage').isVisible(), true);
  await search(page, 'fec_percentage');
  await setting(page, 'fec_percentage').getByRole('spinbutton').fill('25');
  await save(page);
  assert.deepEqual(writes, [{ fec_percentage: 25 }]);
  await page.goto(base + '/settings/advanced');
  await page.locator('input[readonly]').filter({ visible: true }).waitFor();
  assert.equal(await page.locator('input[readonly]').inputValue(), 'custom_setting');
  // Older addresses, from bookmarks, docs and other pages, open the tab that now holds them under its own address.
  for (const [legacy, tab, label] of [['general', 'pc', 'This PC'], ['video', 'picture', 'Picture'], ['display', 'picture', 'Picture'],
    ['hdr', 'picture', 'Picture'], ['encoders', 'picture', 'Picture'], ['frame-limiting', 'picture', 'Picture'], ['audio', 'sound', 'Sound & controls'],
    ['input', 'sound', 'Sound & controls'], ['library', 'games', 'Games'], ['commands', 'games', 'Games']]) {
    await page.goto(base + '/settings/' + legacy);
    await page.waitForURL(base + '/settings/' + tab);
    await page.getByRole('heading', { name: label, exact: true }).waitFor();
  }
  assert.deepEqual(writes, [{ fec_percentage: 25 }]);
});

test('the WebRTC server is a plain toggle that says its signalling is unencrypted and reveals its ports when on', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/network');
  await openGroup(page, 'WebRTC');
  const row = setting(page, 'webrtc_server');
  await row.waitFor();
  // No "Experimental" anywhere in the console.
  assert.match(await row.innerText(), /^WebRTC server\n/);
  assert.doesNotMatch(await row.innerText(), /Experimental/);
  assert.equal(await setting(page, 'webrtc_port').count(), 0);
  await row.getByRole('switch').click();
  await about(row).click();
  assert.match(await row.innerText(), /unencrypted ws:\/\/ on the LAN/);
  assert.match(await row.innerText(), /pairing still requires approval on the Devices page/);
  await page.keyboard.press('Escape');
  await showAdvanced(page);
  assert.equal(await setting(page, 'webrtc_port').getByRole('spinbutton').inputValue(), '8000');
  assert.equal(await setting(page, 'webrtc_media_port').getByRole('spinbutton').inputValue(), '8001');
  await setting(page, 'webrtc_port').getByRole('spinbutton').fill('80');
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).isDisabled(), true);
  await setting(page, 'webrtc_port').getByRole('spinbutton').fill('8000');
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await row.scrollIntoViewIfNeeded();
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'b3-settings-webrtc-toggle.png') });
  }
  await save(page);
  assert.deepEqual(writes, [{ webrtc_server: true }]);
});

test('number and text settings offer named presets, with Custom for any other value', async t => {
  const { page, writes } = await fixture(t, { update_check_interval: 7200 });
  await page.goto(base + '/settings/pc');
  const row = setting(page, 'update_check_interval');
  const menu = row.getByRole('combobox');
  // A stored value that is none of the presets shows as Custom, with its field.
  assert.equal(await menu.locator('option:checked').innerText(), 'Custom');
  assert.equal(await row.getByRole('spinbutton').inputValue(), '7200');
  assert.deepEqual(await menu.locator('option').allInnerTexts(), ['Hourly', 'Every 6 hours', 'Daily', 'Daily at a set time', 'Weekly', 'Custom']);
  await menu.selectOption({ label: 'Weekly' });
  assert.equal(await row.getByRole('spinbutton').count(), 0);
  await save(page);
  assert.deepEqual(writes, [{ update_check_interval: 604800 }]);
  await page.reload();
  assert.equal(await setting(page, 'update_check_interval').getByRole('combobox').locator('option:checked').innerText(), 'Weekly');
});

test('a link to a setting opens the tab that holds it, under that tab\'s address', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/general?setting=webrtc_server');
  await page.waitForURL(base + '/settings/network?setting=webrtc_server');
  await setting(page, 'webrtc_server').waitFor();
  assert.equal(await page.getByRole('link', { name: 'Network', exact: true }).getAttribute('aria-current'), 'page');
  // A section address opens that section.
  await page.goto(base + '/settings/pc#sleep-and-wake');
  await setting(page, 'sleep_after_idle_minutes').waitFor();
  await page.waitForFunction(() => {
    const section = document.getElementById('sleep-and-wake');
    const top = section.getBoundingClientRect().top;
    const margin = parseFloat(getComputedStyle(section).scrollMarginTop);
    // On a tall viewport this section reaches the end of the page before the bar.
    const atEnd = scrollY + innerHeight >= document.documentElement.scrollHeight - 1;
    return top >= document.querySelector('nav.contents').getBoundingClientRect().bottom &&
      (Math.abs(top - margin) <= 1 || (atEnd && top < innerHeight));
  });
});

test('long tabs list their sections in a bar that stays at the top and follows the page', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/picture');
  const bar = page.getByRole('navigation', { name: 'Picture sections' });
  await bar.getByRole('link').first().waitFor();
  const names = (await bar.getByRole('link').allInnerTexts()).map(text => text.trim());
  assert.deepEqual(names.slice(0, 3), ['Preset', 'Streamed display', 'Resolution and refresh rate']);
  assert.ok(names.includes('HDR') && names.includes('Frame pacing'), names.join(', '));
  assert.equal(names.at(-1), 'Integrations');
  await bar.getByRole('link', { name: 'HDR', exact: true }).click();
  await page.waitForFunction(() => {
    // Just under the bar, which wraps on a wide page.
    const top = document.getElementById('hdr').getBoundingClientRect().top;
    const bar = document.querySelector('nav.contents').getBoundingClientRect().bottom;
    return top >= bar && top < bar + 40;
  });
  // The bar marks the section at the top once the page settles.
  await page.waitForFunction(() => document.querySelector('nav.contents a[aria-current="location"]')?.textContent.trim() === 'HDR');
  assert.ok(Math.abs((await bar.boundingBox()).y) <= 1, 'the bar sticks to the top');
  // A folded section opens when its link is followed.
  assert.equal(await fold(page, 'Capture').evaluate(node => node.open), false);
  await bar.getByRole('link', { name: 'Capture', exact: true }).click();
  assert.equal(await fold(page, 'Capture').evaluate(node => node.open), true);
  // On a phone the section picker sits under the console’s own header.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => scrollTo(0, 2000));
  const header = await page.locator('.topbar').boundingBox();
  await page.waitForFunction(() => {
    const nav = document.querySelector('nav.contents').getBoundingClientRect();
    return Math.abs(nav.top - document.querySelector('.topbar').getBoundingClientRect().bottom) <= 2;
  });
  assert.ok((await bar.boundingBox()).y >= header.y + header.height - 2);
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
});

test('Advanced holds sign-in and security, each card as tall as its content', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/advanced');
  const browsers = page.locator('section.panel', { has: page.getByRole('heading', { name: 'Signed-in browsers', exact: true }) });
  const password = page.locator('section.panel', { has: page.getByRole('heading', { name: 'Change password', exact: true }) });
  await browsers.getByText('Chrome on Windows').first().waitFor();
  const [a, b] = [await browsers.boundingBox(), await password.boundingBox()];
  // One column on every page: under each other, each as wide as the page and as tall as its content.
  assert.ok(b.y >= a.y + a.height, 'under each other');
  assert.ok(Math.abs(a.width - b.width) <= 1, 'one width');
  assert.ok(Math.abs(a.height - b.height) > 1, 'neither card is stretched to the other');
  await page.getByRole('region', { name: 'Sign-in and security' }).getByRole('link', { name: /^API tokens/ }).waitFor();
  // Never a Windows password field: the console's own password only.
  assert.equal(await page.getByLabel(/Windows/).count(), 0);
});

async function settingsProof(page, name) {
  if (process.env.RUBYLIGHT_SHELL_SHOTS) {
    await page.screenshot({ path: path.join(process.env.RUBYLIGHT_SHELL_SHOTS, name + '.png'), animations: 'disabled' });
  }
}

test('topic navigation stays a single row, supports keyboard scrolling and returns to Essentials', async t => {
  const { page, writes } = await fixture(t);
  await page.emulateMedia({ reducedMotion: 'reduce', colorScheme: 'light' });
  await page.goto(base + '/settings/picture');
  const bar = page.getByRole('navigation', { name: 'Picture sections' });
  const forward = bar.getByRole('button', { name: 'Scroll sections right' });
  const back = bar.getByRole('button', { name: 'Scroll sections left' });
  await forward.waitFor();
  assert((await bar.boundingBox()).height <= 64);
  await settingsProof(page, 'shell-picture-light-1440');
  await forward.focus();
  await page.keyboard.press('Space');
  await back.waitFor();
  assert(await bar.locator('.track').evaluate(track => track.scrollLeft > 0));
  await back.focus();
  await page.keyboard.press('Space');
  await page.waitForFunction(() => document.querySelector('.contents .track').scrollLeft === 0);
  await page.setViewportSize({ width: 820, height: 900 });
  await page.getByLabel('Settings tab', { exact: true }).waitFor();
  await settingsProof(page, 'shell-picture-light-820');
  const capture = bar.getByRole('link', { name: 'Capture', exact: true });
  await capture.focus();
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => document.querySelector('#capture').open);
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.getByLabel('Settings tab', { exact: true }).selectOption({ label: 'Essentials' });
  await page.waitForURL(base + '/settings');
  await setting(page, 'sunshine_name').waitFor();
  // The search shows the setting itself, ready to edit, and leaves the address alone.
  await search(page, 'phase_lock');
  await setting(page, 'phase_lock').getByRole('switch').press('Space');
  await page.getByText('1 unsaved change', { exact: true }).waitFor();
  await setting(page, 'phase_lock').getByRole('button', { name: /^Undo/ }).press('Enter');
  assert.equal(page.url(), base + '/settings');
  // A link to one setting, as from Ctrl+K, opens its fold and puts the focus on its control.
  await page.goto(base + '/settings/picture?setting=phase_lock');
  await page.waitForFunction(() => document.activeElement.matches('[data-setting="phase_lock"] input'));
  assert.deepEqual(writes, []);
});

test('narrow Settings reviews saved values across topics without echoing private text', async t => {
  const { page, writes } = await fixture(t, { sunshine_name: 'Studio', steamgriddb_api_key: 'fixture-private-value' });
  await page.emulateMedia({ colorScheme: 'dark', reducedMotion: 'reduce' });
  await page.setViewportSize({ width: 320, height: 720 });
  await page.goto(base + '/settings/pc');
  const name = page.getByLabel('PC name', { exact: true });
  await name.waitFor();
  await settingsProof(page, 'shell-advanced-dark-320');
  await name.fill('Office');
  const topic = page.getByLabel('Settings tab', { exact: true });
  await topic.selectOption('sound');
  await setting(page, 'stream_audio').getByRole('switch').press('Space');
  await search(page, 'steamgriddb_api_key');
  await setting(page, 'steamgriddb_api_key').locator('input').fill('other-fixture-value');
  await page.getByRole('button', { name: 'Review changes', exact: true }).click();
  await page.getByRole('heading', { name: 'Review changes' }).waitFor();
  await setting(page, 'sunshine_name').getByText(/Saved Studio/).waitFor();
  await setting(page, 'stream_audio').getByText(/Saved On/).waitFor();
  const apiKey = setting(page, 'steamgriddb_api_key');
  assert.equal(await apiKey.locator('.previous').count(), 0);
  assert.doesNotMatch(await apiKey.innerText(), /fixture-private-value|other-fixture-value/);
  const bar = page.locator('.save-bar');
  assert(await bar.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().bottom <= innerHeight));
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await apiKey.getByRole('button', { name: /^Undo/ }).click();
  await page.getByRole('button', { name: 'Review changes', exact: true }).click();
  await settingsProof(page, 'shell-advanced-review-dark-320');
  await save(page);
  assert.deepEqual(writes, [{ sunshine_name: 'Office', stream_audio: false }]);
});

test('Essentials lists few settings, leads to the game and device editors and works by touch', async t => {
  const { page, writes } = await fixture(t, { sunshine_name: 'Wohnzimmer-Streamingrechner', enable_pairing: false });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto(base + '/settings');
  await setting(page, 'sunshine_name').waitFor();
  const main = page.locator('main');
  assert.match(await main.innerText(), /For every stream from this PC\. A game or a device can have its own\./);
  const own = page.locator('section.panel', { has: page.getByRole('heading', { name: 'For one game or device' }) });
  assert.equal(await own.getByRole('link', { name: /^Games/ }).getAttribute('href'), '/library');
  assert.equal(await own.getByRole('link', { name: /^Devices/ }).getAttribute('href'), '/devices');
  for (const width of [1440, 390, 360, 320]) {
    await page.setViewportSize({ width, height: 844 });
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `sideways scrolling at ${width}px`);
    const small = await main.locator('a, button, summary, select, input').evaluateAll(nodes =>
      nodes.filter(node => {
        // A switch is pressed by its label, which is the target.
        const { width, height } = (node.type === 'checkbox' && node.closest('label') || node).getBoundingClientRect();
        return width && height && (width < 43.5 || height < 43.5);
      }).map(node => node.outerHTML.slice(0, 90)));
    assert.deepEqual(small, [], 'settings, shortcuts and links must be usable by touch');
  }
  await page.goto(base + '/settings/games?setting=library_rom_profiles');
  const rom = setting(page, 'library_rom_profiles');
  await rom.getByRole('button', { name: 'Add profile' }).waitFor();
  await page.waitForFunction(() => document.querySelector('nav.contents select')?.value === 'ROM folders');
  assert.match(await rom.innerText(), /stream defaults/);
  assert.deepEqual(writes, []);
});

test('one save sends only the changed essentials, leaving manual encoder tuning untouched', async t => {
  const { page, writes } = await fixture(t, {
    enable_pairing: false, stream_preset: 'balanced', amd_quality: 'quality', controller: false,
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/settings');
  await setting(page, 'stream_preset').getByRole('combobox').selectOption('lowest_latency');
  await setting(page, 'enable_pairing').getByRole('switch').check();
  await page.getByText('2 unsaved changes', { exact: true }).waitFor();
  await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
  const last = await page.locator('main section.panel').last().boundingBox();
  const bar = await page.locator('.save-bar').boundingBox();
  const dock = await page.getByRole('navigation', { name: 'Tabs' }).boundingBox();
  assert(last.y + last.height <= bar.y, 'the last panel scrolls clear of Save');
  assert(bar.y + bar.height <= dock.y + 1 && dock.y + dock.height <= 844, 'Save sits above the tab bar');
  await save(page);
  assert.deepEqual(writes, [{ stream_preset: 'lowest_latency', enable_pairing: true }]);
});

test('an older address opens the update settings, and the review keeps their control editable', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings#updates');
  await page.waitForURL(base + '/settings/pc#updates');
  const update = setting(page, 'updates').getByRole('combobox');
  await update.waitFor();
  const first = await update.inputValue();
  const next = (await update.locator('option').evaluateAll(opts => opts.map(opt => opt.value))).find(value => value !== first);
  await update.selectOption(next);
  await page.getByRole('navigation', { name: 'Settings tabs' }).getByRole('link', { name: 'Essentials' }).click();
  await update.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: 'Review changes' }).click();
  await update.waitFor();
  assert.equal(await update.inputValue(), next);
  await update.selectOption(first);
  assert.equal(await page.getByRole('button', { name: 'Save changes' }).count(), 0);
  assert.deepEqual(writes, []);
});

test('search finds the parent of a compound field and a phone can open any section', async t => {
  const { page, writes } = await fixture(t);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/settings');
  await search(page, 'host name');
  await setting(page, 'sunshine_name').waitFor();
  await search(page, 'dd_manual_resolution');
  await setting(page, 'dd_resolution_option').getByRole('combobox').waitFor();
  await page.goto(base + '/settings/picture?setting=dd_manual_resolution');
  await page.waitForFunction(() => document.activeElement.closest('[data-setting]')?.dataset.setting === 'dd_resolution_option');
  const jump = page.getByRole('combobox', { name: 'Jump to section' });
  await jump.selectOption('Capture');
  await setting(page, 'capture').getByRole('combobox').waitFor();
  assert.equal(await fold(page, 'Capture').evaluate(node => node.open), true);
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  assert.deepEqual(writes, []);
});

test('search results keep their places while a switch in them turns another setting off', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings');
  await setting(page, 'sunshine_name').waitFor();
  await search(page, 'controller');
  await setting(page, 'gamepad').waitFor();
  const order = () => page.locator('main [data-setting]').evaluateAll(rows => rows.map(row => row.dataset.setting));
  const before = await order();
  // Both are in one category; only the first needs Controller input.
  assert(before.indexOf('gamepad') < before.indexOf('couch_menu'), before.join(', '));
  const controller = setting(page, 'controller').getByRole('switch');
  await controller.press('Space');
  await setting(page, 'gamepad').locator('.dependency').waitFor();
  assert.deepEqual(await order(), before);
  assert.equal(await controller.evaluate(node => node === document.activeElement), true);
  // A new search puts what does nothing now last.
  await search(page, 'controller input');
  await search(page, 'controller');
  await page.waitForFunction(() => {
    const keys = [...document.querySelectorAll('main [data-setting]')].map(row => row.dataset.setting);
    return keys.indexOf('gamepad') > keys.indexOf('couch_menu') && keys.includes('couch_menu');
  });
  assert.deepEqual(writes, []);
});
