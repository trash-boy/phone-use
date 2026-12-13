// Shared harness for the Rust gateway contract suites (tests/rust-gateway-*.test.mjs).
// Each suite starts the real `phone-use-gateway` binary (RUST_GATEWAY_BIN). Device
// peers act as the browser tab: they send DeviceHello, report the device ready with a
// frame 17 event and answer frame 14 requests with the executor in fixtures/browser-executor.mjs.
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import http from 'node:http';
import WebSocket from 'ws';
import { encodeFrame, decodeFrame, FrameType as F, jsonPayload, parsePayload } from '../support/relay-protocol.mjs';
import { createExecutor } from '../fixtures/browser-executor.mjs';

export const binary = process.env.RUST_GATEWAY_BIN;
export const device = { serialNumber: '00008110-001234567890001E', vendorId: 1452, productId: 4776 };
export const origin = 'http://localhost:5173';
export const token = 'rust-contract-controller';
export const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
export const fixturePath = name => fileURLToPath(new URL(`../fixtures/${name}`, import.meta.url));
export const distPath = (...parts) => fileURLToPath(new URL(path.posix.join('../../dist', ...parts), import.meta.url));

export async function until(check, attempts = 250) {
  for (let i = 0; i < attempts; i++) { if (await check()) return; await pause(20); }
  throw new Error('condition timed out');
}

/**
 * Starts the gateway binary. `env` reaches the process environment and the fixture executor
 * of every session created through `app.session()`; `fileEnv` goes to the gateway's `.env` file.
 */
