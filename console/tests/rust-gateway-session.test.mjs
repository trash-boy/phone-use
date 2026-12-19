import assert from 'node:assert/strict';
import { fixtureImageBase64 } from './fixtures/screen-image.mjs';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, readdir, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';
import { encodeFrame, jsonPayload, FrameType as F } from './support/relay-protocol.mjs';
import {
  binary, contract, device, origin, token, until, harness, peer, ready, rejectUpgrade, sendEvent,
} from './helpers/rust-gateway.mjs';

// Session lifecycle: authentication, identities, browser-reported setup, manual commands, pair records and static files.
const unconfigured = {
  backend: 'openai', aiReady: false, model: null, build: 'dev', snapshotGuide: true, snapshotText: true,
  modelReady: false, bridgeRequired: false, bridgeReady: null,
  observationMode: 'ocr', ocrRequired: true, ocrReady: null, ocrStatus: 'notConfigured',
};

contract('device degradation reaches HTTP summary and fleet while safe observations remain dispatchable', async t => {
  const app = await harness(t), s = await app.session();
  const usb = await peer(t, s); await ready(app, s);
  usb.event({ type: 'state', state: 'degraded', message: 'fixture AX unavailable', detail: { prepare: false } });
  const route = `/api/sessions/${s.id}`;
  await until(async () => (await (await app.api(route, s.token)).json()).ready === false);
  const fleet = await (await app.api('/api/fleet')).json();
  assert.equal(fleet.devices.find(d => d.id === s.id).ready, false);
  assert.equal((await app.api(route + '/preview', s.token)).status, 200);
  assert.equal(usb.requests.filter(r => r.request?.op === 'tap').length, 0);
  usb.event({ type: 'ready' });
  await ready(app, s);
  assert.equal((await (await app.api('/api/fleet')).json()).devices.find(d => d.id === s.id).ready, true);
});

contract('preview avoids accessibility snapshots and observation bounds slow element reads', async t => {
  const app = await harness(t, { FIXTURE_ELEMENTS_DELAY_MS: '4000' });
  const s = await app.session(); await peer(t, s); await ready(app, s);
  const route = `/api/sessions/${s.id}`;
  const preview = await app.api(route + '/preview', s.token);
  assert.equal(preview.status, 200);
  const frame = await preview.json(); assert.equal(frame.imageBase64, fixtureImageBase64);
  const stats = await (await app.api(route + '/command', s.token, { requestId: 'counts', deviceId: s.deviceId, tool: 'phone_status' })).json();
  assert.deepEqual(JSON.parse(stats.text).counts, { screenshot: 1, list_elements: 0, launch_app: 0, terminate_app: 0, press_button: 0 });
  const observation = await (await app.api(route + '/screen', s.token)).json();
  assert.equal(observation.imageBase64, fixtureImageBase64); assert.ok(observation.elementsError);
  assert.ok(observation.timings.elementsMs >= 1000 && observation.timings.elementsMs < 3000, JSON.stringify(observation.timings));
  t.diagnostic(`slow 4000 ms element fixture returned after ${observation.timings.elementsMs} ms; preview used zero element reads`);
});

