import test from 'node:test';
import assert from 'node:assert/strict';
import { consumeTaskEvents } from '../../crates/ictl-web/src/ui/local-events.mjs';

test('local task SSE accepts replay, fragmented UTF-8/CRLF and multiple data lines', async () => {
  const bytes = new TextEncoder().encode(': heartbeat\r\n\r\nevent: step\r\ndata: {"id":1,\r\ndata: "thought":"读取屏幕"}\r\n\r\nevent: done\ndata: {"ok":true,"summary":"完成"}\n\n');
  const response = new Response(new ReadableStream({start(c) {for (const byte of bytes) c.enqueue(Uint8Array.of(byte)); c.close();}}));
  const events = [];
  await consumeTaskEvents(response, (event,data) => events.push({event,data}));
  assert.deepEqual(events,[{event:'step',data:{id:1,thought:'读取屏幕'}},{event:'done',data:{ok:true,summary:'完成'}}]);
});
test('local task stream failure rejects so the controller can refollow', async () => {
  const response = new Response(new ReadableStream({start(c) {c.error(new Error('disconnected'));}}));
  await assert.rejects(consumeTaskEvents(response,()=>{}), /disconnected/);
});

test('invalid event payload cancels its open stream before refollowing', async () => {
  let cancelled = false;
  const response = new Response(new ReadableStream({
    start(c) { c.enqueue(new TextEncoder().encode('event: step\ndata: invalid-json\n\n')); },
    cancel() { cancelled = true; },
  }));
  await assert.rejects(consumeTaskEvents(response,()=>{}), SyntaxError);
  assert.equal(cancelled,true);
});
