// Fleet console contract: the controller token sees every phone, sends one task to several, watches cached frames
// and stops tasks, but never drives a phone directly.
import assert from 'node:assert/strict';
import http from 'node:http';
import { contract, harness, peer, ready, until, token, fixtureApiHandler } from './helpers/rust-gateway.mjs';

contract('the fleet console lists phones, starts one task on several and stops them with the controller token', async t => {
  // a model that never answers: started tasks stay running until stopped
  const pending = [];
  const provider = http.createServer(fixtureApiHandler(['POST /v1/chat/completions'], (req, res) => { pending.push(res); req.resume(); }));
  await new Promise(resolve => provider.listen(0, '127.0.0.1', resolve));
  t.after(() => { provider.closeAllConnections(); provider.close(); });
  const app = await harness(t, {
    LLM_BASE_URL: `http://127.0.0.1:${provider.address().port}/v1`, LLM_MODEL: 'fixture-fleet', LLM_API_KEY: 'fixture-key',
  });
  const phones = [];
  for (const selected of [
    // a HarmonyOS USB descriptor names the phone after its host; its hello brings the marketing name
    { platform: 'harmony', serialNumber: 'HMOS_FLEET', vendorId: 0x12d1, productId: 0x5000, productName: 'localhost' },
    { platform: 'android', serialNumber: 'ANDROID_FLEET', vendorId: 0x18d1, productId: 0x4ee7 },
  ]) {
    const s = await app.session({ device: selected });
    const hello = selected.platform === 'harmony' ? { ...selected, productName: 'HUAWEI Mate 40E' } : selected;
    await peer(t, s, hello, { ready: selected.platform === 'harmony' });
    await ready(app, s);
    phones.push(s);
  }
  const [a, b] = phones;

  assert.equal((await app.api('/api/fleet', a.token)).status, 401, 'a session token is not the controller token');
  let fleet = await (await app.api('/api/fleet')).json();
  assert.deepEqual(fleet.devices.map(d => d.id).sort(), [a.id, b.id].sort());
  for (const d of fleet.devices) {
    assert.equal(d.ready, true);
    assert.ok(['harmony', 'android'].includes(d.platform));
    assert.equal(d.task, null);
  }
  assert.equal(fleet.devices.find(d => d.platform === 'harmony').productName, 'HUAWEI Mate 40E');

  // a frame captured for the phone's own page is readable by the console; reading it asks the phone for nothing
  assert.equal((await app.api(`/api/sessions/${a.id}/frame.jpg`)).status, 404);
  assert.equal((await app.api(`/api/sessions/${a.id}/screen`, a.token)).status, 200);
  const frame = await app.api(`/api/sessions/${a.id}/frame.jpg`);
  assert.equal(frame.status, 200);
  assert.match(frame.headers.get('content-type'), /^image\//);
  fleet = await (await app.api('/api/fleet')).json();
  assert.equal(typeof fleet.devices.find(d => d.id === a.id).frameAgeMs, 'number');
  const tag = fleet.devices.find(d => d.id === a.id).frameETag;
  assert.equal(typeof tag, 'string');
  assert.equal(frame.headers.get('etag'), tag);
  const conditional = value => app.api(`/api/sessions/${a.id}/frame.jpg`, token, undefined, {'If-Match':value});
  const pinned = await conditional(tag);
  assert.equal(pinned.status, 200);
  assert.equal(pinned.headers.get('etag'), tag);
  assert.deepEqual(await pinned.arrayBuffer(), await frame.arrayBuffer());
  assert.equal((await conditional('"other-frame"')).status, 412);
  assert.equal((await conditional(tag)).status, 200, 'a mismatch must not recapture the screen');
  // the controller token still cannot act on a phone through its session routes
  assert.equal((await app.api(`/api/sessions/${a.id}/screen`)).status, 401);
  assert.equal((await app.api(`/api/sessions/${a.id}/command`, token, { tool: 'phone_press_button', args: { button: 'home' } })).status, 401);

  // one task, two phones
  const sent = await app.api('/api/fleet/tasks', token, { sessions: [a.id, b.id], instruction: '打开设置，查看系统版本' });
  assert.equal(sent.status, 200);
  const { results } = await sent.json();
  assert.deepEqual(results.map(r => [r.session, r.ok]).sort(), [[a.id, true], [b.id, true]].sort());
  await until(async () => {
    fleet = await (await app.api('/api/fleet')).json();
    return fleet.devices.every(d => d.task?.instruction === '打开设置，查看系统版本');
  });
  // a second task on a busy phone is refused for that phone only
  const again = await (await app.api('/api/fleet/tasks', token, { sessions: [a.id], instruction: '再来一次' })).json();
  assert.equal(again.results[0].ok, false);

  for (const d of fleet.devices) {
    const stop = await app.api(`/api/sessions/${d.id}/tasks/${d.task.id}/stop`, token, {});
    assert.equal(stop.status, 200, await stop.clone().text());
  }
  await until(async () => {
    fleet = await (await app.api('/api/fleet')).json();
    return fleet.devices.every(d => d.task?.state === 'stopped');
  });
  assert.equal((app.logs().match(/event=fleet_task session=\S+ ok=true/g) || []).length, 2);
  assert.match(app.logs(), /event=fleet_task session=\S+ ok=false/);

  // the console page is the SPA
  const page = await fetch(app.base + '/console');
  assert.equal(page.status, 200);
  assert.match(await page.text(), /<div id="root">/);
});