contract('Rust entry point preserves auth, normalized identities, setup, screenshots and command deduplication', async t => {
  const app = await harness(t);
  assert.deepEqual(await (await app.api('/api/config')).json(), unconfigured);
  assert.equal((await app.api('/api/sessions', 'bad', { device })).status, 401);
  assert.equal((await app.api('/api/config', token, undefined, { Origin: 'https://evil.test' })).status, 403);
  const s = await app.session({ device: { ...device, serialNumber: device.serialNumber.replace('-', '').toLowerCase() + '\0\0' } });
  assert.equal(s.deviceId, device.serialNumber);
  const usb = await peer(t, s); await ready(app, s);
  const route = `/api/sessions/${s.id}`;
  const command = { requestId: 'once', deviceId: s.deviceId, tool: 'phone_tap', args: { x: 5, y: 7 } };
  const responses = await Promise.all(Array.from({ length: 5 }, () => app.api(route + '/command', s.token, command).then(r => r.json())));
  assert.ok(responses.every(r => JSON.parse(r.text).taps === 1));
  // Permanent input aliases share the canonical request fingerprint and cannot replay an action.
  const legacy = await (await app.api(route + '/command', s.token, { ...command, tool: 'iphone_tap' })).json();
  assert.deepEqual(legacy, responses[0]);
  assert.equal(JSON.parse(legacy.text).taps, 1);
  const echo = JSON.parse(responses[0].text);
  assert.deepEqual(echo.request, { op: 'tap', x: 5, y: 7 }, 'the browser receives the plain protocol request');
  assert.equal(echo.envelope.lang, 'en'); assert.equal(echo.envelope.timeoutMs, 45000);
  assert.equal((await app.api(route + '/command', s.token, { ...command, args: { x: 6, y: 7 } })).status, 409);
  assert.equal((await app.api(route + '/command', s.token, { ...command, requestId: 'foreign', deviceId: 'a'.repeat(40) })).status, 409);
  assert.equal((await app.api(route + '/command', s.token, { ...command, requestId: 'invalid', args: { x: 1, y: 2, extra: true } })).status, 400);
  const image = await (await app.api(route + '/screen', s.token)).json(); assert.equal(image.imageBase64, fixtureImageBase64); assert.equal(image.deviceId, device.serialNumber);
  // Setup runs in the browser; the gateway only reflects its progress events.
  assert.equal((await app.api(route + '/setup', s.token, {})).status, 404);
  usb.event({ type: 'setup', state: 'running', step: 'ddi', progress: 0.5, transcript: 'Mounting the developer disk image' });
  await until(async () => (await (await app.api(route, s.token)).json()).setup.state === 'running');
  usb.event({ type: 'setup', state: 'complete' });
  const done = await (await app.api(route, s.token)).json();
  await until(async () => (await (await app.api(route, s.token)).json()).setup.state === 'complete');
  assert.equal(done.ready, true);
  assert.equal((await app.api(route, s.token, undefined, {}, 'DELETE')).status, 200);
  assert.equal((await app.api(route, s.token)).status, 404);
});

contract('pair records are stored per account through the service channel and reused by the next browser', async t => {
  const app = await harness(t);
  const record = { udid: device.serialNumber, hostId: 'fixture-host', pairRecordBase64: Buffer.from('fixture plist').toString('base64') };
  const s = await app.session(), usb = await peer(t, s); await ready(app, s);
  assert.deepEqual(await usb.service({ service: 'pairRecord.get' }), { ok: true, result: { record: null } });
  assert.deepEqual(await usb.service({ service: 'pairRecord.put', record }), { ok: true, result: { stored: true } });
  assert.equal((await app.api('/api/sessions', token, { device })).status, 409, 'one live session per device');
  usb.ws.close(); await once(usb.ws, 'close');
  await until(async () => (await app.api(`/api/sessions/${s.id}`, s.token)).status === 404);
  const resumed = await app.session(); const next = await peer(t, resumed); await ready(app, resumed);
  assert.notEqual(resumed.id, s.id);
  assert.deepEqual((await next.service({ service: 'pairRecord.get' })).result.record, record);
  const files = await readdir(path.join(app.dir, 'runtime', 'pair-records'), { recursive: true });
  for (const file of files.filter(name => name.endsWith('.json'))) {
    const name = path.basename(file);
    assert.ok(!name.includes(device.serialNumber) && !file.includes(token), 'paths carry no identifiers or secrets');
    assert.ok((await readFile(path.join(app.dir, 'runtime', 'pair-records', file), 'utf8')).includes('fixture-host'));
  }
  assert.match((await next.service({ service: 'wdaSign' })).error, /^apple_signin_required:/);
  assert.match((await next.service({ service: 'fetch', url: 'http://127.0.0.1:1/' })).error, /not allowed/);
});

