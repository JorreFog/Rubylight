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
  await warmUp(browser, base, ['/', '/devices', '/help']);
});
after(async () => { await browser?.close(); await server?.close(); });

async function fixture(t, options = {}) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, ...options.page });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  let pending = options.pending || [];
  let failures = options.failures || 0;
  const metadata = {
    version: '2.2.2', host_name: 'Fixture host', pc_address: '127.0.0.1', pc_addresses: [],
    paired_devices: 1, enable_pairing: options.pairing !== false, warnings: [],
    encoder_status: { state: 'ready', h264: true },
    capture_status: { displays: [], virtual_display_configured: false },
    virtual_display: { capable: false, ready: false }, audio_enabled: false, features: {}, ...options.metadata,
  };
  page.on('pageerror', error => errors.push(error.message));
  t.after(async () => { await page.close(); assert.deepEqual(errors, []); });
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url());
    assert.equal(url.origin, base, 'the fixture must not contact a real host');
    if (!url.pathname.startsWith('/api/')) return route.continue();
    const reply = body => route.fulfill({ json: body });
    // A test's own answers come first: { json } or { status, json }.
    const own = options.api?.(request.method(), url.pathname, request);
    if (own) {
      if (request.method() !== 'GET') writes.push(url.pathname);
      return route.fulfill({ status: own.status ?? 200, json: own.json });
    }
    if (request.method() !== 'GET') {
      writes.push(url.pathname);
      if (url.pathname === '/api/clients/update' && options.keepWrites) {
        const { uuid, ...changes } = request.postDataJSON();
        const device = options.clients.find(client => client.uuid === uuid);
        for (const [key, value] of Object.entries(changes)) { if (value === null) delete device[key]; else device[key] = value; }
      }
      if (url.pathname === '/api/auth/logout' && options.logoutFailure) {
        return route.fulfill({ status: 503, json: { error: 'Host temporarily unavailable' } });
      }
      if (url.pathname === '/api/pin') pending = [];
      if (url.pathname === '/api/pairing/qr') {
        return reply({ status: true, codes: [{ address: '127.0.0.1', svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>', uri: 'moonlight://pair?fixture' }], name: 'Fixture host', expires_in_seconds: 300 });
      }
      return reply({ status: true, uuid: 'saved-app' });
    }
    if (url.pathname === '/api/auth/status') {
      if (failures-- > 0) return route.fulfill({ status: 503, body: 'Host is restarting' });
      return reply({ status: true, credentials_configured: options.credentials !== false, authenticated: options.authenticated !== false });
    }
    if (url.pathname === '/api/csrf-token') return reply({ csrf_token: 'fixture-token' });
    if (url.pathname === '/api/config') return reply({ sunshine_name: 'Fixture host' });
    if (url.pathname === '/api/metadata') return options.metadataError ? route.fulfill({ status: 503, body: 'Host unavailable' }) : reply(metadata);
    if (url.pathname === '/api/clients/pending') return reply({ requests: pending });
    if (url.pathname === '/api/clients/list') return reply({ clients: options.clients ?? [{ uuid: 'client', name: 'Test device', enabled: true, perm: 0x071f1f00 }] });
    if (url.pathname === '/api/clients/hdr-profiles') return reply({ profiles: [] });
    if (url.pathname === '/api/display-devices') return reply([]);
    if (url.pathname === '/api/apps') return reply({ apps: options.apps ?? [] });
    if (url.pathname === '/api/session/status') return reply({ activeSessions: 0, appRunning: false });
    if (url.pathname === '/api/session-guests') return reply({ guests: [], waiting: [], policy: 'ask', default_permission: 'controller',
      owner: null, owner_name: null, max_guests: 4, version: 1, keyboard_mouse: null });
    if (url.pathname === '/api/session-guests/invites') return reply({ links: [], friends: [], max_links: 8, default_seconds: 86400 });
    if (url.pathname === '/api/rtsp/sessions') return reply({ status: true, sessions: options.streams || [] });
    if (url.pathname === '/api/logs/tail') return reply({ offset: 0, text: '', reset: false });
    if (url.pathname === '/api/updates') return reply({
      releases: [], checked_at: 0, auto_update: true, update_check_interval: 0,
      install_supported: true, update_available: true, phase: 'idle', ...options.updates,
    });
    if (url.pathname === '/api/power') return reply({
      status: true,
      wake: { revision: 1, primary: null, targets: [],
        system: { sleep: 's3', modern_standby: false, hibernate: false, fast_startup: 'off', shutdown_wake: 'unknown' } },
      idle_sleep: { state: 'off', minutes: 0, reason: null, remaining_seconds: null }, last_sleep: null,
      fix: { running: false, changes: [], skipped: [], error: null, fast_startup_off_offered: false, last: null },
    });
    if (url.pathname === '/api/auth/sessions') return reply({ sessions: [] });
    if (url.pathname === '/api/tokens') return reply({ tokens: [] });
    if (url.pathname === '/api/internet-play') return reply({
      enabled: false, portMapping: false, externalIp: null, rendezvous: null, notes: [],
      mapping: { enabled: false, mapped: [], failed: [], method: null, externalIpv4: null, error: null,
        ipv6Method: null, ipv6Pinholes: 0, ipv6Error: null },
    });
    if (url.pathname === '/api/usb') return reply({ status: true, devices: [] });
    if (url.pathname === '/api/token/routes') return reply({ routes: [] });
    // Help's panels, so every page renders without a page error.
    if (url.pathname === '/api/coop/sessions') return reply({ sessions: [] });
    if (url.pathname === '/api/coop') return reply({ mode: { setting: 'nucleus', mode: 'nucleus', label: 'Co-op helper', reason: '' },
      install: { state: 'missing', path: null, chosen: '', version: null, problem: null, error: null }, available: true, reason: null, sessions: [] });
    if (url.pathname === '/api/logs/analysis') return reply({ status: true, findings: [], since: null, until: null, read_bytes: 0 });
    if (url.pathname === '/api/session/console') return reply({ status: true, recovery: { session_id: 1, console_session_id: 1, can_reattach: false, reason: '' } });
    if (url.pathname === '/api/webhooks') return reply({ status: true, events: ['app.started', 'app.stopped'], max: 8, hooks: options.hooks || [], error: null });
    return reply({ status: true, available: false, enabled: false });
  });
  return { page, writes, metadata };
}

async function nav(page, name) { await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name, exact: true }).click(); }
async function cancel(page) { await page.getByRole('dialog').getByRole('button', { name: 'Cancel', exact: true }).click(); }
/** Address, theme and Sign out are behind the PC's button at the foot of the rail. */
async function openPc(page) {
  const button = page.locator('aside').getByRole('button', { name: /Theme and sign out$/ });
  if (await button.getAttribute('aria-expanded') === 'false') await button.click();
}
async function signOut(page) {
  await openPc(page);
  await page.getByRole('button', { name: 'Sign out', exact: true }).click();
}
/** The categories beside the settings; the first is Essentials. */
const category = (page, name) => page.getByRole('navigation', { name: 'Settings tabs' }).getByRole('link', { name });
async function unloadProtected(page) {
  assert.equal(await page.evaluate(() => !window.dispatchEvent(new Event('beforeunload', { cancelable: true }))), true);
}

test('settings drafts survive category changes and canceled navigation', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/logs');
  await nav(page, 'Settings');
  await category(page, 'This PC').click();
  await page.waitForURL(base + '/settings/pc');
  await page.getByRole('heading', { name: 'Updates', level: 3 }).waitFor();
  await page.getByLabel('PC name', { exact: true }).fill('Unsaved name');
  await category(page, 'Network').click();
  await nav(page, 'Games');
  await cancel(page);
  assert.equal(new URL(page.url()).pathname, '/settings/network');
  await unloadProtected(page);
  await page.goBack();
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Unsaved name');
  // Essentials shares the edits, so Back to it asks nothing.
  await page.goBack();
  await page.waitForURL(base + '/settings');
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Unsaved name');
  await page.goBack();
  await cancel(page);
  await page.waitForURL(base + '/settings');
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Unsaved name');
  await page.goBack();
  // An earlier native close can arrive after the next Back has reopened this element.
  const prompt = page.getByRole('dialog');
  await prompt.dispatchEvent('close');
  assert.equal(await prompt.isVisible(), true, 'the previous close event leaves the next prompt open');
  await prompt.getByRole('button', { name: 'Leave', exact: true }).click();
  await page.getByRole('heading', { name: 'Logs', exact: true, level: 1 }).waitFor();
  await page.goForward();
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Fixture host');
});

test('hardware metrics stay off until enabled and save the interval and selection', async t => {
  const { page } = await fixture(t, { api: (method, path) => method === 'GET' && path === '/api/config'
    ? { json: { hardware_metrics: false } } : null });
  const consoleErrors = [];
  page.on('console', message => { if (['error', 'warning'].includes(message.type())) consoleErrors.push(message.text()); });
  await page.goto(base + '/settings/pc');
  assert.equal(await page.title(), 'Settings · Rubylight');
  const enabled = page.getByRole('switch', { name: /^Hardware metrics/ });
  const hardware = page.locator('summary', { hasText: 'Hardware metrics' });
  await hardware.waitFor();
  if (!await enabled.isVisible()) await hardware.click();
  await enabled.waitFor();
  assert.equal(await enabled.isChecked(), false);
  assert.equal(await page.getByLabel('Metrics update interval', { exact: true }).count(), 0);
  await page.locator('[data-setting=hardware_metrics] label').click();
  // Named intervals are menu choices; Custom opens a field for any other.
  const menu = page.getByLabel('Metrics update interval', { exact: true });
  assert.equal(await menu.inputValue(), '1000');
  await menu.selectOption({ label: 'Custom' });
  const interval = page.getByLabel('Metrics update interval, custom value', { exact: true });
  assert.equal(await interval.inputValue(), '1000');
  await interval.fill('499');
  assert.equal(await interval.getAttribute('aria-invalid'), 'true');
  await page.getByText('Enter a number from 500 to 10000.', { exact: true }).waitFor();
  await interval.fill('750');
  const selection = page.getByRole('group', { name: 'Metrics filter', exact: true });
  await selection.getByRole('button', { name: 'Add', exact: true }).click();
  await page.getByLabel('Metrics filter, item 1', { exact: true }).fill('cpu_usage_percent');
  assert.equal(await page.locator('vite-error-overlay').count(), 0);
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await enabled.scrollIntoViewIfNeeded();
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'hardware-metrics-desktop.png') });
    await page.setViewportSize({ width: 390, height: 844 });
    await selection.scrollIntoViewIfNeeded();
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'hardware-metrics-mobile.png') });
  }
  const saved = page.waitForRequest(request => new URL(request.url()).pathname === '/api/config' && request.method() !== 'GET');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  const body = (await saved).postDataJSON();
  assert.equal(body.hardware_metrics, true);
  assert.equal(body.hardware_metrics_interval, 750);
  assert.deepEqual(body.hardware_metrics_selection, ['cpu_usage_percent']);
  assert.deepEqual(consoleErrors, []);
});

test('pairing a device leaves the app draft open and explains PIN verification', async t => {
  const { page, writes } = await fixture(t, { pending: [{ uniqueid: 'new-device', name: 'New device', age_seconds: 0 }] });
  await page.goto(base + '/logs');
  await nav(page, 'Games');
  await page.getByRole('link', { name: 'Add manually', exact: true }).first().click();
  await page.getByLabel('Name', { exact: true }).fill('Unsaved app');
  await page.getByLabel('PIN for New device').fill('1234');
  await page.locator('.banner').getByRole('button', { name: 'Pair', exact: true }).click();
  await page.getByText(/If it rejects the PIN, start pairing again/).waitFor();
  assert(writes.includes('/api/pin'));
  assert.equal(new URL(page.url()).pathname, '/library/new');
  assert.equal(await page.getByLabel('Name', { exact: true }).inputValue(), 'Unsaved app');
  await unloadProtected(page);
  await page.goBack();
  await cancel(page);
  await page.waitForURL(base + '/library/new');
  assert.equal(await page.getByLabel('Name', { exact: true }).inputValue(), 'Unsaved app');
  await nav(page, 'Devices');
  await cancel(page);
  assert.equal(new URL(page.url()).pathname, '/library/new');
});

test('device drafts block links, tab closure and browser Back', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/logs');
  await nav(page, 'Devices');
  await page.getByRole('button', { name: 'Settings Test device', exact: true }).click();
  await page.getByLabel('Name', { exact: true }).fill('Unsaved device');
  await nav(page, 'Games');
  await cancel(page);
  await unloadProtected(page);
  await page.goBack();
  await cancel(page);
  await page.waitForURL(base + '/devices');
  assert.equal(await page.getByLabel('Name', { exact: true }).inputValue(), 'Unsaved device');
});

test('disabled pairing offers to turn it on right there instead of claiming no request is waiting', async t => {
  const { page } = await fixture(t, { pairing: false });
  await page.goto(base + '/devices');
  assert.equal(await page.getByText('Waiting for a request', { exact: true }).count(), 0);
  await page.getByRole('button', { name: 'Allow pairing', exact: true }).waitFor();
});

test('an unavailable host retries automatically and recovers with a usable navigation shell', async t => {
  const { page } = await fixture(t, { failures: 2 });
  await page.goto(base + '/settings/general');
  await page.getByRole('heading', { name: 'Cannot connect to Rubylight' }).waitFor();
  await page.getByRole('button', { name: 'Retry now' }).click();
  await page.getByRole('navigation', { name: 'Main' }).waitFor();
  // The older address opens the tab under its own.
  await page.waitForURL(base + '/settings/pc');
  await page.getByLabel('Couch menu language').waitFor();
  await page.getByText('This console is in English only.', { exact: false }).waitFor();
});

test('Install now needs confirmation and disabled update checks disable automatic installation', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/pc#updates');
  await page.locator('summary', { hasText: 'Schedule and release notes' }).click();
  await page.getByText('Off — automatic update checks are disabled', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Install now', exact: true }).click();
  await page.getByText(/so save your game first/).waitFor();
  await cancel(page);
  assert(!writes.includes('/api/updates/install_now'));
  await page.getByRole('button', { name: 'Install now', exact: true }).click();
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'console-install-confirmation.png') });
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'console-install-confirmation-mobile.png') });
  }
  const installed = page.waitForResponse(response => response.url().endsWith('/api/updates/install_now'));
  await page.getByRole('dialog').getByRole('button', { name: 'Install now', exact: true }).click();
  await installed;
  assert.equal(writes.filter(value => value === '/api/updates/install_now').length, 1);
});

test('the next update check says when it runs, and that a stream holds it back', async t => {
  const now = Math.floor(Date.now() / 1000);
  const shot = async (page, name) => {
    if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) await page.locator('section', { hasText: 'Next check' }).first().screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, name) });
  };
  const scheduled = { checked_at: now - 600, update_check_interval: 86400, next_check_at: now + 85800, deferred: false };
  const normal = await fixture(t, { updates: scheduled });
  await normal.page.goto(base + '/settings/pc#updates');
  await normal.page.locator('summary', { hasText: 'Schedule and release notes' }).click();
  await normal.page.getByText('Next check', { exact: true }).waitFor();
  assert.equal(await normal.page.getByText('After the stream').count(), 0);
  assert.equal(await normal.page.getByText('Shortly').count(), 0);
  await shot(normal.page, 'updates-panel-scheduled.png');
  const held = await fixture(t, { updates: { ...scheduled, checked_at: now - 90000, next_check_at: now - 3600, deferred: true } });
  await held.page.goto(base + '/settings/pc#updates');
  await held.page.locator('summary', { hasText: 'Schedule and release notes' }).click();
  await held.page.getByText('After the stream', { exact: true }).waitFor();
  assert.equal(await held.page.getByText('Shortly').count(), 0);
  await shot(held.page, 'updates-panel-deferred.png');
  const overdue = await fixture(t, { updates: { ...scheduled, checked_at: now - 90000, next_check_at: now - 3600 } });
  await overdue.page.goto(base + '/settings/pc#updates');
  await overdue.page.locator('summary', { hasText: 'Schedule and release notes' }).click();
  await overdue.page.getByText('Shortly', { exact: true }).waitFor();
});

test('signing out respects unsaved settings and only logs out after confirmation', async t => {
  const { page, writes } = await fixture(t);
  await page.goto(base + '/settings/pc');
  await page.getByLabel('PC name', { exact: true }).fill('Keep this draft');
  await signOut(page);
  await cancel(page);
  assert(!writes.includes('/api/auth/logout'));
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Keep this draft');
  await signOut(page);
  await page.getByRole('dialog').getByRole('button', { name: 'Leave', exact: true }).click();
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert.equal(writes.filter(value => value === '/api/auth/logout').length, 1);
});

