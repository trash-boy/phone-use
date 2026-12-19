import test from "node:test";
import assert from "node:assert/strict";
import { AndroidCommands, androidUID, inputViewport, quote } from "../web/android/core.mjs";
import { AndroidRelay, encodeFrame, decodeFrame } from "../web/android/relay.mjs";
import { encodeFrame as nodeEncode, decodeFrame as nodeDecode } from "./support/relay-protocol.mjs";
import { BrowserClient } from "../web/client.mjs";
import { readFileSync } from "node:fs";
const m2aCases = JSON.parse(readFileSync(new URL("../../platforms/android/tests/fixtures/m2a.json", import.meta.url), "utf8"));
for (const scenario of m2aCases) test(`M2a shared native/WASM: ${scenario.name}`, async () => {
  const { adapter, state, shell } = fixture();
  state.tree = () => scenario.xml;
  if (scenario.noViewport) state.screen = "";
  const response = await adapter.execute(scenario.request, signal(), "en");
  assert.equal(response.kind, scenario.kind);
  if (scenario.text) assert.ok((response.text ?? response.message).includes(scenario.text), JSON.stringify(response));
  assert.deepEqual(shell().filter(c => c.startsWith("input tap")), scenario.tap ? [`${scenario.tap} 2>&1`] : []);
});
test("M2a cancellation stops a pending read and the plain-dump fallback", async () => {
  const controller = new AbortController(), calls = [];
  const { adapter } = fixture({ shell: async (command) => {
    calls.push(command);
    controller.abort();
    return new Promise(() => {});
  } });
  assert.equal((await adapter.execute({ op: "wait_for", text: "Target", timeout_ms: 1000 }, controller.signal)).failure.delivery, "not_sent");
  assert.equal(calls.length, 1);
});
test("M2a total budget bounds a shell that ignores its timeout", async () => {
  const calls = [];
  const { adapter } = fixture({ shell: async (command, _signal, timeout) => {
    calls.push([command, timeout]);
    return new Promise(() => {});
  } });
  const result = await adapter.execute({ op: "wait_for", text: "Target", timeout_ms: 10 }, signal(), "en");
  assert.equal(result.kind, "error");
  assert.equal(result.failure.delivery, "not_sent");
  assert.equal(calls.length, 1);
  assert.ok(calls[0][1] <= 10);
});
const turn = () => new Promise((resolve) => setImmediate(resolve));
const signal = () => new AbortController().signal;
const xml = '<hierarchy rotation="0"><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]"><node text="搜索 &amp; 设置" content-desc="中文" resource-id="com.android.settings:id/search" class="android.widget.TextView" enabled="true" bounds="[10,20][210,120]"/><node text="hidden" visible-to-user="false" bounds="[0,0][1,1]"/></node></hierarchy>';
const viewport = (orientation = 0, w = 1080, h = 2400) => `  Viewport INTERNAL: displayId=0, valid=true, orientation=${orientation}, logicalFrame=[0, 0, ${w}, ${h}]`;
// Node has no canvas: a stand-in that records the crops drawn and answers a 3-byte "JPEG"
const draws = [];
globalThis.OffscreenCanvas = class {
  constructor(width, height) { this.size = [width, height]; }
  getContext() { return { drawImage: (...args) => { this.sample = args[0]; draws.push(args); },
    clearRect: () => { this.sample = null; },
    getImageData: (_x,_y,w,h) => ({data:new Uint8ClampedArray(w*h*4).fill(this.sample?.pixel ?? 0)}) }; }
  async convertToBlob() { return { size: 3, arrayBuffer: async () => Uint8Array.of(1, 2, 3).buffer }; }
};
const video = (frames = { n: 0 }) => ({ mailbox: {}, snapshot: async () => {
  frames.n++;
  return { bitmap: { width: 576, height: 1280, close() { frames.closed = (frames.closed || 0) + 1; } },
    viewport: { width: 1080, height: 2400, orientation: 0 }, sourceBytes: 999, sourceFormat: "h264-stream" };
} });
/// The shared executor on a scripted phone: `screen` is what `dumpsys input` reports (change it to turn the phone)
function fixture(overrides = {}) {
  const calls = [], state = { screen: viewport(), tree: () => xml };
  const adapter = new AndroidCommands({ deviceId: "android:ABC", video: video(),
    controller: { setClipboard: async (value) => calls.push(["clipboard", value]), injectKeyCode: async (key) => calls.push(["key", key.keyCode, key.action]) },
    shell: async (command) => {
      calls.push(["shell", command]);
      if (command.startsWith("dumpsys input")) return state.screen;
      if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
      if (command.startsWith("uiautomator")) return state.tree();
      return "";
    }, ...overrides });
  const shell = () => calls.filter((c) => c[0] === "shell").map((c) => c[1]);
  return { adapter, calls, state, shell };
}
test("Android serial namespaces preserve case and cannot alias an Apple UID or path", () => {
  assert.equal(androidUID("ABC_1\0"), "android:ABC_1");
  assert.equal(androidUID("android:ABC_1"), "android:ABC_1");
  for (const value of ["", "../bad", "bad serial", "abc\0def", "x".repeat(129)]) assert.throws(() => androidUID(value));
  assert.equal(quote("https://test/?q=';$(touch /bad)"), "'https://test/?q='\\'';$(touch /bad)'");
  assert.deepEqual(inputViewport(viewport(1, 2400, 1080)), { width: 2400, height: 1080, orientation: 1 });
});
test("Android observation runs the shared executor: video frame, Chinese elements in screenshot pixels, usable image without a tree", async () => {
  const { adapter } = fixture();
  const result = JSON.parse((await adapter.execute({ op: "observe", limit: 80, snapshot_timeout_ms: 0 }, signal())).text);
  assert.equal(result.deviceId, "android:ABC"); assert.equal(result.imageBase64, "AQID");
  assert.match(result.elementsText, /搜索 & 设置/);
  assert.equal(result.timings.sourceFormat, "h264-stream");
  assert.deepEqual(adapter.view, { width: 576, height: 1280, nativeWidth: 1080, nativeHeight: 2400, orientation: 0 });
  const { adapter: fallback } = fixture({ shell: async () => { throw new Error("UI busy"); } });
  const partial = JSON.parse((await fallback.execute({ op: "observe", limit: 80, snapshot_timeout_ms: 0 }, signal())).text);
  assert.equal(partial.imageBase64, result.imageBase64); assert.match(partial.elementsError, /unavailable/);
});
test('Android WebUSB WindowReader reuses the process, never the tree, and drops malformed streams',async()=>{
  let opened=0,reads=0,closed=0;
  const {adapter,shell}=fixture({
    windowReaderDex:Buffer.from('dex\nfixture').toString('base64'),
    async openWindowReader(command,abort){
      opened++;
      assert.match(command,/phoneuse\.WindowReader/);
      let out;
      const stdout=new ReadableStream({start(c){out=c;}});
      abort.addEventListener('abort',()=>{closed++;out.close();});
      const stdin=new WritableStream({write(request){
        assert.deepEqual([...request],[87]);reads++;
        if(reads===3){out.enqueue(Uint8Array.of(255,255,255,255));return;}
        const body=Buffer.from(`<displays><display id="0"><window type="TYPE_APPLICATION" layer="0" bounds="[0,0][1080,2400]"><hierarchy><node class="android.widget.Button" text="Fresh ${reads}" enabled="true" bounds="[0,0][200,200]"/></hierarchy></window></display></displays>`);
        const size=Buffer.alloc(4);size.writeUInt32BE(body.length);
        out.enqueue(size.subarray(0,2));out.enqueue(Buffer.concat([size.subarray(2),body]));
      }});
      return {stdin,stdout};
    }
  });
  const observe=async limit=>JSON.parse((await adapter.execute({op:'observe',limit,snapshot_timeout_ms:1000},signal())).text);
  await observe(0);assert.equal(opened,0);
  assert.match((await observe(10)).elementsText,/Fresh 1/);
  assert.match((await observe(10)).elementsText,/Fresh 2/);
  assert.equal(opened,1);assert.equal(shell().filter(c=>c.startsWith('uiautomator')).length,0);
  for(let i=0;i<2;i++)assert.match((await observe(10)).elementsText,/搜索 & 设置/);
  assert.deepEqual([reads,opened,closed],[3,1,1]);
});

