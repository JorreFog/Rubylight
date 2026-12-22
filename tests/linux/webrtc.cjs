// Streams the desktop to a browser tab: signs in at BASE, opens the stream page, starts the desktop
// and checks that new pictures arrive and that they move.
//   node webrtc.cjs https://127.0.0.1:48524 OUT_DIR [SECONDS]
const {chromium} = require('playwright');
const fs = require('node:fs'), path = require('node:path');
const [base, out, seconds = '8'] = process.argv.slice(2);
if (!base || !out) { console.error('usage: webrtc.cjs URL OUT_DIR [SECONDS]'); process.exit(2); }
(async () => {
  fs.mkdirSync(out, {recursive: true});
  const browser = await chromium.launch({args: ['--autoplay-policy=no-user-gesture-required']});
  const page = await (await browser.newContext({ignoreHTTPSErrors: true, viewport: {width: 1440, height: 900}})).newPage();
  page.on('pageerror', e => console.log('script error:', e.message));
  page.on('console', m => { if (m.type() === 'error') console.log('console:', m.text()); });
  page.on('response', async r => { if (r.status() >= 400) console.log(r.status(), new URL(r.url()).pathname, (await r.text().catch(() => '')).slice(0, 300)); });
  await page.addInitScript(() => {
    const Real = RTCPeerConnection; window.peers = [];
    window.RTCPeerConnection = function (...a) { const p = new Real(...a); window.peers.push(p); return p; };
    window.RTCPeerConnection.prototype = Real.prototype; Object.setPrototypeOf(window.RTCPeerConnection, Real);
  });
  await page.goto(base + '/login');
  await page.getByLabel('Username', {exact: true}).fill('test');
  await page.getByLabel('Password', {exact: true}).fill(process.env.BUTTERPOLLO_TEST_PASSWORD || 'rust-smoke-only');
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  await page.waitForURL(url => !url.pathname.startsWith('/login'), {timeout: 10000});
  await page.goto(base + '/stream'); await page.waitForTimeout(1500);
  await page.screenshot({path: path.join(out, 'stream-page.png')});
  // Before it is asked for its games, the page only offers to connect.
  const main = page.getByRole('main'), start = main.getByRole('button', {name: /^Stream/}).first();
  const connect = main.getByRole('button', {name: 'Connect', exact: true});
  await start.or(connect).first().waitFor({timeout: 10000});
  if (await connect.isVisible()) await connect.click();
  await start.waitFor({timeout: 10000});
  const choose = async (label, wanted) => {
    const list = page.getByLabel(label, {exact: true}), names = await list.locator('option').allInnerTexts();
    const name = names.find(n => n.includes(wanted)); if (!name) throw new Error(`${label} offers no ${wanted}: ${names}`);
    await list.selectOption({label: name});
  };
  await choose('Codec', process.env.RL_CODEC || 'H.264'); await choose('Resolution', process.env.RL_SIZE || '720');
  await start.click({timeout: 5000});
  const video = page.locator('video').first(); await video.waitFor({state: 'attached', timeout: 15000});
  const state = () => page.evaluate(async () => {
    const v = document.querySelector('video'), c = document.createElement('canvas'); c.width = 64; c.height = 36;
    const g = c.getContext('2d'); if (v?.videoWidth) g.drawImage(v, 0, 0, 64, 36);
    const stats = []; for (const p of window.peers) for (const s of (await p.getStats()).values()) if (s.type === 'inbound-rtp') stats.push({kind: s.kind, frames: s.framesDecoded, fps: s.framesPerSecond, lost: s.packetsLost, energy: s.totalAudioEnergy, samples: s.totalSamplesReceived, concealed: s.concealedSamples, decoder: s.decoderImplementation});
    return {width: v?.videoWidth, height: v?.videoHeight, pixels: [...g.getImageData(0, 0, 64, 36).data], stats};
  });
  await page.waitForFunction(() => document.querySelector('video')?.videoWidth > 0, null, {timeout: 20000}).catch(() => console.log('no picture within 20 s'));
  await page.waitForTimeout(1500);
  const before = await state(); await page.waitForTimeout(Number(seconds) * 1000); const after = await state();
  await page.screenshot({path: path.join(out, 'streaming.png')});
  const moved = before.pixels.filter((v, i) => Math.abs(v - after.pixels[i]) > 16).length;
  const kind = (s, k) => s.stats.find(x => x.kind === k) ?? {};
  const fps = (kind(after, 'video').frames - kind(before, 'video').frames) / Number(seconds), energy = kind(after, 'audio').energy - kind(before, 'audio').energy;
  console.log(JSON.stringify({size: [after.width, after.height], fps, moved, sound_energy: energy, video: kind(after, 'video'), audio: kind(after, 'audio')}));
  await browser.close();
  const ok = fps > 20 && moved > 100 && energy > 0; console.log(ok ? 'PASS' : 'FAIL'); process.exit(ok ? 0 : 1);
})().catch(e => { console.error('FAIL', e.message); process.exit(1); });
