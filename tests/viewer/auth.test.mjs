import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, readFile, rm } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// The browser job supplies an embedded build. Offline framing tests need neither npm nor a listener.
test('viewer form/token login, console assets and unchanged host routes in Chromium', { skip: !process.env.RUST_VIEWER_BIN, timeout: 60000 }, async t => {
  const { chromium } = await import('../../browser-control/node_modules/playwright/index.mjs');
  const dir = await mkdtemp(join(tmpdir(), 'f4-viewer-'));
  const data = join(dir, 'data');
  await mkdir(data);
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (/^(PHONE_USE_|ICTL_|LLM_|CONTROL_ACCESS_TOKEN|GATEWAY_|WEB_DIST_DIR)/.test(key)) delete env[key];
  }
  Object.assign(env, { PHONE_USE_LANG: 'en', PHONE_USE_VIEWER_CODEC: 'mjpeg' });
  for (const key of ['XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_RUNTIME_DIR']) {
    env[key] = join(dir, key);
    await mkdir(env[key], { mode: 0o700 });
  }
  const proc = spawn(process.env.RUST_VIEWER_BIN, ['--data-dir', data, '--socket', join(dir, 'none.sock'), 'viewer', '--port', '0', '--tls', 'off'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let logs = '';
  proc.stdout.on('data', b => { logs += b; });
  proc.stderr.on('data', b => { logs += b; });
  t.after(async () => {
    if (proc.exitCode === null && proc.signalCode === null) { const exited = once(proc, 'exit'); proc.kill('SIGTERM'); await exited; }
    await rm(dir, { recursive: true, force: true });
  });
  const deadline = Date.now() + 20000;
  while (!/http:\/\/127\.0\.0\.1:(\d+)\//.test(logs)) {
    assert.equal(proc.exitCode, null, logs);
    assert.ok(Date.now() < deadline, logs);
    await new Promise(r => setTimeout(r, 50));
  }
  const port = logs.match(/http:\/\/127\.0\.0\.1:(\d+)\//)[1];
  const base = `http://127.0.0.1:${port}`;
  const token = JSON.parse(await readFile(join(data, 'viewer-tokens.json'), 'utf8')).find(t => t.name === 'owner').token;
  const chrome = process.env.CHROME_BIN || (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : undefined);
  const browser = await chromium.launch({ headless: true, ...(chrome && existsSync(chrome) ? { executablePath: chrome } : {}) });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(() => {
    window.cspErrors = [];
    document.addEventListener('securitypolicyviolation', e => window.cspErrors.push(e.violatedDirective));
  });
  assert.equal((await page.goto(base)).status(), 401);
  assert.equal(await page.locator('form[action="/login"]').count(), 1);
  await page.locator('#token').fill('wrong-token');
  await Promise.all([page.waitForNavigation(), page.locator('#submit').click()]);
  assert.equal(await page.locator('.err').count(), 1);
  await page.locator('#token').fill(token);
  await Promise.all([page.waitForURL(`${base}/console/`), page.locator('#submit').click()]);
  await page.locator('.app.fleet').waitFor();
  assert.equal(await page.evaluate(() => window.__PHONE_USE_CONSOLE__), true);
  const cookie = (await context.cookies()).find(c => c.name === `ictl_viewer_${port}`);
  assert.ok(cookie.httpOnly && cookie.sameSite === 'Strict');
  assert.notEqual(cookie.value, token);
  assert.deepEqual(errors, []);
  assert.deepEqual(await page.evaluate(() => window.cspErrors), []);
  const assets = await page.locator('script[src]').evaluateAll(nodes => nodes.map(n => n.src));
  assert.ok(assets.some(src => src.includes('/console/assets/')));
  for (const src of assets) assert.equal((await context.request.get(src)).status(), 200);
  assert.equal((await context.request.get(`${base}/console/api/fleet`)).status(), 200);
  assert.equal((await context.request.get(`${base}/api/agent/backends`)).status(), 200);
  // The host had no logout handler before F4; preserve its response and cookie behavior.
  assert.equal((await context.request.get(`${base}/logout`)).status(), 404);
  assert.equal((await context.request.get(`${base}/console/api/fleet`)).status(), 200);
  await context.clearCookies();
  assert.equal((await context.request.get(`${base}/console/api/fleet`)).status(), 401);
  await page.goto(`${base}/?token=${encodeURIComponent(token)}`);
  await page.waitForURL(`${base}/console/`);
  await page.locator('.app.fleet').waitFor();
  assert.equal(new URL(page.url()).search, '');
  assert.deepEqual(errors, []);
});
