import { readFileSync } from 'node:fs';
import test from 'node:test';
import assert from 'node:assert/strict';
import wasm from '../web/wasm.mjs';

const geometry = zoom => ({ rect: { left: 30, top: 20, width: 390 * zoom, height: 844 * zoom }, width: 390, height: 844, dpt_scale: 1, generation: 1 });
function machine() {
  let state = null, time = 0;
  return { step(type, fields = {}) { state = wasm.interactionStep(state, { type, now: time, ...fields }); return state; }, tick(ms) { time += ms; }, get state() { return state; } };
}
function begin(m, zoom = 1) { return m.step('begin', { id: 1, primary: true, x: 130 * zoom + 30, y: 200 * zoom + 20, geometry: geometry(zoom), mode: 'auto' }); }
function move(m, dx, zoom = 1) { return m.step('move', { id: 1, x: (130 + dx) * zoom + 30, y: 200 * zoom + 20, geometry: geometry(zoom) }); }
function end(m, dx = 0, zoom = 1) { return m.step('end', { id: 1, x: (130 + dx) * zoom + 30, y: 200 * zoom + 20, geometry: geometry(zoom) }); }

test('Dpt classification is invariant under zoom, letterbox and DPR; Moving never returns to tap', () => {
  for (const zoom of [0.5, 1, 2]) {
    const m = machine(); begin(m, zoom);
    for (let i = 0; i < 100; i++) { move(m, 8.1, zoom); move(m, 7.9, zoom); }
    end(m, 0, zoom);
    assert.equal(m.state.queue[0].command.tool, 'phone_swipe');
    const tap = machine(); begin(tap, zoom); move(tap, 7.9, zoom); end(tap, 7.9, zoom);
    assert.equal(tap.state.queue[0].command.tool, 'phone_tap');
  }
});
test('500ms long press, 6 Dpt eligibility, hold then drag and a single semantic operation', () => {
  for (const [ms, dx, tool] of [[499, 0, 'phone_tap'], [500, 6, 'phone_long_press'], [501, 6.1, 'phone_tap'], [501, 8.1, 'phone_swipe']]) {
    const m = machine(); begin(m); move(m, dx); m.tick(ms); end(m, dx);
    assert.equal(m.state.queue[0].command.tool, tool);
    assert.equal(m.state.queue.length, 1);
  }
  const m = machine(); begin(m); m.tick(500); move(m, 9); m.tick(100); end(m, 15);
  assert.equal(m.state.queue[0].command.args.hold, 0.5);
});
test('cancel paths clear local Down, queue and cannot revive on pointerup or late reply', () => {
  for (const reason of ['pointercancel', 'lostpointercapture', 'blur', 'hidden', 'pagehide', 'websocket', 'fence', 'unmount', 'geometry']) {
    const m = machine(); begin(m); end(m); m.step('dispatch'); begin(m);
    m.step('cancel', { reason }); end(m);
    assert.equal(m.state.active, null, reason);
    assert.equal(m.state.queue.length, 0, reason);
    assert.equal(m.state.overlays[0].status, 'unknown', reason);
    m.step('reply', { id: 1, status: 'sent' });
    assert.equal(m.state.overlays[0].status, 'unknown', 'late success cannot erase cancellation uncertainty');
  }
});
test('single flight, four waiting operations, 250ms expiry, revocation clears with a notice', () => {
  const m = machine(); begin(m); end(m); m.step('dispatch');
  for (let i = 0; i < 5; i++) { begin(m); end(m); }
  assert.equal(m.state.queue.length, 4);
  assert.match(m.state.notice, /上限/);
  m.tick(251); m.step('tick');
  assert.equal(m.state.queue.length, 0);
  assert.ok(m.state.overlays.some(o => o.status === 'not_sent'));
  m.step('cancel', { reason: 'fence' });
  assert.match(m.state.notice, /清空/);
});
test('pending, queued, transport receipt and Unknown are distinct; operation overlay deduplicates', () => {
  const m = machine(); begin(m);
  assert.equal(m.state.overlays[0].status, 'pending');
  end(m); assert.equal(m.state.overlays.length, 1); assert.equal(m.state.overlays[0].status, 'queued');
  m.step('dispatch'); assert.equal(m.state.overlays[0].status, 'queued');
  m.step('reply', { id: 1, status: 'sent' });
  m.step('reply', { id: 1, status: 'unknown' });
  assert.equal(m.state.overlays.length, 1); assert.equal(m.state.overlays[0].status, 'sent');
});
test('stale frames, geometry changes and missing density never authorize inferred gestures', () => {
  const m = machine(); m.step('frame', { connected: true, stamp: 0, video: false }); m.tick(5001); m.step('tick');
  assert.equal(m.state.stale, true); begin(m); end(m); assert.equal(m.state.queue.length, 0);
  m.step('frame', { connected: true, stamp: 5001, video: false });
  begin(m); end(m); assert.equal(m.state.queue.length, 1);
  const n = machine(); n.step('begin', { id: 1, primary: true, x: 100, y: 100, geometry: { ...geometry(1), dpt_scale: null }, mode: 'auto' });
  assert.equal(n.state.active, null); assert.match(n.state.notice, /单位/);
  begin(n); n.step('end', { id: 1, x: 100, y: 100, geometry: geometry(2) }); assert.equal(n.state.queue.length, 0);
});