test('a slow first-run check never mounts Home while opening account setup', async t => {
  const unexpected = [];
  const { page } = await fixture(t, {
    api: (method, endpoint) => {
      if (endpoint === '/api/csrf-token') return;
      unexpected.push(method + ' ' + endpoint);
      return { status: 401, json: { error: 'Set up an account first' } };
    },
  });
  let release;
  const response = new Promise(resolve => { release = resolve; });
  await page.route('**/api/auth/status', async route => {
    await response;
    await route.fulfill({ json: { credentials_configured: false, authenticated: false } });
  });
  await page.goto(base + '/');
  await page.getByText('Loading Rubylight…').waitFor();
  // Give an already-cached Home chunk time to load ahead of the auth decision.
  await page.waitForTimeout(500);
  release();
  await page.locator('#new-username').waitFor();
  assert.equal(new URL(page.url()).pathname, '/setup');
  assert.deepEqual(unexpected, []);
});

test('signing out never mounts the previous Devices page inside the sign-in screen', async t => {
  const unexpected = [];
  let signedOut = false;
  const { page } = await fixture(t, {
    api: (method, endpoint) => {
      if (endpoint === '/api/auth/logout') {
        signedOut = true;
        return { json: { status: true } };
      }
      if (signedOut && !['/api/auth/status', '/api/csrf-token'].includes(endpoint)) {
        unexpected.push(method + ' ' + endpoint);
        return { status: 401, json: { error: 'Signed out' } };
      }
    },
  });
  await page.goto(base + '/devices');
  await page.getByRole('heading', { name: 'Devices', exact: true }).waitFor();
  await page.waitForLoadState('networkidle');
  await signOut(page);
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert(signedOut);
  assert.deepEqual(unexpected, []);
});

test('a late pairing poll cannot refresh the session after Sign out', async t => {
  const { page, writes } = await fixture(t);
  let release, started;
  const pending = new Promise(resolve => { started = resolve; });
  const untilSignOut = new Promise(resolve => { release = resolve; });
  await page.route('**/api/clients/pending', async route => {
    started();
    await untilSignOut;
    await route.fulfill({ status: 401, json: { error: 'Signed out' } });
  }, { times: 1 });
  await page.goto(base + '/devices');
  await pending;
  await signOut(page);
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  const late = page.waitForResponse(r => r.url().endsWith('/api/clients/pending') && r.status() === 401);
  release();
  await late;
  await page.waitForLoadState('networkidle');
  assert(writes.includes('/api/auth/logout'));
  assert(!writes.includes('/api/auth/refresh'));
});

test('a failed sign out retains the draft and allows a retry', async t => {
  const { page } = await fixture(t, { logoutFailure: true });
  await page.goto(base + '/settings/pc');
  await page.getByLabel('PC name', { exact: true }).fill('Still editing');
  await signOut(page);
  await page.getByRole('dialog').getByRole('button', { name: 'Leave', exact: true }).click();
  await page.getByText(/Signing out failed: Host temporarily unavailable/).waitFor();
  assert.equal(await page.getByLabel('PC name', { exact: true }).inputValue(), 'Still editing');
  assert.equal(await page.getByRole('button', { name: 'Sign out', exact: true }).isEnabled(), true);
});

test('small-screen navigation scrolls, supports Escape, and moves focus to the destination', async t => {
  const { page } = await fixture(t);
  await page.setViewportSize({ width: 640, height: 360 });
  await page.goto(base + '/logs');
  const menu = page.getByRole('button', { name: 'Menu', exact: true });
  await menu.click();
  const signOut = page.getByRole('button', { name: 'Sign out', exact: true });
  await signOut.scrollIntoViewIfNeeded();
  const bounds = await signOut.boundingBox();
  assert(bounds && bounds.y >= 0 && bounds.y + bounds.height <= 360);
  await page.keyboard.press('Escape');
  assert.equal(await menu.getAttribute('aria-expanded'), 'false');
  assert.equal(await menu.evaluate(element => element === document.activeElement), true);
  await menu.click();
  await nav(page, 'Settings');
  await page.getByLabel('PC name', { exact: true }).waitFor();
  assert.equal(await menu.getAttribute('aria-expanded'), 'false');
  assert.equal(await page.locator('main').evaluate(element => element === document.activeElement), true);
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
});

test('keyboard users can skip navigation and malformed URLs keep the console usable', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/logs');
  await page.getByRole('heading', { name: 'Logs', exact: true }).waitFor();
  await page.keyboard.press('Tab');
  assert.equal(await page.getByRole('link', { name: 'Skip to content', exact: true }).evaluate(element => element === document.activeElement), true);
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('main').evaluate(element => element === document.activeElement), true);
  // Vite rejects malformed escapes before serving the app; exercise client routing directly.
  await page.evaluate(() => {
    history.pushState({ rubylightIndex: 1 }, '', '/settings/%broken');
    dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
  });
  await page.getByRole('heading', { name: 'Page not found', exact: true }).waitFor();
  await nav(page, 'Settings');
  await page.getByLabel('PC name', { exact: true }).waitFor();
});

test('the sidebar groups tools, names each theme choice and copies the host address', async t => {
  const { page } = await fixture(t);
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin: base });
  await page.goto(base + '/');
  const sidebar = page.locator('aside');
  const main = page.getByRole('navigation', { name: 'Main' });
  // allInnerTexts does not wait: let the shell render its links first.
  await main.getByRole('link', { name: 'Help', exact: true }).waitFor();
  assert.deepEqual((await main.locator(':scope > .nav-group').getByRole('link').allInnerTexts()).map(text => text.trim()),
    ['Home', 'Games', 'Workstations', 'Devices', 'Settings', 'Help']);
  // A desktop window keeps the whole sidebar in view with Advanced open: the links are
  // a calm 44-48 px apart and the PC's button is never pushed off. What it opens stays on screen too.
  await page.setViewportSize({ width: 1440, height: 900 });
  await main.locator('summary', { hasText: 'Advanced' }).click();
  await main.getByRole('link', { name: 'Webhooks', exact: true }).waitFor();
  const pitch = await main.getByRole('link').evaluateAll(links => links.slice(1, 5).map((link, i) =>
    link.getBoundingClientRect().top - links[i].getBoundingClientRect().top));
  assert(pitch.every(value => value >= 44 && value <= 48), `nav pitch ${pitch}`);
  for (const height of [900, 600]) {
    await page.setViewportSize({ width: 1440, height });
    await openPc(page);
    assert(await sidebar.locator('.pc-menu').evaluate(menu => menu.getBoundingClientRect().top >= 0));
    const signOut = await sidebar.getByRole('button', { name: 'Sign out', exact: true }).boundingBox();
    assert(signOut && signOut.y + signOut.height <= height, `Sign out ends at ${signOut?.y + signOut?.height}px in a ${height}px window`);
  }
  await page.setViewportSize({ width: 1280, height: 720 });
  await openPc(page);
  await sidebar.getByText('Version 2.2.2', { exact: true }).waitFor();
  const dark = page.getByRole('group', { name: 'Theme', exact: true }).getByRole('button', { name: 'Dark theme', exact: true });
  assert.equal(await dark.getAttribute('title'), 'Theme: Dark');
  assert.equal(await dark.getAttribute('aria-pressed'), 'false');
  await dark.click();
  assert.equal(await dark.getAttribute('aria-pressed'), 'true');
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await sidebar.getByRole('button', { name: 'Copy address', exact: true }).click();
  await page.getByText('Copied the address.', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), '127.0.0.1');
  // The sidebar's background runs to the bottom of a long page.
  const heights = await page.evaluate(() => [document.querySelector('aside').getBoundingClientRect().height, document.documentElement.scrollHeight]);
  assert(heights[0] >= heights[1] - 1, `sidebar ${heights[0]}px on a ${heights[1]}px page`);
  // A short page still has the page colour down to the bottom of the window.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('button', { name: 'Menu', exact: true }).click();
  await nav(page, 'Settings');
  await page.getByLabel('PC name', { exact: true }).waitFor();
  await page.goto(base + '/tokens');
  await page.getByRole('heading', { name: 'API tokens', exact: true }).waitFor();
  const colours = await page.evaluate(() => [getComputedStyle(document.documentElement).backgroundColor, getComputedStyle(document.body).backgroundColor]);
  assert.notEqual(colours[0], 'rgba(0, 0, 0, 0)');
  assert.equal(colours[0], colours[1]);
});

test('notice links stay in the sentence, disclosures share one chevron, header actions sit on the title line', async t => {
  const { page } = await fixture(t, { apps: [{ uuid: 'portal', name: 'Portal 2' }, { uuid: 'hades', name: 'Hades II' }] });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/devices?pair=qr');
  const summary = page.locator('summary', { hasText: 'Other ways to pair' });
  await summary.waitFor();
  assert.deepEqual(await summary.evaluate(element => [getComputedStyle(element).listStyleType, getComputedStyle(element, '::after').content]), ['none', '""']);
  // The shared .notice is a paragraph: a link inside its text stays one line of the
  // sentence, not a column of syllables ("Set/tin/gs" at 390 px).
  const height = await page.evaluate(() => {
    const notice = document.createElement('p');
    notice.className = 'notice';
    notice.innerHTML = 'Pairing is off. Turn on Allow pairing in <a href="/settings">Settings</a> to pair a new device. Devices already paired keep working.';
    document.querySelector('main').append(notice);
    const link = notice.querySelector('a').getBoundingClientRect().height;
    const line = parseFloat(getComputedStyle(notice).lineHeight);
    const display = getComputedStyle(notice).display;
    notice.remove();
    return { link, line, display };
  });
  assert.equal(height.display, 'block');
  assert(height.link < height.line * 1.5, `link ${height.link}px on ${height.line}px lines`);
  // Shared page header actions are centred on the h1, with the subtitle below.
  const editor = async () => {
    await page.goto(base + '/library/portal');
    await page.getByRole('button', { name: 'Move later' }).waitFor();
  };
  for (const [width, route] of [[1440, '/troubleshoot'], [1440, '/library']]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto(base + route);
    const header = page.locator('.page-header');
    const [title, actions] = await Promise.all([header.locator('h1').boundingBox(), header.locator('.actions').boundingBox()]);
    assert(Math.abs(title.y + title.height / 2 - (actions.y + actions.height / 2)) <= 2, `${route} at ${width}px`);
  }
  // A phone puts them under the subtitle, or under the title when there is none.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/troubleshoot');
  await page.locator('.page-header .actions').waitFor();
  const [subtitle, actions] = await Promise.all([page.locator('.page-header .subtitle').boundingBox(), page.locator('.page-header .actions').boundingBox()]);
  assert(actions.y >= subtitle.y + subtitle.height);
  await editor();
  const [title, editorActions] = await Promise.all([page.locator('main header h1').boundingBox(), page.locator('main header .actions').boundingBox()]);
  assert(editorActions.y >= title.y + title.height, 'actions under the title on a phone');
  // Home has none: launchers add their games by themselves.
  await page.goto(base + '/');
  await page.getByRole('heading', { name: 'Home', level: 1 }).waitFor();
  assert.equal(await page.locator('.page-header .actions').count(), 0);
});

for (const [playnite, expected] of [
  [{ status: 503, json: { error: 'Playnite did not answer' } }, /Syncing Playnite failed: .*Playnite did not answer/],
  [{ json: { status: true, changed: true, game_count: 43 } }, /Your library is up to date with your launchers\./],
]) {
  test(`Sync now keeps the Playnite result: ${playnite.status ? 'a failure is shown' : 'a Playnite-only addition counts'}`, async t => {
    const { page } = await fixture(t, {
      apps: [{ uuid: 'desktop', name: 'Desktop' }],
      api: (method, path) => {
        if (path === '/api/playnite/status') return { json: { status: true, enabled: true, active: true, available: true, installed: true,
          installed_version: '1.4.0', packaged_version: '1.4.0', update_available: false, auto_sync: true, game_count: 42, synced_seconds_ago: 30 } };
        if (path === '/api/library/discovery') return { json: { status: true, sources: [{ source: 'steam', name: 'Steam', state: 'available', errors: [] }], games: [] } };
        if (method !== 'POST') return null;
        if (path === '/api/playnite/force_sync') return playnite;
        if (path === '/api/library/sync') return { json: { status: true, added: 0, removed: 0, playnite: true } };
        if (path === '/api/steam/force_sync') return { json: { status: true, changed: false, game_count: 4, importable_game_count: 0 } };
        return null;
      },
    });
    await page.goto(base + '/library');
    await page.getByText('Playnite', { exact: true }).first().waitFor();
    await page.getByRole('button', { name: 'Sync now' }).click();
    await page.getByText(expected).waitFor();
    if (playnite.status) await page.getByText('Nothing new: your library already has every game.').waitFor();
  });
}

test('canceling a confirm a device menu opened keeps the menu and gives focus back to its item', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/devices');
  const manage = page.locator('details.more', { has: page.locator('summary', { hasText: 'Manage' }) });
  await manage.locator('summary').click();
  const item = manage.getByRole('button', { name: 'Unpair all' });
  await item.click();
  await cancel(page);
  await page.getByRole('dialog').waitFor({ state: 'hidden' });
  assert.equal(await manage.evaluate(node => node.open), true, 'the menu stays open under its dialog');
  assert.equal(await item.evaluate(node => node === document.activeElement), true, 'focus is back on Unpair all');
  // A click outside closes it; focus still inside goes to the summary, not the page.
  await page.evaluate(() => document.querySelector('h1').click());
  assert.equal(await manage.evaluate(node => node.open), false);
  assert.equal(await manage.locator('summary').evaluate(node => node === document.activeElement), true);
  // Confirming an item closes the menu, and focus lands on its summary.
  await manage.locator('summary').click();
  await item.click();
  await page.getByRole('dialog').getByRole('button', { name: 'Unpair all', exact: true }).click();
  await page.getByRole('dialog').waitFor({ state: 'hidden' });
  await page.waitForFunction(() => document.activeElement?.tagName === 'SUMMARY');
  assert.equal(await manage.evaluate(node => node.open), false);
  assert.equal(await manage.locator('summary').evaluate(node => node === document.activeElement), true);
});

test('a hidden Launch button takes no clicks, and a touch screen always shows it', async t => {
  const apps = [{ uuid: 'mirage', name: 'Assassin’s Creed Mirage' }];
  const { page } = await fixture(t, { apps });
  await page.goto(base + '/library');
  const launch = page.getByRole('button', { name: 'Launch Assassin’s Creed Mirage on PC' });
  await launch.waitFor({ state: 'attached' });
  await page.mouse.move(0, 0);
  const look = () => launch.evaluate(node => [getComputedStyle(node).opacity, getComputedStyle(node).pointerEvents]);
  assert.deepEqual(await look(), ['0', 'none']);
  await page.locator('.card', { hasText: 'Assassin’s Creed Mirage' }).first().hover();
  await page.waitForTimeout(250);
  assert.deepEqual((await look())[1], 'auto');
  // A touch laptop has a mouse too, but Launch stays visible and tappable.
  const { page: touch } = await fixture(t, { apps, page: { hasTouch: true } });
  await touch.goto(base + '/library');
  const tap = touch.getByRole('button', { name: 'Launch Assassin’s Creed Mirage on PC' });
  await tap.waitFor();
  assert.equal(await touch.evaluate(() => matchMedia('(any-pointer: coarse)').matches), true);
  assert.deepEqual(await tap.evaluate(node => [getComputedStyle(node).opacity, getComputedStyle(node).pointerEvents]), ['1', 'auto']);
});

test('on a phone a long game title in the editor keeps whole words above its actions', async t => {
  const apps = [{ uuid: 'mirage', name: 'Assassin’s Creed Mirage' }, { uuid: 'witcher', name: 'The Witcher 3: Wild Hunt' }, { uuid: 'desktop', name: 'Desktop' }];
  const { page } = await fixture(t, { apps });
  await page.setViewportSize({ width: 390, height: 844 });
  for (const app of apps.slice(0, 2)) {
    await page.goto(base + '/library/' + app.uuid);
    const title = page.getByRole('heading', { name: app.name, level: 1 });
    await title.waitFor();
    await page.getByRole('button', { name: 'Move later' }).waitFor();
    const fit = await title.evaluate(node => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const lines = new Set([...range.getClientRects()].map(rect => Math.round(rect.top))).size;
      const words = node.textContent.split(' ').length;
      return { width: node.getBoundingClientRect().width, lines, words };
    });
    assert.ok(fit.width > 300, `${app.name}: title ${fit.width}px wide`);
    assert.ok(fit.lines < fit.words, `${app.name}: ${fit.lines} lines for ${fit.words} words`);
    const [box, actions] = await Promise.all([title.boundingBox(), page.locator('main header .actions').boundingBox()]);
    assert.ok(actions.y >= box.y + box.height, `${app.name}: actions under the title`);
  }
});

test('the first panel sits the same distance below the page header on every page', async t => {
  const { page } = await fixture(t);
  const gap = async (path, ready) => {
    await page.goto(base + path);
    await page.getByRole('heading', { name: ready, level: 1 }).waitFor();
    await page.waitForLoadState('networkidle');
    return page.locator('.page-header').first().evaluate(header => {
      let next = header.nextElementSibling;
      while (next && next.getBoundingClientRect().height === 0) next = next.nextElementSibling;
      return Math.round(next.getBoundingClientRect().top - header.getBoundingClientRect().bottom);
    });
  };
  const devices = await gap('/devices', 'Devices');
  // Help had an empty anchor that added a second grid gap above its first panel.
  assert.equal(await gap('/help', 'Help'), devices);
  assert.equal(await gap('/troubleshoot', 'Troubleshoot'), devices);
});