contract('Rust serves built frontend and excludes secrets, traversal and unsupported files', async t => {
  const app = await harness(t);
  const page = await fetch(app.base + '/'); assert.equal(page.status, 200); assert.match(page.headers.get('content-type'), /text\/html/);
  const html = await page.text(); assert.match(html, /assets\//);
  const asset = html.match(/src="([^"]+\.js)"/)[1]; assert.equal((await fetch(new URL(asset, app.base + "/"))).status, 200);
  const head = await fetch(app.base + '/', { method: 'HEAD' }); assert.equal(head.status, 200); assert.equal(await head.text(), '');
  for (const url of ['/.env', '/%2eenv', '/assets/missing.js', '/api/missing', '/%2e%2e%2fCargo.toml']) assert.equal((await fetch(app.base + url)).status, 404, url);
});

contract('command results remain retired after cache eviction', async t => {
  const app = await harness(t);
  const s = await app.session(); await peer(t, s); await ready(app, s);
  const route = `/api/sessions/${s.id}/command`;
  const command = { deviceId: s.deviceId, tool: 'phone_status' };
  assert.equal((await app.api(route, s.token, { ...command, requestId: 'original' })).status, 200);
  for (let i = 0; i < 256; i++) assert.equal((await app.api(route, s.token, { ...command, requestId: `evict-${i}` })).status, 200);
  const expired = await app.api(route, s.token, { ...command, requestId: 'original' });
  assert.equal(expired.status, 409); assert.match((await expired.json()).error, /cannot be replayed/);
});

contract('Rust serves WASM GET and HEAD with streaming MIME and rejects missing modules', async t => {
  const app = await harness(t);
  const files = await readdir(fileURLToPath(new URL('../dist/assets', import.meta.url)));
  const wasm = files.find(name => name.endsWith('.wasm'));
  assert.ok(wasm, 'production build must contain a real WASM module');
  const route = '/assets/' + wasm;
  const response = await fetch(app.base + route);
  assert.equal(response.status, 200);
  assert.equal(response.headers.get('content-type'), 'application/wasm');
  const bytes = new Uint8Array(await response.arrayBuffer());
  assert.deepEqual([...bytes.slice(0, 4)], [0, 97, 115, 109]);
  const head = await fetch(app.base + route, { method: 'HEAD' });
  assert.equal(head.headers.get('content-type'), 'application/wasm');
  assert.equal(Number(head.headers.get('content-length')), bytes.length);
  assert.equal(await head.text(), '');
  assert.equal((await fetch(app.base + '/assets/missing.wasm')).status, 404);
});

contract('session creation authenticates, checks the exact origin and validates the device and body', async t => {
  const app = await harness(t);
  assert.equal((await app.api('/api/sessions', 'bad', { device })).status, 401);
  assert.equal((await app.api('/api/sessions', token, { device }, { Origin: 'http://evil' })).status, 403);
  assert.equal((await app.api('/api/sessions', token, { device: { ...device, vendorId: 1 } })).status, 400);
  assert.equal((await app.api('/api/sessions', token, { device: { ...device, serialNumber: '../../escape' } })).status, 400);
  assert.equal((await app.api('/api/sessions', token, null)).status, 400);
  assert.ok(!app.logs().includes('event=native_started'));
});

