import assert from 'node:assert/strict';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { viewerPage } from './page.mjs';

const html = viewerPage();

// Exercise the embedded page's handlers with their network and DOM boundaries replaced.
function handlers(names, context) {
  const functions = names.map(name => {
    const match = html.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^}`, 'm'));
    assert.ok(match, name);
    return match[0];
  });
  return runInNewContext(functions.join('\n') + '\n({' + names.join(', ') + '})', context);
}

const noop = () => {};
const common = { performance, tr: String, show: noop, renderFeed: noop, refreshStatusSoon: noop, feedEpoch: 1 };

test('pointer and page lifecycle cancellation releases once and drops unsent moves', async () => {
  for (const event of ['pointercancel', 'lostpointercapture', 'blur', 'pagehide', 'visibilitychange']) {
    const listeners = {}, sent = [];
    const listen = { addEventListener: (name, fn) => { listeners[name] = fn; } };
    const T = { on: true, last: { x: 10, y: 20 }, keep: 1, gesture: 1,
      q: [{ phase: 'move', gesture: 1 }, { phase: 'move', gesture: 1 }], busy: false };
    const context = { ...common, T, W: { on: false, pend: {}, idle: 1, raf: 1 },
      stage: listen, window: listen, document: { ...listen, hidden: true },
      down: { pointerId: 1, live: true, legacy: false }, S: { display: { id: 'view' }, udid: 'original-device' },
      dims: () => ({ W: 100, H: 100 }), toPoints: () => null, hideHoverDot: noop,
      hoverDot: null, alertQuiet: noop, clearInterval: noop, clearTimeout: noop, cancelAnimationFrame: noop,
      api: async (_url, body, device) => { sent.push([body.phase, device, body.view]); return { ok: true }; },
    };
    const functions = ['endPointer', 'cancelGestures', 'fingerUp', 'touchSend', 'touchPump'].map(name => {
      const first = html.match(new RegExp(`^(?:async )?function ${name}\\([^\\n]+`, 'm'))[0];
      return first.endsWith('}') ? first : html.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^}`, 'm'))[0];
    });
    const events = html.slice(html.indexOf("stage.addEventListener('pointerup'"), html.indexOf('/* ---------- 滚轮'));
    runInNewContext(functions.join('\n') + '\n' + events, context);
    // Every cancellation discards unsent normal samples; the release retains its original device/view.
    listeners[event]({ pointerId: 1, clientX: 10, clientY: 20 });
    listeners[event]({ pointerId: 1 });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(sent.filter(([phase]) => phase === 'up').length, 1, event);
    assert.deepEqual(sent.at(-1), ['up', 'original-device', 'view']);
    assert.equal(T.on, false);
    assert.equal(sent.length, 1);
  }
});

test('two rejected stale downs keep live touch available for the next gesture', async () => {
  for (const reply of [new Error('HTTP 409'), { ok: false }, { ok: false, retry_as_gesture: false }]) {
    const S = { liveTouch: true };
    const T = { q: [], busy: false, fails: 0, gesture: 0 };
    const context = {
      ...common, S, T, W: { on: false }, down: null, loadInfo: noop, fingerUp: noop, hideHoverDot: noop,
      async api() { if (reply instanceof Error) throw reply; return reply; },
    };
    const { touchPump } = handlers(['touchPump'], context);
    for (let i = 0; i < 2; i++) {
      context.down = { legacy: false, gesture: T.gesture + 1 };
      T.q.push({ phase: 'down', device: 'phone', view: 'old', epoch: 1, gesture: ++T.gesture });
      await touchPump();
      assert.equal(T.fails, 0);
      assert.equal(context.down, null, 'do not replay a rejected press');
    }
    assert.equal(S.liveTouch, true);
    context.api = async (url, body) => { assert.equal(body.view, 'new'); return { ok: true }; };
    T.q.push({ phase: 'down', device: 'phone', view: 'new', epoch: 1, gesture: ++T.gesture });
    await touchPump();
    assert.equal(S.liveTouch, true);
  }
});