test('on a phone, webhook rows line up with the note under them and the header name stays whole', async t => {
  const { page } = await fixture(t, { hooks: [{ url: 'https://home.example/hooks/rubylight', events: ['app.started'], last: null }] });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + '/webhooks');
  const row = page.locator('li', { hasText: 'home.example' });
  await row.waitFor();
  const inset = node => node.getBoundingClientRect().left + parseFloat(getComputedStyle(node).paddingLeft);
  const note = await page.locator('p', { hasText: 'X-Rubylight-Signature' }).evaluate(inset);
  const content = await row.evaluate(inset);
  assert.ok(Math.abs(content - note) < 1, `row content at ${content}, note at ${note}`);
  const name = await page.locator('code', { hasText: 'X-Rubylight-Signature' }).evaluate(node =>
    [node.getClientRects().length, getComputedStyle(node).whiteSpace]);
  assert.deepEqual(name, [1, 'nowrap']);
});

test('normal PIN pairing stays primary while Artemis alternatives expand', async t => {
  const { page } = await fixture(t, { pending: [{ uniqueid: 'new-device', name: 'New device', age_seconds: 0 }] });
  await page.goto(base + '/devices');
  const pin = page.getByLabel('PIN shown on New device', { exact: true });
  await pin.waitFor();
  assert.equal(await page.getByLabel('Passphrase', { exact: true }).isVisible(), false);
  const other = page.locator('summary', { hasText: 'Other ways to pair' });
  await other.focus();
  await page.keyboard.press('Enter');
  await page.getByLabel('Passphrase', { exact: true }).waitFor();
  assert.equal(await pin.isVisible(), true);
  await other.press('Enter');
  assert.equal(await page.getByLabel('Passphrase', { exact: true }).isVisible(), false);
});

test('an empty library offers installed imports and manual additions', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/library');
  await page.getByRole('link', { name: 'Add games', exact: true }).first().waitFor();
  assert(await page.getByRole('link', { name: 'Add manually', exact: true }).count() >= 1);
  assert.equal(await page.getByRole('link', { name: 'Add games', exact: true }).first().getAttribute('href'), '/library/import');
});

test('a squeezed Browse button keeps its label on one line', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/library/new');
  const browse = page.getByRole('button', { name: 'Browse', exact: true }).first();
  await browse.waitFor();
  const box = await browse.boundingBox();
  assert(box.height >= 44 && box.height < 60, `Browse wrapped onto ${box.height}px`);
});

test('a device already waiting for a PIN shows as soon as the console loads', async t => {
  const { page } = await fixture(t, { pending: [{ uniqueid: 'waiting', name: 'Waiting phone', age_seconds: 5 }] });
  await page.goto(base + '/logs');
  await page.getByRole('navigation', { name: 'Main' }).waitFor();
  // The shell polls every 3 s; the request must not wait for that.
  await page.getByLabel('PIN for Waiting phone', { exact: true }).waitFor({ timeout: 2000 });
});

test('choosing a settings tab from the keyboard keeps focus on that tab', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings/pc');
  const network = page.getByRole('link', { name: /^Network/ });
  await network.focus();
  await page.keyboard.press('Enter');
  await page.waitForURL(base + '/settings/network');
  await page.waitForTimeout(100);
  assert.equal(await network.evaluate(element => element === document.activeElement), true);
});

test('Workstations follows host availability without offering to start sessions', async t => {
  const status = { enabled: false, checks: [], background_mode: 'workstation', access: { revision: 1, profile: 'balanced', devices: [] } };
  const { page } = await fixture(t, { api: (_, path) => path === '/api/workstations' ? { json: status } : null });
  await page.goto(base + '/workstations');
  const warning = page.getByRole('heading', { name: 'Set up Workstation Mode', exact: true });
  await warning.waitFor();
  await page.locator('summary', { hasText: 'Background games' }).click();
  await page.getByText(/choose Co-op helper and save/).waitFor();
  const helper = page.getByRole('link', { name: 'Background game mode' });
  assert.match(await helper.getAttribute('href'), /setting=background_mode$/);
  assert.equal(await page.getByRole('main').getByRole('link', { name: 'Pair a device' }).getAttribute('href'), '/devices?pair=qr');
  assert.equal(await page.getByRole('button', { name: /^Start/ }).count(), 0);
  status.enabled = true;
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await warning.waitFor({ state: 'detached' });
  // Turning it on makes no background game play yet.
  await page.getByText(/choose Co-op helper and save/).waitFor();
  assert.equal(await page.getByRole('button', { name: /^Start/ }).count(), 0);
});

const workstationGrant = {
  view: false, control: false, wan: false, terminal: false, clipboard_read: false, clipboard_write: false,
  files_read: false, files_write: false, playback: false, microphone: false, webcam: false, printer: false,
  usb: false, tablet: false, security_key: false, notifications: false, require_approval: false,
};

const gameHost = {
  metadata: { capture_status: { displays: [{ display_name: 'Monitor' }], virtual_display_configured: false } },
  apps: [{ name: 'Desktop', uuid: 'desktop' }],
};

test('Home checks game access once when idle and recovers after the device permission changes', async t => {
  let reads = 0, unavailable = true;
  const device = { uuid: 'viewer', name: 'Tablet', perm: 0x03000000, enabled: true, connected: true };
  const { page, writes } = await fixture(t, { ...gameHost, api: (_, path) => {
    if (path !== '/api/clients/list') return null;
    reads++;
    return unavailable ? { status: 503, json: { error: 'Unavailable' } } : { json: { clients: [device] } };
  } });
  await page.clock.install();
  await page.goto(base + '/');
  const hero = page.getByRole('region', { name: 'PC status' });
  await hero.getByRole('heading', { name: 'Can’t check game access' }).waitFor();
  unavailable = false;
  await hero.getByRole('button', { name: 'Retry' }).click();
  await hero.getByRole('heading', { name: 'Check game access' }).waitFor();
  assert.equal(await hero.getByRole('heading', { name: 'Ready to play' }).count(), 0);
  assert.equal(await hero.getByRole('link', { name: 'Review devices' }).getAttribute('href'), '/devices?view=paired');
  await hero.getByRole('link', { name: 'Active sessions 0' }).waitFor();
  await hero.getByRole('link', { name: 'Connected devices 1' }).waitFor();
  const before = reads;
  await page.clock.runFor(10_000);
  assert.equal(reads, before, 'a stream poll must not start another device read');
  device.enabled = false;
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await hero.getByRole('heading', { name: 'Your devices are switched off' }).waitFor();
  device.enabled = true;
  device.perm = 0x071f1f00;
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await hero.getByRole('heading', { name: 'Ready to play' }).waitFor();
  await hero.getByRole('button', { name: 'Connection help' }).press('Enter');
  await hero.getByRole('heading', { name: 'Connect from your device' }).waitFor();
  assert.equal(await hero.getByRole('link', { name: 'Get help' }).getAttribute('href'), '/help');
  assert.deepEqual(writes, []);
});

test('Home keeps ordinary streaming separate from Work setup and protects edits on the return trip', async t => {
  const grant = { ...workstationGrant };
  const device = { id: 'a'.repeat(64), name: 'Work tablet', enabled: true, grant };
  const status = { enabled: false, background_mode: 'workstation', checks: [
    { id: 'windows', title: 'Windows edition', detail: 'Windows 11 Pro', state: 'pass' },
    { id: 'audio', title: 'Audio isolation', detail: 'Dedicated output not verified.', state: 'blocked' },
  ], access: { revision: 3, profile: 'balanced', devices: [device], activity: [] } };
  let reads = 0, firstRead = 0;
  const requests = [];
  const { page, writes } = await fixture(t, { ...gameHost, page: { viewport: { width: 390, height: 844 }, reducedMotion: 'reduce' },
    api: (method, path, request) => {
      if (path !== '/api/workstations') return null;
      if (method === 'GET') { if (!reads++) firstRead = Date.now(); return { json: status }; }
      const payload = request.postDataJSON();
      requests.push(payload);
      if (payload.op === 'grant') device.grant = payload.grant;
      if (payload.op === 'revoke_all') device.grant = grant;
      status.access.revision++;
      return { json: status.access };
    },
  });
  await page.goto(base + '/');
  const main = page.getByRole('main');
  await main.getByRole('heading', { name: 'Ready to play' }).waitFor();
  assert.equal(reads, 0, 'Windows discovery belongs to Workstations');
  const work = main.getByRole('link', { name: /Workstations.*Check availability/ });
  await work.press('Enter');
  await main.getByRole('heading', { name: 'Set up Workstation Mode' }).waitFor();
  await main.getByRole('heading', { name: 'Device access' }).waitFor();
  const button = await main.getByRole('button', { name: 'Set up', exact: true }).boundingBox();
  assert(button && button.y + button.height < 844, 'setup begins in the first phone viewport');
  const edit = main.getByRole('button', { name: 'Edit access for Work tablet' });
  const checks = main.locator('summary', { hasText: 'PC checks' });
  await main.getByText('Dedicated output not verified.').filter({ visible: true }).waitFor();
  const detail = main.getByText('Windows 11 Pro');
  assert.equal(await detail.isVisible(), false);
  await checks.press('Space');
  await detail.waitFor();
  await checks.press('Enter');
  await edit.press('Enter');
  const toggle = name => main.getByRole('switch', { name });
  const control = toggle(/^Control workstation/);
  const allow = toggle(/^Require approval/);
  assert(await control.isDisabled());
  assert.equal(await toggle(/^Integrated terminal/).count(), 0);
  await toggle(/^View workstation/).press('Space');
  assert.equal(await allow.isChecked(), false);
  const save = main.getByRole('button', { name: 'Save access' });
  await save.click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Connect without local approval').waitFor();
  await cancel(page);
  assert.deepEqual(writes, []);
  await allow.press('Space');
  const home = page.getByRole('navigation', { name: 'Tabs' }).getByRole('link', { name: 'Home', exact: true });
  await home.click();
  await dialog.getByText('Discard unsaved workstation changes?').waitFor();
  await cancel(page);
  assert(await allow.isChecked());
  await save.click();
  await main.getByText('Approval required', { exact: true }).waitFor();
  assert.deepEqual(requests[0], { op: 'grant', expected_revision: 3, id: device.id,
    grant: { ...grant, view: true, require_approval: true } });
  await control.press('Space');
  await main.locator('summary', { hasText: 'Shell access' }).press('Space');
  await toggle(/^Integrated terminal/).press('Space');
  await save.click();
  await dialog.getByText('Integrated terminal').waitFor();
  assert.equal(requests.length, 1, 'sensitive rights require an explicit confirmation');
  await dialog.getByRole('button', { name: 'Confirm and save' }).click();
  await main.getByText('Additional permissions include Integrated terminal.').waitFor();
  assert.deepEqual(requests[1], { op: 'grant', expected_revision: 4, id: device.id,
    grant: { ...grant, view: true, require_approval: true, control: true, terminal: true } });
  await main.getByRole('button', { name: 'Revoke all access' }).click();
  await dialog.getByRole('button', { name: 'Revoke all access' }).click();
  await main.getByText('No access', { exact: true }).waitFor();
  assert.deepEqual(requests[2], { op: 'revoke_all', expected_revision: 5 });
  await home.click();
  await main.getByRole('heading', { name: 'Ready to play' }).waitFor();
  // The page asks again every 3 s at most; no save adds a request of its own.
  assert(reads <= 1 + Math.floor((Date.now() - firstRead) / 3000), `${reads} reads`);
  assert.deepEqual(writes, Array(3).fill('/api/workstations'));
});

test('Workstations locks a conflicting profile save and recovers only from a new host reply', async t => {
  let stale = false, writes = 0;
  const status = { enabled: false, checks: [], access: { revision: 2, profile: 'balanced', devices: [] } };
  const { page } = await fixture(t, { api: (method, path) => {
    if (path !== '/api/workstations') return null;
    if (method === 'GET') return stale ? { status: 503, json: { error: 'Unavailable' } } : { json: status };
    writes++;
    return { status: 409, json: { error: 'Access changed.' } };
  } });
  await page.goto(base + '/workstations');
  const main = page.getByRole('main');
  await main.locator('summary', { hasText: 'Resource preference' }).press('Enter');
  await main.getByRole('radio', { name: /^Protect local gaming/ }).check();
  const save = main.getByRole('button', { name: 'Save preference' });
  await save.click();
  const refresh = main.getByRole('button', { name: 'Refresh latest settings' });
  await refresh.waitFor();
  assert(await save.isDisabled());
  stale = true;
  await refresh.click();
  await main.getByText('Work status is out of date').waitFor();
  assert(await save.isDisabled());
  stale = false;
  status.access.profile = 'workstation_priority';
  status.access.revision++;
  await refresh.click();
  await main.getByRole('heading', { name: 'Set up Workstation Mode', exact: true }).waitFor();
  assert(await main.getByRole('radio', { name: /^Workstation priority/ }).isChecked());
  assert.equal(writes, 1);
});

test('Home reviews a display change before applying it and rechecks the resulting host state', async t => {
  const patches = [];
  const { page, metadata } = await fixture(t, { apps: gameHost.apps,
    metadata: { virtual_display: { ready: true, capable: true } },
    api: (method, path, request) => {
      if (method !== 'PATCH' || path !== '/api/config') return null;
      patches.push(request.postDataJSON());
      metadata.capture_status.virtual_display_configured = true;
      return { json: { status: true } };
    },
  });
  await page.goto(base + '/');
  const hero = page.getByRole('region', { name: 'PC status' });
  const fix = hero.getByRole('button', { name: 'Use a virtual display' });
  await fix.click();
  await page.getByRole('dialog').getByText(/changes the saved display setting/).waitFor();
  await cancel(page);
  assert.deepEqual(patches, []);
  await fix.click();
  await page.getByRole('dialog').getByRole('button', { name: 'Use a virtual display' }).click();
  await hero.getByRole('heading', { name: 'Ready to play' }).waitFor();
  assert.deepEqual(patches, [{ virtual_display_mode: 'per_client' }]);
});