contract('two sessions get isolated executors and tokens and close independently', async t => {
  const app = await harness(t);
  const otherDevice = { ...device, serialNumber: '00008110-001234567890002E' };
  const first = await app.session(), second = await app.session({ device: otherDevice });
  const a = await peer(t, first), b = await peer(t, second, otherDevice);
  await ready(app, first); await ready(app, second);
  assert.equal((await app.api(`/api/sessions/${second.id}/command`, second.token, { requestId: 'b-only', deviceId: second.deviceId, tool: 'phone_status' })).status, 200);
  assert.equal(a.requests.length, 0, 'commands reach only their own browser'); assert.equal(b.requests.length, 1);
  assert.equal(await rejectUpgrade(first.relayUrl), 409, 'a second relay for the same session is refused');
  assert.equal((await app.api(`/api/sessions/${first.id}`, second.token)).status, 401);
  const route = `/api/sessions/${first.id}/command`;
  assert.equal((await app.api(route, first.token, { requestId: 'power', deviceId: first.deviceId, tool: 'phone_press_button', args: { button: 'power' } })).status, 400);
  const screen = await (await app.api(`/api/sessions/${first.id}/screen`, first.token)).json();
  assert.equal(screen.imageBase64, fixtureImageBase64);
  assert.equal(screen.caption, 'fixture points 390×844');
  assert.equal(JSON.parse(screen.elementsText).request.op, 'observe');
  assert.equal(JSON.parse(screen.elementsText).request.limit, 80);
  a.ws.close(); await once(a.ws, 'close');
  await until(async () => (await app.api(`/api/sessions/${first.id}`, first.token)).status === 404);
  assert.equal((await app.api(`/api/sessions/${second.id}/command`, second.token, { requestId: 'alive', deviceId: second.deviceId, tool: 'phone_status' })).status, 200);
});

for (const padding of ['', '\0'.repeat(16)]) {
  contract(`raw24${padding ? ' NUL-padded' : ''} identities normalize across hello and commands`, async t => {
    const app = await harness(t);
    const rawDevice = { ...device, serialNumber: device.serialNumber.replace('-', '').toLowerCase() + padding };
    const first = await app.session({ device: rawDevice });
    assert.equal(first.deviceId, device.serialNumber);
    const usb = await peer(t, first, rawDevice); await ready(app, first);
    const command = await app.api(`/api/sessions/${first.id}/command`, first.token, { requestId: 'raw-device', deviceId: rawDevice.serialNumber, tool: 'phone_status' });
    assert.equal(command.status, 200);
    assert.equal(usb.requests.length, 1);
    assert.equal((await app.api('/api/sessions', token, { device })).status, 409, 'the device has an active session');
  });
}

contract('concurrent session creation for one device yields a single session', async t => {
  const app = await harness(t);
  const responses = await Promise.all([app.api('/api/sessions', token, { device }), app.api('/api/sessions', token, { device })]);
  assert.deepEqual(responses.map(r => r.status).sort(), [201, 409]);
});

contract('an iPhone is not ready until its browser reports it, and /api/sessions shows the reported state', async t => {
  const app = await harness(t), s = await app.session();
  const usb = await peer(t, s, device, { ready: false });
  const listed = async () => (await (await app.api('/api/sessions')).json()).sessions.find(x => x.id === s.id);
  await until(async () => (await listed())?.state === 'connecting');
  assert.equal((await listed()).ready, false);
  usb.event({ type: 'state', state: 'pairing', message: 'Tap Trust on the iPhone' });
  await until(async () => (await listed()).state === 'pairing');
  const snapshot = await (await app.api(`/api/sessions/${s.id}`, s.token)).json();
  assert.equal(snapshot.device.message, 'Tap Trust on the iPhone'); assert.equal(snapshot.ready, false);
  const pending = app.api(`/api/sessions/${s.id}/command`, s.token, { requestId: 'waits', deviceId: s.deviceId, tool: 'phone_status' });
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.equal(usb.requests.length, 0, 'nothing is sent before the device is ready');
  usb.event({ type: 'ready', detail: { model: 'iPhone fixture' } });
  assert.equal((await pending).status, 200);
  assert.equal((await listed()).ready, true); assert.equal((await listed()).state, 'ready');
  usb.event({ type: 'busy', busy: true, reason: 'local user' });
  await until(async () => (await listed()).busy === true);
  usb.event({ type: 'state', state: 'Bad State!' });
  await once(usb.ws, 'close');
  await until(async () => (await app.api(`/api/sessions/${s.id}`, s.token)).status === 404);
});

contract('relay URL follows the configured HTTPS public base URL', async t => {
  const app = await harness(t, { PUBLIC_BASE_URL: 'https://control.example.test' });
  const s = await app.session();
  assert.equal(new URL(s.relayUrl).origin, 'wss://control.example.test');
  assert.equal(new URL(s.relayUrl).pathname, '/ios/device/ws');
});