test('Android WindowReader warmup never waits for spawn, reads early or replays a launch', {timeout:10000},async()=>{
  for(const mode of ['ready','unhinted','other app','blocked','slow','failed spawn','failed launch','cancel']){
    let opened=0,writes=0,closed=0,launches=0;
    const pending=Promise.withResolvers(),ac=new AbortController();
    const app=mode==='other app'?'com.android.settings':'com.miui.calculator';
    const {adapter}=fixture({
      windowReaderDex:Buffer.from('dex\nfixture').toString('base64'),
      async openWindowReader(_command,abort){
        opened++;
        abort.addEventListener('abort',()=>closed++);
        if(mode==='slow')await pending.promise;
        if(mode==='failed spawn')throw Error('reader unavailable');
        return {stdout:new ReadableStream(),stdin:new WritableStream({write(){writes++}})};
      },
      async shell(cmd){
        if(cmd.startsWith('cmd package resolve-activity'))return `${app}/.Main`;
        assert.ok(cmd.startsWith('am start'));
        launches++;
        await turn();
        if(mode==='cancel')ac.abort();
        return mode==='failed launch'?'Status: failed':'Status: ok';
      }
    });
    const request={op:'launch_app',app};
    const options={inputBlocked:mode==='blocked',warmWindowReader:mode!=='unhinted'};
    const answer=await adapter.execute(request,Object.assign(ac.signal,options),'en');
    pending.resolve();await turn();
    const active=!['unhinted','other app','blocked'].includes(mode);
    assert.deepEqual([opened,writes,launches],[Number(active),0,Number(mode!=='blocked')],mode);
    if(mode!=='cancel')assert.equal(answer.kind,['failed launch','blocked'].includes(mode)?'error':'text',mode);
    assert.equal(closed,Number(active&&mode!=='ready'),mode);
    if(mode==='ready'){
      const second=await adapter.execute(request,Object.assign(signal(),options),'en');
      assert.equal(second.kind,'text');assert.deepEqual([opened,writes,launches],[1,0,2]);
    }
    adapter.free();
  }
});

test("zero element limits skip the hierarchy; a region crops the frame with an exact coordinate mapping", async () => {
  const { adapter, shell } = fixture();
  const observation = JSON.parse((await adapter.execute({ op: "observe", limit: 0, snapshot_timeout_ms: 0 }, signal())).text);
  assert.equal(observation.elementsText, ""); assert.equal(observation.elementsError, undefined);
  assert.equal(shell().filter((c) => c.startsWith("uiautomator")).length, 0, "OCR-only observations must skip uiautomator");
  const full = await adapter.execute({ op: "screenshot", region: null }, signal());
  assert.equal(full.kind, "image"); assert.equal(full.geometry.coordinate_scale, 1);
  const crop = await adapter.execute({ op: "screenshot", region: [1.25, 2.5, 10.6, 20.4] }, signal());
  assert.deepEqual(crop.geometry.region, { x: 1.25, y: 2.5, width: 10.6, height: 20.4 });
  assert.equal(crop.geometry.width, 11); assert.equal(crop.geometry.height, 20);
  assert.deepEqual(draws.at(-1).slice(1), [1.25, 2.5, 10.6, 20.4, 0, 0, 11, 20]);
});
test("Android coordinate actions map to display pixels and stop when the phone turned since the screenshot", async () => {
  const { adapter, state, shell } = fixture();
  await adapter.execute({ op: "screenshot", region: null }, signal());
  await adapter.execute({ op: "tap", x: 288, y: 640, count: 1 }, signal());
  assert.ok(shell().some((c) => c.startsWith("input tap 540 1200")), shell().join("\n"));
  state.screen = viewport(2);
  const turned = await adapter.execute({ op: "tap", x: 288, y: 640, count: 1 }, signal());
  assert.equal(turned.kind, "error"); assert.match(turned.message, /turned|方向/);
  state.screen = viewport(0, 2400, 1080);
  const length = shell().length;
  const swiped = await adapter.execute({ op: "swipe", from: [1, 1], to: [2, 2], seconds: 0.3, hold: 0 }, signal());
  assert.equal(swiped.kind, "error");
  assert.ok(!shell().slice(length).some((c) => c.startsWith("input")), "no input after the phone turned");
});
test("Android verified text pastes through scrcpy and only then submits; missing target taps nothing", async () => {
  const scenario = JSON.parse(readFileSync(new URL("../../platforms/android/tests/fixtures/m2b.json", import.meta.url), "utf8"))
    .find(c => c.request.submit && !c.code);
  let reads = 0;
  const { adapter, calls } = fixture({ shell: async command => {
    if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
    if (command.startsWith("uiautomator")) return scenario.trees[Math.min(reads++, scenario.trees.length - 1)];
    return "";
  }});
  const typed = await adapter.execute(scenario.request, signal());
  assert.equal(typed.outcome.field_verified, true);
  assert.deepEqual(calls.filter(c => c[0] === "clipboard"), [["clipboard", { content: scenario.request.text, paste: true, sequence: 1n }]]);
  assert.deepEqual(calls.filter(c => c[0] === "key"), [["key", 66, 0], ["key", 66, 1]]);
  const result = await adapter.execute({ op: "tap_element", text: "not present", index: 0 }, signal());
  assert.equal(result.outcome.tapped_nothing, true);
  const bad = await adapter.execute({ op: "launch_app", app: "x; touch /bad" }, signal());
  assert.equal(bad.kind, "error");
  assert.ok(!calls.some((c) => String(c[1]).includes("touch")));
});
test("a cancelled Android request rejects and sends no input", async () => {
  const { adapter, shell } = fixture();
  const abort = new AbortController(); abort.abort();
  await assert.rejects(adapter.execute({ op: "tap", x: 1, y: 1, count: 1 }, abort.signal));
  assert.equal(shell().length, 0);
});
class Socket extends EventTarget {
  sent = []; send(bytes) { this.sent.push(decodeFrame(bytes)); } close() { this.closed = true; }
  receive(type, id, value) { this.dispatchEvent(new MessageEvent("message", { data: encodeFrame(type, id, value).buffer })); }
}
function relayFixture(execute) {
  const socket = new Socket(); const relay = new AndroidRelay(socket, "android:ABC", execute);
  socket.receive(17, 0, { ready: true, deviceId: "android:ABC" });
  return { socket, relay };
}
test('split observation preserves Unicode and numeric metadata, omitting only the original image', async t=>{
  const deviceId='android:ABC';
  const early='{"deviceId":"android:ABC","caption":"屏幕📷","coordinateMapping":{"scaleX":1.0},"imageBase64":"AQID"}';
  const complete=early.slice(0,-1)+',"elementsText":"页面","timings":{"n":12}}';
  const cases=[complete, complete.replace('"imageBase64":','"imageBase64": '),
    complete.replace('AQID','BAUG'),complete.replace('"imageBase64":','"nested":{"imageBase64":"AQID"},"imageBase64":')];
  let index=0;
  const {socket,relay}=relayFixture(async(_request,s)=>{
    s.onObservationImage(early);
    return {kind:'text',text:cases[index++],frameGuard:s.frameGuard};
  });
  t.after(()=>relay.close());await relay.ready;
  for(const [i,source] of cases.entries()){
    socket.receive(14,i+1,{deviceId,request:{op:'observe',limit:80,snapshot_timeout_ms:1000},control:{frameGuard:'r'+i,frameGeneration:1,inputBlocked:true,earlyImage:true}});
    await relay.chain;
    const [part,final]=socket.sent.splice(0);
    assert.equal(part.type,20);assert.equal(part.value.text,early);assert.equal(final.type,15);
    const expected=JSON.parse(source);
    if(expected.imageBase64==='AQID')expected.imageBase64=null;
    assert.deepEqual(JSON.parse(final.value.result.text),expected);
    assert.match(final.value.result.text,/"scaleX":1\.0/);
  }
});