test('Home retries a failed display verification without repeating the write', async t => {
  let saved = false;
  const { page, metadata, writes } = await fixture(t, { apps: gameHost.apps,
    metadata: { virtual_display: { ready: true, capable: true } },
    api: (method, path) => {
      if (method === 'PATCH' && path === '/api/config') {
        saved = true;
        metadata.capture_status.virtual_display_configured = true;
        return { json: { status: true } };
      }
      if (saved && path === '/api/metadata') return { status: 503, json: { error: 'Unavailable' } };
      return null;
    },
  });
  await page.goto(base + '/');
  const hero = page.getByRole('region', { name: 'PC status' });
  await hero.getByRole('button', { name: 'Use a virtual display' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Use a virtual display' }).click();
  await hero.getByRole('heading', { name: 'Can’t reach this PC' }).waitFor();
  assert.equal(await hero.getByRole('button', { name: 'Use a virtual display' }).count(), 0);
  saved = false;
  await hero.getByRole('button', { name: 'Retry' }).click();
  await hero.getByRole('heading', { name: 'Ready to play' }).waitFor();
  assert.deepEqual(writes, ['/api/config']);
});

test('Home shows optional wake setup alongside playable games and confirms adapter changes', async t => {
  const changes = ['Test adapter can wake this PC'];
  const power = {
    wake: { primary: 'adapter', targets: [{ mac: 'adapter', state: 'needs_setup' }], system: {} },
    idle_sleep: { state: 'off' }, fix: { running: false, changes, last: null },
  };
  const writes = [];
  const { page } = await fixture(t, { ...gameHost, api: (method, path, request) => {
    if (path === '/api/power') return { json: power };
    if (method === 'POST' && path === '/api/power/wake/fix') {
      writes.push(request.postDataJSON());
      power.wake.targets[0].state = 'ready';
      return { json: { status: true, changes: [], skipped: [] } };
    }
    return null;
  } });
  await page.goto(base + '/');
  const main = page.getByRole('main');
  await main.getByRole('heading', { name: 'Ready to play' }).waitFor();
  await main.getByRole('heading', { name: 'Needs attention' }).waitFor();
  await main.getByText(/Open Nightjar or Moonlight on your device/).waitFor();
  const checks = main.getByRole('region', { name: 'Streaming checks' });
  const wake = checks.getByRole('button', { name: /^Turn on/ });
  await wake.click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText(/network adapter will restart.*Test adapter can wake/).waitFor();
  await page.keyboard.press('Escape');
  assert.deepEqual(writes, []);
  await wake.press('Enter');
  await dialog.getByRole('button', { name: /^Turn on/ }).click();
  await checks.waitFor({ state: 'detached' });
  assert.deepEqual(writes, [{ changes, fast_startup_off: false }]);
});

test('Home cancels a stale review if the PC recovers before the user confirms', async t => {
  const { page, metadata, writes } = await fixture(t, {
    apps: gameHost.apps, metadata: { virtual_display: { ready: true, capable: true } },
  });
  await page.goto(base + '/');
  await page.getByRole('button', { name: 'Use a virtual display' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.waitFor();
  metadata.capture_status.displays = [{ display_name: 'Restored monitor' }];
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await page.locator('main h2', { hasText: 'Ready to play' }).waitFor();
  await dialog.getByRole('button', { name: 'Use a virtual display' }).click();
  await page.getByText(/PC checks changed/).waitFor();
  assert.deepEqual(writes, []);
});

test('Workstations keeps disabled pairings read-only and the device route reachable on a narrow phone', async t => {
  const longName = 'Wohnzimmerbildschirmeinstellungen・リビングゲーム配信サーバー'.repeat(3);
  const status = { enabled: false, checks: [
    { id: 'windows', title: 'Windows edition', detail: 'Windows 11 Pro', state: 'pass' },
    { id: 'encoder', title: longName, detail: longName, state: 'blocked' }
  ],
    access: { revision: 1, profile: 'balanced', devices: [
      { id: 'a'.repeat(64), name: longName, enabled: false, grant: workstationGrant },
    ] } };
  const { page, writes } = await fixture(t, { page: { viewport: { width: 360, height: 800 }, reducedMotion: 'reduce' },
    api: (_, path) => path === '/api/workstations' ? { json: status } : null,
  });
  await page.goto(base + '/workstations');
  const main = page.getByRole('main');
  await main.getByText(/All paired devices are switched off/).waitFor();
  assert.equal(await main.getByRole('button', { name: /^Edit access/ }).count(), 0);
  assert.equal(await main.getByRole('button', { name: /^Revoke/ }).count(), 0);
  await main.locator('summary', { hasText: 'PC checks' }).press('Enter');
  await page.addStyleTag({ content: ':root { --text-sm: 20px; --text: 24px; --text-md: 28px; --text-lg: 32px; }' });
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await main.getByRole('link', { name: 'Open Devices' }).press('Enter');
  await page.waitForURL(base + '/devices?view=paired');
  await main.getByRole('button', { name: 'Settings Test device' }).waitFor();
  assert.equal(await main.getByRole('heading', { name: 'Scan with Nightjar' }).count(), 0);
  assert.deepEqual(writes, []);
  await main.getByRole('button', { name: 'Pair a device' }).press('Enter');
  await main.getByRole('heading', { name: 'Scan with Nightjar' }).waitFor();
});

test('the stream card shows present to sent across the metrics, also on a phone', async t => {
  const spread = (mean_ms, p99_ms) => ({ mean_ms, p95_ms: p99_ms, p99_ms });
  const stream = {
    uuid: 'stream', device_name: 'Living room', role: 'stream', state: 'RUNNING', width: 2560, height: 1440,
    fps: 120, video_format: 1, hdr: true, vrr: true, chroma: 'packed_444', bit_depth: 10,
    encoder: 'amf', capture_backend: 'wgc', encoder_bitrate_kbps: 50_000,
    pyrowave_minimum_kbps: null, pyrowave_recommended_kbps: null, audio_channels: 2, frames_sent: 1200,
    bytes_sent: 0, idr_requests: 1, uptime_seconds: 10, warnings: [],
    performance: {
      fps: 120, bitrate_mbps: 30, encode_mean_ms: 3, encode_p95_ms: 3.3, encode_p99_ms: 3.5,
      host_processing_mean_ms: 3.29, host_processing_p95_ms: 3.6, host_processing_p99_ms: 3.99,
      host_processing_max_ms: 4.4, frame_age_mean_ms: 0.7, frame_age_p95_ms: 1.2, present_to_send_mean_ms: 4.3,
      send_interval_p99_ms: 9, sample_frames: 240,
      history: [29, 30].map(bitrate_mbps => ({ bitrate_mbps, fps: 120, host_processing_mean_ms: 3.29 })),
      stages: { frames: 600, window_seconds: 5, present_to_sent: spread(4.26, 7.46), moonlight_host: spread(3.29, 3.99) },
    },
    stutter: {
      windows: 4, pictures: 600, late_pictures: 12, lost_ms: 124.6, dominant: 'encode',
      stages: [
        { id: 'encode', lost_ms: 76.8, percent: 62 },
        { id: 'send', lost_ms: 37.4, percent: 30 },
        { id: 'capture', lost_ms: 10.4, percent: 8 },
      ],
      not_measured: ['game', 'network', 'decode', 'present'],
    },
  };
  // A single stream uses the stage's own drawer. A second device adds per-stream cards.
  const streams = [stream];
  const { page } = await fixture(t, { streams, api: (_, path) => {
    if (path === '/api/session/status') return { json: { activeSessions: streams.length, appRunning: true, appName: 'Skybound' } };
    if (path === '/api/session/suspend') return { json: { status: true, state: 'resuming', app_title: 'Skybound', suspended_count: 1 } };
    return null;
  } });
  await page.goto(base + '/');
  const showDetails = page.getByRole('button', { name: 'Stream details', exact: true });
  const chart = page.getByRole('img', { name: /Bitrate over the last/ });
  await page.getByRole('button', { name: 'Resume game' }).waitFor();
  await showDetails.waitFor();
  await page.getByRole('group', { name: 'Session actions' }).getByRole('button', { name: 'Quit game' }).waitFor();
  assert.equal(await chart.count(), 0);
  await showDetails.click();
  await chart.waitFor();
  const details = page.getByRole('region', { name: 'Stream details' });
  assert.match(await details.innerText(), /Present to sent\s+4\.3 ms\s+99% below 7\.5 ms/);
  assert.equal(await showDetails.getAttribute('aria-expanded'), 'true');
  assert.equal(await showDetails.getAttribute('aria-controls'), await details.getAttribute('id'));
  await page.setViewportSize({ width: 360, height: 800 });
  // What the picture is made of is one line of the open details.
  const format = details.locator('.format');
  assert.match(await format.innerText(), /Packed 4:4:4 10-bit/);
  assert(await format.evaluate(line => line.scrollWidth <= line.clientWidth && line.getBoundingClientRect().right <= innerWidth));
  await page.setViewportSize({ width: 1440, height: 900 });
  streams.unshift({ ...stream, uuid: 'second', device_name: 'Tablet', state: 'STOPPING', chroma: '420', bit_depth: 8, hdr: false });
  await page.reload();
  const card = page.getByRole('article', { name: 'Stream to Living room' });
  await card.getByText('Packed 4:4:4 10-bit', { exact: true }).waitFor();
  await page.getByRole('article', { name: 'Stream to Tablet' }).getByText('4:2:0 8-bit', { exact: true }).waitFor();
  // The header follows the running stream even while another device is disconnecting.
  assert.equal(await chart.count(), 0);
  await showDetails.click();
  await card.getByRole('img', { name: /Bitrate over the last/ }).waitFor();
  assert.equal(await chart.count(), 1);
  assert(await card.locator('summary', { hasText: 'Stream details & performance' }).evaluate(node =>
    node === document.activeElement && node.parentElement.open));
  const label = card.getByText('Present to sent', { exact: true });
  await label.waitFor();
  const row = label.locator('xpath=..');
  assert.match(await row.innerText(), /4\.3 ms[\s\S]*Windows' present to the last packet sent[\s\S]*99% below 7\.5 ms/);
  // The end-to-end figure gets the whole width of the metrics, not a fifth column.
  const grid = await card.locator('dl.metrics').boundingBox();
  const cell = await row.boundingBox();
  const single = await card.locator('dl.metrics').getByText('Frame rate', { exact: true }).locator('xpath=..').boundingBox();
  // Within the metrics' 1px border.
  assert(cell.width >= grid.width - 3 && cell.width > single.width * 3, `row ${cell.width}px, metrics ${grid.width}px`);
  const lost = card.getByText('Where pictures lost time', { exact: true });
  await lost.waitFor();
  assert.match(await lost.locator('xpath=..').innerText(), /62% in encoding[\s\S]*12 of 600 new pictures[\s\S]*125 ms, 62% of it in encoding/);
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await card.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'stream-card-desktop.png') });
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await row.scrollIntoViewIfNeeded();
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  const narrow = await row.boundingBox();
  assert(narrow.width <= 390);
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await card.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'stream-card-mobile.png') });
  }
  // The old connection may still be stopping when the same device resumes.
  streams[0] = { ...stream, state: 'STOPPING' };
  streams.push({ ...stream, role: 'input_only' });
  await page.reload();
  await showDetails.click();
  await card.nth(1).getByRole('img', { name: /Bitrate over the last/ }).waitFor();
  assert.equal(await chart.count(), 1);
  await page.getByRole('link', { name: 'Active sessions 2' }).waitFor();
  await page.getByRole('link', { name: 'Connected devices 1' }).waitFor();
  streams.pop();
  streams.shift();
  stream.performance.stages.frames = 0;
  await page.reload();
  await showDetails.click();
  assert.match(await details.innerText(), /Present to sent\s+–\s+No new pictures/);
});


