import test from 'node:test';
import assert from 'node:assert/strict';
import { Readable } from 'node:stream';
import { modelReplyHandler, nativeCounts } from './helpers/rust-gateway.mjs';
import { createExecutor } from './fixtures/browser-executor.mjs';

function request(method, url, body = '') {
  const req = Readable.from([body]);
  return Object.assign(req, { method, url });
}
function response() {
  return { status: null, body: '', writeHead(status) { this.status = status; }, end(body = '') { this.body = body; } };
}

test('catalog probes do not parse an empty body or consume task model replies', async () => {
  const requests = [];
  const replies = [];
  const handle = modelReplyHandler(requests, async n => { replies.push(n); return { body: { reply: n } }; });
  for (let i = 0; i < 3; i++) {
    const res = response();
    await handle(request('GET', '/v1/models'), res);
    assert.equal(res.status, 200);
    assert.equal(JSON.parse(res.body).data[0].id, 'fixture-replies');
  }
  assert.deepEqual(requests, []); assert.deepEqual(replies, []);
  const res = response();
  await handle(request('POST', '/v1/chat/completions', '{"messages":[]}'), res);
  assert.deepEqual(requests, [{ messages: [] }]); assert.deepEqual(replies, [1]);
  assert.deepEqual(JSON.parse(res.body), { reply: 1 });
  const missing = response();
  await handle(request('GET', '/unknown'), missing);
  assert.equal(missing.status, 404); assert.equal(requests.length, 1);
});

test('fixture counters remain readable while a device action hangs without submitting another command', async () => {
  const executor = createExecutor({ deviceId: 'fixture' });
  void executor.execute({ op: 'tap', x: 999, y: 7 });
  const counts = await nativeCounts({ usb: { executor }, app: { api() { assert.fail('counter read must not enter device queue'); } } });
  assert.equal(counts.taps, 1);
  counts.counts.screenshot = 999;
  assert.equal((await nativeCounts({ usb: { executor } })).counts.screenshot, 0, 'snapshot cannot mutate counters');
  executor.close();
});
