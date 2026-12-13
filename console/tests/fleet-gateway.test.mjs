// A real Chromium page, built WASM and gateway. Only the USB peer is simulated.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { createServer } from 'node:net';
import { chromium } from 'playwright';
import { contract, harness, origin, peer, ready, token } from './helpers/rust-gateway.mjs';

contract('fleet browser recovers when the gateway cache changes between the card and the download', async t => {
  // The gateway needs its own origin before startup to serve the module scripts.
  const listener = createServer().listen(0, '127.0.0.1');
  await once(listener, 'listening');
  const { port } = listener.address();
  await new Promise(resolve => listener.close(resolve));
  const app = await harness(t, {
    PORT: String(port), ALLOWED_ORIGINS: `${origin},http://127.0.0.1:${port}`, AI_OBSERVATION: 'image',
  });
  const session = await app.session();
  const phone = await peer(t, session);
  await ready(app, session);
  const capture = async () => {
    const response = await app.api(`/api/sessions/${session.id}/screen`, session.token);
    assert.equal(response.status, 200);
    await response.arrayBuffer();
  };
  await capture();
  const chrome = process.env.CHROME_BIN || (process.platform === 'darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : undefined);
  const browser = await chromium.launch({ headless: true,
    ...(chrome && existsSync(chrome) ? { executablePath: chrome } : {}),
  });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.addInitScript(token => localStorage.setItem('phone-use.access-token', JSON.stringify({
    token, expiresAt: Date.now() + 86400000,
  })), token);
  const downloads = [];
  page.on('response', response => {
    if (response.url().endsWith('/frame.jpg')) downloads.push({
      status: response.status(), expected: response.request().headers()['if-match'], actual: response.headers().etag,
    });
  });
  // Advance the frame once, after the first If-Match has already been chosen.
  await page.route('**/frame.jpg', async route => {
    await capture();
    await route.continue();
  }, { times: 1 });
  await page.goto(app.base + '/console');
  await page.waitForFunction(() => document.querySelector('.fleet-frame img')?.naturalWidth > 0);
  assert.deepEqual(downloads.map(r => r.status), [412, 200]);
  assert.ok(downloads[0].expected && downloads[1].expected);
  assert.notEqual(downloads[0].expected, downloads[1].expected);
  assert.equal(downloads[1].expected, downloads[1].actual);
  assert.equal(phone.requests.filter(r => ['screenshot','observe'].includes(r.op)).length, 2,
    'watching cached images must not cause another device capture');
  phone.ws.close();
  await page.locator('.fleet-card').waitFor({ state: 'detached' });
});