test('Home keeps loading, readiness, host errors and the library order distinct', async t => {
  const monitor = { virtual_display_configured: false, displays: [{ active: true, display_name: 'Monitor', width: 1920, height: 1080 }] };
  const options = { metadata: { paired_devices: 0, encoder_status: { state: 'checking' }, capture_status: monitor },
    apps: ['Fourth', 'First', 'Second', 'Third', 'Fifth'].map((name, index) => ({ name, uuid: String(index) })) };
  const { page, metadata } = await fixture(t, options);
  await page.clock.install();
  await page.goto(base + '/');
  // Pairing needs no encoder: an unpaired PC leads with its two ways while the check runs.
  const hero = page.getByRole('region', { name: 'PC status' });
  await hero.getByRole('heading', { name: 'Let’s connect your device', exact: true }).waitFor();
  await hero.getByRole('heading', { name: 'Scan with Nightjar', exact: true }).waitFor();
  await hero.getByRole('heading', { name: 'Enter a PIN', exact: true }).waitFor();
  assert.equal(await page.getByRole('heading', { name: 'Ready to play', exact: true }).count(), 0);
  const games = page.locator('main a[href^="/library/"] strong');
  await games.first().waitFor();
  assert.deepEqual(await games.allTextContents(), ['Fourth', 'First', 'Second', 'Third', 'Fifth']);
  metadata.paired_devices = 1;
  await page.clock.runFor(30_100);
  await page.getByRole('heading', { name: 'Checking this PC…', exact: true }).waitFor();
  assert.equal(await page.getByRole('heading', { name: 'Scan with Nightjar', exact: true }).count(), 0);
  metadata.encoder_status = { state: 'ready', h264: true };
  await page.clock.runFor(30_100);
  await page.getByRole('heading', { name: 'Ready to play', exact: true }).waitFor();
  // A ready PC stops polling metadata. Returning to the tab checks it again.
  options.metadataError = true;
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await page.getByRole('heading', { name: 'Can’t reach this PC', exact: true }).waitFor();
  assert.equal(await page.getByRole('heading', { name: 'Ready to play', exact: true }).count(), 0);
  options.metadataError = false;
  metadata.encoder_status = { state: 'failed', h264: false };
  await page.getByRole('button', { name: 'Retry', exact: true }).click();
  await page.getByRole('heading', { name: 'No video encoder', exact: true }).waitFor();
  // The hero names the one problem and leads to its settings; no second list repeats it.
  assert.equal(await hero.getByRole('link', { name: 'Encoder settings', exact: true }).getAttribute('href'), '/settings/picture?setting=encoder');
  assert.equal(await page.getByRole('heading', { name: 'Needs attention', exact: true }).count(), 0);
  const details = hero.getByRole('button', { name: 'PC details', exact: true });
  assert.equal(await details.getAttribute('aria-expanded'), 'false');
  await details.click();
  await page.getByRole('heading', { name: 'This PC', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Needs attention', exact: true }).waitFor();
  await hero.getByRole('button', { name: 'Hide PC details', exact: true }).waitFor();
});

test('Home offers one PIN entry for a pending request, with the permission controls when pairing the first device', async t => {
  for (const paired_devices of [0, 1]) {
    const { page } = await fixture(t, { pending: [{ uniqueid: 'waiting', name: 'Tablet', age_seconds: 5 }],
      metadata: { paired_devices, capture_status: { virtual_display_configured: true, displays: [] } } });
    await page.goto(base + '/');
    await page.getByLabel(paired_devices ? 'PIN for Tablet' : 'PIN shown on Tablet', { exact: true }).waitFor();
    assert.equal(await page.getByPlaceholder('PIN', { exact: true }).count(), 1);
    if (!paired_devices) await page.getByText('The first device gets Everything. Work access requires separate permission in Workstations.').waitFor();
  }
});

test('a device that pairs while Home shows the code becomes its card, and Home is ready to play', async t => {
  const clients = [];
  const { page, metadata } = await fixture(t, { clients, apps: gameHost.apps,
    metadata: { paired_devices: 0, capture_status: { virtual_display_configured: false, displays: [{ active: true, display_name: 'Monitor' }] } } });
  await page.clock.install();
  await page.goto(base + '/');
  const hero = page.getByRole('region', { name: 'PC status' });
  await hero.getByRole('heading', { name: 'Let’s connect your device', exact: true }).waitFor();
  // The first device gets everything, so there is nothing to choose yet.
  await hero.getByText('The first device gets Everything. Work access requires separate permission in Workstations.').waitFor();
  assert.equal(await page.getByRole('group', { name: 'This device can' }).count(), 0);
  clients.push({ uuid: 'pixel', name: 'Pixel 9', enabled: true, perm: 0x071f1f00 });
  metadata.paired_devices = 1;
  await page.clock.runFor(5_100);
  await hero.getByRole('heading', { name: 'Pixel 9', exact: true }).waitFor();
  await hero.getByRole('heading', { name: 'Ready to play', exact: true }).waitFor();
  assert.equal(await hero.getByRole('heading', { name: 'Enter a PIN', exact: true }).count(), 0);
  assert.equal(await hero.getByRole('heading', { name: 'Scan with Nightjar', exact: true }).count(), 0);
  assert.equal(await page.getByRole('group', { name: 'This device can' }).count(), 0, 'the choice waits while the card shows');
  await hero.getByRole('button', { name: 'Pair another device', exact: true }).click();
  await hero.getByRole('heading', { name: 'Pair another device', exact: true }).waitFor();
  await hero.getByRole('heading', { name: 'Scan with Nightjar', exact: true }).waitFor();
  await hero.locator('summary', { hasText: 'Pairing access' }).press('Enter');
  await page.getByRole('group', { name: 'This device can' }).waitFor();
  clients.push({ uuid: 'tablet', name: 'Tablet', enabled: true, perm: 0x03000000 });
  metadata.paired_devices = 2;
  await page.clock.runFor(5_100);
  await hero.getByRole('heading', { name: 'Device paired', exact: true }).waitFor();
  assert.equal(await hero.getByText('Ready to play', { exact: true }).count(), 0, 'watch-only does not imply launch access');
});

const pairingPhone = { viewport: { width: 390, height: 844 }, reducedMotion: 'reduce', hasTouch: true };
const focused = locator => locator.evaluate(element => document.activeElement === element);

test('a closed pairing panel keeps Watch only, but never Everything', async t => {
  const clients = [{ uuid: 'first', name: 'TV', enabled: true, connected: false, perm: 0x071f1f00 }];
  const { page } = await fixture(t, { clients });
  await page.goto(base + '/devices');
  const access = page.locator('summary', { hasText: 'Pairing access' });
  for (const [chosen, reopened] of [['Everything', 'Play games'], ['Watch only', 'Watch only']]) {
    await page.getByRole('button', { name: 'Pair a device', exact: true }).click();
    await access.click();
    await page.getByRole('radio', { name: new RegExp('^' + chosen) }).check();
    await access.getByText(chosen, { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Close pairing', exact: true }).click();
    await access.waitFor({ state: 'detached' });
    await page.getByRole('button', { name: 'Pair a device', exact: true }).click();
    await access.getByText(reopened, { exact: true }).waitFor();
    await access.click();
    assert(await page.getByRole('radio', { name: new RegExp('^' + reopened) }).isChecked(), `${chosen} opens as ${reopened}`);
    await page.getByRole('button', { name: 'Close pairing', exact: true }).click();
  }
});

test('game access recovery opens the paired list directly, and a real request can still arrive', async t => {
  const clients = [{ uuid: 'first', name: 'TV', enabled: true, connected: false, perm: 0x03000000 }];
  const pending = [];
  const { page, writes } = await fixture(t, { ...gameHost, clients, pending });
  await page.clock.install();
  await page.goto(base + '/');
  const main = page.getByRole('main');
  await main.getByRole('link', { name: 'Review devices' }).click();
  await page.waitForURL(base + '/devices?view=paired');
  await main.getByRole('button', { name: 'Settings TV' }).click();
  await main.getByLabel('Name', { exact: true }).fill('Edited TV');
  assert.equal(await main.getByRole('list', { name: 'Pairing steps' }).count(), 0);
  assert.deepEqual(writes, [], 'no automatic pairing code while reviewing access');
  pending.push({ uniqueid: 'phone', name: 'Phone', age_seconds: 0 });
  await page.clock.runFor(3_200);
  await main.getByLabel('PIN shown on Phone').waitFor();
  assert.equal(await main.getByLabel('Name', { exact: true }).inputValue(), 'Edited TV');
});

test('the Devices PIN link guides a late request, rejection, retry and actual confirmation on a phone', async t => {
  const request = { uniqueid: 'desk', name: 'Desk phone', address: '127.0.0.1', age_seconds: 0 };
  const clients = [{ uuid: 'first', name: 'First device', enabled: true, connected: false, perm: 0x071f1f00 }];
  const submissions = [];
  let pending = [], reject = false;
  const { page, writes } = await fixture(t, { page: pairingPhone, clients, api: (method, path, call) => {
    if (path === '/api/clients/pending') return { json: { requests: pending } };
    if (method !== 'POST' || path !== '/api/pin') return null;
    submissions.push(call.postDataJSON());
    if (reject) return { status: 400, json: { error: 'Request declined' } };
    // This confirms delivery only. The client can still reject the PIN.
    pending = [];
    return { json: { status: true } };
  } });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  const main = page.getByRole('main');
  await main.getByText('Waiting for a request').waitFor();
  await main.getByText(/In Nightjar, scan the QR code or choose this PC to get a PIN/).waitFor();
  assert(await focused(main.getByRole('heading', { name: 'Enter a PIN' })));
  assert.equal(await main.getByPlaceholder('PIN', { exact: true }).count(), 0, 'there is no field before a request');
  pending = [request];
  await page.clock.runFor(3_200);
  const pin = main.getByLabel('PIN shown on Desk phone', { exact: true });
  await pin.waitFor();
  assert(await focused(pin));
  assert.equal(await pin.evaluate(node => node.getBoundingClientRect().bottom <= innerHeight), true);
  const access = main.locator('summary', { hasText: 'Pairing access' });
  await access.press('Enter');
  await main.getByRole('radio', { name: /^Watch only/ }).check();
  await access.press('Enter');
  await access.getByText('Watch only').waitFor();
  await pin.fill('12 34');
  await pin.press('Enter');
  await main.getByText('Waiting for confirmation').waitFor();
  await page.clock.runFor(9_000);
  await main.getByText(/rejected the PIN, start pairing on that device again/).waitFor();
  assert.equal(await main.getByText('Desk phone is paired.', { exact: true }).count(), 0);
  assert.deepEqual(submissions, [{ uniqueid: 'desk', name: 'Desk phone', pin: '1234', access: 'view' }]);
  assert.deepEqual(writes, ['/api/pin'], 'reading status must not request a QR code or write new settings');
  pending = [request];
  await main.getByRole('button', { name: 'Check again' }).tap();
  await pin.waitFor();
  assert.equal(await pin.inputValue(), '');
  reject = true;
  await pin.fill('2345');
  await main.getByRole('button', { name: 'Pair device', exact: true }).tap();
  await main.getByText(/Check the PIN on your device and try again/).waitFor();
  assert.equal(await pin.inputValue(), '');
  assert.equal(await pin.getAttribute('aria-invalid'), 'true');
  assert(await focused(pin));
  reject = false;
  await pin.fill('3456');
  await pin.press('Enter');
  await main.getByText('Waiting for confirmation').waitFor();
  clients.push({ uuid: 'confirmed', name: 'Desk phone', enabled: true, connected: false, perm: 0x03000000 });
  await main.getByRole('button', { name: 'Check again' }).tap();
  await main.getByText('Desk phone is paired.', { exact: true }).waitFor();
  await main.getByText('This device can’t start games. To let it, open its access below and choose Play games.').waitFor();
  assert.deepEqual(submissions.map(body => body.access), ['view', 'view', 'view']);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  clients.pop();
  await page.clock.runFor(5_100);
  await main.getByText('Waiting for a request').waitFor();
  assert.equal(await main.getByText('Desk phone is paired.', { exact: true }).count(), 0);
});

test('a failed request check can recover without showing a stale PIN or turning QR pairing on', async t => {
  let unavailable = true;
  const { page, writes } = await fixture(t, {
    page: { ...pairingPhone, viewport: { width: 320, height: 800 } },
    metadata: { qr_pairing: false },
    api: (_, path) => {
      if (path !== '/api/clients/pending') return null;
      return unavailable ? { status: 503, json: { error: 'Unavailable' } }
        : { json: { requests: [{ uniqueid: 'device', name: 'Living room TV', age_seconds: 1 }] } };
    },
  });
  await page.goto(base + '/devices?pair=pin');
  await page.getByText('Couldn’t check for pairing requests').waitFor();
  assert.equal(await page.getByPlaceholder('PIN', { exact: true }).count(), 0);
  unavailable = false;
  await page.getByRole('button', { name: 'Check again' }).tap();
  const pin = page.getByLabel('PIN shown on Living room TV');
  await pin.waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await pin.fill('1234');
  assert.equal(await pin.evaluate(node => node.scrollWidth <= node.clientWidth), true);
  assert.deepEqual(writes, []);
});

test('a late PIN request never takes focus away from an access choice', async t => {
  let pending = [];
  const { page } = await fixture(t, { page: pairingPhone, api: (_, path) => path === '/api/clients/pending'
    ? { json: { requests: pending } } : null });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  const main = page.getByRole('main');
  await main.getByText('Waiting for a request').waitFor();
  await main.locator('summary', { hasText: 'Pairing access' }).press('Enter');
  const play = main.getByRole('radio', { name: /^Play games/ });
  await play.focus();
  pending = [{ uniqueid: 'one', name: 'First', age_seconds: 0 }];
  await page.clock.runFor(3_100);
  await main.getByLabel('PIN shown on First').waitFor();
  assert(await focused(play));
  pending = [{ uniqueid: 'two', name: 'Second', age_seconds: 0 }];
  await page.clock.runFor(3_100);
  await main.getByLabel('PIN shown on Second').waitFor();
  assert(await focused(play));
});

test('the approval banner opens all PIN requests in Devices without changing browser permissions', async t => {
  const pending = [
    { uniqueid: 'tv', name: 'Web TV', age_seconds: 2, webrtc: true },
    { uniqueid: 'phone', name: 'Phone', age_seconds: 1 },
  ];
  const submissions = [];
  const { page } = await fixture(t, { page: pairingPhone, pending, api: (method, path, call) => {
    if (method !== 'POST' || path !== '/api/pin') return null;
    submissions.push(call.postDataJSON());
    pending.shift();
    return { json: { status: true } };
  } });
  await page.goto(base + '/help');
  const review = page.getByRole('link', { name: 'View all in Devices' });
  assert.equal(await review.getAttribute('href'), '/devices?pair=pin');
  await review.press('Enter');
  await page.waitForURL(base + '/devices?pair=pin');
  const first = page.getByLabel('PIN shown on Web TV');
  const other = page.getByLabel('PIN shown on Phone');
  await first.waitFor();
  assert(await focused(first));
  await page.getByText('Browser requests use their own default permissions.').waitFor();
  await other.fill('12');
  await first.fill('1234');
  await first.press('Enter');
  await first.waitFor({ state: 'detached' });
  assert.equal(await other.inputValue(), '12');
  assert.deepEqual(submissions, [{ pin: '1234', uniqueid: 'tv', name: 'Web TV' }]);
});

const phoneRequest = {
  uniqueid: 'phone', request_id: '98beb5bf-54af-4a56-a933-423f9952f531',
  name: 'Desk phone', age_seconds: 6, address: '192.0.2.12',
};
const tvRequest = {
  uniqueid: 'tv', request_id: '8b5dc669-06d3-4306-bf09-d2bfb5ec0ad0',
  name: 'Den TV', age_seconds: 3, address: '192.0.2.17', webrtc: true,
};

test('Decline consumes one PIN wait, leaves the next draft intact and never sends the typed PIN', async t => {
  const pending = [phoneRequest, tvRequest];
  const { page, writes } = await fixture(t, {
    pending, page: { ...pairingPhone, viewport: { width: 360, height: 800 }, colorScheme: 'dark' },
  });
  let release;
  const held = new Promise(resolve => { release = resolve; });
  const declines = [];
  await page.route('**/api/clients/pending/deny', async route => {
    const request = route.request();
    declines.push([request.method(), request.postDataJSON()]);
    await held;
    pending.shift();
    await route.fulfill({ json: { status: true } });
  });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  const first = page.getByLabel('PIN shown on Desk phone');
  const other = page.getByLabel('PIN shown on Den TV');
  const decline = page.getByRole('button', { name: 'Decline request from Desk phone' });
  await other.fill('56');
  await first.fill('1234');
  await page.clock.runFor(3_200);
  assert.equal(await first.inputValue(), '1234');
  assert(await focused(first));
  await page.keyboard.press('Tab');
  await page.keyboard.press('Tab');
  assert(await focused(decline));
  await consoleProof(page, 'pair-decline-keyboard');
  await page.keyboard.press('Enter');
  await page.locator('button[aria-busy="true"]').filter({ hasText: 'Decline' }).waitFor();
  assert(await decline.isDisabled());
  assert(await first.evaluate(el => el.readOnly && el.form.querySelector('[type=submit]').disabled));
  await first.evaluate(el => el.form.requestSubmit());
  await decline.dispatchEvent('click');
  release();
  await first.waitFor({ state: 'detached' });
  await page.getByText('Declined the request from Desk phone. Paired devices keep their access.').waitFor();
  assert.deepEqual(declines, [['POST', { uniqueid: phoneRequest.uniqueid, request_id: phoneRequest.request_id }]]);
  assert.deepEqual(writes, []);
  assert.equal(await other.inputValue(), '56');
  assert(await focused(page.getByRole('form', { name: 'Pairing request for Den TV' })));
  await page.keyboard.press('Tab');
  assert(await focused(other));
  await other.fill('5678');
  const sent = page.waitForRequest(request => request.url().endsWith('/api/pin'));
  await other.press('Enter');
  assert.deepEqual((await sent).postDataJSON(), { pin: '5678', name: tvRequest.name, uniqueid: 'tv', request_id: tvRequest.request_id });
  await page.getByText('Waiting for confirmation').waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
});

test('all four PIN digits fit as the two actions wrap into one row', async t => {
  const { page } = await fixture(t, { pending: [phoneRequest], page: { reducedMotion: 'reduce' } });
  await page.goto(base + '/devices?pair=pin');
  const pin = page.getByLabel('PIN shown on Desk phone');
  await pin.fill('1234');
  for (const width of [320, 360, 390, 820, 1040, 1060, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    // The shell changes between its rail and its tab bar just after the window does.
    await page.locator(width <= 860 ? '.shell.compact' : '.shell:not(.compact)').waitFor();
    assert(await pin.evaluate(node => node.scrollWidth <= node.clientWidth &&
      [...node.form.querySelectorAll('button')].every(button => button.offsetHeight >= 44 && button.scrollWidth <= button.clientWidth) &&
      document.documentElement.scrollWidth <= innerWidth), `PIN controls at ${width}px`);
  }
});

test('a failed Decline can be retried without losing the PIN, then a new request starts clean', async t => {
  let pending = [phoneRequest];
  let attempts = 0;
  const { page, writes } = await fixture(t, { page: pairingPhone, api: (method, path) => {
    if (path === '/api/clients/pending') return { json: { requests: pending } };
    if (method !== 'POST' || path !== '/api/clients/pending/deny') return null;
    if (++attempts === 1) return { status: 503, json: { error: 'Host temporarily unavailable.' } };
    pending = [];
    return { json: { status: true } };
  } });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  const input = page.getByLabel('PIN shown on Desk phone');
  const decline = page.getByRole('button', { name: /^Decline/ });
  await input.fill('1234');
  await decline.tap();
  await page.getByRole('alert').filter({ hasText: 'Couldn’t decline' }).waitFor();
  assert(await focused(decline));
  assert.equal(await input.inputValue(), '1234');
  assert.equal(await input.getAttribute('aria-invalid'), null);
  assert(await page.getByRole('button', { name: 'Approve', exact: true }).isEnabled());
  await consoleProof(page, 'pair-decline-retry');
  await decline.press('Space');
  await page.getByText('Request declined', { exact: true }).waitFor();
  await page.getByText(/Paired devices keep their access/).waitFor();
  assert(await focused(page.getByRole('heading', { name: 'Request declined' })));
  assert.deepEqual(writes, ['/api/clients/pending/deny', '/api/clients/pending/deny']);
  await page.getByRole('button', { name: 'Check again' }).tap();
  await page.getByText('No request yet').waitFor();
  assert(await focused(page.getByRole('button', { name: 'Check again' })));
  pending = [{ ...phoneRequest, request_id: '212fc8a0-fba5-4970-8409-a3641fff27e4' }];
  await page.clock.runFor(3_200);
  assert.equal(await input.inputValue(), '');
  assert.equal(await page.getByText('Request declined', { exact: true }).count(), 0);
  assert.equal(await page.getByText(/Couldn’t decline/).count(), 0);
});

for (const banner of [false, true]) {
  test(`a new wait on the same device clears its PIN and ignores the earlier decision in the ${banner ? 'banner' : 'panel'}`, async t => {
    const pending = [phoneRequest];
    const { page, writes } = await fixture(t, { pending, page: { reducedMotion: 'reduce' }, metadata: { qr_pairing: false } });
    const action = banner ? '/api/clients/pending/deny' : '/api/pin';
    let release;
    const held = new Promise(resolve => { release = resolve; });
    await page.route('**' + action, async route => {
      await held;
      await route.fulfill({ json: { status: true } });
    }, { times: 1 });
    await page.clock.install();
    await page.goto(base + (banner ? '/' : '/devices?pair=pin'));
    const input = page.getByPlaceholder('PIN', { exact: true });
    await input.fill('1234');
    const sent = page.waitForRequest(request => request.url().endsWith(action));
    if (banner) await page.getByRole('button', { name: /^Decline/ }).press('Enter');
    else await input.press('Enter');
    const { uniqueid, name, request_id } = phoneRequest;
    assert.deepEqual((await sent).postDataJSON(), banner
      ? { uniqueid, request_id } : { uniqueid, request_id, name, pin: '1234', access: 'play' });
    const next = '40b11a98-70b4-4f85-99dd-ee42e65acf50';
    pending[0] = { ...phoneRequest, request_id: next };
    await page.clock.runFor(3_200);
    await page.waitForFunction(() => document.querySelector('input[placeholder="PIN"]')?.value === '');
    assert(await focused(page.getByRole('form', { name: 'Pairing request for Desk phone' })));
    await input.fill('5678');
    const refreshed = page.waitForResponse(response => response.url().endsWith('/api/clients/pending'));
    release();
    await refreshed;
    assert.equal(await input.inputValue(), '5678');
    assert(await focused(input));
    assert.equal(await page.getByText(/^PIN sent|^Declined the request/).count(), 0);
    const approval = page.waitForRequest(request => request.url().endsWith('/api/pin'));
    await input.press('Enter');
    assert.deepEqual((await approval).postDataJSON(), { uniqueid, request_id: next, name, pin: '5678', ...(banner ? {} : { access: 'play' }) });
    await input.waitFor({ state: 'detached' });
    assert.deepEqual(writes, ['/api/pin']);
    if (banner) assert(await focused(page.getByRole('main')));
    else await page.getByText('Waiting for confirmation').waitFor();
  });
}

test('a stale Decline refreshes the wait and a new request can still pair', async t => {
  let pending = [phoneRequest];
  const { page } = await fixture(t, { api: (_, path) => {
    if (path === '/api/clients/pending') return { json: { requests: pending } };
    if (path === '/api/clients/pending/deny') {
      pending = [];
      return { status: 400, json: { error: 'Pairing request no longer exists.' } };
    }
    if (path === '/api/pin') pending = [];
    return null;
  } });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  await page.getByRole('button', { name: /^Decline/ }).click();
  await page.getByText('Request ended', { exact: true }).waitFor();
  assert.equal(await page.getByText('Request declined', { exact: true }).count(), 0);
  assert.equal(await page.getByPlaceholder('PIN', { exact: true }).count(), 0);
  pending = [tvRequest];
  await page.getByRole('button', { name: 'Check again' }).click();
  const input = page.getByLabel('PIN shown on Den TV');
  await input.waitFor();
  assert(await focused(input));
  await input.fill('1234');
  await input.press('Enter');
  await page.getByText('Waiting for confirmation').waitFor();
});

test('a late pairing confirmation never replaces another device’s active PIN or its retry', async t => {
  const pending = [phoneRequest];
  const clients = [{ uuid: 'first', name: 'First device', enabled: true, connected: false, perm: 0x071f1f00 }];
  const { page } = await fixture(t, { pending, clients, page: pairingPhone, api: (_, path) => {
    if (path === '/api/clients/pending/deny') return { status: 503, json: { error: 'Try again.' } };
  } });
  await page.clock.install();
  await page.goto(base + '/devices?pair=pin');
  await page.locator('.device .name').filter({ hasText: 'First device' }).waitFor();
  const input = page.getByLabel('PIN shown on Desk phone');
  await input.fill('5678');
  clients.push({ uuid: 'tv', name: 'Other device', enabled: true, connected: false, perm: 0x03000000 });
  await page.clock.runFor(5_100);
  await page.getByText('Other device is paired.', { exact: true }).waitFor();
  assert.equal(await input.inputValue(), '5678');
  assert(await focused(input));
  await page.getByRole('button', { name: /^Decline/ }).press('Enter');
  await page.getByRole('alert').filter({ hasText: 'Couldn’t decline' }).waitFor();
  await page.getByRole('button', { name: 'Approve', exact: true }).tap();
  await page.getByText('Waiting for confirmation').waitFor();
  assert.equal(await page.getByText(/Couldn’t decline/).count(), 0);
});

test('the narrow banner can decline without a PIN, including in forced colors', async t => {
  const pending = [{ ...phoneRequest, name: 'Wohnzimmer-Bildschirmeinstellungen' }];
  const { page, writes } = await fixture(t, {
    pending, page: { ...pairingPhone, viewport: { width: 360, height: 800 }, colorScheme: 'dark', forcedColors: 'active' },
    api: (_, path) => {
      if (path !== '/api/clients/pending/deny') return null;
      pending.pop();
      return { json: { status: true } };
    },
  });
  await page.goto(base + '/help');
  const input = page.getByLabel(/^PIN for Wohnzimmer/);
  const decline = page.getByRole('button', { name: /^Decline request/ });
  await input.focus();
  await page.keyboard.press('Tab');
  assert(await focused(decline));
  assert(await decline.evaluate(node => node.matches(':focus-visible') && node.offsetHeight >= 44 && node.offsetWidth >= 44));
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await consoleProof(page, 'pair-banner-contrast');
  await page.keyboard.press('Space');
  await page.getByText(/Declined the request from Wohnzimmer/).waitFor();
  assert(await focused(page.getByRole('main')));
  assert.deepEqual(writes, ['/api/clients/pending/deny']);
});

test('QR and PIN methods switch by touch, and a locked PIN link never changes host settings', async t => {
  const { page, metadata, writes } = await fixture(t, { page: pairingPhone, pairing: false });
  await page.goto(base + '/devices?pair=pin');
  const allow = page.getByRole('button', { name: 'Allow pairing' });
  await allow.waitFor();
  assert(await focused(allow));
  assert.deepEqual(writes, []);
  metadata.enable_pairing = true;
  await page.goto(base + '/devices?pair=qr');
  const qr = page.getByRole('heading', { name: 'Scan with Nightjar' });
  await page.getByText('Copy pairing link').waitFor();
  assert(await focused(qr));
  await page.getByRole('button', { name: 'Use PIN' }).tap();
  await page.getByText('Waiting for a request').waitFor();
  assert.equal(await qr.isVisible(), false);
  await page.getByRole('button', { name: 'Scan QR code' }).tap();
  await qr.waitFor();
  assert(writes.every(path => path === '/api/pairing/qr'));
});

/** A host whose codes keep the access they were made with; `asked` is what each request wanted. */
function pairingCodes(asked, more) {
  return (method, path, request) => {
    if (path === '/api/pairing/qr') {
      asked.push(request.postDataJSON().access);
      return { json: { status: true, name: 'Fixture host', expires_in_seconds: 180, codes: [{ address: '127.0.0.1',
        svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>', uri: `rubylight://pair?fixture=${asked.length}` }] } };
    }
    return more?.(method, path);
  };
}

test('unpairing every device while a code shows replaces it with one for the first device', async t => {
  const clients = [{ uuid: 'tv', name: 'Den TV', enabled: true, connected: false, perm: 0x071f1f00 }], asked = [];
  const { page, metadata } = await fixture(t, { clients, api: pairingCodes(asked, (_, path) => {
    if (path !== '/api/clients/unpair-all') return null;
    clients.length = 0;
    metadata.paired_devices = 0;
    return { json: { status: true } };
  }) });
  await page.goto(base + '/devices?pair=qr');
  const link = page.getByRole('link', { name: 'Open in Nightjar' });
  await link.waitFor();
  const before = await link.getAttribute('href');
  await page.locator('summary', { hasText: 'Manage' }).click();
  await page.getByRole('button', { name: 'Unpair all' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Unpair all', exact: true }).click();
  // The page now promises the next device everything, which the code for a later one never gives.
  await page.getByText(/^The first device gets Everything\./).waitFor();
  assert.equal(await page.locator('summary', { hasText: 'Pairing access' }).count(), 0);
  await page.waitForFunction(old => {
    const now = document.querySelector('a[href^="rubylight:"]')?.getAttribute('href');
    return now && now !== old;
  }, before);
});

test('a Watch only link sent to someone does not choose for the next device', async t => {
  const asked = [];
  const { page } = await fixture(t, { api: pairingCodes(asked) });
  await page.goto(base + '/devices');
  const pair = page.getByRole('button', { name: 'Pair a device', exact: true });
  await pair.click();
  await page.getByRole('link', { name: 'Open in Nightjar' }).waitFor();
  const choice = page.locator('summary', { hasText: 'Pairing access' });
  await choice.click();
  await page.getByRole('radio', { name: /^Watch only/ }).check();
  await page.waitForFunction(() => document.querySelector('a[href="rubylight://pair?fixture=2"]'));
  await page.getByRole('button', { name: 'Close pairing', exact: true }).click();
  await pair.click();
  await page.waitForFunction(() => document.querySelector('a[href="rubylight://pair?fixture=3"]'));
  assert.match(await choice.innerText(), /Play games/);
  assert.deepEqual(asked, ['play', 'view', 'play']);
});

test('PIN submission waits for actual paired-device confirmation and keeps view-only permissions', async t => {
  const clients = [{ uuid: 'first', name: 'First device', enabled: true, connected: false, perm: 0x071f1f00 }];
  const { page } = await fixture(t, { clients, pending: [{ uniqueid: 'tablet', name: 'Tablet', age_seconds: 0 }] });
  await page.clock.install();
  await page.goto(base + '/devices');
  await page.locator('.device .name').filter({ hasText: 'First device' }).waitFor();
  const pin = page.getByLabel('PIN shown on Tablet', { exact: true });
  await pin.fill('12 34');
  assert.equal(await pin.inputValue(), '1234');
  await page.getByRole('button', { name: 'Pair device', exact: true }).click();
  await page.getByText(/^PIN sent to Tablet/).waitFor();
  assert.equal(await page.getByText('Tablet is paired.', { exact: true }).count(), 0);
  clients.push({ uuid: 'tablet', name: 'Tablet', enabled: true, connected: false, perm: 0x03000000, custom: 'keep', output_name_override: 'Other display' });
  await page.clock.runFor(5_100);
  await page.getByText('Tablet is paired.', { exact: true }).waitFor();
  assert.equal(await page.getByText('Pick a game on the device to start playing.', { exact: true }).count(), 0);
  await page.getByText('Can watch streams, but cannot start games or use controls.', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Settings Tablet', exact: true }).click();
  assert.equal(await page.getByLabel('Display', { exact: true }).isVisible(), false);
  await page.getByLabel('Name', { exact: true }).fill('Renamed tablet');
  const request = page.waitForRequest(request => new URL(request.url()).pathname === '/api/clients/update');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const body = (await request).postDataJSON();
  assert.deepEqual(body, { uuid: 'tablet', name: 'Renamed tablet' });
  const saved = { ...clients[1], ...body };
  assert.equal(saved.perm, 0x03000000);
  assert.equal(saved.custom, 'keep');
  assert.equal(saved.output_name_override, 'Other display');
});


test('the host control checkbox drives the saved flag and keeps its section open', async t => {
  const clients = [{ uuid: 'phone', name: 'Phone', enabled: true, connected: true, perm: 0x071f1f00 }];
  const { page } = await fixture(t, { clients, keepWrites: true });
  await page.goto(base + '/devices');
  await page.getByRole('button', { name: 'Settings Phone', exact: true }).click();
  await page.getByText('Custom permissions', { exact: true }).click();
  const box = page.getByLabel('Host control: change graphics driver settings, quit games, install a Rubylight update and manage guests from this device', { exact: true });
  assert.equal(await box.isChecked(), false);
  const section = page.locator('details').filter({ has: page.locator('summary', { hasText: 'Custom permissions' }) });
  await box.check();
  // Host control isn't cut off by saving, so the stream warning stays away.
  await page.getByText('Unsaved changes', { exact: true }).waitFor();
  assert.equal(await page.getByText("Saving ends this device's current stream.").count(), 0);
  const request = page.waitForRequest(request => new URL(request.url()).pathname === '/api/clients/update');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  assert.deepEqual((await request).postDataJSON(), { uuid: 'phone', host_control: true });
  await page.getByText('Unsaved changes', { exact: true }).waitFor({ state: 'hidden' });
  assert.equal(await box.isChecked(), true);
  assert.equal(clients[0].host_control, true);
  await box.uncheck();
  assert.equal(await section.evaluate(details => details.open), true);
  // Removing a permission bit does end the stream, and the editor says so.
  await page.getByLabel('Keyboard', { exact: true }).uncheck();
  await page.getByText("Saving ends this device's current stream.").waitFor();
});


test('console journeys reflow across themes and screen sizes with usable buttons', async t => {
  const { page } = await fixture(t, { metadata: { capture_status: { displays: [{ display_name: 'Monitor' }] } } });
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme, reducedMotion: 'reduce' });
    for (const viewport of [{ width: 1440, height: 900 }, { width: 834, height: 1112 }, { width: 390, height: 844 }, { width: 720, height: 450 }]) {
      await page.setViewportSize(viewport);
      for (const [route, heading] of [['/', 'Home'], ['/devices', 'Devices'], ['/devices?pair=qr', 'Devices'], ['/settings/picture', 'Settings'], ['/settings/advanced', 'Settings'], ['/settings', 'Settings'], ['/library/new', 'New app'], ['/help', 'Help'], ['/troubleshoot', 'Troubleshoot']]) {
        await page.goto(base + route);
        await page.getByRole('heading', { name: heading, exact: true, level: 1 }).waitFor();
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), colorScheme + ' ' + viewport.width + ' ' + route);
        const small = await page.getByRole('button').evaluateAll(buttons => buttons.filter(button => {
          const rect = button.getBoundingClientRect();
          return !button.classList.contains('visually-hidden') && rect.width && rect.height && (rect.width < 43.5 || rect.height < 43.5);
        }).map(button => button.textContent.trim()));
        assert.deepEqual(small, [], 'Buttons need 44px targets on ' + route);
        if (process.env.BUTTERPOLLO_TEST_ARTIFACTS && viewport.width !== 720) {
          await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, (route.replaceAll(/[/?]/g, '-') || 'home') + '-' + colorScheme + '-' + viewport.width + '.png'), fullPage: true });
        }
      }
    }
  }
});

test('login and account setup remain readable on mobile in both themes', async t => {
  for (const credentials of [false, true]) {
    const { page } = await fixture(t, { credentials, authenticated: false });
    await page.setViewportSize({ width: 390, height: 844 });
    for (const colorScheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme });
      await page.goto(base + '/');
      await page.getByRole('heading', { name: credentials ? 'Sign in' : 'Set up Rubylight', exact: true }).waitFor();
      await page.getByLabel('Username', { exact: true }).fill('fixture-user');
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      for (const input of await page.locator('input:not([type=checkbox])').all()) {
        assert((await input.boundingBox()).height >= 44);
      }
      if (credentials) assert((await page.locator('.remember').boundingBox()).height >= 44);
      if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, (credentials ? 'login' : 'setup') + '-' + colorScheme + '.png'), fullPage: true });
    }
  }
});