test('two confirmed HID connection failures still enable whole-gesture fallback', async () => {
  const S = { liveTouch: true };
  const T = { q: [], busy: false, fails: 0, gesture: 0 };
  const context = { ...common, S, T, down: null, clearInterval: noop, fingerUp: noop, api: async () => ({ ok: false, retry_as_gesture: true }) };
  const { touchPump } = handlers(['touchPump'], context);
  for (let i = 0; i < 2; i++) {
    context.down = { legacy: false, gesture: T.gesture + 1 };
    T.q.push({ phase: 'down', device: 'phone', view: 'same', epoch: 1, gesture: ++T.gesture });
    await touchPump();
    assert.equal(context.down.legacy, true);
  }
  assert.equal(S.liveTouch, false);
});

test('a late transport error drops only moves from the original gesture', async () => {
  let rejectFirst;
  const pending = new Promise((_, reject) => { rejectFirst = reject; });
  const T = { q: [], busy: false, fails: 0, gesture: 1 };
  const sent = [];
  const context = {
    ...common, T, S: { liveTouch: true }, down: { gesture: 1 },
    async api(_url, event) {
      sent.push([event.phase, event.view]);
      if (sent.length === 1) await pending;
      return { ok: true };
    },
  };
  const { touchPump } = handlers(['touchPump'], context);
  const first = { device: 'phone', epoch: 1, gesture: 1, view: 'first' };
  const next = { ...first, gesture: 2, view: 'next' };
  T.q.push({ ...first, phase: 'down' });
  const draining = touchPump();
  T.q.push({ ...first, phase: 'move' }, { ...first, phase: 'up' }, { ...next, phase: 'down' }, { ...next, phase: 'move' });
  T.gesture = 2;
  context.down = { gesture: 2, legacy: false };
  rejectFirst(new Error('connection lost'));
  await draining;
  assert.deepEqual(sent, [['down', 'first'], ['up', 'first'], ['down', 'next'], ['move', 'next']]);
  assert.equal(context.down.legacy, false);
  assert.equal(T.fails, 0);
});

test('a named element can be tapped without a rendered frame and targets its device', async () => {
  const row = { label: 'Settings', type: 'Button', x: 5, y: 10, width: 20, height: 20 };
  const S = { mode: 'live', udid: 'phone', display: null, elements: [row, row], elState: 'ok' };
  const list = {}, count = {};
  const requests = [], marks = [];
  let geometry = null;
  const { tapElement, renderElements } = handlers(['renderElements', 'tapElement', 'api', 'act'], {
    ...common, S, LANG: 'en', dims: () => geometry, guarded: () => false, highlight: noop, esc: String,
    drawMark: (kind, who, point) => marks.push([kind, who, point.x, point.y]), round1: n => n,
    $: id => ({ '#el-q': { value: '' }, '#elements': list, '#el-count': count })[id],
    fetch: async (url, opts) => {
      requests.push([url, opts.headers['X-Ictl-Device'], JSON.parse(opts.body)]);
      return { ok: true, json: async () => ({ ok: true }) };
    },
  });
  renderElements();
  assert.match(list.innerHTML, /data-action="tap-el"/);
  assert.doesNotMatch(list.innerHTML, / disabled/);
  await tapElement(1);
  assert.deepEqual(requests, [['/api/tap_element', 'phone', { text: 'Settings', index: 1 }]]);
  assert.deepEqual(marks, []);
  geometry = { W: 390, H: 844 };
  await tapElement(0);
  assert.deepEqual(marks, [['tap', 'user', 15, 20]]);
});

test('hovering keeps the HID session warm at most every 20 seconds', () => {
  const sent = [];
  let now = 100000;
  const context = {
    S: { liveTouch: true, mode: 'live' }, T: { warm: 0 }, dims: () => ({ W: 1, H: 1 }), guarded: () => false,
    touchSend: phase => sent.push(phase), Date: { now: () => now },
  };
  const { touchWarm } = handlers(['touchWarm'], context);
  touchWarm(); touchWarm();
  now += 19999; touchWarm();
  assert.deepEqual(sent, ['prepare'], 'one prepare per 20 s while the pointer moves');
  now += 1; touchWarm();
  assert.deepEqual(sent, ['prepare', 'prepare']);
  context.S.liveTouch = false; now += 20000; touchWarm();
  assert.equal(sent.length, 2, 'no warm-up without live touch');
});