test("Android relay wire format agrees with Rust/iOS framing and rejects oversized or mismatched frames", () => {
  const frame = encodeFrame(14, 7, { text: "你好" });
  const node = nodeDecode(frame);
  assert.equal(node.requestId, 7); assert.equal(node.type, 14);
  assert.deepEqual(decodeFrame(nodeEncode({ type: 15, requestId: 9, payload: Buffer.from('{"ok":true}') })), { type: 15, requestId: 9, value: { ok: true } });
  frame[2] = 1; assert.throws(() => decodeFrame(frame));
  assert.throws(() => encodeFrame(14, 1, "x".repeat(1024 * 1024)));
});
test("relay service calls (frame 19) resolve with the gateway's frame 18 reply and reject on error or close", async () => {
  const { socket, relay } = relayFixture(async () => ({ kind: "text", text: "ok" }));
  await relay.ready;
  const fetched = relay.service({ service: "fetch", url: "https://example.test/a" });
  const failed = relay.service({ service: "wdaSign" });
  const pending = relay.service({ service: "pairRecord.get" });
  assert.deepEqual(socket.sent.map((f) => [f.type, f.requestId, f.value.service]), [[19, 1, "fetch"], [19, 2, "wdaSign"], [19, 3, "pairRecord.get"]]);
  socket.receive(18, 2, { ok: false, error: "WDA signing is not available yet" });
  socket.receive(18, 1, { ok: true, result: { status: 200, bodyBase64: "" } });
  socket.receive(18, 99, { ok: true, result: null });
  assert.deepEqual(await fetched, { status: 200, bodyBase64: "" });
  await assert.rejects(failed, /WDA signing is not available yet/);
  assert.equal(relay.closed, false, "a reply to an unknown call is ignored");
  relay.close();
  await assert.rejects(pending, /Relay closed/);
  await assert.rejects(relay.service({ service: "fetch" }), /Relay closed/);
});
test("Android relay serializes actions, cancels queued work, and rejects duplicate action IDs without replay", async () => {
  let release; const gate = new Promise((resolve) => { release = resolve; }); const calls = [];
  const { socket, relay } = relayFixture(async (request) => { calls.push(request.x); if (request.x === 1) await gate; return { kind: "text", text: "ok" }; });
  await relay.ready;
  socket.receive(14, 1, { deviceId: "android:ABC", request: { op: "tap", x:1, y:1 } });
  socket.receive(14, 2, { deviceId: "android:ABC", request: { op: "tap", x:2, y:2 } });
  socket.receive(16, 2, null); await turn(); release(); await relay.chain;
  assert.deepEqual(calls, [1]); assert.deepEqual(socket.sent.map((f) => f.requestId), [1, 2]);
  assert.equal(socket.sent[1].value.result.failure.delivery, "not_sent");
  socket.receive(14, 1, { deviceId: "android:ABC", request: { op: "tap", x:1, y:1 } });
  assert.equal(relay.closed, true); assert.deepEqual(calls, [1]);
});
test("a tap that expires behind the previous WebUSB request is never dispatched", async () => {
  const calls = [];
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const { socket, relay } = relayFixture(async request => {
    calls.push(request.x);
    if (request.x === 1) await gate;
    return {kind: 'text', text: 'ok'};
  });
  await relay.ready;
  socket.receive(14, 1, { deviceId: 'android:ABC', request: { op: 'tap', x: 1, y: 1 } });
  socket.receive(14, 2, { deviceId: 'android:ABC', request: { op: 'tap', x: 2, y: 2 }, remainingMs: 1 });
  socket.receive(14, 3, { deviceId: 'android:ABC', request: { op: 'tap', x: 3, y: 3 }, remainingMs: 30000, expiresAtMs: Date.now() - 100 });
  await new Promise(resolve => setTimeout(resolve, 15));
  release();
  await relay.chain;
  assert.deepEqual(calls, [1]);
  assert.equal(socket.sent[1].value.result.failure.delivery, 'not_sent');
  assert.equal(socket.sent[2].value.result.failure.delivery, 'not_sent');
  relay.close();
});
test("M6a cancellation keeps the relay fenced until the stalled executor actually stops", async () => {
  let started, release;
  const start = new Promise(resolve => { started = resolve; });
  const stopped = new Promise(resolve => { release = resolve; });
  const calls = [];
  const { socket, relay } = relayFixture(async r => {
    calls.push(r.x);
    if (r.x === 1) { started(); await stopped; }
    return { kind: "text", text: "stopped" };
  });
  await relay.ready;
  socket.receive(14, 1, { deviceId: "android:ABC", request: { op: "tap", x:1, y:1 } });
  await start;
  socket.receive(16, 1, null);
  socket.receive(14, 2, { deviceId: "android:ABC", request: { op: "tap", x:2, y:2 } });
  await turn();
  assert.deepEqual(calls, [1]);
  assert.equal(socket.sent.length, 0, "cancel is not a stopped receipt");
  release();
  await relay.chain;
  assert.deepEqual(calls, [1, 2]);
  assert.deepEqual(socket.sent.map(frame => frame.requestId), [1, 2]);
  relay.close();
});
test("Android relay replies to malformed requests and keeps its queue usable", {timeout:3000}, async () => {
  const calls=[];
  const {socket,relay}=relayFixture(async request=>{calls.push(request.op);return {kind:"text",text:"ok"};});
  await relay.ready;
  const invalid=[{op:"first"},{op:"tap",x:"invalid",y:2},null,undefined];
  invalid.forEach((request,index)=>socket.receive(14,index+1,{deviceId:"android:ABC",request}));
  socket.receive(14,5,{deviceId:"android:ABC",request:{op:"status"},trace:{traceId:"password_SECRET"}});
  socket.receive(14,6,{deviceId:"android:ABC",request:{op:"status"}});
  await relay.chain;
  assert.equal(relay.closed,false); assert.deepEqual(calls,["status"]);
  assert.deepEqual(socket.sent.map(frame=>frame.requestId),[1,2,3,4,5,6]);
  for(const frame of socket.sent.slice(0,5)) {
    assert.equal(frame.value.result.kind,"error");
    assert.equal(frame.value.result.failure.delivery,"not_sent");
    assert.equal(frame.value.result.error.code,"INVALID_ARGUMENT");
    assert.ok(!JSON.stringify(frame.value.result).includes("password_SECRET"));
  }
  socket.receive(14,2,{deviceId:"android:ABC",request:{op:"status"}});
  assert.equal(relay.closed,true,"a rejected ID must never replay");
  assert.deepEqual(calls,["status"]);
});

test("Android relay preserves device diagnostics while redacting request secrets before truncation", {timeout:3000}, async () => {
  const secret="type_text_PRIVATE_密码",token="token_PRIVATE",pair="pairRecord_PRIVATE";
  const {socket,relay}=relayFixture(async request=>{
    if(request.op==="type_text") throw new Error(`ADB disconnected while typing ${secret}; token=${token}; pairRecord=${pair}`);
    if(request.op==="replace_text") return {kind:"error",message:`Field unreadable after ${secret}`,failure:{delivery:"unknown",stage:"readback"}};
    throw new Error("Target not found: accessibility tree unavailable");
  });
  await relay.ready;
  socket.receive(14,1,{deviceId:"android:ABC",request:{op:"type_text",text:secret,submit:false,token,pairRecord:{data:pair}}});
  socket.receive(14,2,{deviceId:"android:ABC",request:{op:"replace_text",text:secret,submit:false}});
  socket.receive(14,3,{deviceId:"android:ABC",request:{op:"status"}});
  await relay.chain;
  assert.match(socket.sent[0].value.result.message,/ADB disconnected/);
  assert.match(socket.sent[1].value.result.message,/Field unreadable/);
  assert.equal(socket.sent[1].value.result.failure.delivery,"unknown");
  assert.equal(socket.sent[2].value.result.message,"Target not found: accessibility tree unavailable");
  for(const frame of socket.sent) for(const value of [secret,token,pair]) assert.ok(!JSON.stringify(frame.value.result).includes(value));
  relay.close();
});

test("BrowserClient routes Android to its SDK without Apple pair records and closes the same SDK", async () => {
  let chosen = false, closed = false; const posts = [];
  const sdk = { requestUSBAccess() { chosen = true; return Promise.resolve({ device: {}, hello: { platform: "android", serialNumber: "ABC", vendorId: 123, productId: 456 } }); }, getPairRecord: async () => undefined,
    pairDevice: async () => ({ relay: { close() {} } }), closeDeviceRelayTarget: async () => { closed = true; } };
  const client = new BrowserClient({ sdk: { requestUSBAccess() { throw new Error("Wrong iOS SDK"); } }, androidSdk: sdk, usbEvents: null, fetchImpl: async (url, options) => {
    if (options.method === "POST") posts.push(JSON.parse(options.body));
    return { ok: true, json: async () => ({ id: "android-session", deviceId: "android:ABC", token: "secret" }) };
  } });
  const pending = client.connect({ apiBase: "http://cloud", platform: "android", accessToken: "controller" }); assert.equal(chosen, true);
  await pending; assert.equal(posts[0].device.platform, "android"); assert.equal(posts[0].device.serialNumber, "android:ABC"); assert.equal(posts[0].pairRecord, undefined);
  assert.equal(client.snapshot().session.platform, "android"); assert.equal(client.snapshot().phase, "connected");
  await client.disconnect(); assert.equal(closed, true);
});

test('Android video startup retries once after closing the previous stream and keeps shell fallback bounded', async () => {
  const {startAndroidControl}=await import('../web/android/sdk.mjs');
  for (const failures of [0,1,2,3]) {
    const target={abort:new AbortController()}, attempts=[], closed=[];
    const start=startAndroidControl(target,true,async video=>{
      assert.equal(closed.length,attempts.length*2);
      attempts.push(video);
      target.scrcpy={close:async()=>{await Promise.resolve();closed.push('client')}};
      target.video={close:()=>closed.push('video')};
      if(attempts.length<=failures)throw Error('handshake failed');
    },()=>{});
    if(failures===3)await assert.rejects(start,/handshake failed/);else await start;
    assert.deepEqual(attempts,[true,true,false].slice(0,failures+1));
    assert.deepEqual(closed,Array.from({length:failures},()=>['video','client']).flat());
  }
});

test('Android video startup never retries after cancellation or a control-only failure',async()=>{
  const {startAndroidControl}=await import('../web/android/sdk.mjs');
  for(const supports of [true,false]){
    const target={abort:new AbortController()},calls=[];
    const start=startAndroidControl(target,supports,async video=>{
      calls.push(video);throw Error('unavailable');
    },()=>target.abort.abort());
    await assert.rejects(start,supports?/cancelled/:/unavailable/);
    assert.deepEqual(calls,[supports]);
  }
});