test('a WebRTC TV is badged on the PIN list and the Devices page, and keeps its normal controls', async t => {
  const clients = [
    { uuid: 'phone', name: 'Phone', enabled: true, connected: false, perm: 0x071f1f00 },
    { uuid: 'tv', name: 'Living room TV', enabled: false, connected: false, perm: 0x071f1f00, webrtc: { clientId: 'ab'.repeat(16) } },
  ];
  const { page } = await fixture(t, { clients, pending: [{ uniqueid: 'request', name: 'Den TV', age_seconds: 3, webrtc: true }] });
  await page.goto(base + '/devices');
  const tv = page.locator('.device').filter({ hasText: 'Living room TV' });
  await tv.getByText('WebRTC', { exact: true }).waitFor();
  await tv.getByText('Disabled', { exact: true }).waitFor();
  assert.equal(await page.locator('.device').filter({ hasText: 'Phone' }).getByText('WebRTC', { exact: true }).count(), 0);
  await page.getByRole('list', { name: 'Waiting for a PIN' }).getByText('WebRTC', { exact: true }).waitFor();
  if (process.env.BUTTERPOLLO_TEST_ARTIFACTS) {
    await page.screenshot({ path: path.join(process.env.BUTTERPOLLO_TEST_ARTIFACTS, 'b3-devices-webrtc-badge.png') });
  }
});

async function consoleProof(page, name) {
  if (process.env.RUBYLIGHT_SHELL_SHOTS) {
    await page.screenshot({ path: path.join(process.env.RUBYLIGHT_SHELL_SHOTS, name + '.png'), animations: 'disabled' });
  }
}

test('first run validates the fields, accepts autofill and honors this browser’s sign-in choice', async t => {
  let configured = false, authenticated = false;
  const { page, writes } = await fixture(t, {
    page: { hasTouch: true, viewport: { width: 360, height: 800 }, reducedMotion: 'reduce', colorScheme: 'dark' },
    metadata: { paired_devices: 0 }, clients: [],
    api: (method, endpoint, request) => {
      if (endpoint === '/api/auth/status') return { json: { credentials_configured: configured, authenticated } };
      if (endpoint === '/api/password') {
        assert.deepEqual(request.postDataJSON(), { newUsername: 'fixture', newPassword: 'local-fixture', confirmNewPassword: 'local-fixture' });
        configured = true;
        return { json: { status: true } };
      }
      if (endpoint === '/api/auth/login') {
        assert.equal(request.postDataJSON().remember_me, false);
        authenticated = true;
        return { json: { status: true, csrf_token: 'fixture-session' } };
      }
    },
  });
  await page.goto(base + '/');
  const create = page.getByRole('button', { name: 'Create account' });
  await create.waitFor();
  await consoleProof(page, 'shell-setup-dark-360');
  const box = await create.boundingBox();
  assert(box && box.y + box.height <= 800, 'the first action is on screen');
  await create.tap();
  assert.equal(await page.evaluate(() => document.activeElement.id), 'new-username');
  await page.getByLabel('Username', { exact: true }).fill(' fixture ');
  await page.locator('#new-password').fill('short');
  await create.tap();
  assert.equal(await page.evaluate(() => document.activeElement.id), 'new-password');
  assert.equal(await page.locator('#new-password').getAttribute('aria-describedby'), 'new-password-error');
  await page.getByRole('button', { name: 'Show password', exact: true }).tap();
  assert.equal(await page.locator('#new-password').getAttribute('type'), 'text');
  await page.getByRole('button', { name: 'Hide password', exact: true }).tap();
  await page.locator('#new-password').fill('local-fixture');
  await page.locator('#confirm-password').fill('mismatch');
  await create.tap();
  assert.equal(await page.evaluate(() => document.activeElement.id), 'confirm-password');
  await page.getByText('The passwords do not match.', { exact: true }).waitFor();
  assert.deepEqual(writes, []);
  // Password managers may fill without dispatching input events.
  await page.locator('#confirm-password').evaluate(input => { input.value = 'local-fixture'; });
  await page.getByRole('checkbox', { name: /Keep me signed in/ }).uncheck();
  await create.tap();
  await page.getByRole('heading', { name: 'Home', level: 1 }).waitFor();
  assert.equal(writes.filter(url => url === '/api/password').length, 1);
  assert.equal(writes.filter(url => url === '/api/auth/login').length, 1);
});

test('first run recovers from interrupted automatic sign-in without setting credentials twice', async t => {
  let configured = false, authenticated = false, attempts = 0;
  const { page, writes } = await fixture(t, { api: (_, endpoint) => {
    if (endpoint === '/api/auth/status') return { json: { credentials_configured: configured, authenticated } };
    if (endpoint === '/api/password') {
      configured = true;
      return { json: { status: true } };
    }
    if (endpoint === '/api/auth/login') {
      if (!attempts++) return { status: 503, json: { error: 'Please try again.' } };
      authenticated = true;
      return { json: { csrf_token: 'fixture-session' } };
    }
  } });
  await page.goto(base + '/');
  await page.locator('#new-username').fill('fixture');
  await page.locator('#new-password').fill('local-fixture');
  await page.locator('#confirm-password').fill('local-fixture');
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'Account created' }).waitFor();
  assert.equal(await page.locator('[name=password]').count(), 0);
  await consoleProof(page, 'shell-setup-recovery-light-1440');
  await page.getByRole('button', { name: 'Continue to sign in' }).click();
  await page.getByRole('heading', { name: 'Sign in' }).waitFor();
  await page.locator('#username').fill('fixture');
  await page.locator('#password').fill('local-fixture');
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'Home', level: 1 }).waitFor();
  assert.deepEqual(writes, ['/api/password', '/api/auth/login', '/api/auth/login']);
});