test('single primary pointer, letterbox clamp, frozen geometry and bounded 1000Hz move sampling', () => {
  const m = machine();
  m.step('begin', { id: 2, primary: false, x: 160, y: 220, geometry: geometry(1), mode: 'auto' });
  assert.equal(m.state.active, null);
  begin(m); m.step('begin', { id: 2, primary: true, x: 160, y: 220, geometry: geometry(1), mode: 'auto' });
  assert.equal(m.state.active.pointer, 1);
  for (let i = 0; i < 10000; i++) { m.tick(1); move(m, i % 10); }
  assert.equal(m.state.queue.length, 0, 'discrete moves are never transmitted or queued');
  assert.equal(m.state.overlays.length, 1);
  end(m, 9); assert.equal(m.state.queue.length, 1);
  const n = machine(); begin(n);
  n.step('move', { id: 1, x: -100, y: 220, geometry: geometry(1) });
  assert.equal(n.state.active.to.x, 0, 'captured coordinates clamp after Down');
  n.tick(500); n.step('tick'); assert.equal(n.state.active, null);
  const boxed = machine(), g = { ...geometry(1), rect: { left: 0, top: 0, width: 1000, height: 844 } };
  boxed.step('begin', { id: 1, primary: true, x: 50, y: 220, geometry: g, mode: 'auto' });
  assert.equal(boxed.state.active, null, 'letterbox is never a Down target');
});
test('NotSent fades, Unknown survives timers, and video/screenshots use separate expiry budgets', () => {
  const m = machine(); begin(m); end(m); m.step('dispatch'); m.step('reply', { id: 1, status: 'not_sent' });
  m.tick(1251); m.step('tick'); assert.equal(m.state.overlays.length, 0);
  begin(m); end(m); m.step('dispatch'); m.step('reply', { id: 2, status: 'unknown' });
  m.tick(10000); m.step('tick'); assert.equal(m.state.overlays[0].status, 'unknown');
  assert.equal(m.state.blocked, true);
  for (const [video, budget] of [[true, 2000], [false, 5000]]) {
    const n = machine(); n.step('frame', { connected: true, stamp: 0, video }); n.tick(budget); n.step('tick');
    assert.equal(n.state.stale, false); n.tick(1); n.step('tick'); assert.equal(n.state.stale, true);
    n.step('frame', { connected: true, stamp: 0, video }); assert.equal(n.state.stale, true, 'reconnection is not a fresh frame');
  }
});