test("ADB shell preserves raw screenshot bytes, reports nonzero exits, and closes cancelled streams", async () => {
  const { runShell } = await import('../web/android/sdk.mjs');
  const { ReadableStream } = await import('@yume-chan/stream-extra');
  let killed = 0, captured;
  const make = (bytes, code = 0) => ({ subprocess: { shellProtocol: { spawn: async (command, abort) => {
    captured = command;
    return { stdout: new ReadableStream({start(c){c.enqueue(bytes);c.close();}}), stderr: new ReadableStream({start(c){c.close();}}),exited:Promise.resolve(code),kill(){killed++;} };
  } } } });
  const raw = Uint8Array.from([137,80,78,71,13,10,26,10,0,255]);
  assert.deepEqual(await runShell(make(raw),'screencap -p',signal(),100,true),raw);assert.equal(captured,'screencap -p');assert.equal(killed,1);
  await assert.rejects(runShell(make(new Uint8Array(),1),'am start',signal(),100),/failed \(1\)/);assert.equal(killed,2);
  const abort = new AbortController();abort.abort();
  await assert.rejects(runShell(make(raw),'input tap 1 2',abort.signal));assert.equal(killed,2,'cancelled input must not dispatch');
});

test("Unicode adapter produces a real published scrcpy clipboard packet with the exact UTF-8 content", async () => {
  const { ScrcpyOptions3_3_3, ScrcpyControlMessageSerializer } = await import('@yume-chan/scrcpy');
  const serializer = new ScrcpyControlMessageSerializer(new ScrcpyOptions3_3_3({video:false,audio:false,control:true}));
  let bytes;
  const tree = JSON.parse(readFileSync(new URL("../../platforms/android/tests/fixtures/m2b.json", import.meta.url), "utf8"))[0].trees[0];
  const { adapter } = fixture({shell: async command => command.startsWith("dumpsys window") ? "mCurrentFocus=Window{42 u0 com.example/.Main}" : command.startsWith("uiautomator") ? tree : "", controller:{async setClipboard(message) {
    const result=serializer.setClipboard(message);
    bytes=Array.isArray(result)?result[0]:result;
  }}});
  const content='你好，Android 👋';
  await adapter.execute({op:'type_text',text:content,submit:false},signal());
  const view=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
  assert.equal(view.getBigUint64(1),1n);assert.equal(bytes[9],1,'paste must be enabled');
  assert.equal(view.getUint32(10),new TextEncoder().encode(content).length);
  assert.equal(new TextDecoder().decode(bytes.subarray(14)),content);
});

test("Android observation reads the tree while the screenshot is still being taken", async () => {
  let release; const gate = new Promise((resolve) => { release = resolve; });
  const slow = { mailbox: {}, snapshot: async () => { await gate; return video().snapshot(); } };
  const { adapter } = fixture({ video: slow });
  const observed = adapter.execute({ op: "observe", limit: 80, snapshot_timeout_ms: 0 }, signal());
  await new Promise((resolve) => setTimeout(resolve, 60)); release();
  const result = JSON.parse((await observed).text);
  assert.ok(result.timings.elementsMs < result.timings.screenshotMs, JSON.stringify(result.timings));
  assert.ok(result.timings.screenshotMs >= 50, JSON.stringify(result.timings));
});

test("Android elements keep unlabeled text fields and drop empty wrappers", async () => {
  const { adapter, state } = fixture();
  state.tree = () => '<hierarchy><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]"><node class="android.widget.EditText" focusable="true" bounds="[10,20][100,40]"/><node text="设置" bounds="[10,60][100,100]"/></node></hierarchy>';
  const listed = await adapter.execute({ op: "list_elements", filter: "", limit: 80 }, signal());
  const lines = listed.text.split("\n");
  assert.equal(lines.length, 2, listed.text); assert.match(lines[0], /EditText/); assert.match(lines[1], /设置/);
  assert.equal(listed.data.matched_count, 2);
});

test("production control-only options support Unicode paste ACK without subscribing to phone clipboard changes", async () => {
  const { createAndroidScrcpyOptions } = await import('../web/android/options.mjs');
  const { ScrcpyControlMessageSerializer } = await import('@yume-chan/scrcpy');
  const { BufferedReadableStream, ReadableStream } = await import('@yume-chan/stream-extra');
  const options = createAndroidScrcpyOptions();
  assert.equal(options.value.clipboardAutosync,false);
  assert.equal(options.value.sendDeviceMeta,false);
  assert.ok(options.serialize().includes("send_device_meta=false"));
  assert.equal(options.clipboard,undefined);
  await assert.rejects(options.deviceMessageParsers.parse(0,{}),/Unsolicited Android clipboard data rejected/);
  const serializer = new ScrcpyControlMessageSerializer(options);
  const [packet, acknowledged] = serializer.setClipboard({sequence:7n,content:'平板中文输入 🟢',paste:true});
  assert.equal(new TextDecoder().decode(packet.subarray(14)),'平板中文输入 🟢');
  const ack = new Uint8Array(8);new DataView(ack.buffer).setBigUint64(0,7n);
  const stream = new BufferedReadableStream(new ReadableStream({start(c){c.enqueue(ack);c.close();}}));
  await options.deviceMessageParsers.parse(1,stream);
  await acknowledged;
  const pending=serializer.setClipboard({sequence:8n,content:'cancelled',paste:true})[1];
  const rejected=assert.rejects(pending);
  options.deviceMessageParsers.close();
  await rejected;
});

test("published scrcpy client routes real clipboard control packets and ACKs with production options", async () => {
  const { createAndroidScrcpyOptions } = await import('../web/android/options.mjs');
  const { AdbScrcpyClient } = await import('@yume-chan/adb-scrcpy');
  const { Consumable, ReadableStream } = await import('@yume-chan/stream-extra');
  let input,wire;
  const client = new AdbScrcpyClient({ options:createAndroidScrcpyOptions(),
    process:{kill:async()=>input.close(),exited:new Promise(()=>{})},
    output:new ReadableStream({start(c){c.close();}}),
    controlStream:{ readable:new ReadableStream({start(c){input=c;}}),writable:new Consumable.WritableStream({write(bytes){
      wire=bytes;
      const ack=new Uint8Array(9);ack[0]=1;ack.set(bytes.subarray(1,9),1);input.enqueue(ack);
    }})},
  });
  await client.controller.setClipboard({sequence:23n,content:'真实控制通道中文',paste:true});
  assert.equal(new TextDecoder().decode(wire.subarray(14)),'真实控制通道中文');
  await client.close();
});

test("live video observations wait for a new decoded device frame and discard cached frames on failure", async () => {
  const { FrameMailbox } = await import('../web/android/video.mjs');
  const mailbox = new FrameMailbox();mailbox.configure();mailbox.publish({width:1280,height:848});
  let settled=false;
  const fresh=mailbox.wait({after:mailbox.sequence,epoch:mailbox.epoch,timeoutMs:100}).then(frame=>{settled=true;return frame;});
  await turn();assert.equal(settled,false,'a retained frame is not a fresh observation');
  mailbox.publish({width:1280,height:848});assert.equal((await fresh).sequence,2);
  mailbox.fail(new Error('decoder failed'));
  await assert.rejects(mailbox.wait({after:0}),/decoder failed/);assert.equal(mailbox.latest,null);assert.equal(mailbox.waiters.size,0);
});

test("rotation capture waits for a new encoder epoch and two rendered frames, including 180 degrees", async () => {
  const { FrameMailbox, sameViewport } = await import('../web/android/video.mjs');
  const mailbox=new FrameMailbox();mailbox.configure();mailbox.publish({width:1280,height:848});
  let settled=false;
  const fresh=mailbox.wait({after:mailbox.sequence,epoch:mailbox.epoch+1,minFrames:2,timeoutMs:100}).then(frame=>{settled=true;return frame;});
  mailbox.publish({width:1280,height:848});await turn();assert.equal(settled,false);
  mailbox.configure();mailbox.publish({width:1280,height:848});await turn();assert.equal(settled,false);
  mailbox.publish({width:1280,height:848});await fresh;
  assert.equal(sameViewport({width:3048,height:2032,orientation:0},{width:3048,height:2032,orientation:2}),false);
  assert.equal(sameViewport(null,{width:1,height:1,orientation:0}),false);
});

test("missing live frames and cancelled captures retire their waiters rather than returning placeholders", async () => {
  const { FrameMailbox } = await import('../web/android/video.mjs');
  const mailbox=new FrameMailbox();
  await assert.rejects(mailbox.wait({timeoutMs:5}),/No fresh Android video frame/);
  assert.equal(mailbox.waiters.size,0);
  const abort=new AbortController();const result=mailbox.wait({signal:abort.signal});abort.abort();
  await assert.rejects(result);assert.equal(mailbox.waiters.size,0);
});

test("video capture options limit device-side size and rate while keeping audio and clipboard autosync disabled", async () => {
  const { createAndroidScrcpyOptions } = await import('../web/android/options.mjs');
  const options=createAndroidScrcpyOptions({video:true});
  assert.equal(options.value.video,true);assert.equal(options.value.maxSize,1280);assert.equal(options.value.maxFps,30);
  assert.equal(options.value.audio,false);assert.equal(options.value.clipboardAutosync,false);assert.equal(options.value.sendDeviceMeta,false);
  assert.ok(options.serialize().includes('max_size=1280'));
});

