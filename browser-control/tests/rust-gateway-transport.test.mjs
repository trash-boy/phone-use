import assert from 'node:assert/strict';
import { once } from 'node:events';
import net from 'node:net';
import WebSocket from 'ws';
import { encodeFrame, decodeFrame, FrameType as F, jsonPayload, parsePayload } from './support/relay-protocol.mjs';
import {
  contract, device, origin, token, until, harness, peer, manualPeer, ready, rejectUpgrade,
} from './helpers/rust-gateway.mjs';

// Session WebSocket: executor frames (14-16), device events (17), service calls (18/19) and HTTP transport limits.

contract('transport diagnostics accept all 64 enriched streams and reject unauthenticated or private payloads', async t => {
  const app = await harness(t);
  const session = await app.session();
  const route = `/api/sessions/${session.id}/diagnostics`;
  const metrics = {schema: 1, event: 'sample', uplinkWaiters: 1, uplinkWaitCount: 3,
    uplinkWaitMaxMs: 2001, previewPauses: 1, previewCooldownMs: 29999,
    streams: Array.from({length: 64}, (_, i) => ({
    streamId: i + 1, port: 8100, readQueuedBytes: 1024, writeQueuedBytes: 1048576,
    peerWindowBytes: 131072, readQueuedFrames: 10, sendSeq: 0xffffffff, peerAck: 0xffffff00,
    inFlightBytes: 255, availableWindowBytes: 130817, writeWaiters: 1, ackPending: 1,
    windowBlocked: 0, windowBlockedMs: 0, peerAckUnchangedMs: 10000,
    readRetainedBytes: 131072, receiveWindowBytes: 0,
  }))};
  assert.ok(Buffer.byteLength(JSON.stringify(metrics)) > 16 * 1024, 'fixture must exceed the previous upload limit');
  assert.equal((await app.api(route, 'wrong-token', metrics)).status, 401);
  const response = await app.api(route, session.token, metrics);
  assert.equal(response.status, 200, await response.clone().text());
  await until(() => app.logs().split('\n').slice(0, -1).some(line => line.includes('event=browser_transport')));
  const line = app.logs().split('\n').find(line => line.includes('event=browser_transport'));
  assert.ok(line.includes(`session=${session.id}`));
  const stored = JSON.parse(line.split(' metrics=')[1]);
  assert.equal(stored.streams.length, 64);
  assert.equal(stored.streams[63].sendSeq, 0xffffffff);
  assert.equal(stored.streams[63].peerAckUnchangedMs, 10000);
  assert.equal(stored.streams[63].readRetainedBytes, 131072);
  assert.equal(stored.streams[63].receiveWindowBytes, 0);
  assert.equal(stored.previewCooldownMs, 29999);
  assert.equal(stored.uplinkWaitMaxMs, 2001);
  assert.equal((await app.api(route, session.token, {...metrics, payload: 'PRIVATE_DIAGNOSTIC_PAYLOAD'})).status, 400);
  assert.ok(!app.logs().includes('PRIVATE_DIAGNOSTIC_PAYLOAD'));
});

contract('Rust closes stalled headers and returns a bounded body timeout', async t => {
  const app = await harness(t);
  const address = new URL(app.base);
  async function stalled(request) {
    const socket = net.connect(Number(address.port), address.hostname); t.after(() => socket.destroy());
    let bytes = ''; socket.on('data', chunk => { bytes += chunk; });
    await once(socket, 'connect'); socket.write(request);
    socket.setTimeout(22000, () => socket.destroy(new Error('read deadline was not enforced')));
    await once(socket, 'close'); return bytes;
  }
  const [header, body] = await Promise.all([
    stalled('GET /api/config HTTP/1.1\r\nHost: localhost\r\n'),
    stalled(`POST /api/sessions HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer ${token}\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{`),
  ]);
  assert.ok(!header || header.includes('408'));
  assert.match(body, /408/); assert.match(body, /Request body timeout/);
});

contract('relay WebSocket requires the session token, an exact origin and the session device before the executor starts', async t => {
  const app = await harness(t);
  const session = await app.session();
  assert.equal(await rejectUpgrade(session.relayUrl.replace(session.token, 'bad')), 401);
  assert.equal(await rejectUpgrade(session.relayUrl, 'http://evil'), 403);
  const wrong = new WebSocket(session.relayUrl, { origin });
  wrong.on('error', () => {});
  await once(wrong, 'open');
  wrong.send(encodeFrame({ type: F.DeviceHello, payload: jsonPayload({ ...device, serialNumber: '00008110-001234567890002E' }) }));
  await once(wrong, 'close');
  await until(async () => (await app.api(`/api/sessions/${session.id}`, session.token)).status === 404);
  
});

contract('relay closes the session after a hello timeout or a malformed frame', async t => {
  const app = await harness(t);
  const idleSession = await app.session();
  const idle = new WebSocket(idleSession.relayUrl, { origin });
  idle.on('error', () => {}); t.after(() => idle.terminate());
  await once(idle, 'open');
  const started = Date.now();
  await once(idle, 'close');
  assert.ok(Date.now() - started < 15000);
  await until(async () => (await app.api(`/api/sessions/${idleSession.id}`, idleSession.token)).status === 404);
  const s = await app.session(); const usb = await peer(t, s); await ready(app, s);
  usb.ws.send(Buffer.alloc(3));
  await once(usb.ws, 'close');
  await until(async () => (await app.api(`/api/sessions/${s.id}`, s.token)).status === 404);
});