// Read-only login: the picture takes no finger (the server refuses anyway, with an error each time); a note, not a flood
test('a read-only page sends no finger and says so once in a while', () => {
  const shown = [], sent = [];
  const S = { readOnly: true, liveTouch: true, mode: 'live' };
  const context = { S, tr: String, show: (m, k) => shown.push([m, k]), Date: { now: () => context.now }, now: 10000,
    T: { warm: 0 }, dims: () => ({ W: 1, H: 1 }), guarded: () => false, touchSend: (...a) => sent.push(a) };
  const fns = ['viewOnly', 'touchWarm'].map(n => html.match(new RegExp(`^function ${n}\\([^]*?^}`, 'm'))[0]).join('\n');
  const { viewOnly, touchWarm } = runInNewContext('let viewOnlyShown = 0;\n' + fns + '\n({ viewOnly, touchWarm })', context);
  assert.equal(viewOnly(), true);
  assert.equal(viewOnly(), true);
  assert.equal(shown.length, 1, 'once, not on every touch');
  context.now += 4000;
  viewOnly();
  assert.equal(shown.length, 2);
  touchWarm();
  assert.equal(sent.length, 0, 'not even the HID session warmed');
  S.readOnly = false;
  assert.equal(viewOnly(), false);
  context.now += 20000;                       // past its once-in-20-s
  touchWarm();
  assert.equal(sent.length, 1);
});