test("Android hardware buttons use the persistent control channel and release a key if cancelled after DOWN", async () => {
  const keys = []; const controller = { async injectKeyCode(key) { keys.push(key); } };
  const { adapter, calls } = fixture({ controller });
  await adapter.execute({ op: 'press_button', button: 'home' }, signal());
  assert.deepEqual(keys.map(key => [key.action, key.keyCode]), [[0, 3], [1, 3]]);
  assert.equal(calls.length, 0, 'no Java shell process for a scrcpy-backed hardware key');
  const cancel = new AbortController(); keys.length = 0;
  controller.injectKeyCode = async key => { keys.push(key); if (key.action === 0) cancel.abort(); };
  assert.equal((await adapter.execute({ op: 'press_button', button: 'back' }, cancel.signal)).kind, 'error');
  assert.deepEqual(keys.map(key => [key.action, key.keyCode]), [[0, 4], [1, 4]]);
});

test('failed video canvas draws never become fresh device observations', async (t) => {
  const wasm = (await import('../web/wasm.mjs')).default;
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
  Object.defineProperty(globalThis, 'OffscreenCanvas', {
    configurable: true,
    value: class {
      constructor(width, height) { this.width = width; this.height = height; }
      getContext() { return {drawImage() { throw new Error('closed decoder frame'); }}; }
    },
  });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, 'OffscreenCanvas', previous);
    else delete globalThis.OffscreenCanvas;
  });
  let renderer;
  const capture = new wasm.AndroidVideoCapture({
    signal: signal(),
    controller: {},
    readViewport: async () => ({width: 100, height: 200, orientation: 0}),
    video: {metadata: {codec: 0}, stream: new ReadableStream()},
    decoderFactory(options) {
      renderer = options.renderer;
      return {writable: new WritableStream(), dispose() {}};
    },
    streamFactory: sink => new WritableStream(sink),
  });
  t.after(() => capture.close());
  renderer.draw({});
  assert.equal(capture.mailbox.sequence, 0);
  assert.equal(capture.mailbox.latest, null);
  assert.match(capture.mailbox.error.message, /closed decoder frame/);
  await assert.rejects(capture.ready(signal()), /closed decoder frame/);
});

test('Android URL schemes are case insensitive while preserving the original shell argument', async () => {
  const commands = [];
  const {adapter} = fixture({shell: async command => { commands.push(command); return 'Status: ok'; }});
  await adapter.execute({op: 'open_url', url: 'HTTPS://Example.com/CaseSensitive?Key=Value'}, signal());
  assert.equal(commands[0], "am start -W -a android.intent.action.VIEW -d 'HTTPS://Example.com/CaseSensitive?Key=Value' 2>&1");
  await adapter.execute({op: 'open_url', url: 'MAILTO:Test@Example.com'}, signal());
  assert.equal(commands[1], "am start -W -a android.intent.action.VIEW -d 'MAILTO:Test@Example.com' 2>&1");
  for (const url of ['JAVASCRIPT:alert(1)', 'intent://scan/#Intent;scheme=zxing;end', 'snssdk1128://feed']) {
    const refused = await adapter.execute({op: 'open_url', url}, signal());
    assert.equal(refused.kind, 'error'); assert.match(refused.message, /Unsupported URL scheme/);
  }
  assert.equal(commands.length, 2);
});

test('a still screen snapshots its latest video frame at once, and the live view draws every frame', async (t) => {
  const wasm = (await import('../web/wasm.mjs')).default;
  const saved = ['OffscreenCanvas', 'createImageBitmap'].map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)]);
  Object.defineProperty(globalThis, 'OffscreenCanvas', {
    configurable: true,
    value: class {
      constructor(width, height) { this.width = width; this.height = height; }
      getContext() { return {drawImage() {},clearRect() {},getImageData:(_x,_y,w,h)=>({data:new Uint8ClampedArray(w*h*4)})}; }
    },
  });
  Object.defineProperty(globalThis, 'createImageBitmap', {
    configurable: true,
    value: async canvas => ({width: canvas.width, height: canvas.height, close() {}}),
  });
  t.after(() => {
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor); else delete globalThis[name];
    }
  });
  let renderer;
  const frame = () => { renderer.setSize(100, 200); renderer.draw({}); };
  const capture = new wasm.AndroidVideoCapture({
    signal: signal(),
    controller: {resetVideo: async () => { capture.mailbox.configure(); setTimeout(() => { frame(); frame(); }, 0); }},
    readViewport: async () => ({width: 1000, height: 2000, orientation: 0}),
    video: {metadata: {codec: 0}, stream: new ReadableStream()},
    decoderFactory(options) {
      renderer = options.renderer;
      return {writable: new WritableStream(), dispose() {}};
    },
    streamFactory: sink => new WritableStream(sink),
  });
  t.after(() => capture.close());
  const first = await capture.snapshot(signal());
  assert.equal(first.bitmap.width, 100);
  const started = Date.now();
  const still = await capture.snapshot(signal());
  assert.equal(still.bitmap.height, 200);
  assert.ok(Date.now() - started < 1000, 'no wait for a frame a still screen never sends');

  const epochBefore = capture.mailbox.epoch;
  const refreshed = await capture.snapshot(guardedSignal());
  assert.equal(refreshed.epoch, epochBefore + 1, 'guarded static screens require fresh decoder output');
  assert.ok(capture.mailbox.epochFrames >= 2);
  refreshed.bitmap.close();
  const drawn = []; const sizes = [];
  const canvas = {width: 0, height: 0, getContext: () => ({drawImage: source => drawn.push(source)})};
  capture.startLive(canvas, (width, height) => { sizes.push([width, height]); canvas.__ictlFrameAt = -1e12; });
  assert.ok(canvas.__ictlFrameAt >= 0, 'P0B first valid frame stamp survives the geometry callback');
  assert.deepEqual([canvas.width, canvas.height, drawn.length], [100, 200, 1], 'the latest frame shows at once');
  assert.deepEqual(sizes, [[100, 200]]);
  frame();
  assert.equal(drawn.length, 2);
  capture.stopLive();
  frame();
  assert.equal(drawn.length, 2);
  let ended = 0;
  capture.startLive(canvas, () => {}, () => ended++);
  renderer.setSize(100, 200);
  capture.close();
  assert.equal(ended, 0, 'closing the session is not the video failing');
  assert.throws(() => capture.startLive(canvas, () => {}, () => {}), /closed/);
});

test('relay uses the gateway timeoutMs and keeps the 40-second default when omitted', async t => {
  const delays = [];
  const original = globalThis.setTimeout;
  t.mock.method(globalThis, 'setTimeout', (fn, ms, ...args) => {
    delays.push(ms); return original(fn, ms, ...args);
  });
  const { socket, relay } = relayFixture(async () => ({ kind: 'text', text: 'ok' }));
  await relay.ready;
  delays.length = 0;
  socket.receive(14, 1, { deviceId: 'android:ABC', request: { op: 'status' }, timeoutMs: 1234 });
  await relay.chain;
  socket.receive(14, 2, { deviceId: 'android:ABC', request: { op: 'status' } });
  await relay.chain;
  relay.close();
  assert.deepEqual(delays, [1234, 40000]);
});

const m2bCases = JSON.parse(readFileSync(new URL("../../platforms/android/tests/fixtures/m2b.json", import.meta.url), "utf8"));
for (const scenario of m2bCases) test(`M2b shared native/WASM text: ${scenario.name}`, async () => {
  let reads = 0;
  const { adapter, calls } = fixture({ shell: async command => {
    if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
    if (command.startsWith("uiautomator")) return scenario.trees[Math.min(reads++, scenario.trees.length - 1)];
    return "";
  }});
  const r = await adapter.execute(scenario.request, signal(), "en");
  assert.equal(reads, scenario.reads, JSON.stringify(r));
  assert.equal(calls.filter(c => c[0] === "clipboard").length, scenario.writes, JSON.stringify(r));
  if (scenario.code) assert.equal(r.error?.code, scenario.code, JSON.stringify(r));
  else {
    assert.equal(r.kind, "text", JSON.stringify(r));
    assert.equal(r.outcome.field_verified, scenario.verified);
  }
  assert.equal(calls.filter(c => c[0] === "key" && c[1] === 66).length,
    !scenario.code && scenario.request.submit ? 2 : 0, JSON.stringify(r));
});

test("M2b Unknown paste never falls back/replays, including after a later call", async () => {
  let pastes = 0, input = 0;
  const { adapter } = fixture({ controller: { setClipboard: async () => { pastes++; throw Error("sdk-secret-canary"); } },
    shell: async command => {
      if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
      if (command.startsWith("uiautomator")) return m2bCases[0].trees[0];
      if (command.startsWith("input")) input++;
      return "";
    }
  });
  const r = await adapter.execute({op:"type_text",text:"secret-canary",submit:true}, signal(), "en");
  assert.equal(r.failure.delivery, "unknown");
  assert.equal(r.error.code, "DELIVERY_UNKNOWN");
  assert.ok(!JSON.stringify(r).includes("canary"));
  assert.equal((await adapter.execute({op:"type_text",text:"abc",submit:false}, signal(), "en")).kind,"error");
  assert.equal(pastes, 1);
  assert.equal(input, 0);
});