contract('gateway refuses to start without a controller secret and never prints it', async t => {
  const dir = await mkdtemp(path.join(tmpdir(), 'rust-gateway-entry-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const missing = spawn(binary, [], { cwd: dir, env: { ...process.env, CONTROL_ACCESS_TOKEN: '', PORT: '0', RUNTIME_DIR: path.join(dir, 'runtime') } });
  let stderr = ''; missing.stderr.on('data', bytes => { stderr += bytes; });
  const [code] = await once(missing, 'exit');
  assert.notEqual(code, 0); assert.match(stderr, /CONTROL_ACCESS_TOKEN required/);
  const app = await harness(t);
  assert.deepEqual(await (await fetch(app.base + '/api/config')).json(), unconfigured);
  assert.ok(!app.output().includes(token) && !app.logs().includes(token));
});

contract('unconfigured AI rejects tasks explicitly while manual control stays available', async t => {
  const app = await harness(t), s = await app.session(); await peer(t, s); await ready(app, s);
  const result = await app.api(`/api/sessions/${s.id}/tasks`, s.token, { instruction: 'go' });
  assert.equal(result.status, 503); assert.match((await result.json()).error, /AI is not configured/);
  assert.equal((await app.api(`/api/sessions/${s.id}/command`, s.token, { requestId: 'manual-no-ai', deviceId: s.deviceId, tool: 'phone_status' })).status, 200);
});

contract('static files serve the SPA through GET and HEAD and refuse symlinks, traversal and API paths', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'rust-gateway-static-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  await mkdir(path.join(root, 'assets'));
  await writeFile(path.join(root, 'index.html'), '<title>Console</title>');
  await writeFile(path.join(root, 'assets', 'app.js'), 'export {}');
  await symlink('/etc/passwd', path.join(root, 'leak.txt'));
  const app = await harness(t, { WEB_DIST_DIR: root });
  for (const route of ['/', '/console/session']) {
    const response = await fetch(app.base + route);
    assert.equal(response.status, 200, route); assert.match(await response.text(), /Console/);
  }
  const head = await fetch(app.base + '/', { method: 'HEAD' });
  assert.equal(head.status, 200); assert.equal(await head.text(), '');
  assert.equal((await fetch(app.base + '/assets/app.js')).headers.get('content-type'), 'text/javascript; charset=utf-8');
  for (const route of ['/assets/missing.js', '/leak.txt', '/%2e%2e%2fsecret', '/api/missing']) assert.equal((await fetch(app.base + route)).status, 404, route);
  assert.notEqual((await fetch(app.base + '/ios/device/ws')).status, 200, 'the relay route is never a static file');
  assert.equal((await fetch(app.base + '/api/sessions', { method: 'POST', body: '{}' })).status, 401);
  assert.equal((await fetch(app.base + '/api/config')).status, 200);
});

contract('binary screen route returns the latest frame bytes with session auth and no caching', async t => {
  const app = await harness(t), s = await app.session();
  const route = `/api/sessions/${s.id}/screen.jpg`;
  assert.equal((await app.api(route, 'wrong-token')).status, 401);
  assert.equal((await app.api(route, token)).status, 401, 'the controller secret is not a session credential');
  await peer(t, s); await ready(app, s);
  const response = await app.api(route, s.token);
  assert.equal(response.status, 200, await response.clone().text());
  assert.equal(response.headers.get('cache-control'), 'no-store');
  // The fixture frame is a PNG; real captures are JPEG and are labelled image/jpeg.
  assert.equal(response.headers.get('content-type'), 'image/png');
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), Buffer.from(fixtureImageBase64, 'base64'));
  // The JSON preview is unchanged and shows the same frame.
  const preview = await (await app.api(`/api/sessions/${s.id}/preview`, s.token)).json();
  assert.equal(preview.imageBase64, fixtureImageBase64);
  // `?image=0` keeps the metadata but leaves the picture to screen.jpg.
  const lean = await (await app.api(`/api/sessions/${s.id}/preview?image=0`, s.token)).json();
  assert.equal(lean.imageBase64, undefined);
  assert.equal(lean.caption, preview.caption);
  assert.equal((await app.api(`/api/sessions/${s.id}`, s.token, undefined, {}, 'DELETE')).status, 200);
  assert.equal((await app.api(route, s.token)).status, 404);
});