test('sign-in retry keeps the username, hides the password and returns to the requested page', async t => {
  let authenticated = false, attempts = 0;
  const { page } = await fixture(t, {
    page: { viewport: { width: 820, height: 750 } },
    api: (_, endpoint, request) => {
      if (endpoint === '/api/auth/status') return { json: { credentials_configured: true, authenticated } };
      if (endpoint === '/api/auth/login') {
        if (!attempts++) return { status: 401, json: { error: 'Check the username and password.' } };
        assert.deepEqual(request.postDataJSON(), { username: 'fixture', password: 'local-fixture', remember_me: false });
        authenticated = true;
        return { json: { csrf_token: 'fixture-session' } };
      }
    },
  });
  await page.goto(base + '/devices?view=paired');
  await page.getByRole('heading', { name: 'Sign in' }).waitFor();
  await consoleProof(page, 'shell-login-light-820');
  await page.locator('#username').fill('fixture');
  await page.locator('#password').fill('incorrect');
  const show = page.getByRole('button', { name: 'Show password', exact: true });
  await show.focus();
  await page.keyboard.press('Space');
  assert.equal(await page.locator('#password').getAttribute('type'), 'text');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  await page.getByText('Check the username and password.', { exact: true }).waitFor();
  assert.equal(await page.locator('#username').inputValue(), 'fixture');
  assert.equal(await page.locator('#password').getAttribute('type'), 'password');
  assert.equal(await page.evaluate(() => document.activeElement.id), 'password');
  await page.keyboard.type('local-fixture');
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'Devices', level: 1 }).waitFor();
  assert.equal(page.url(), base + '/devices?view=paired');
});

test('the game preset and permission details point separately to Work access', async t => {
  const { page, writes } = await fixture(t, {
    page: { hasTouch: true, viewport: { width: 360, height: 800 }, reducedMotion: 'reduce' },
    api: (_, endpoint) => endpoint === '/api/workstations'
      ? { json: { enabled: false, checks: [], background_mode: 'workstation', access: { revision: 1, profile: 'balanced', devices: [] } } }
      : null,
  });
  await page.goto(base + '/devices?view=paired');
  await page.getByText('Game access · Everything').waitFor();
  const summary = page.getByText('View permissions', { exact: true });
  await summary.tap();
  await page.locator('details.access-details[open]').getByText(/Launch apps/).waitFor();
  assert.equal(await page.getByText('All permissions').count(), 0);
  await consoleProof(page, 'shell-device-permissions-light-360');
  await page.getByRole('link', { name: 'Review Device access in Workstations' }).tap();
  await page.getByRole('heading', { name: 'Device access' }).waitFor();
  await page.waitForFunction(() => document.activeElement.id === 'device-access');
  assert.deepEqual(writes, []);
});

test('the rail and canvas stay in place, and the compact menu can return to the current page', async t => {
  const { page } = await fixture(t, { page: { reducedMotion: 'reduce' } });
  await page.goto(base + '/');
  const shell = () => page.evaluate(() => {
    const rail = document.querySelector('aside').getBoundingClientRect();
    const canvas = getComputedStyle(document.documentElement);
    return [rail.x, rail.width, canvas.backgroundColor, getComputedStyle(document.body).backgroundColor];
  });
  for (const theme of ['Dark', 'Light']) {
    await openPc(page);
    await page.getByRole('button', { name: theme + ' theme' }).click();
    await page.keyboard.press('Escape');
    assert(await focused(page.locator('.pc-button')), 'Escape gives focus back to the PC button');
    await page.waitForFunction(() => {
      const { backgroundColor } = getComputedStyle(document.documentElement);
      const hex = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim();
      const rgb = hex.slice(1).match(/../g).map(value => parseInt(value, 16)).join(', ');
      return backgroundColor === 'rgb(' + rgb + ')';
    });
    const home = await shell();
    assert.equal(home[2], home[3]);
    for (const name of ['Settings', 'Logs', 'Home']) {
      if (name === 'Logs') await page.locator('#main-navigation summary').click();
      await nav(page, name);
      await page.getByRole('heading', { level: 1, name, exact: true }).waitFor();
      assert.deepEqual(await shell(), home);
      if (name === 'Home') await page.locator('#main-navigation details[open] > summary').click();
    }
  }
  await page.setViewportSize({ width: 640, height: 360 });
  const menu = page.getByRole('button', { name: 'Menu' });
  await page.locator('.topbar .find').waitFor();
  await menu.focus();
  await page.keyboard.press('Enter');
  await page.locator('#main-navigation').waitFor();
  // The sheet takes focus, so the next Tab reaches its first link: the page shown.
  assert(await focused(page.locator('aside')));
  await page.keyboard.press('Tab');
  assert.equal(await page.evaluate(() => document.activeElement.closest('aside') && document.activeElement.getAttribute('aria-current')), 'page');
  await page.keyboard.press('Enter');
  assert.equal(await menu.getAttribute('aria-expanded'), 'false');
  assert.equal(await page.evaluate(() => document.activeElement.id), 'main-content');
  await menu.click();
  await page.getByRole('button', { name: 'Sign out', exact: true }).scrollIntoViewIfNeeded();
  await consoleProof(page, 'shell-menu-light-640');
  assert((await menu.boundingBox()).y >= 0);
  await page.setViewportSize({ width: 980, height: 650 });
  await page.locator('aside .find').waitFor();
  await page.setViewportSize({ width: 320, height: 568 });
  await page.locator('.topbar .find').waitFor();
  await page.waitForFunction(() => document.querySelector('.menu').getAttribute('aria-expanded') === 'false');
  await menu.click();
  await consoleProof(page, 'shell-menu-light-320');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
});

test('Essentials reviews edits in place, protects the draft on failure and asks before restart', async t => {
  const config = { sunshine_name: 'Living room', stream_audio: true };
  const bodies = [];
  const { page, writes } = await fixture(t, {
    page: { hasTouch: true, viewport: { width: 390, height: 844 }, colorScheme: 'dark', reducedMotion: 'reduce' },
    api: (method, endpoint, request) => {
      if (endpoint !== '/api/config') return null;
      if (method === 'GET') return { json: config };
      assert.equal(method, 'PATCH');
      bodies.push(request.postDataJSON());
      if (bodies.length === 1) return { status: 503, json: { error: 'The PC is busy.' } };
      Object.assign(config, bodies.at(-1));
      return { json: { status: true, restart_required: true } };
    },
  });
  await page.goto(base + '/settings');
  const name = page.getByLabel('PC name', { exact: true });
  await name.fill('Studio');
  await page.getByRole('switch', { name: 'Stream audio', exact: true }).tap();
  const review = page.getByRole('button', { name: 'Review changes', exact: true });
  await page.getByText('2 unsaved changes', { exact: true }).waitFor();
  await review.tap();
  // The review lists only what changed, with the saved value, and each row can be corrected there.
  const dialog = page.getByRole('dialog');
  await page.getByRole('heading', { name: 'Review changes', level: 2 }).waitFor();
  assert(await page.evaluate(() => document.activeElement.classList.contains('content')), 'focus moves to the list');
  assert.deepEqual(await page.locator('main [data-setting]').evaluateAll(rows => rows.map(row => row.dataset.setting)), ['sunshine_name', 'stream_audio']);
  const row = key => page.locator(`[data-setting=${key}]`);
  assert.match(await row('sunshine_name').innerText(), /Applies after a restart[\s\S]*Saved Living room/);
  assert.match(await row('stream_audio').innerText(), /Saved On/);
  await consoleProof(page, 'shell-review-dark-390');
  await page.getByRole('button', { name: 'Undo PC name' }).press('Enter');
  assert.equal(await name.inputValue(), 'Living room');
  await name.fill('Office');
  await page.getByRole('button', { name: 'Close', exact: true }).tap();
  // A category shares the edits; leaving Settings asks.
  await page.getByRole('combobox', { name: 'Settings tab' }).selectOption({ label: 'This PC (1 unsaved)' });
  await page.waitForURL(base + '/settings/pc');
  assert.equal(await name.inputValue(), 'Office');
  await page.getByRole('navigation', { name: 'Tabs' }).getByRole('link', { name: 'Home', exact: true }).tap();
  await cancel(page);
  assert.equal(await name.inputValue(), 'Office');
  assert.deepEqual(writes, []);
  await page.getByRole('button', { name: 'Save changes', exact: true }).tap();
  await page.getByText(/Saving settings failed.*The PC is busy.*Your edits are still here/).waitFor();
  assert.equal(await name.inputValue(), 'Office');
  assert.equal(await page.getByRole('dialog').isVisible(), false);
  await consoleProof(page, 'shell-retry-dark-390');
  await page.getByRole('button', { name: 'Retry save' }).tap();
  await page.getByRole('button', { name: 'Restart now', exact: true }).tap();
  await dialog.getByText(/Streams in progress disconnect/).waitFor();
  await cancel(page);
  assert.deepEqual(bodies, [{ sunshine_name: 'Office', stream_audio: false }, { sunshine_name: 'Office', stream_audio: false }]);
  assert.deepEqual(writes, ['/api/config', '/api/config']);
  assert.equal(await page.getByRole('button', { name: 'Restart now' }).isVisible(), true);
});

test('Essentials at keyboard zoom keeps search, review and discard reachable, and search results are edited in place', async t => {
  const { page, writes } = await fixture(t, { page: { reducedMotion: 'reduce' } });
  await page.goto(base + '/settings');
  const name = page.getByLabel('PC name', { exact: true });
  await name.fill('A new name');
  await page.evaluate(() => { document.documentElement.style.zoom = '2'; });
  const review = page.getByRole('button', { name: 'Review changes', exact: true });
  await review.waitFor();
  await consoleProof(page, 'shell-settings-zoom-200');
  const search = page.getByRole('searchbox', { name: 'Search settings' });
  const width = await search.boundingBox();
  assert(width.width >= 300, 'the search remains usable at 200% zoom');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await review.focus();
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'Review changes', level: 2 }).waitFor();
  assert.equal(await name.inputValue(), 'A new name');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await name.waitFor();
  await page.getByRole('button', { name: 'Discard' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Discard' }).click();
  assert.equal(await name.inputValue(), 'Fixture host');
  // A result is the setting itself, a Tab away from the search and ready to edit.
  await search.fill('max_bitrate');
  await page.getByRole('heading', { name: 'Search results', level: 2 }).waitFor();
  let reached = '';
  for (let i = 0; i < 12 && reached !== 'max_bitrate'; i++) {
    await page.keyboard.press('Tab');
    reached = await page.evaluate(() => document.activeElement.closest('[data-setting]')?.dataset.setting ?? '');
  }
  assert.equal(reached, 'max_bitrate');
  await search.press('Escape');
  assert.equal(await search.inputValue(), '');
  await name.waitFor();
  assert(await focused(search), 'emptying the search keeps it focused');
  assert.deepEqual(writes, []);
});

test('Undo and Reset to default never share a touch target when a setting is reviewed on a phone', async t => {
  const { page } = await fixture(t, { page: { hasTouch: true, viewport: { width: 390, height: 844 } } });
  await page.goto(base + '/settings');
  await page.getByLabel('PC name', { exact: true }).fill('Studio');
  await page.getByRole('button', { name: 'Review changes' }).tap();
  const buttons = page.locator('[data-setting=sunshine_name] .meta button');
  await buttons.first().waitFor();
  assert.equal(await buttons.count(), 2);
  const covered = await buttons.evaluateAll(nodes => nodes.filter(node => {
    const box = node.getBoundingClientRect();
    return [0.1, 0.5, 0.9].some(y => !node.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height * y)));
  }).map(node => node.textContent.trim()));
  assert.deepEqual(covered, []);
});

test('closing the review gives focus back to Review changes', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/settings');
  await page.getByLabel('PC name', { exact: true }).fill('Studio');
  const review = page.getByRole('button', { name: 'Review changes' });
  await review.press('Enter');
  await page.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await page.getByLabel('PC name', { exact: true }).waitFor();
  assert(await focused(review), 'focus is on ' + await page.evaluate(() => document.activeElement.outerHTML.slice(0, 60)));
});

test('a button that disappears when it is pressed leaves the focus on the page', async t => {
  const device = { id: 'a'.repeat(64), name: 'Tablet', enabled: true, grant: { ...workstationGrant, view: true, require_approval: true } };
  const work = { enabled: false, checks: [], background_mode: 'workstation', access: { revision: 1, profile: 'balanced', devices: [device], activity: [] } };
  const { page } = await fixture(t, { apps: [{ uuid: 'one', name: 'One' }, { uuid: 'two', name: 'Two' }], api: (method, path, request) => {
    if (path === '/api/library/discovery') return { json: { status: true, sources: [{ source: 'steam', name: 'Steam', state: 'available', errors: [] }],
      games: ['1', '2'].map(id => ({ source: 'steam', id, uuid: 'game-' + id, name: 'Game ' + id, install_dir: '', has_cover: false, already_added: false, unavailable_reason: null })) } };
    if (path === '/api/library/import') return { json: { status: true, results: request.postDataJSON().games.map(game => ({ ...game, result: 'added', error: null })) } };
    if (path !== '/api/workstations') return null;
    if (method === 'GET') return { json: work };
    const body = request.postDataJSON();
    if (body.op === 'grant') device.grant = body.grant;
    if (body.op === 'profile') work.access.profile = body.profile;
    work.access.revision++;
    return { json: work.access };
  } });
  const button = name => page.getByRole('button', { name, exact: true });
  const lost = [];
  const press = async (where, target, done) => {
    await target.press('Enter');
    await target.waitFor({ state: 'detached' });
    // A button that says "Adding games…" while it works is gone only after that.
    await done?.waitFor();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    if (await page.evaluate(() => document.activeElement === document.body)) lost.push(where);
  };
  await page.goto(base + '/library/import');
  const game = page.getByRole('checkbox', { name: 'Add Game 1 from Steam' });
  await game.press('Space');
  await press('Add games: Clear', button('Clear'));
  await game.press('Space');
  await press('Add games: Add selected games', button('Add selected games'), page.getByText('1 game added.', { exact: true }));
  await page.goto(base + '/library');
  await press('Games: Select', button('Select'));
  await press('Games: Done', button('Done'));
  await page.getByRole('searchbox', { name: 'Search games by name' }).fill('One');
  await press('Games: Clear filters', button('Clear filters'));
  await page.goto(base + '/settings');
  const name = page.getByLabel('PC name', { exact: true });
  await name.fill('Studio');
  await press('Settings: Undo', button('Undo PC name'));
  await name.fill('Studio');
  await press('Settings: Save changes', button('Save changes'));
  await press('Settings: Dismiss', button('Dismiss'));
  await page.goto(base + '/workstations');
  await button('Edit access for Tablet').press('Enter');
  await page.getByRole('switch', { name: /^Control workstation/ }).press('Space');
  await press('Workstations: Save access', button('Save access'));
  await page.locator('summary', { hasText: 'Resource preference' }).press('Enter');
  await page.getByRole('radio', { name: /^Protect local gaming/ }).press('Space');
  await press('Workstations: Save preference', button('Save preference'));
  assert.deepEqual(lost, []);
});

test('the PC menu is the next Tab stop after its button, and Escape returns there', async t => {
  const { page } = await fixture(t);
  await page.goto(base + '/devices');
  await page.getByRole('button', { name: 'Settings Test device' }).waitFor();
  const button = page.locator('.pc-button');
  await button.press('Enter');
  await page.keyboard.press('Tab');
  assert(await page.evaluate(() => !!document.activeElement.closest('.pc-menu')), 'Tab reaches what the button opened');
  await page.keyboard.press('Escape');
  assert(await focused(button));
  assert.equal(await button.getAttribute('aria-expanded'), 'false');
});

test('keyboard navigation keeps edited controls clear of the mobile header and save bar', async t => {
  const { page, writes } = await fixture(t, { page: { viewport: { width: 390, height: 700 }, reducedMotion: 'reduce' } });
  await page.goto(base + '/settings');
  await page.getByLabel('PC name', { exact: true }).fill('Kitchen');
  await page.getByRole('button', { name: 'Review changes' }).waitFor();
  let visited = 0;
  let reachedSaveBar = false;
  for (let i = 0; i < 30; i++) {
    await page.keyboard.press('Tab');
    const active = await page.evaluate(async () => {
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const target = document.activeElement;
      const rect = target.getBoundingClientRect();
      return {
        inSaveBar: !!target.closest('.save-bar'),
        label: target.getAttribute('aria-label') || target.innerText || target.id,
        visible: rect.top >= document.querySelector('.topbar').getBoundingClientRect().bottom - 1
          && rect.bottom <= document.querySelector('.save-bar').getBoundingClientRect().top + 1,
      };
    });
    if (active.inSaveBar) {
      reachedSaveBar = true;
      break;
    }
    visited++;
    assert(active.visible, active.label + ' must be clear of the sticky controls');
  }
  assert(reachedSaveBar, 'Tab navigation must reach the save bar');
  assert(visited >= 10, `expected to check at least 10 controls before the save bar, checked ${visited}`);
  assert.deepEqual(writes, []);
});