function touchHarness(extra = {}) {
  const clock = { time: 0, jobs: new Map(), seq: 0 }, sent = [], notices = [];
  const context = { ...common, performance: { now: () => clock.time },
    S: { display: { id: 'old-view' }, udid: 'old-device' },
    T: { q: [], busy: false, on: true, gesture: 1, last: { x: 10, y: 20 } },
    W: { on: false, pend: {}, idle: 0, raf: 0 }, down: { pointerId: 1 },
    stage: {}, hoverDot: null, alertQuiet: noop, hideHoverDot: noop, loadInfo: noop,
    clearInterval: noop, setInterval: () => 1, cancelAnimationFrame: noop,
    setTimeout: (fn, ms) => { const id = ++clock.seq; clock.jobs.set(id, { fn, at: clock.time + ms }); return id; },
    clearTimeout: id => clock.jobs.delete(id), show: text => notices.push(text),
    api: async (_url, body, device) => { sent.push([body.phase, device, body.view]); return { ok: true }; }, ...extra };
  const names = ['touchSend', 'touchPump', 'fingerDown', 'fingerMove', 'fingerUp', 'cancelGestures'];
  const sources = names.map(name => {
    const first = html.match(new RegExp(`^(?:async )?function ${name}\\([^\\n]+`, 'm'))[0];
    return first.endsWith('}') ? first : html.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^}`, 'm'))[0];
  });
  const api = runInNewContext(sources.join('\n') + '\n({' + names.join(',') + '})', context);
  return { ...api, context, clock, sent, notices, async advance(ms) {
    clock.time += ms;
    for (const [id, job] of [...clock.jobs]) if (job.at <= clock.time) { clock.jobs.delete(id); job.fn(); }
    await new Promise(resolve => setImmediate(resolve));
  } };
}

test('1000Hz viewer moves remain latest-only and throttle at 50Hz; Up bypasses the throttle', async () => {
  const h = touchHarness();
  for (let i = 0; i < 1000; i++) h.touchSend('move', { x: i, y: 1 });
  assert.equal(h.context.T.q.length, 1);
  assert.equal(h.sent.length, 0);
  await h.advance(20); assert.equal(h.sent.length, 1);
  h.touchSend('move', { x: 1000, y: 1 });
  await h.advance(1); assert.equal(h.sent.length, 1);
  h.fingerUp({ x: 1000, y: 1 });
  await h.advance(0);
  assert.deepEqual(h.sent.map(s => s[0]), ['move', 'up']);
  assert.equal(h.context.T.q.length, 0);
});
test('viewer discrete Down buffer caps at four and cancels to the original contact after view/device changes', async () => {
  const h = touchHarness(); h.context.T.busy = true;
  for (let i = 0; i < 5; i++) { h.context.T.gesture++; h.touchSend('down', { x: 1, y: 1 }); }
  assert.equal(h.context.T.q.length, 4); assert.match(h.notices.at(-1), /上限/);
  h.context.T.contact = { gesture: 1, device: 'old-device', view: 'old-view', epoch: 1 };
  h.context.T.on = true; h.context.S.udid = 'new-device'; h.context.S.display.id = 'new-view';
  h.cancelGestures(); assert.equal(h.context.T.q.length, 1);
  h.context.T.busy = false; await h.touchPump();
  assert.deepEqual(h.sent, [['up', 'old-device', 'old-view']]);
});
test('viewer unknown release clears ordinary input and blocks new Down', async () => {
  const h = touchHarness({ api: async () => ({ ok: false }) });
  h.context.T.q.push({ phase: 'up', gesture: 1, epoch: 1 }, { phase: 'down', gesture: 2, epoch: 1 });
  await h.touchPump(); assert.equal(h.context.T.releaseUnknown, true);
  assert.equal(h.context.T.q.length, 0);
  assert.equal(h.fingerDown({ x: 1, y: 1 }), null);
  assert.match(h.notices.at(-1), /未知/);
});

test('viewer feed disconnect releases the original contact before advancing the feed epoch', async () => {
  const h = touchHarness({ S: { stream: 'ok', elements: [], elState: 'ok' }, firstFrameTimer: 0,
    stopMjpegTurn: noop, stopVideo: noop, cv: {}, live: { style: {}, removeAttribute: noop }, marks: { replaceChildren: noop },
    applyZoom: noop, showStageNote: noop, renderChips: noop, renderElements: noop, retryTimer: 0 });
  h.context.T.contact = { gesture: 1, device: 'original-device', view: 'original-view', epoch: 1 };
  const {feedError} = handlers(['feedError'], { ...h.context, cancelGestures: h.cancelGestures });
  feedError(); await h.advance(0);
  assert.deepEqual(h.sent, [['up', 'original-device', 'original-view']]);
  assert.equal(h.context.T.on, false);
});
test('viewer task control revocation clears buffered Down and releases the active contact', async () => {
  const h = touchHarness({ guarded: () => true, $$: () => [], $: () => ({}),
    S: { mode: 'live', udid: 'old-device', display: { id: 'old-view' }, devices: [] },
    typeEl: {}, deviceEl: {}, pickerSync: { device: noop }, activeTask: () => null });
  h.context.T.busy = true;
  h.context.T.q.push({ phase: 'down', gesture: 2 });
  const {renderManual} = handlers(['renderManual'], { ...h.context, cancelGestures: h.cancelGestures });
  renderManual(); assert.equal(h.context.T.q.length, 1); assert.equal(h.context.T.q[0].phase, 'up');
  h.context.T.busy = false; await h.touchPump();
  assert.deepEqual(h.sent.map(e => e[0]), ['up']);
});
test('viewer read-only revocation cancels an already pressed contact while cleanup remains allowed', async () => {
  const h = touchHarness({ document: { documentElement: { toggleAttribute: noop } }, $: () => ({}),
    frame: { toggleAttribute: noop, dataset: {} }, feedId: '', loadDeviceState: noop,
    S: { mode: 'live', udid: 'old-device', display: { id: 'old-view' }, devices: [] } });
  const {applyInfo} = handlers(['applyInfo'], { ...h.context, cancelGestures: h.cancelGestures });
  applyInfo({udid:'old-device',display:{id:'old-view'},login:{role:'view',name:'viewer'}});
  await h.advance(0);
  assert.equal(h.context.S.readOnly, true);
  assert.deepEqual(h.sent.map(e => e[0]), ['up']);
});

test('expired unsent viewer Down cannot be followed by keepalive Move or an unnecessary Up', async () => {
  const h = touchHarness();
  h.context.T.q.push({phase:'down',gesture:1,epoch:1,queued:0}, {phase:'move',gesture:1,epoch:1,queued:0}, {phase:'up',gesture:1,epoch:1,queued:0});
  h.clock.time = 251;
  await h.touchPump(); h.fingerMove({x:1,y:2}); await h.advance(100);
  assert.equal(h.context.T.on, false);
  assert.deepEqual(h.sent, []);
  assert.match(h.notices.at(-1), /250ms/);
});

test('P0B rejected Down drops its whole tail without an orphan Up or release fence', async () => {
  for (const result of [{ ok: false, failure: { delivery: 'not_sent' } }, { ok: false, retry_as_gesture: true }]) {
    const sent = [];
    const h = touchHarness({ api: async (_, b) => { sent.push(b.phase); return result; } });
    h.context.T.q = ['down', 'move', 'up'].map(phase => ({ phase, gesture: 1, epoch: 1, queued: 0, p: { x: 1, y: 2 } }));
    await h.touchPump();
    assert.deepEqual(sent, ['down']);
    assert.equal(!!h.context.T.releaseUnknown, false);
    assert.equal(h.context.T.on, false);
  }
});
test('P0B discrete gestures use device points and clamp captured release', () => {
  const sent = [];
  const context = { S: { display: {} }, down: { pointerId: 1, p: { x: 10, y: 20 }, t: 0, cx: 10, cy: 20 },
    performance: { now: () => 100 }, dims: () => ({ W: 390, H: 844 }), hoverDot: null,
    toPoints: (_x, _y, clamp) => clamp ? { x: 390, y: 20 } : null,
    userGesture: (...args) => sent.push(args), cancelGestures: noop, show: noop, tr: String };
  handlers(['endPointer'], context).endPointer({ pointerId: 1, clientX: 15, clientY: 20 }, false);
  assert.equal(sent[0]?.[0], 'swipe');
  assert.equal(sent[0][2].x, 390);
});

test('P0B human refresh clears release uncertainty only after maintenance confirmation', async () => {
  const sent = [];
  const h = touchHarness({ S: { mode: 'live', daemon: { control: { generation: 7, phase: 'NeedsReconciliation' } } },
    loadDeviceState: async () => {}, act: async (path, body) => { sent.push([path, body]); return { ok: true }; } });
  h.context.T.on = false; h.context.T.releaseUnknown = true;
  const source = html.match(/^async function reconcileTouch\([^]*?^}/m);
  assert.ok(source, 'refresh has an explicit reconciliation path');
  const reconcile = runInNewContext(source[0] + '\nreconcileTouch', h.context);
  await reconcile();
  assert.equal(h.context.T.releaseUnknown, false);
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), [['/api/reconcile', { generation: 7 }]]);
});

test('P0B an old release failure cannot fence a new device lifecycle', async () => {
  const h = touchHarness({ api: async () => ({ ok: false }) });
  h.context.T.lifecycle = 2;
  h.context.T.q.push({ phase: 'up', gesture: 1, epoch: 1, lifecycle: 1 });
  await h.touchPump();
  assert.equal(!!h.context.T.releaseUnknown, false);
});


test('P0B lost Up HTTP reply clears local uncertainty when daemon already confirms release', async () => {
  const sent = [];
  const h = touchHarness({ S: { daemon: { control: { phase: 'NeedsReconciliation', generation: 6 } } },
    loadDeviceState: async () => { h.context.S.daemon.control = { phase: 'ActorOwned', generation: 7, inFlight: 0, contactHeld: false }; },
    act: async (...args) => { sent.push(args); return { ok: false }; } });
  h.context.T.on = false; h.context.T.releaseUnknown = true;
  const { reconcileTouch } = handlers(['reconcileTouch'], h.context);
  assert.equal(await reconcileTouch(), true);
  assert.equal(h.context.T.releaseUnknown, false);
  assert.deepEqual(sent, [], 'a settled daemon must not be sent an invalid reconciliation');
});

test('P0B refresh keeps the release fence without explicit daemon proof or successful reconciliation', async () => {
  for (const control of [undefined, {}, { phase: 'ActorOwned', generation: 7 },
    { phase: 'ActorOwned', generation: 7, inFlight: 1, contactHeld: false },
    { phase: 'ActorOwned', generation: 7, inFlight: 0, contactHeld: true },
    { phase: 'NeedsReconciliation', generation: 7, inFlight: 0, contactHeld: false }]) {
    const sent = [];
    const h = touchHarness({ S: { daemon: { control } }, loadDeviceState: async () => {},
      act: async (...args) => { sent.push(args); return { ok: false }; } });
    h.context.T.on = false; h.context.T.releaseUnknown = true;
    assert.equal(await handlers(['reconcileTouch'], h.context).reconcileTouch(), false);
    assert.equal(h.context.T.releaseUnknown, true);
    assert.equal(sent.length, control?.phase === 'NeedsReconciliation' ? 1 : 0);
  }
});