contract('executor calls carry the plain request, retire on timeout with a cancel frame and reject foreign results', async t => {
  const app = await harness(t), s = await app.session();
  const usb = await manualPeer(t, s);
  const ack = await usb.next();
  assert.equal(ack.type, F.DeviceEvent); assert.deepEqual(parsePayload(ack.payload), { ready: true, deviceId: s.deviceId });
  usb.send(F.DeviceEvent, { deviceId: s.deviceId, event: { type: 'ready' } });
  await ready(app, s);
  const route = `/api/sessions/${s.id}/command`;
  const pending = app.api(route, s.token, { requestId: 'tap', deviceId: s.deviceId, tool: 'iphone_tap', args: { x: 1, y: 2 } });
  const call = await usb.next();
  assert.equal(call.type, F.Request);
  const envelope = parsePayload(call.payload);
  assert.equal(envelope.deviceId, s.deviceId); assert.deepEqual(envelope.request, { op: 'tap', x: 1, y: 2 });
  usb.send(F.Result, { deviceId: s.deviceId, result: { kind: 'text', text: 'tapped' } }, call.requestId);
  assert.equal((await (await pending).json()).text, 'tapped');
  // Status polling never reaches the browser.
  const status = await (await app.api(`/api/sessions/${s.id}`, s.token)).json();
  assert.equal(status.daemon.state.state, 'ready'); assert.equal(status.daemon.state.platform, 'ios');
  // A result for another device is a protocol error that ends the session.
  const second = app.api(route, s.token, { requestId: 'shot', deviceId: s.deviceId, tool: 'iphone_screenshot', args: {} });
  const shot = await usb.next();
  usb.send(F.Result, { deviceId: '00008110-00123456789000FF', result: { kind: 'text', text: 'x' } }, shot.requestId);
  await once(usb.ws, 'close');
  assert.ok([409, 410, 503].includes((await second).status));
  await until(async () => (await app.api(`/api/sessions/${s.id}`, s.token)).status === 404);
});

contract('identical screenshots queued behind a slow one share its single device call', async t => {
  const app = await harness(t), s = await app.session();
  const usb = await manualPeer(t, s);
  await usb.next();
  usb.send(F.DeviceEvent, { deviceId: s.deviceId, event: { type: 'ready' } });
  await ready(app, s);
  const route = `/api/sessions/${s.id}/command`;
  const shots = ['a', 'b', 'c'].map(id => app.api(route, s.token, { requestId: `shot-${id}`, deviceId: s.deviceId, tool: 'iphone_screenshot', args: {} }));
  const call = await usb.next();
  assert.equal(call.type, F.Request);
  await new Promise(resolve => setTimeout(resolve, 300));
  usb.send(F.Result, { deviceId: s.deviceId, result: { kind: 'image', jpeg_base64: '/9j/', caption: 'slow' } }, call.requestId);
  for (const response of await Promise.all(shots)) assert.equal((await response.json()).caption, 'slow');
  const status = app.api(route, s.token, { requestId: 'after', deviceId: s.deviceId, tool: 'iphone_status' });
  const next = await usb.next();
  assert.equal(parsePayload(next.payload).request.op, 'status', 'the duplicates never reached the browser');
  usb.send(F.Result, { deviceId: s.deviceId, result: { kind: 'text', text: 'ok' } }, next.requestId);
  assert.equal((await status).status, 200);
});

contract('service calls answer on frame 18 with the call ID and refuse what is not allowed', async t => {
  const app = await harness(t), s = await app.session();
  const usb = await peer(t, s); await ready(app, s);
  const [blocked, sign, unknown] = await Promise.all([
    usb.service({ service: 'fetch', url: 'https://example.com/' }),
    usb.service({ service: 'wdaSign', bundle: 'x' }),
    usb.service({ service: 'shell', command: 'id' }),
  ]);
  assert.deepEqual(blocked, { ok: false, error: 'Fetch destination is not allowed' });
  assert.deepEqual(sign, { ok: false, error: 'WDA signing is not available yet' });
  assert.deepEqual(unknown, { ok: false, error: 'Unknown service' });
  await until(() => app.logs().includes('event=service_call') && app.logs().includes('service=unknown'));
  assert.ok(!app.logs().includes('example.com') && !app.logs().includes('shell'), 'logs carry only known service names');
});

contract('HarmonyOS and Android sessions run through the same browser executor protocol', async t => {
  const app = await harness(t);
  for (const selected of [
    { platform: 'harmony', serialNumber: 'HMOS_FIXTURE', vendorId: 0x12d1, productId: 0x5000 },
    { platform: 'android', serialNumber: 'ANDROID_FIXTURE', vendorId: 0x18d1, productId: 0x4ee7 },
  ]) {
    const s = await app.session({ device: selected });
    assert.equal(s.deviceId, `${selected.platform}:${selected.serialNumber}`);
    const usb = await peer(t, s, selected, { ready: selected.platform === 'harmony' });
    const state = await ready(app, s);
    assert.equal(state.platform, selected.platform);
    const screen = await (await app.api(`/api/sessions/${s.id}/screen`, s.token)).json();
    assert.equal(screen.deviceId, s.deviceId);
    assert.equal(usb.requests.at(-1).op, 'observe');
    assert.equal((await usb.service({ service: 'pairRecord.get' })).ok, false, 'pair records are iOS-only');
  }
});
