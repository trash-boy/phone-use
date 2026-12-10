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

test('P2 LAN HTTP continuity works without randomUUID or subtle', async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis,'crypto');
  const saved = Object.fromEntries(['document','MutationObserver','addEventListener','sessionStorage','location'].map(k=>[k,Object.getOwnPropertyDescriptor(globalThis,k)]));
  try {
    const root={querySelectorAll:()=>[],querySelector:()=>null,addEventListener(){}};
    Object.assign(globalThis,{document:{getElementById:()=>root},MutationObserver:class{observe(){}},addEventListener(){},sessionStorage:memory(),location:{origin:'http://192.168.1.5'}});
    const { webcrypto, createHash }=await import('node:crypto');
    Object.defineProperty(globalThis,'crypto',{configurable:true,value:{getRandomValues: webcrypto.getRandomValues.bind(webcrypto)}});
    const m=await import('../../crates/ictl-web/src/ui/continuity.mjs?p2-lan');
    m.startContinuity();
    assert.equal(await m.setPrincipal('SECRET'),false);
    m.rememberConnection();
    assert.equal(await m.setPrincipal('SECRET'),true,'same principal retains scope');
    const salt=sessionStorage.getItem('phone-use.ui.salt');
    assert.equal(salt.length,64,'salt has 256 bits of browser cryptographic randomness');
    const expected=createHash('sha256').update(`${salt}:${location.origin}:SECRET`).digest('hex');
    assert.equal(JSON.parse(sessionStorage.getItem('phone-use.ui.v1.'+expected)).connected,true,'pure JS SHA-256 matches the standard digest');

    assert.equal(await m.setPrincipal('OTHER_SECRET'),false,'principals remain isolated');
    assert.equal(await m.setPrincipal(''),false);
  } finally {
    for(const [k,v] of Object.entries(saved)) {if(v)Object.defineProperty(globalThis,k,v);else delete globalThis[k];}
    if(original)Object.defineProperty(globalThis,'crypto',original);else delete globalThis.crypto;
  }
});

test('P2 access tokens require opt-in and expire within thirty days',async()=>{
  const original=Object.getOwnPropertyDescriptor(globalThis,'localStorage');
  const s=memory();Object.defineProperty(globalThis,'localStorage',{configurable:true,value:s});
  try {
    const m=await import('../../crates/ictl-web/src/ui/continuity.mjs');
    m.saveAccessToken('SECRET',false);assert.equal(s.getItem('phone-use.access-token'),null);
    m.saveAccessToken('SECRET',true);
    const record=JSON.parse(s.getItem('phone-use.access-token'));
    assert.equal(record.token,'SECRET'); assert.ok(record.expiresAt<=Date.now()+30*86400000);
    assert.equal(m.readAccessToken(),'SECRET');
    for(const value of ['OLD_RAW_SECRET','{',JSON.stringify({token:'SECRET',expiresAt:Date.now()-1}),JSON.stringify({token:'SECRET',expiresAt:Date.now()+31*86400000})]) {
      s.setItem('phone-use.access-token',value);assert.equal(m.readAccessToken(),'');assert.equal(s.getItem('phone-use.access-token'),null);
    }
    m.saveAccessToken('SECRET',true);m.clearAccessToken();assert.equal(m.readAccessToken(),'');
    Object.defineProperty(globalThis,'localStorage',{configurable:true,get(){throw Error('blocked');}});
    assert.doesNotThrow(()=>m.saveAccessToken('SECRET',true));assert.equal(m.readAccessToken(),'');assert.doesNotThrow(()=>m.clearAccessToken());
  } finally { if(original)Object.defineProperty(globalThis,'localStorage',original);else delete globalThis.localStorage; }
});