test('verified density changes native units without changing Dpt slop; crop offsets map to API coordinates', () => {
  const m = machine(), g = { ...geometry(1), dpt_scale: 2, offset_x: 40, offset_y: 60 };
  m.step('begin', { id: 1, primary: true, x: 160, y: 220, geometry: g, mode: 'auto' });
  m.step('move', { id: 1, x: 175.8, y: 220, geometry: g });
  m.step('end', { id: 1, x: 175.8, y: 220, geometry: g });
  assert.equal(m.state.queue[0].command.tool, 'phone_tap');
  assert.deepEqual(m.state.queue[0].command.args, { x: 170, y: 260 });
});
test('Unknown reconciliation requires an explicit new frame and never replays the old operation', () => {
  const m = machine(); begin(m); end(m); m.step('dispatch'); m.step('reply', { id: 1, status: 'unknown' });
  m.step('reconcile'); assert.equal(m.state.blocked, true);
  m.tick(1); m.step('frame', { connected: true, stamp: 1, video: false });
  assert.equal(m.state.blocked, true);
  m.step('reconcile'); assert.equal(m.state.blocked, false);
  assert.equal(m.state.queue.length, 0); assert.equal(m.state.flight, null);
});

const x1Fixture = JSON.parse(readFileSync(new URL('../../crates/ictl-execution-core/tests/fixtures/x1.json', import.meta.url), 'utf8'));
for (const reason of x1Fixture.lifecycle) test(`X1 lifecycle matrix: ${reason}`, () => {
  for (const phase of ['pressed', 'queued', 'in_flight']) {
    const m = machine(); begin(m);
    if (phase !== 'pressed') end(m);
    if (phase === 'in_flight') m.step('dispatch');
    m.step('cancel', { reason }); m.step('cancel', { reason });
    assert.equal(m.state.active, null); assert.equal(m.state.queue.length, 0);
    assert.equal(m.state.blocked, phase === 'in_flight');
    for (const id of [99, 1, 1]) m.step('reply', { id, status: 'sent' });
    m.step('dispatch');
    assert.equal(m.state.flight, null); assert.equal(m.state.overlays.length, 1);
    assert.equal(m.state.overlays[0].status, phase === 'in_flight' ? 'unknown' : 'not_sent');
  }
});

for (const c of x1Fixture.cancellation) test(`X1 A-side terminal receipt: ${c.name}`, () => {
  const m = machine(); begin(m);
  if (c.fault === 'before') {
    m.step('cancel', { reason: c.name }); end(m);
    assert.equal(m.state.queue.length, c.writes);
    assert.equal(m.state.overlays[0].status, c.delivery);
    return;
  }
  end(m); m.step('dispatch');
  assert.equal(Number(m.state.flight !== null), c.writes);
  if (['cancel', 'duplicate'].includes(c.fault)) m.step('cancel', { reason: c.name });
  if (c.fault === 'duplicate') m.step('cancel', { reason: c.name });
  // The B-side receipt is the shared fixture fact. A-side cancellation still retains its review marker.
  m.step('reply', { id: 1, status: c.delivery });
  for (const id of [99, 1, 1]) m.step('reply', { id, status: 'sent' });
  m.step('dispatch');
  assert.equal(m.state.flight, null); assert.equal(m.state.queue.length, 0);
  assert.equal(m.state.overlays.length, 1); assert.equal(m.state.overlays[0].status, 'unknown');
  assert.equal(m.state.blocked, true);
});

test('P0B hardware and text receipts share the Unknown review gate', () => {
  const m = machine();
  m.step('command_reply', { status: 'not_sent' }); assert.equal(m.state.blocked, false);
  m.step('command_reply', { status: 'unknown' }); assert.equal(m.state.blocked, true);
  begin(m); end(m); assert.equal(m.state.queue.length, 0);
  assert.match(m.state.notice, /核对/);
});

test('F3c-3 every viewer zoom step and fit preserve exact tap points in scrolled client rectangles', () => {
  for (const zoom of [0.5, 0.67, 0.75, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 0.823]) {
    for (const [left,top] of [[30,20],[-120,-240]]) {
      const m=machine();
      const g={...geometry(zoom),rect:{left,top,width:390*zoom,height:844*zoom}};
      const event={id:1,x:left+130*zoom,y:top+200*zoom,geometry:g};
      m.step('begin',{...event,primary:true,mode:'tap'});
      m.step('end',event);
      assert.deepEqual(m.state.queue[0].command,{tool:'phone_tap',args:{x:130,y:200}},`zoom ${zoom}, origin ${left},${top}`);
    }
  }
});