contract('relay accepts the session token from an Authorization header or a subprotocol instead of the URL', async t => {
  const app = await harness(t);
  const bare = url => { const u = new URL(url); u.searchParams.delete('token'); return u.toString(); };
  const hello = ws => ws.send(encodeFrame({ type: F.DeviceHello, payload: jsonPayload(device) }));
  const viaHeader = await app.session();
  const header = new WebSocket(bare(viaHeader.relayUrl), { origin, headers: { Authorization: `Bearer ${viaHeader.token}` } });
  t.after(() => header.terminate());
  await once(header, 'open'); hello(header); sendEvent(header, viaHeader.deviceId, { type: 'ready' }); await ready(app, viaHeader);
  await (await app.api(`/api/sessions/${viaHeader.id}`, viaHeader.token, undefined, {}, 'DELETE')).text();
  const viaProtocol = await app.session();
  const protocol = new WebSocket(bare(viaProtocol.relayUrl), ['ictl.relay', `ictl.token.${viaProtocol.token}`], { origin });
  t.after(() => protocol.terminate());
  await once(protocol, 'open');
  assert.equal(protocol.protocol, 'ictl.relay');
  hello(protocol); sendEvent(protocol, viaProtocol.deviceId, { type: 'ready' }); await ready(app, viaProtocol);
  const wrong = new WebSocket(bare(viaProtocol.relayUrl), ['ictl.relay', 'ictl.token.wrong'], { origin });
  const [, response] = await once(wrong, 'unexpected-response');
  assert.equal(response.statusCode, 401);
});

for (const signal of ['SIGTERM', 'SIGKILL']) {
  contract(`${signal} leaves no named session uploads, even after restarting the same gateway`, async t => {
    const temp = await mkdtemp(path.join(tmpdir(), 'rust-gateway-shutdown-'));
    t.after(() => rm(temp, { recursive: true, force: true }));
    const runtime = path.join(temp, 'runtime');
    const uploads = path.join(temp, 'uploads');
    await mkdir(uploads);
    const old = path.join(uploads, 'ictl-legacy');
    await mkdir(old);
    await writeFile(path.join(old, 'unrelated'), 'keep');
    const env = {TMPDIR:uploads, RUNTIME_DIR:runtime};
    const app = await harness(t, env);
    const check = async () => {
      assert.deepEqual(await readdir(uploads), ['ictl-legacy']);
      assert.deepEqual(await readdir(old), ['unrelated']);
      assert.equal(await readFile(path.join(old, 'unrelated'), 'utf8'), 'keep');
    };
    for (let i = 0; i < 8; i++) {
      const s = await app.session({ device: { ...device, serialNumber: `00008110-${i.toString(16).padStart(16, '0')}` } });
      const response = await app.api(`/api/sessions/${s.id}/attachments`, s.token, {
        name:'synthetic.png', mimeType:'image/png', dataBase64:fixtureImageBase64,
      });
      assert.equal(response.status, 201);
      assert.equal((await response.json()).size, Buffer.from(fixtureImageBase64,'base64').length);
    }
    assert.equal((await (await app.api('/api/sessions')).json()).sessions.length,8);
    await check();
    const exited = once(app.process, 'close', { signal: AbortSignal.timeout(10000) });
    app.process.kill(signal);
    assert.deepEqual(await exited, signal === 'SIGTERM' ? [0,null] : [null,'SIGKILL']);
    await check();
    const second = await harness(t,env);
    assert.deepEqual((await (await second.api('/api/sessions')).json()).sessions, []);
    await check();
  });
}
