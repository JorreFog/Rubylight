// Walks every console page of a running host in Chromium: each must render without script errors,
// failed requests or horizontal overflow, on a desktop and a phone. Screenshots go to OUT.
//   node console.cjs https://127.0.0.1:48524 OUT_DIR
const {chromium} = require('playwright');
const fs = require('node:fs'), path = require('node:path');
const [base, out] = process.argv.slice(2);
if (!base || !out) { console.error('usage: console.cjs URL OUT_DIR'); process.exit(2); }
const pages = ['/', '/library', '/library/import', '/stream', '/devices', '/workstations', '/sessions', '/clips', '/settings', '/logs', '/help', '/troubleshoot', '/tokens', '/webhooks'];
(async () => {
  fs.mkdirSync(out, {recursive: true});
  const browser = await chromium.launch();
  let bad = 0;
  for (const [form, viewport] of [['desktop', {width: 1440, height: 900}], ['phone', {width: 390, height: 844}]]) {
    const context = await browser.newContext({ignoreHTTPSErrors: true, viewport, reducedMotion: 'reduce'});
    const page = await context.newPage();
    let problems = [];
    page.on('pageerror', e => problems.push('script: ' + e.message));
    page.on('response', r => { if (r.status() >= 400) problems.push(`${r.status()} ${new URL(r.url()).pathname}`); });
    await page.goto(base + '/login');
    await page.getByLabel('Username', {exact: true}).fill('test');
    await page.getByLabel('Password', {exact: true}).fill(process.env.BUTTERPOLLO_TEST_PASSWORD || 'rust-smoke-only');
    await page.getByRole('button', {name: 'Sign in', exact: true}).click();
    await page.waitForURL(url => !url.pathname.startsWith('/login'), {timeout: 10000});
    problems = [];
    for (const route of pages) {
      await page.goto(base + route); await page.waitForTimeout(700);
      const {overflow, text} = await page.evaluate(() => ({overflow: document.documentElement.scrollWidth - innerWidth, text: document.querySelector('main')?.innerText.length ?? 0}));
      if (overflow > 0) problems.push(`overflow ${overflow}px`);
      if (text < 20) problems.push('no content');
      await page.screenshot({path: path.join(out, `${form}${route.replaceAll('/', '-') === '-' ? '-overview' : route.replaceAll('/', '-')}.png`), fullPage: true});
      console.log(problems.length ? 'FAIL' : 'PASS', form, route, problems.join('; ')); bad += problems.length; problems = [];
    }
    await context.close();
  }
  await browser.close(); process.exit(bad ? 1 : 0);
})().catch(e => { console.error('FAIL', e.message); process.exit(1); });
