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

test('supervisor publishes full M1 revisions and Failed never becomes legacy ready', () => {
  const events = [];
  const publish = healthPublisher(event => events.push(event), { ok: true });
  for (const [phase, revision] of [['ready', 1], ['recovering', 2], ['failed', 3], ['ready', 4]]) {
    publish({ state: phase === 'ready' ? 'ready' : 'error', native: false,
      supervisor: { phase, revision, reason: 'runner exited' },
      health: { deviceEpoch: 9, revision, capabilities: { deviceEpoch: 9, revision } } });
  }
  assert.deepEqual(events.map(e => [e.type, e.snapshot.revision]),
    [1, 2, 3, 4].map(revision => ['health_updated', revision]));
});

test('restart worker replaces only WDA, owns cleanup, and never sends business input', async () => {
  const { wdaRestartWorker, WDA_ENV } = await import('../web/ios/bridge.mjs');
  const calls = [];
  const restart = wdaRestartWorker({ ios: { openSetup: async () => ({
    processes: async bundle => { calls.push(['processes', bundle]); return [{ pid: 42 }]; },
    signal: async (...args) => calls.push(['signal', ...args]),
    launchInBackground: async (...args) => calls.push(['launch', ...args]),
    close: async () => calls.push(['close']),
  }) }, bundleId: 'runner' });
  await restart(new AbortController().signal);
  assert.deepEqual(calls, [['processes', 'runner'], ['signal', 42, 9], ['launch', 'runner', WDA_ENV], ['close']]);
});

test('timed-out subscriber waits for worker cleanup and cancels late launches', async () => {
  const { wdaRestartWorker } = await import('../web/ios/bridge.mjs');
  let release;
  const pending = new Promise(resolve => { release = resolve; });
  let opens = 0, launches = 0, closes = 0;
  const restart = wdaRestartWorker({ ios: { openSetup: async () => {
    opens++;
    return { processes: async () => { await pending; return []; },
      launchInBackground: async () => { launches++; }, close: async () => { closes++; } };
  } }, bundleId: 'runner' });
  const abort = new AbortController();
  const first = restart(abort.signal);
  await Promise.resolve(); await Promise.resolve();
  abort.abort();
  const nextAbort = new AbortController();
  const next = restart(nextAbort.signal);
  nextAbort.abort();
  release();
  await assert.rejects(first, /closed/);
  await assert.rejects(next, /cancelled/);
  assert.deepEqual([opens, launches, closes], [1, 0, 1]);
});

test('supervised initial failure remains connected for health and human Retry', async () => {
  const { openWdaSession } = await import('../web/ios/bridge.mjs');
  const session = { status: async () => ({ state: 'error' }) };
  let supplied;
  const restart = () => {};
  const result = await openWdaSession({ openSession: async options => { supplied = options; return session; } },
    { restart, progress: () => {}, log: () => {} });
  assert.equal(result, session);
  assert.equal(supplied.wda.restart, restart);
});

test('concurrent restart subscribers serialize physical workers through cleanup', async () => {
  const { wdaRestartWorker } = await import('../web/ios/bridge.mjs');
  let active = 0, peak = 0, launches = 0;
  const restart = wdaRestartWorker({ ios: { openSetup: async () => {
    active++; peak = Math.max(peak, active);
    return { processes: async () => [], launchInBackground: async () => { launches++; }, close: async () => { active--; } };
  } }, bundleId: 'runner' });
  await Promise.all([restart(), restart(), restart()]);
  assert.deepEqual([active, peak, launches], [0, 1, 3]);
});

test('browser explicitly announces first Ready once, and recovery uses revisioned health', () => {
  const events = [];
  const publish = healthPublisher(event => events.push(event), { ok: true }, { announceReady: true });
  const status = (phase, revision) => ({ state: phase === 'ready' ? 'ready' : 'error', native: false,
    supervisor: { phase, revision }, health: { revision } });
  publish(status('recovering', 1));
  assert.deepEqual(events.map(event => event.type), ['health_updated']);
  publish(status('ready', 2));
  assert.deepEqual(events.map(event => event.type), ['health_updated', 'health_updated', 'ready']);
  publish(status('ready', 2));
  publish(status('recovering', 3));
  publish(status('ready', 4));
  assert.equal(events.filter(event => event.type === 'ready').length, 1);
  assert.deepEqual(events.filter(event => event.type === 'health_updated').map(event => event.snapshot.revision), [1, 2, 3, 4]);
});

test('P0B unchanged health publishes only a two second heartbeat', () => {
  const events = []; let now = 0;
  const publish = healthPublisher(e => events.push(e), { ok: true }, { now: () => now });
  const status = { state: 'error', native: false, supervisor: { phase: 'failed', revision: 1 }, health: { revision: 1 } };
  publish(status);
  for (now = 50; now < 2000; now += 50) publish(status);
  assert.equal(events.length, 1);
  publish(status); assert.equal(events.length, 2);
  status.health.revision = 2; publish(status); assert.equal(events.length, 3);
});

test('P0B DDI retry remounts before retrying the WDA supervisor and republishes health', async () => {
  const { installDeveloperImageRetry } = await import('../web/ios/bridge.mjs');
  const calls = [], ddi = { ok: false, error: 'mount failed' };
  const session = { retryWda: async () => { calls.push('retry'); return true; }, status: async () => ({ state: 'ready' }) };
  installDeveloperImageRetry(session, ddi, async () => { calls.push('mount'); return { ok: true }; }, () => calls.push('publish'));
  await session.retryWda();
  assert.deepEqual(calls, ['mount', 'retry', 'publish']);
  assert.equal(ddi.ok, true);
});

test('P0B DDI overlays keep health revisions monotonic across remount and producer updates', () => {
  const events = [], ddi = { ok: false, error: 'mount' };
  const publish = healthPublisher(e => events.push(e), ddi);
  const status = { state: 'ready', native: false, health: { revision: 4, capabilities: { revision: 4, entries: { wda: { availability: 'available' } } } } };
  publish(status);
  ddi.ok = true; publish(status);
  status.health.revision++; status.health.capabilities.revision++; publish(status);
  assert.deepEqual(events.map(e => e.snapshot.revision), [4, 5, 6]);
  assert.deepEqual(events.map(e => e.snapshot.capabilities.revision), [4, 5, 6]);
});