test("M2b cancellation during submit Down awaits its Up before finishing", async () => {
  const abort = new AbortController(), keys = [];
  let reads = 0, released = false;
  const { adapter } = fixture({controller: { setClipboard: async () => {}, injectKeyCode: async key => {
      keys.push([key.keyCode, key.action]);
      if (key.action === 0) abort.abort();
      else { await turn(); released = true; }
    }},
    shell: async command => {
      if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
      if (command.startsWith("uiautomator")) return m2bCases[0].trees[Math.min(reads++,1)];
      return "";
    }
  });
  assert.equal((await adapter.execute({op:"type_text",text:"abc",submit:true}, abort.signal)).failure.delivery, "sent");
  assert.deepEqual(keys, [[66,0],[66,1]]);
  assert.equal(released,true);
  assert.equal(reads,2);
});

test("M2b failed Down or missing Up receipt still releases or quarantines", async () => {
  for (const failure of ["down", "up", "up-timeout"]) {
    let reads = 0;
    const keys = [];
    const { adapter } = fixture({controller: { setClipboard: async () => {}, injectKeyCode: async key => {
        keys.push(key.action);
        if (failure === "down" && key.action === 0) throw Error("sdk-secret-canary");
        if (failure === "up" && key.action === 1) throw Error("sdk-secret-canary");
        if (failure === "up-timeout" && key.action === 1) await new Promise(() => {});
      }},
      shell: async command => {
        if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
        if (command.startsWith("uiautomator")) return m2bCases[0].trees[Math.min(reads++,1)];
        return "";
      }
    });
    const r = await adapter.execute({op:"type_text",text:"abc",submit:true}, signal(), "en");
    assert.equal(r.failure.delivery, "unknown", JSON.stringify(r));
    assert.ok(!JSON.stringify(r).includes("canary"));
    assert.deepEqual(keys,[0,1]);
    const later = await adapter.execute({op:"press_button",button:"home"}, signal(), "en");
    assert.equal(later.kind,"error");
    assert.deepEqual(keys,[0,1]);
  }
});

test("M2b replace readback supplies the next elements without another dump", async () => {
  const c = m2bCases.find(c => c.name === "replace without submit 3R");
  let reads = 0;
  const { adapter } = fixture({shell: async command => {
    if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
    if (command.startsWith("uiautomator")) return c.trees[Math.min(reads++,2)];
    return "";
  }});
  assert.equal((await adapter.execute(c.request,signal(),"en")).outcome.field_verified,true);
  await adapter.execute({op:"settle",max_ms:100,automatic:true},signal(),"en");
  assert.equal((await adapter.execute({op:"list_elements",filter:"",limit:10},signal(),"en")).kind,"text");
  assert.equal(reads,3);
});

test("M2b acknowledged paste cancellation retains Sent rather than quarantining a known receipt", async () => {
  const abort = new AbortController();
  let pastes = 0, reads = 0;
  const keys = [];
  const {adapter} = fixture({controller: {setClipboard: async () => {pastes++; abort.abort();},injectKeyCode: async key => {keys.push(key.keyCode);}},
    shell: async command => {
      if (command.startsWith("dumpsys window")) return "mCurrentFocus=Window{42 u0 com.example/.Main}";
      if (command.startsWith("uiautomator")) {reads++; return m2bCases[0].trees[0];}
      return "";
    }
  });
  assert.equal((await adapter.execute({op:"type_text",text:"abc",submit:true},abort.signal)).failure.delivery, "sent");
  assert.equal(pastes,1);
  assert.equal(reads,1);
  assert.equal((await adapter.execute({op:"press_button",button:"back"},signal(),"en")).kind,"text");
  assert.deepEqual(keys,[4,4]);
});

const m2bGestureCases=JSON.parse(readFileSync(new URL("../../platforms/android/tests/fixtures/m2b-gesture.json",import.meta.url),"utf8"));
for(const c of m2bGestureCases)test(`M2b gesture native/WASM: ${c.name}`,async()=>{
  let reads=0;const commands=[];
  const {adapter}=fixture({shell:async(command)=>{
    commands.push(command);
    if(command.startsWith("dumpsys input"))return viewport();
    if(command.startsWith("dumpsys window"))return "mCurrentFocus=Window{42 u0 com.example/.Main}";
    if(command.startsWith("uiautomator")){
      if(command.includes("--windows"))return "Usage: uiautomator dump [--compressed] [file]";
      return c.trees[Math.min(reads++,c.trees.length-1)];
    }
    return "";
  }});
  const r=await adapter.execute(c.request,signal(),"en");
  const expected=c.tap;
  assert.deepEqual(commands.filter(s=>s.startsWith("input tap")),expected?[`${expected} 2>&1`]:[],JSON.stringify(r));
  assert.equal(commands.filter(s=>s.startsWith("input swipe")).length,c.scrolls,JSON.stringify(r));
  if(c.code){assert.equal(r.error.code,c.code);assert.equal(r.failure.delivery,"not_sent");assert.equal(r.error.sideEffectDelivery,"sent");}
  else assert.equal(r.kind,"text",JSON.stringify(r));
  if(c.stop){assert.equal(r.data.stop_reason,c.stop);assert.deepEqual(r.data.rows.map(r=>r.label),c.rows);}
  if(c.miss)assert.equal(r.outcome.tapped_nothing,true);
  assert.ok(commands.filter(s=>s.startsWith("input swipe")).every(s=>s.endsWith("1000 2>&1")));
});

function evidenceVideo(mode="stable"){
  let n=0;
  return {get reads(){return n;},mailbox:{epoch:1,error:null,get latest(){
    n++;return {sequence:mode==="old"?1:n,epoch:1,capturedAt:performance.now(),width:576,height:1280,canvas:{pixel:mode==="changing"?n:1}};
  }}};
}
test("M2b automatic settle hashes new mailbox frames with zero dumps; old frames do not prove stability",async()=>{
  for(const mode of ["stable","old","changing"]){
    const stream=evidenceVideo(mode);const commands=[];
    const {adapter}=fixture({video:stream,shell:async c=>{commands.push(c);throw Error("settle must not run shell");}});
    const at=performance.now();
    const r=await adapter.execute({op:"settle",max_ms:1500,automatic:true},signal(),"en");
    assert.equal(r.outcome.settle.status,mode==="stable"?"stable":"unverified",JSON.stringify(r));
    assert.equal(r.outcome.settle.scope,"pixels");
    assert.equal(commands.length,0);
    assert.ok(performance.now()-at<800,"400ms policy plus CI scheduling margin");
  }
});
test("M2b automatic settle without cheap evidence returns immediately with no shell",async()=>{
  const {adapter,shell}=fixture({video:null});
  const r=await adapter.execute({op:"settle",max_ms:1500,automatic:true},signal(),"en");
  assert.equal(r.outcome.settle.reason,"no_cheap_evidence");assert.equal(shell().length,0);
});
test("M2b swipe then automatic settle reuses its proof without a second probe budget",async()=>{
  const stream=evidenceVideo();const commands=[];
  const {adapter}=fixture({video:stream,shell:async c=>{
    commands.push(c);if(c.startsWith("dumpsys input"))return viewport();
    if(c.startsWith("dumpsys window"))return "mCurrentFocus=Window{42 u0 com.example/.Main}";return "";
  }});
  const r=await adapter.execute({op:"swipe",from:[50,100],to:[50,300],seconds:1,hold:0},signal(),"en");
  assert.equal(r.outcome.settle.status,"stable",JSON.stringify(r));const n=stream.reads;
  const next=await adapter.execute({op:"settle",max_ms:1500,automatic:true},signal(),"en");
  assert.equal(next.outcome.settle.status,"stable");assert.equal(stream.reads,n);
  assert.equal(commands.filter(c=>c.startsWith("uiautomator")).length,0);
});
test("M2b long press cancellation awaits isolated UP before allowing another request",async()=>{
  const abort=new AbortController();const commands=[];let complete=false,release;const gate=new Promise(resolve=>release=resolve);
  const {adapter,calls}=fixture({shell:async(c,s)=>{
    commands.push(c);if(c.startsWith("dumpsys input"))return viewport();
    if(c.startsWith("dumpsys window"))return "mCurrentFocus=Window{42 u0 com.example/.Main}";
    if(c.startsWith("input swipe")){abort.abort();await turn();complete=true;assert.equal(s.aborted,false);}
    if(c.startsWith("input motionevent UP")){assert.equal(complete,true);assert.equal(s.aborted,false);await gate;}
    return "";
  }});
  let ended=false;const first=adapter.execute({op:"long_press",x:50,y:100,seconds:2},abort.signal).finally(()=>ended=true);
  const rejected=first.then(r => assert.equal(r.failure.delivery, "sent"));await turn();await turn();
  const next=adapter.execute({op:"press_button",button:"back"},signal(),"en");await turn();
  assert.equal(ended,false);assert.equal(calls.filter(c=>c[0]==="key").length,0);release();
  await rejected;assert.equal((await next).kind,"text");
  assert.equal(commands.filter(c=>c.startsWith("input swipe")).length,1);
  assert.equal(commands.filter(c=>c.startsWith("input motionevent UP")).length,1);
});
test("M2b unknown gesture and release never replay or open the next input",async()=>{
  for(const failure of ["gesture","up","up-timeout"]){
    const abort=new AbortController();const commands=[];let releaseSignal;
    const {adapter}=fixture({shell:async(c,s)=>{
      commands.push(c);if(c.startsWith("dumpsys input"))return viewport();
      if(c.startsWith("dumpsys window"))return "mCurrentFocus=Window{42 u0 com.example/.Main}";
      if(c.startsWith("input swipe")){
        if(failure==="gesture")throw Error("sdk-secret-canary");
        abort.abort();
      }
      if(c.startsWith("input motionevent UP")){
        assert.equal(s.aborted,false);
        if(failure==="up")throw Error("release-secret-canary");
        if(failure==="up-timeout"){releaseSignal=s;await new Promise(()=>{});}
      }
      return "";
    }});
    if(failure==="gesture"){
      const r=await adapter.execute({op:"long_press",x:50,y:100,seconds:1},abort.signal,"en");
      assert.equal(r.failure.delivery,"unknown");assert.ok(!JSON.stringify(r).includes("canary"));
    }else { const r = await adapter.execute({op:"long_press",x:50,y:100,seconds:1},abort.signal); assert.equal(r.error.reason, "contact_release_unknown"); }
    if(failure==="up-timeout")assert.equal(releaseSignal.aborted,true);
    assert.equal((await adapter.execute({op:"press_button",button:"home"},signal(),"en")).kind,"error");
    assert.equal(commands.filter(c=>c.startsWith("input swipe")).length,1);
    assert.equal(commands.filter(c=>c.startsWith("input motionevent UP")).length,1);
  }
});