test('one-time PIN masks the passphrase, sends one request, recovers from refusal and guides Nightjar', async t => {
  const submitted = [];
  let release;
  const held = new Promise(resolve => { release = resolve; });
  const { page, writes } = await fixture(t, {
    page: { ...pairingPhone, viewport: { width: 360, height: 800 }, colorScheme: 'dark' },
    metadata: { qr_pairing: false },
    api: (method, endpoint, request) => {
      if (endpoint !== '/api/otp') return null;
      assert.equal(method, 'POST');
      submitted.push(request.postDataJSON());
      if (submitted.length === 1) return { status: 503, json: { error: 'The PC is busy.' } };
      return { json: { status: true, otp: '0482', name: 'Fixture host', ip: '127.0.0.1' } };
    },
  });
  let attempts = 0;
  await page.route('**/api/otp', async route => {
    attempts++;
    if (attempts === 1) await held;
    return route.fallback();
  });
  await page.goto(base + '/devices?pair=qr');
  await page.getByText('Other ways to pair', { exact: true }).tap();
  const passphrase = page.getByLabel('Passphrase', { exact: true });
  const create = page.getByRole('button', { name: 'Create PIN', exact: true });
  assert.equal(await passphrase.getAttribute('type'), 'password');
  assert.equal(await passphrase.getAttribute('autocomplete'), 'off');
  assert.equal(await passphrase.getAttribute('minlength'), '4');
  assert.equal(await passphrase.inputValue(), '');
  await passphrase.fill('abc');
  assert.equal(await create.isDisabled(), true);
  await passphrase.fill('sample-phrase');
  await page.getByRole('button', { name: 'Show passphrase', exact: true }).tap();
  assert.equal(await passphrase.getAttribute('type'), 'text');
  const start = page.waitForRequest(request => request.url().endsWith('/api/otp'));
  try {
    await create.tap();
    await start;
    assert.equal(await passphrase.getAttribute('type'), 'password');
    assert(await passphrase.evaluate(input => input.readOnly));
    assert.equal(await create.getAttribute('aria-busy'), 'true');
    assert.equal(await create.isDisabled(), true);
    await passphrase.press('Enter');
    await page.locator('.otp form').dispatchEvent('submit');
    assert.equal(attempts, 1, 'a pending request cannot create another PIN');
  } finally {
    release();
  }
  const refusal = page.locator('.otp').getByRole('alert');
  await refusal.waitFor();
  assert.equal(await refusal.innerText(), 'Creating a PIN failed: The PC is busy.');
  assert.equal(await passphrase.inputValue(), 'sample-phrase');
  assert.equal(await create.isEnabled(), true);
  await create.tap();
  const code = page.locator('.otp .code');
  await code.waitFor();
  assert.equal(await refusal.count(), 0, 'successful retry clears the previous failure');
  assert.equal(await page.getByText(/Creating a PIN failed/).count(), 0);
  assert.equal(await code.innerText(), '0482');
  await page.getByText('Pair with one-time PIN', { exact: true }).waitFor();
  assert.match(await page.locator('.otp .result').innerText(), /Nightjar.*Pair with one-time PIN.*passphrase/);
  assert.match(await page.locator('.otp .result').innerText(), /Works once/);
  assert.equal(await page.evaluate(() => [localStorage, sessionStorage].some(storage =>
    Object.values(storage).some(value => value.includes('sample-phrase') || value.includes('0482')))), false);
  assert.deepEqual(submitted, Array(2).fill({ passphrase: 'sample-phrase', deviceName: '', access: 'play' }));
  assert.deepEqual(writes, ['/api/otp', '/api/otp']);
  await page.locator('.otp').evaluate(node => node.scrollIntoView({ block: 'center' }));
  await consoleProof(page, 'shell-one-time-pin-dark-360');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await passphrase.fill('replaced');
  await code.waitFor({ state: 'detached' });
  assert.equal(await page.getByText('0482').count(), 0);
  await page.getByText(/previous PIN.*may still work/).waitFor();
  await page.reload();
  await page.getByText('Other ways to pair', { exact: true }).tap();
  assert.equal(await passphrase.inputValue(), '');
  assert.equal(await code.count(), 0);
});

test('one-time PIN uses selected access, hides replaced codes after edits, and expires on the client', async t => {
  const bodies = [];
  const { page, writes } = await fixture(t, {
    metadata: { qr_pairing: false },
    api: (_, endpoint, request) => {
      if (endpoint !== '/api/otp') return null;
      bodies.push(request.postDataJSON());
      if (bodies.length === 2) return { status: 503, json: { error: 'Try again.' } };
      return { json: { status: true, otp: bodies.length === 1 ? '1234' : '5678', name: 'Fixture host', ip: '127.0.0.1' } };
    },
  });
  await page.clock.install();
  await page.goto(base + '/devices?pair=qr');
  await page.locator('summary', { hasText: 'Pairing access' }).click();
  await page.getByRole('radio', { name: /^Watch only/ }).check();
  await page.getByText('Other ways to pair', { exact: true }).click();
  const passphrase = page.getByLabel('Passphrase', { exact: true });
  const name = page.locator('.otp').getByLabel('Device name', { exact: true });
  await passphrase.fill('abcd');
  await name.fill('  TV  ');
  await name.press('Enter');
  const code = page.locator('.otp .code');
  await code.waitFor();
  assert.equal(await code.innerText(), '1234');
  assert.deepEqual(bodies, [{ passphrase: 'abcd', deviceName: 'TV', access: 'view' }]);
  await page.getByRole('radio', { name: /^Play games/ }).check();
  assert.equal(await code.count(), 0, 'a different access choice cannot show the old PIN');
  await name.fill('Tablet');
  await page.getByRole('button', { name: 'Create a new PIN', exact: true }).click();
  await page.getByText(/Creating a PIN failed: Try again/).waitFor();
  assert.equal(await code.count(), 0, 'a failed replacement cannot redisplay the previous PIN');
  await passphrase.press('Enter');
  await code.waitFor();
  assert.equal(await code.innerText(), '5678');
  assert.deepEqual(bodies.at(-1), { passphrase: 'abcd', deviceName: 'Tablet', access: 'play' });
  await name.fill('Handheld');
  assert.equal(await code.count(), 0);
  await page.getByRole('button', { name: 'Create a new PIN', exact: true }).click();
  await code.waitFor();
  await page.clock.fastForward(181_000);
  await page.getByText('This PIN expired.', { exact: true }).waitFor();
  assert.equal(await code.count(), 0);
  assert.deepEqual(writes, Array(4).fill('/api/otp'));
});

test('Games filters by source and title and resets only game overrides through the draft', async t => {
  const apps = [
    { uuid: 'first', name: 'Horizon', 'steam-id': '101', cmd: 'game.exe',
      'config-overrides': { max_bitrate: 45000, fec_percentage: 10 },
      'device-overrides': { tv: { 'config-overrides': { max_bitrate: 20000 } } } },
    { uuid: 'second', name: 'Horizon II', 'launcher-source': 'epic' },
    { uuid: 'third', name: 'Skybound', 'steam-id': '102' },
  ];
  const { page, writes } = await fixture(t, { apps, page: pairingPhone });
  await page.goto(base + '/library');
  const search = page.getByRole('searchbox', { name: 'Search games by name' });
  await search.fill('Horizon');
  await page.getByLabel('Filter games').selectOption('steam');
  const list = page.getByRole('list', { name: 'Games', exact: true });
  assert.equal(await list.getByRole('listitem').count(), 1);
  await list.getByRole('button', { name: 'Launch Horizon on PC' }).waitFor();
  await page.getByRole('button', { name: 'Clear filters' }).click();
  assert.equal(await list.getByRole('listitem').count(), 3);
  assert.equal(await search.inputValue(), '');
  // Only a game with settings of its own says so.
  assert.equal(await list.getByRole('link', { name: /Edit stream overrides/ }).count(), 1);
  await list.getByRole('link', { name: /^2 .*Edit stream overrides for Horizon$/ }).click();
  const panel = page.locator('#game-overrides');
  await panel.locator('summary').first().waitFor();
  assert(await focused(panel.locator('summary').first()));
  const bitrate = panel.locator('input[id$="-game-max_bitrate"]');
  assert.equal(await bitrate.inputValue(), '45000');
  await bitrate.fill('-1');
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await save.waitFor();
  assert(await save.isDisabled());
  await bitrate.evaluate(node => node.closest('details').open = false);
  await panel.locator('summary').first().click();
  await page.getByRole('button', { name: 'Review', exact: true }).click();
  await bitrate.waitFor();
  assert(await focused(bitrate));
  await panel.getByRole('button', { name: 'Reset game overrides' }).click();
  await panel.getByText('Uses the default settings', { exact: true }).waitFor();
  assert(await focused(panel.locator('summary').first()));
  await page.waitForFunction(() => document.querySelector('footer.bar button[type="submit"]')?.disabled === false);
  assert.deepEqual(writes, []);
  const submitted = page.waitForRequest(request => request.method() === 'POST' && request.url().endsWith('/api/apps'));
  await save.click();
  const record = (await submitted).postDataJSON();
  assert.equal(record['config-overrides'], undefined);
  assert.deepEqual(record['device-overrides'], apps[0]['device-overrides']);
  assert.equal(record.cmd, 'game.exe');
});

test('the name of a monitor that is not connected can be cleared and typed over, also with a listed one', async t => {
  const listed = '\\\\.\\DISPLAY1', away = '\\\\.\\DISPLAY9';
  const { page } = await fixture(t, { apps: [{ uuid: 'one', name: 'One', 'display-output': away }],
    metadata: { capture_status: { displays: [{ display_name: listed, friendly_name: 'Desk monitor' }], virtual_display_configured: false } } });
  await page.goto(base + '/library/one');
  const field = page.getByLabel('Monitor name', { exact: true });
  await field.waitFor({ state: 'attached' });
  if (!await field.isVisible()) await page.locator('main details', { has: field }).first().locator(':scope > summary').click();
  assert.equal(await field.inputValue(), away);
  await field.fill('');
  assert.equal(await field.isVisible(), true, 'an empty name keeps its field');
  await field.pressSequentially(listed);
  assert.equal(await field.inputValue(), listed);
  assert(await focused(field), 'the field stays under the hands that type in it');
  const submitted = page.waitForRequest(request => request.method() === 'POST' && request.url().endsWith('/api/apps'));
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  assert.equal((await submitted).postDataJSON()['display-output'], listed);
});

test('Sessions and Clips turn rows into labelled blocks when the table has no room, and never hide a column', async t => {
  const now = Date.now();
  const session = { id: 's1', device: 'phone', device_name: 'Pixel 9', app_id: 3, app: 'Skybound', role: 'stream', transport: 'moonlight',
    codec: 'hevc', width: 2400, height: 1080, fps: 120, hdr: false, bitrate_kbps: 50_000, requested_bitrate_kbps: 50_000, mean_bitrate_kbps: 47_600,
    mean_fps: 119.4, p95_fps: 117.8, loss_percent: 0.04, end_reason: 'ended', end_detail: '', end_category: null,
    started_unix_ms: now - 3_840_000, ended_unix_ms: now - 120_000, duration_ms: 3_720_000 };
  const clip = { id: 'clip', app_title: 'Skybound', created_unix_ms: now - 240_000, duration_ms: 60_000, width: 2400, height: 1080, fps: 120,
    codec: 'hevc', hdr: false, container: 'mp4', size_bytes: 96_000_000, kind: 'replay', recovered: false };
  const used = { quota_used_bytes: 96_000_000, quota_limit_bytes: 20_000_000_000 };
  const { page } = await fixture(t, { api: (_, path) => ({
    '/api/sessions/history': { json: { status: true, limit: 200, days: 90, bytes: 1, sessions: [session, { ...session, id: 's2', app: 'Jade Circuit' }] } },
    '/api/dvr': { json: { state: 'armed', reason: 'none', ring_buffered_secs: 48, ring_capacity_secs: 60, recording: false, recording_elapsed_secs: 0,
      clips_dir_available: true, container: 'mp4', enabled: true, clips_dir: 'D:\\Clips', ...used } },
    '/api/dvr/clips': { json: { clips: [clip], next_cursor: null, ...used } },
  })[path] });
  for (const [route, caption] of [['/sessions', /./], ['/clips', /^Saved clips/]]) {
    await page.goto(base + route);
    const region = page.locator('main .scroll.stack').filter({ has: page.locator('caption', { hasText: caption }) });
    await region.waitFor();
    const seen = new Set();
    for (const width of [1440, 1280, 1160, 1024, 880, 390, 360]) {
      await page.setViewportSize({ width, height: 900 });
      if (width <= 860) await page.getByRole('navigation', { name: 'Tabs' }).waitFor();
      const look = await region.evaluate(node => ({
        room: node.clientWidth, hidden: node.scrollWidth - node.clientWidth,
        blocks: getComputedStyle(node.querySelector('tbody tr')).display === 'grid',
        labels: [...node.querySelectorAll('td[data-label]')].map(cell => getComputedStyle(cell, '::before').content),
      }));
      assert.equal(look.blocks, look.room <= 980, `${route} at ${width}px has ${look.room}px`);
      assert(look.hidden <= 1, `${route} at ${width}px hides ${look.hidden}px`);
      assert(look.labels.length > 0 && look.labels.every(label => look.blocks ? label.length > 2 && label !== 'none' : label === 'none'), 'labels show with the blocks');
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${route} at ${width}px`);
      seen.add(look.blocks);
    }
    assert.equal(seen.size, 2, `${route} was seen as a table and as blocks`);
  }
});

test('console motion is brief, turns off immediately, and Work stays opaque on narrow screens', async t => {
  const { page } = await fixture(t, { api: (_, endpoint) => endpoint === '/api/workstations'
    ? { json: { enabled: false, checks: [], background_mode: 'workstation', access: { revision: 1, profile: 'balanced', devices: [] } } }
    : null });
  await page.goto(base + '/workstations');
  await page.getByRole('heading', { name: 'Set up Workstation Mode' }).waitFor();
  const current = page.locator('nav a[aria-current=page]');
  const timings = () => current.evaluate(link => getComputedStyle(link).transitionDuration.split(',').map(parseFloat));
  assert((await timings()).every(seconds => seconds >= 0.1 && seconds <= 0.22), 'hover answers at once: ' + await timings());
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert((await timings()).every(seconds => seconds === 0));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('button', { name: 'Menu' }).click();
  assert.equal(await page.locator('aside nav').evaluate(node => getComputedStyle(node).animationName), 'none');
  await page.keyboard.press('Escape');
  await page.locator('summary', { hasText: 'Resource preference' }).click();
  assert.equal(await page.evaluate(() => document.getAnimations().length), 0);
  assert.equal(await page.evaluate(() => [...document.querySelectorAll('main, main *')].some(node => getComputedStyle(node).backdropFilter !== 'none')), false);
  assert.equal(await page.getByRole('button', { name: /^Start/ }).count(), 0);
});

test('Logs draws only the lines in view of 5000 and still reaches every one', async t => {
  const text = Array.from({ length: 5200 }, (_, i) =>
    `2026-12-18T10:00:00.${String(i).padStart(6, '0')}Z  ${i % 50 ? 'INFO' : 'WARN'} butterpollo::stream: line ${i}${i === 300 ? ' needle' : ''}${i === 4000 ? ' ' + 'x'.repeat(400) : ''}`).join('\n') + '\n';
  let more = '';
  const { page } = await fixture(t, {
    api: (_, path, request) => {
      if (path !== '/api/logs/tail') return null;
      if (new URL(request.url()).searchParams.get('offset') === '-1') return { json: { offset: text.length, text, reset: false, head: 'h' } };
      const chunk = more; more = '';
      return { json: { offset: text.length + chunk.length, text: chunk, reset: false } };
    },
  });
  await page.goto(base + '/logs');
  const log = page.getByRole('log', { name: 'Host log' });
  await log.getByText('line 5199', { exact: false }).waitFor();
  // The newest 5000 lines are kept, a few dozen are drawn, and the view follows the latest.
  assert(await log.locator('.line').count() < 200);
  const shown = () => log.evaluate(element => {
    const box = element.getBoundingClientRect();
    return [...element.querySelectorAll('.line')].filter(line => {
      const r = line.getBoundingClientRect();
      return r.bottom > box.top && r.top < box.bottom;
    }).map(line => line.textContent);
  });
  assert.match((await shown()).at(-1), /line 5199$/);
  more = '2026-12-18T10:00:01.000000Z  INFO butterpollo::stream: line 5200\n';
  await log.getByText('line 5200', { exact: false }).waitFor();
  assert.match((await shown()).at(-1), /line 5200$/);
  // The longest line sets the scroll width though it is not drawn.
  assert(await log.evaluate(element => element.scrollWidth > element.clientWidth + 1000));
  // A match far above the drawn lines is brought into view.
  await page.getByLabel('Search the log').fill('needle');
  await page.getByText('1 match', { exact: true }).waitFor();
  await page.keyboard.press('Enter');
  await log.locator('mark.current').waitFor();
  assert((await shown()).some(line => line.endsWith('line 300 needle')));
  assert.equal(await page.getByRole('switch', { name: 'Follow latest' }).isChecked(), false);
  // Scrolled to the top, the oldest kept line (5201 read, 5000 kept) is drawn.
  await log.evaluate(element => { element.scrollTop = 0; element.dispatchEvent(new Event('scroll')); });
  await page.waitForFunction(() => /line 201$/.test(document.querySelector('[role=log] .line')?.textContent ?? ''));
  // Where lines wrap, every line is drawn as before.
  await page.setViewportSize({ width: 480, height: 800 });
  await page.waitForFunction(() => document.querySelectorAll('[role=log] .line').length === 5000);
});
