import test from 'node:test';
import assert from 'node:assert/strict';
import { anchorTarget, readState, writeState, NEAR_BOTTOM } from '../../crates/ictl-web/src/ui/continuity.mjs';

const memory = () => { const m = new Map(); return { getItem: k => m.get(k) ?? null, setItem: (k,v) => m.set(k,v), removeItem: k => m.delete(k) }; };
test('reading anchors use identity then nearest surviving predecessor, never a foreign task scrollTop', () => {
  const saved = { id: 'c', offset: -12, before: ['b','a'], follow: false };
  assert.deepEqual(anchorTarget(saved, ['a','b','c']), { id:'c', offset:-12 });
  assert.deepEqual(anchorTarget(saved, ['a','b','d']), { id:'b', offset:-12 });
  assert.equal(anchorTarget(saved, ['x','y']), null);
  assert.equal(NEAR_BOTTOM, 64);
});
test('versioned allowlist rejects corruption, oversize, non-finite offsets and secrets', () => {
  const s = memory();
  assert.equal(writeState(s, 'p', { tab:'mcp', expanded:true, anchors:{ chat:{id:'a', offset:2, before:[], follow:false} }, token:'SECRET', input:'DRAFT', screenshot:'PIXELS' }), true);
  assert.equal(s.getItem('p').includes('SECRET'), false);
  assert.equal(s.getItem('p').includes('DRAFT'), false);
  assert.equal(s.getItem('p').includes('PIXELS'), false);
  assert.equal(readState(s,'p').tab, 'mcp');
  const wide=Object.fromEntries(Array.from({length:20},(_,i)=>[String(i),{id:'行'.repeat(200),offset:0,before:Array(10).fill('行'.repeat(200)),follow:false}]));
  assert.equal(writeState(s,'wide',{anchors:wide}),false,'the 100KB bound counts UTF-8 bytes');
  for (const bad of ['{', JSON.stringify({v:99}), ' '.repeat(102401)]) {
    s.setItem('p', bad); assert.equal(readState(s,'p'), null);
  }
  assert.equal(writeState(s,'p',{anchors:{chat:{id:'a',offset:Infinity}}}), false);
});
test('blocked storage and quota failures leave safe defaults', () => {
  const blocked = {getItem(){throw Error('denied');},setItem(){throw Error('quota');}};
  assert.equal(readState(blocked,'p'), null);
  assert.equal(writeState(blocked,'p',{tab:'task'}), false);
});