test('M6a task observation crosses the relay with a read-only grant on Android', async () => {
  const { adapter, shell } = fixture();
  const { socket, relay } = relayFixture((request, signal, lang) => adapter.execute(request, signal, lang));
  await relay.ready;
  try {
    for (const [index, limit] of [0, 80].entries()) {
      socket.receive(14, index + 1, {
        deviceId: 'android:ABC', request: { op: 'observe', limit, snapshot_timeout_ms: 0 },
        control: { generation: null, owner: null, inputBlocked: true }, lang: 'en',
      });
      await relay.chain;
      const response = socket.sent.at(-1).value.result;
      assert.equal(response.kind, 'text', JSON.stringify(response));
      const observed = JSON.parse(response.text);
      assert.equal(observed.deviceId, 'android:ABC');
      assert.equal(observed.imageBase64, 'AQID');
      assert.equal(observed.elementsText === '', limit === 0);
    }
    socket.receive(14, 3, {
      deviceId: 'android:ABC', request: { op: 'tap', x: 10, y: 10, count: 1 },
      control: { generation: null, owner: null, inputBlocked: true }, lang: 'en',
    });
    await relay.chain;
    assert.equal(socket.sent.at(-1).value.result.kind, 'error');
    assert.equal(shell().filter(c => c.startsWith('input ')).length, 0);
  } finally { relay.close(); }
});

test('M6a a read-only grant cannot send input on Android', async () => {
  const { adapter, shell } = fixture();
  const readOnly = signal();
  readOnly.inputBlocked = true;
  const response = await adapter.execute({ op: 'tap', x: 10, y: 10, count: 1 }, readOnly, 'en');
  assert.equal(response.kind, 'error');
  assert.equal(shell().filter(c => c.startsWith('input ')).length, 0);
});

test('M6a read-only screenshot rendering still respects cancellation after capture', async () => {
  const abort = new AbortController();
  abort.signal.inputBlocked = true;
  const frames = video();
  const { adapter } = fixture({ video: {
    snapshot: async () => { const frame = await frames.snapshot(); abort.abort(); return frame; },
  } });
  const before = draws.length;
  const r = await adapter.execute({ op: 'observe', limit: 0, snapshot_timeout_ms: 0 }, abort.signal, 'en');
  assert.equal(r.kind, 'error');
  assert.equal(draws.length, before, 'cancelled reads must stop before JPEG rendering');
});

const x1Fixture = JSON.parse(readFileSync(new URL('../../core/execution/tests/fixtures/x1.json', import.meta.url), 'utf8'));
for (const c of x1Fixture.cancellation) test(`X1 Android/WASM cancellation: ${c.name}`, async () => {
  const abort = new AbortController(), commands = [];
  let downStopped = false, upSignal, lateResolve;
  const { adapter, calls } = fixture({ shell: async (cmd, signal) => {
    commands.push(cmd);
    if (cmd.startsWith('dumpsys input')) return viewport();
    if (cmd.startsWith('dumpsys window')) return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
    if (cmd.startsWith('input swipe')) {
      assert.equal(signal.aborted, false);
      await turn(); downStopped = true;
      if (['lost', 'late'].includes(c.fault)) throw Error('receipt lost');
      if (['cancel', 'duplicate', 'timeout'].includes(c.fault)) abort.abort();
      if (c.fault === 'duplicate') abort.abort();
    }
    if (cmd.startsWith('input motionevent UP')) {
      assert.equal(downStopped, true, 'cleanup must follow the stopped write');
      assert.equal(signal.aborted, false, 'cleanup has its own cancellation scope');
      upSignal = signal;
      if (['timeout', 'late'].includes(c.fault)) await new Promise(resolve => lateResolve = resolve);
    }
    return '';
  }});
  if (c.fault === 'before') abort.abort();
  const request = adapter.execute({ op: 'long_press', x: 50, y: 100, seconds: 1 }, abort.signal, 'en');
  if (c.fault === 'before') await assert.rejects(request);
  else {
    const r = await request;
    assert.equal(r.failure.delivery, c.delivery);
  }
  assert.equal(commands.filter(s => s.startsWith('input swipe')).length, c.writes);
  assert.equal(commands.filter(s => s.startsWith('input motionevent UP')).length, c.writes);
  if (['timeout', 'late'].includes(c.fault)) {
    assert.equal(upSignal.aborted, true);
    lateResolve('late success'); await turn();
  }
  const next = await adapter.execute({ op: 'press_button', button: 'home' }, signal(), 'en');
  assert.equal(next.kind === 'error', c.blocked);
  assert.equal(commands.filter(s => s.startsWith('input swipe')).length, c.writes);
  if (c.blocked) assert.equal(calls.filter(c => c[0] === 'key').length, 0);
});

for (const c of x1Fixture.identity) test(`X1 Android/WASM identity: ${c.name}`, async () => {
  const xml = rows => '<hierarchy rotation="0"><node class="android.widget.FrameLayout" bounds="[0,0][1080,2400]">' + rows.map(([id,text],i) => `<node resource-id="${id}" text="${text}" class="android.widget.Button" enabled="true" bounds="[20,${300+100*i}][220,${350+100*i}]"/>`).join('') + '</node></hierarchy>';
  const trees = [xml(c.before), xml(c.after), xml(c.after)]; let reads = 0, windowProbes = 0;
  const { adapter } = fixture({ shell: async cmd => {
    if (cmd.startsWith('dumpsys input')) return viewport();
    if (cmd.startsWith('dumpsys window')) return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
    if (cmd.startsWith('uiautomator')) {
      if (cmd.includes('--windows')) {
        windowProbes++;
        return 'Usage: uiautomator dump [--compressed] [file]'; // Same unsupported probe as native FakeShell.
      }
      return trees[Math.min(reads++, 2)];
    }
    return '';
  }});
  const r = await adapter.execute({ op:'scroll_collect', down:true, max_scrolls:1, limit:50, filter:'', until:'' }, signal(), 'en');
  assert.equal(r.kind, 'text', `collection ambiguity preserves content: ${JSON.stringify(r)}`);
  if (c.name === 'anonymous_repeats') assert.equal(r.data.rows.length, 4);
  if (c.name === 'recycled_id_different_text') assert.equal(r.data.rows.length, 3);
  if (c.overlap !== undefined) assert.equal(r.data.rows.length, c.before.length + c.after.length - c.overlap);
  assert.equal(windowProbes, 1, 'unsupported multi-window capability is probed only once');
});

for (const fault of ['before-input', 'release-timeout']) test(`P0B WASM relay retains structured cancellation: ${fault}`, async () => {
  let socket; const commands = [];
  const { adapter } = fixture({ shell: async (c, signal) => {
    commands.push(c);
    if (c.startsWith('dumpsys input')) {
      if (fault === 'before-input') socket.receive(16, 91, null);
      return viewport();
    }
    if (c.startsWith('dumpsys window')) return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
    if (c.startsWith('input swipe')) socket.receive(16, 91, null);
    if (c.startsWith('input motionevent UP')) { assert.equal(signal.aborted, false); await new Promise(() => {}); }
    return '';
  } });
  const f = relayFixture((r, signal) => adapter.execute(r, signal, 'en')); socket = f.socket;
  await f.relay.ready;
  socket.receive(14, 91, { deviceId: 'android:ABC', request: { op: 'long_press', x: 50, y: 100, seconds: 1 } });
  await f.relay.chain;
  const result = socket.sent.find(f => f.requestId === 91).value.result;
  assert.equal(result.failure?.delivery, fault === 'before-input' ? 'not_sent' : 'unknown');
  if (fault === 'release-timeout') assert.equal(result.error?.reason, 'contact_release_unknown');
  else assert.equal(commands.some(c => c.startsWith('input ')), false);
  f.relay.close();
});