export async function harness(t, env = {}, fileEnv = {}) {
  const dir = await mkdtemp(path.join(tmpdir(), 'rust-gateway-contract-'));
  await writeFile(path.join(dir, '.env'), Object.entries(fileEnv).map(([key, value]) => `${key}=${value}`).join('\n'));
  const child = spawn(binary, [], { cwd: dir, env: { ...process.env, HOST: '127.0.0.1', PORT: '0', CONTROL_ACCESS_TOKEN: token,
    ALLOWED_ORIGINS: origin, RUNTIME_DIR: path.join(dir, 'runtime'),
    LLM_BACKEND: 'openai', WEB_DIST_DIR: distPath(), LLM_BASE_URL: '', LLM_MODEL: '', LLM_API_KEY: '',
    AI_OBSERVATION: 'ocr', OCR_WORKER: fixturePath('ocr-worker.mjs'), ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
  let output = '', errors = '', startupError;
  child.on('error', error => { startupError = error; });
  child.stdout.on('data', chunk => { output += chunk; }); child.stderr.on('data', chunk => { errors += chunk; });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const exit = once(child, 'exit');
      child.kill('SIGTERM');
      const timer = setTimeout(() => child.kill('SIGKILL'), 6000);
      try { await exit; } finally { clearTimeout(timer); }
    }
    await rm(dir, { recursive: true, force: true });
  });
  await until(() => { if (startupError) throw startupError; if (child.exitCode !== null) throw new Error(errors); return /Gateway listening http:\/\/[^\s]+/.test(output); });
  const base = output.match(/Gateway listening (http:\/\/[^\s]+)/)[1];
  const api = (route, key = token, body, headers = {}, method = body === undefined ? 'GET' : 'POST') => fetch(base + route, {
    method, headers: { Authorization: `Bearer ${key}`, ...(body === undefined ? {} : { 'Content-Type': 'application/json' }), ...headers },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  const session = async (extra = {}) => {
    const response = await api('/api/sessions', token, { device, ...extra }); assert.equal(response.status, 201, await response.clone().text());
    return { ...(await response.json()), fixtureEnv: env };
  };
  return { api, session, base, dir, env, process: child, logs: () => errors, output: () => output };
}

/** Sends a frame 17 device event for `deviceId`. */
export function sendEvent(ws, deviceId, event) {
  ws.send(encodeFrame({ type: F.DeviceEvent, payload: jsonPayload({ deviceId, event }) }));
}

/**
 * A browser tab driving the session's device: hello, a `ready` event once the gateway accepts
 * the hello, and fixture answers to every request. `ready: false` leaves the device not ready.
 */
export async function peer(t, session, selected = device, { ready: markReady = true } = {}) {
  const ws = new WebSocket(session.relayUrl, { origin });
  ws.on('error', () => {});
  const deviceId = session.deviceId;
  const executor = createExecutor({ env: session.fixtureEnv || {}, deviceId, event: event => { if (ws.readyState === WebSocket.OPEN) sendEvent(ws, deviceId, event); } });
  const requests = [], cancels = [], replies = new Map();
  let nextCall = 1;
  ws.on('message', async bytes => {
    const f = decodeFrame(bytes);
    if (f.type === F.DeviceEvent && f.requestId === 0) {
      const ack = parsePayload(f.payload);
      if (ack.ready === true && ack.deviceId === deviceId && markReady) sendEvent(ws, deviceId, { type: 'ready' });
      return;
    }
    if (f.type === F.Cancel) { cancels.push(f.requestId); return; }
    if (f.type === F.ServiceReply) { replies.get(f.requestId)?.(parsePayload(f.payload)); replies.delete(f.requestId); return; }
    if (f.type !== F.Request) return;
    const envelope = parsePayload(f.payload);
    requests.push(envelope.request);
    const result = await executor.execute(envelope.request, envelope);
    if (ws.readyState === WebSocket.OPEN) ws.send(encodeFrame({ type: F.Result, requestId: f.requestId, payload: jsonPayload({ deviceId, result }) }));
  });
  await once(ws, 'open');
  ws.send(encodeFrame({ type: F.DeviceHello, payload: jsonPayload(selected) }));
  t.after(() => { executor.close(); ws.terminate(); });
  return {
    ws, requests, cancels, executor,
    event: event => sendEvent(ws, deviceId, event),
    /** A frame 19 service call; resolves with its frame 18 reply. */
    service: call => new Promise(resolve => {
      const id = nextCall++;
      replies.set(id, resolve);
      ws.send(encodeFrame({ type: F.ServiceCall, requestId: id, payload: jsonPayload(call) }));
    }),
  };
}

/** A relay peer that queues every frame for the test to answer by hand. */
export async function manualPeer(t, session, selected = device) {
  const ws = new WebSocket(session.relayUrl, { origin });
  ws.on('error', () => {});
  const queued = [], waiters = [];
  ws.on('message', bytes => { const frame = decodeFrame(bytes); if (waiters.length) waiters.shift()(frame); else queued.push(frame); });
  await once(ws, 'open');
  ws.send(encodeFrame({ type: F.DeviceHello, payload: jsonPayload(selected) }));
  t.after(() => ws.terminate());
  return {
    ws,
    send(type, payload = {}, requestId = 0, streamId = 0) { ws.send(encodeFrame({ type, requestId, streamId, payload: Buffer.isBuffer(payload) ? payload : jsonPayload(payload) })); },
    next() { return queued.length ? Promise.resolve(queued.shift()) : new Promise(resolve => waiters.push(resolve)); },
  };
}

/** Resolves with the HTTP status of a refused WebSocket upgrade. */
export function rejectUpgrade(url, websocketOrigin = origin) {
  return new Promise(resolve => {
    const ws = new WebSocket(url, { origin: websocketOrigin });
    ws.on('error', () => {});
    ws.on('unexpected-response', (_, response) => { response.resume(); ws.terminate(); resolve(response.statusCode); });
  });
}

export async function ready(app, session) {
  let state;
  await until(async () => { state = await (await app.api(`/api/sessions/${session.id}`, session.token)).json(); return state.ready; });
  return state;
}

/**
 * Registers a contract against the Rust gateway binary. Without RUST_GATEWAY_BIN the
 * contract fails instead of silently passing; SKIP_RUST_GATEWAY=1 skips it explicitly.
 */
export const contract = (name, fn) => {
  if (binary) return test(name, fn);
  if (process.env.SKIP_RUST_GATEWAY === '1') return test(name, { skip: 'SKIP_RUST_GATEWAY=1' }, () => {});
  return test(name, () => {
    assert.fail('RUST_GATEWAY_BIN is not set; build the gateway (npm run test:rust) or set SKIP_RUST_GATEWAY=1');
  });
};

/** Keep local port scans and other external probes out of fixture scripts, assertions and counters. */
export function fixtureApiHandler(routes, handle) {
  const allowed = new Set(routes);
  return (req, res) => {
    if (!allowed.has(`${req.method} ${req.url}`)) {
      res.writeHead(404); res.end(); return;
    }
    return handle(req, res);
  };
}

/** Route catalog probes separately: only completion requests may consume the reply script. */
export function modelReplyHandler(requests, respond) {
  return async (req, res) => {
    if (req.method === 'GET' && req.url === '/v1/models') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ data: [{ id: 'fixture-replies' }] }));
      return;
    }
    if (req.method !== 'POST' || req.url !== '/v1/chat/completions') {
      // Local port scans and other external probes must not consume scripted API replies.
      res.writeHead(404); res.end(); return;
    }
    let body = '';
    for await (const chunk of req) body += chunk;
    requests.push(JSON.parse(body));
    const reply = await respond(requests.length, requests.at(-1));
    if (!reply) return;
    res.writeHead(reply.status || 200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(reply.body));
  };
}

/** Starts a gateway with a fake OpenAI-compatible provider and one running task. */
export async function modelReplyTask(t, respond, env = {}) {
  const requests = [];
  const provider = http.createServer(modelReplyHandler(requests, respond));
  await new Promise(resolve => provider.listen(0, '127.0.0.1', resolve));
  t.after(() => { provider.closeAllConnections(); provider.close(); });
  const app = await harness(t, {
    LLM_BASE_URL: `http://127.0.0.1:${provider.address().port}/v1`,
    LLM_MODEL: 'fixture-replies', LLM_API_KEY: 'fixture-reply-key', ...env,
  });
  const session = await app.session();
  const usb = await peer(t, session);
  await ready(app, session);
  const route = `/api/sessions/${session.id}`;
  const response = await app.api(route + '/tasks', session.token, { instruction: 'Inspect the fixture safely' });
  assert.equal(response.status, 201);
  const task = await response.json();
  const snapshot = async () => (await app.api(route, session.token)).json();
  return { app, session, route, task, requests, snapshot, usb };
}

export function modelCompletion(content, finish_reason = 'stop') {
  return { body: { choices: [{ finish_reason, message: { content } }] } };
}

/** Read test instrumentation outside the device queue, including while a call is hung. */
export async function nativeCounts(fixture) {
  return fixture.usb.executor.snapshot();
}
