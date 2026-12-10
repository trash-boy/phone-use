import test from 'node:test';
import assert from 'node:assert/strict';
import { iosHealth, healthPublisher } from '../web/ios/health.mjs';

test('DDI failure and failed prepare report degraded with their reasons', () => {
  assert.deepEqual(iosHealth({ state: 'ready', native: true }, { ok: false, error: 'DDI mount refused' }), {
    type: 'state', state: 'degraded', message: 'DDI mount refused',
    detail: { ddi: false, prepare: true, wda: null, reason: 'DDI mount refused' },
  });
  const event = iosHealth({ state: 'error', native: true, error: 'remoteAXService unavailable' }, { ok: true });
  assert.equal(event.state, 'degraded'); assert.equal(event.detail.prepare, false);
  assert.equal(event.message, 'remoteAXService unavailable');
});

test('runtime WDA health changes are published and recover to ready without duplicate events', () => {
  const events = [];
  const publish = healthPublisher(event => events.push(event), { ok: true });
  publish({ state: 'ready', native: false });
  publish({ state: 'ready', native: false });
  publish({ state: 'error', native: false, error: 'WDA unreachable' });
  publish({ state: 'error', native: false, error: 'WDA unreachable' });
  publish({ state: 'ready', native: false });
  assert.deepEqual(events.map(event => [event.type, event.detail.wda]), [['ready', true], ['state', false], ['ready', true]]);
  assert.equal(events[1].message, 'WDA unreachable');
});

test('ensureDeveloperImage returns failure health instead of losing the mount error', async () => {
  const { ensureDeveloperImage } = await import('../web/ios/bridge.mjs');
  const failure = await ensureDeveloperImage({ ensureDdi: async () => { throw new Error('DDI mount refused'); } }, {}, () => {});
  assert.deepEqual(failure, { ok: false, error: 'DDI mount refused' });
  assert.deepEqual(await ensureDeveloperImage({ ensureDdi: async () => null }, {}, () => {}), { ok: true });
});