const guardedSignal = (id = 'a', generation = 1) => Object.assign(signal(), {frameGuard: id, controlGeneration: generation});
async function guardFixture(controller) {
  const { FrameMailbox } = await import('../web/android/video.mjs');
  const mailbox = new FrameMailbox();
  const canvas = {width: 576, height: 1280, pixel: 1};
  mailbox.configure(); mailbox.publish(canvas);
  const state = {focus: 'mCurrentFocus=Window{42 u0 com.example/.Main}', viewport: viewport()};
  const inputs = [];
  const {adapter} = fixture({
    ...(controller ? {controller} : {}),
    video: {mailbox, snapshot: async () => ({bitmap: {...canvas, close() {}}, epoch: mailbox.epoch,
      viewport: {width: 1080, height: 2400, orientation: 0}, sourceFormat:'h264-stream'})},
    shell: async cmd => {
      if (cmd.startsWith('dumpsys input')) { state.onProbe?.(); return state.viewport; }
      if (cmd.startsWith('dumpsys window')) return state.focus;
      if (cmd.startsWith('input ')) inputs.push(cmd);
      return '';
    },
  });
  const read = (s = guardedSignal()) => adapter.execute({op:'observe', limit:0, snapshot_timeout_ms:0}, s, 'en');
  const tap = (s = guardedSignal()) => adapter.execute({op:'tap', x:10, y:20}, s, 'en');
  return {read, tap, state, canvas, inputs, mailbox, adapter};
}
test('guarded scrcpy tap uses checked video pixels and never duplicates via shell', async () => {
  const touches=[];
  const {read, tap, inputs, mailbox, canvas} = await guardFixture({async injectTouch(touch){ touches.push(touch); }});
  await read();
  assert.equal((await tap()).kind,'text');
  assert.deepEqual(touches.map(t=>[t.action,t.pointerId,t.pointerX,t.pointerY,t.videoWidth,t.videoHeight,t.pressure]),
    [[0,-2n,10,20,576,1280,1],[1,-2n,10,20,576,1280,0]]);
  assert.equal((await tap()).failure.delivery,'not_sent');
  await read(); canvas.pixel=2; mailbox.publish(canvas);
  assert.equal((await tap()).failure.delivery,'not_sent');
  assert.equal(touches.length,2); assert.equal(inputs.length,0);
  assert.equal((await tap(signal())).kind,'text'); assert.equal(inputs.length,1);
});
for (const fault of ['down','up','abort']) test(`guarded scrcpy tap releases once after ${fault} without replay`,async()=>{
  const actions=[]; const abort=new AbortController();
  const {read,tap,inputs}=await guardFixture({async injectTouch({action}){
    actions.push(action);
    if(fault==='abort' && !action)abort.abort();
    if((fault==='down' && !action)||(fault==='up' && action)) throw Error('detached');
  }});
  await read();
  const result=await tap(Object.assign(abort.signal,{frameGuard:'a',controlGeneration:1}));
  assert.equal(result.kind,'error');
  assert.equal(result.failure.delivery,fault==='abort'?'sent':'unknown');
  assert.deepEqual(actions,[0,1]); assert.equal(inputs.length,0);
});

test('frame guard accepts one unchanged task frame, consumes its reference and leaves manual touches available', async () => {
  const {read, tap, inputs, mailbox, canvas} = await guardFixture();
  assert.equal((await read()).frameGuard, 'a');
  mailbox.publish(canvas);
  assert.equal((await tap()).kind, 'text');
  assert.equal((await tap()).failure.delivery, 'not_sent');
  assert.equal((await tap(signal())).kind, 'text');
  assert.equal(inputs.length, 2);
});
for (const fault of ['pixels', 'duringProbe', 'decoderReset', 'streamFailure', 'reference', 'generation', 'rotation', 'viewportLost', 'focus', 'ambiguousFocus', 'abortedRead']) {
  test(`frame guard blocks ${fault} before touch`, async () => {
    const {read,tap,state,canvas,mailbox,inputs} = await guardFixture();
    const abort = new AbortController();
    assert.equal((await read(Object.assign(abort.signal, {frameGuard:'a',controlGeneration:1}))).frameGuard, 'a');
    if (fault === 'pixels') { canvas.pixel = 2; mailbox.publish(canvas); }
    if (fault === 'duringProbe') state.onProbe = () => {canvas.pixel = 3; mailbox.publish(canvas);};
    if (fault === 'decoderReset') {mailbox.configure(); mailbox.publish(canvas);}
    if (fault === 'streamFailure') mailbox.fail(new Error('disconnected'));
    if (fault === 'rotation') state.viewport = viewport(2);
    if (fault === 'viewportLost') state.viewport = '';
    if (fault === 'focus') state.focus = 'mCurrentFocus=Window{53 u0 com.example/.Dialog}';
    if (fault === 'ambiguousFocus') state.focus += '\nmCurrentFocus=Window{53 u0 com.example/.Dialog}';
    if (fault === 'abortedRead') abort.abort();
    const result = await tap(guardedSignal(fault === 'reference' ? 'b' : 'a', fault === 'generation' ? 2 : 1));
    assert.equal(result.kind, 'error');
    assert.equal(result.failure.delivery, 'not_sent');
    assert.equal(result.failure.stage, 'preflight');
    assert.deepEqual(inputs, []);
  });
}
test('repeated minor frames stay stale, and the next transition still interrupts exactly once', async t=>{
  const {read,tap,canvas,mailbox,inputs}=await guardFixture();
  let time=100, changes=0;
  t.mock.method(performance,'now',()=>time);
  const publish=pixel=>{time+=100;canvas.pixel=pixel;mailbox.publish(canvas);};
  const signal=Object.assign(guardedSignal(),{onSceneChanged:()=>changes++});
  await read(signal);
  for (let i=0;i<30;i++)publish(3);
  publish(1);
  assert.equal(changes,0);
  assert.equal((await tap()).failure.delivery,'not_sent');
  await read(signal);
  for(const pixel of [3,3,3,1,3,220,220,1])publish(pixel);
  assert.equal(changes,1);
  assert.equal((await tap()).failure.delivery,'not_sent');
  await read(signal);
  canvas.pixel=5; // Within the sampling interval. The forced check cannot use the cached digest.
  assert.equal((await tap()).failure.delivery,'not_sent');
  assert.deepEqual(inputs,[]);
});

test('frame guard remembers a sampled popup after it disappears', async t => {
  const {read,tap,canvas,mailbox,inputs} = await guardFixture();
  let time = 100;
  t.mock.method(performance, 'now', () => time);
  await read(); time += 150; canvas.pixel = 5; mailbox.publish(canvas);
  time += 150; canvas.pixel = 1; mailbox.publish(canvas);
  assert.equal((await tap()).error.code, 'CONTEXT_CHANGED');
  await read(); time += 30_001;
  assert.equal((await tap()).failure.delivery, 'not_sent');
  assert.deepEqual(inputs, []);
});

test('frame guard overlaps focus and video and rejects an unguarded screenshot fallback', async () => {
  const {FrameMailbox} = await import('../web/android/video.mjs');
  const mailbox = new FrameMailbox(), bitmap = {width:576,height:1280,close(){}};
  mailbox.configure(); mailbox.publish(bitmap);
  let focused = false, active = false, missing = false;
  const {adapter} = fixture({video:{mailbox,snapshot: async () => {
    if (missing) throw new Error('disconnected');
    active = true; await turn(); active = false;
    return {bitmap, epoch:mailbox.epoch, viewport:{width:1080,height:2400,orientation:0}};
  }}, shell: async cmd => {
    if (cmd.startsWith('dumpsys window')) { focused = active; return 'mCurrentFocus=Window{42 u0 com.example/.Main}'; }
    throw new Error('unexpected fallback');
  }});
  const shot = () => adapter.execute({op:'screenshot',region:null},guardedSignal());
  assert.equal((await shot()).frameGuard,'a');
  assert.ok(focused, 'focus probe must run during capture');
  missing = true;
  const error = await shot(); assert.equal(error.kind,'error'); assert.equal(error.frameGuard,undefined);
});

for (const request of [{op:'swipe',from:[20,50],to:[20,100],seconds:0.3,hold:0}, {op:'long_press',x:30,y:40,seconds:1}]) {
  test(`guarded ${request.op} cannot use an obsolete crop or swipe after an overlay`, async () => {
    const {read,adapter,inputs,canvas,mailbox} = await guardFixture();
    await read();
    const crop = () => adapter.execute({op:'screenshot',region:[0,0,100,110]},guardedSignal('crop'));
    assert.equal((await crop()).frameGuard,'crop');
    assert.equal((await adapter.execute(request,guardedSignal('a'))).error.code,'CONTEXT_CHANGED');
    await crop(); canvas.pixel++; mailbox.publish(canvas);
    assert.equal((await adapter.execute(request,guardedSignal('crop'))).error.code,'CONTEXT_CHANGED');
    assert.deepEqual(inputs,[]);
    await crop();
    assert.equal((await adapter.execute(request,guardedSignal('crop'))).kind,'text');
    assert.equal(inputs.length,1);
  });
}
