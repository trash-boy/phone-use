import assert from 'node:assert/strict';
import { fixtureImageBase64 } from './fixtures/screen-image.mjs';
import { once } from 'node:events';
import http from 'node:http';
import WebSocket from 'ws';
import { encodeFrame, jsonPayload } from './support/relay-protocol.mjs';
import { contract, origin, token, until, harness, ready, fixtureApiHandler } from './helpers/rust-gateway.mjs';

// Android sessions driven through the browser ADB relay, answered by the shared executor (phone-use-android via WASM).

// The page's pixels in Node: a video that always has a frame, and a canvas whose JPEG is `base64`
const video = counter => ({ mailbox: {}, snapshot: async () => {
  if (counter) counter.n++;
  return { bitmap: { width: 576, height: 1280, close() {} }, viewport: { width: 1080, height: 2400, orientation: 0 }, sourceBytes: 1000, sourceFormat: 'h264-stream' };
} });
function canvas(t, base64) {
  const previous = globalThis.OffscreenCanvas;
  globalThis.OffscreenCanvas = class {
    getContext() { return {
      drawImage: source => {this.pixel = source.pixel;}, clearRect() {},
      getImageData: (_x,_y,w,h) => ({data:new Uint8ClampedArray(w*h*4).fill(this.pixel)}),
    }; }
    async convertToBlob() { const bytes = Uint8Array.from(Buffer.from(base64, 'base64')); return { size: bytes.length, arrayBuffer: async () => bytes.buffer }; }
  };
  t.after(() => { globalThis.OffscreenCanvas = previous; });
}

function inputLayout(label, text) {
  const value = text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;').replaceAll("'", '&apos;');
  return `<hierarchy rotation="0"><node class="android.widget.FrameLayout" package="com.example" bounds="[0,0][1080,2400]"><node class="android.widget.TextView" text="${label}" enabled="true" bounds="[0,0][100,100]"/><node class="android.widget.EditText" focused="true" password="false" package="com.example" resource-id="com.example:id/input" text="${value}" enabled="true" focusable="true" bounds="[100,200][980,320]"/></node></hierarchy>`;
}

contract('Android uses browser ADB RPC with session isolation, compressed observations, deduplication and disconnect cleanup', async t => {
  const { AndroidRelay } = await import('../web/android/relay.mjs');
  const { AndroidCommands } = await import('../web/android/core.mjs');
  const app = await harness(t);
  const android = { platform:'android', serialNumber:'R5C_ABC-123',vendorId:1256,productId:1234,productName:'Android fixture' };
  const s = await app.session({ device: android });
  assert.equal(s.deviceId,'android:R5C_ABC-123'); assert.match(s.relayUrl,/\/device\/ws\?/);
  const duplicate = await app.api('/api/sessions',token,{device:android}); assert.equal(duplicate.status,409);
  const calls=[];canvas(t,'anBlZw==');
  let input='';
  const commands = new AndroidCommands({deviceId:s.deviceId,video:video(),
    shell:async command=>{
      calls.push(command);
      if(command.startsWith('dumpsys window'))return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
      if(command.startsWith('uiautomator'))return inputLayout('设置',input);
      return '';
    },
    controller:{setClipboard:async value=>{calls.push(value.content);input+=value.content;}},
  });
  const ws = new WebSocket(s.relayUrl,{origin});
  const relay = new AndroidRelay(ws,s.deviceId,(request,signal)=>commands.execute(request,signal));
  t.after(()=>relay.close());
  await once(ws,'open');
  ws.send(encodeFrame({type:1,payload:jsonPayload({...android,serialNumber:s.deviceId})}));await relay.ready;
  const state = await ready(app,s);assert.equal(state.platform,'android');assert.equal(state.daemon.state.state,'ready');assert.equal(state.setup.state,'complete');
  const route=`/api/sessions/${s.id}`;
  const screen=await (await app.api(route+'/screen',s.token)).json();
  assert.equal(screen.imageBase64,'anBlZw==');assert.match(screen.elementsText,/设置/);assert.equal(screen.deviceId,s.deviceId);
  const body={requestId:'unicode',deviceId:s.deviceId,tool:'phone_type_text',args:{text:'你好安卓',submit:false}};
  const response=await app.api(route+'/command',s.token,body);assert.equal(response.status,200);assert.equal((await response.json()).kind,'text');
  assert.equal((await app.api(route+'/command',s.token,body)).status,200);assert.equal(calls.filter(c=>c==='你好安卓').length,1,'duplicate HTTP request must not type twice');
  assert.equal((await app.api(route+'/command',s.token,{...body,requestId:'wrong-device',deviceId:'android:OTHER'})).status,409);
  assert.equal((await app.api(route+'/command',token,body)).status,401,'controller token cannot control a session');
  const disconnected=once(ws,'close');relay.close();await disconnected;
  await until(async()=>[404,410].includes((await app.api(route,s.token)).status));
  const replacement=await app.session({device:android});assert.notEqual(replacement.id,s.id);
});

contract('Android AI tasks observe the Android device and require confirmation before Unicode submit', async t => {
  const { AndroidRelay } = await import('../web/android/relay.mjs');
  const { AndroidCommands } = await import('../web/android/core.mjs');
  const bodies=[],providerRequests=[];
  // Ignore local port scans and other external probes before recording API traffic.
  const provider=http.createServer(fixtureApiHandler(['GET /v1/models','POST /v1/chat/completions'],async (request,response)=>{
    providerRequests.push(`${request.method} ${request.url}`);
    if(request.method==='GET' && request.url==='/v1/models') {
      response.setHeader('Content-Type','application/json');
      response.end(JSON.stringify({data:[{id:'fixture'}]}));return;
    }
    let body='';for await(const chunk of request) body+=chunk;
    assert.ok(body, `empty completion body: ${request.method} ${request.url}`);
    bodies.push(JSON.parse(body));
    const action=bodies.length===1 ? {type:'action',tool:'phone_type_text',args:{text:'你好，安卓 👋',submit:true},reason:'输入用户指定的中文并提交'} : {type:'done',message:'已观察提交后的 Android 页面'};
    response.setHeader('Content-Type','application/json');response.end(JSON.stringify({choices:[{message:{content:JSON.stringify(action)}}]}));
  }));
  await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
  t.after(()=>{provider.closeAllConnections();provider.close();});
  const app=await harness(t,{LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'fixture-only'});
  const selected={platform:'android',serialNumber:'AI_TEST',vendorId:1256,productId:1234};
  const s=await app.session({device:selected});
  const typed=[],keys=[],captures={n:0};canvas(t,fixtureImageBase64);
  let input='';
  const commands=new AndroidCommands({deviceId:s.deviceId,video:video(captures),
    controller:{setClipboard:async message=>{typed.push(message.content);input+=message.content;}},
    shell:async command=>{
      if(command.startsWith('dumpsys window'))return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
      if(command.startsWith('uiautomator'))return inputLayout('结果',input);
      if(command.startsWith('input keyevent'))keys.push(command);
      return '';
    },
  });
  const ws=new WebSocket(s.relayUrl,{origin});
  const relay=new AndroidRelay(ws,s.deviceId,(request,signal)=>commands.execute(request,signal));
  t.after(()=>relay.close());await once(ws,'open');
  ws.send(encodeFrame({type:1,payload:jsonPayload(selected)}));await relay.ready;await ready(app,s);
  // The public configuration endpoint legitimately reads the provider catalog without a JSON body.
  assert.equal((await app.api('/api/config')).status,200);
  const route=`/api/sessions/${s.id}`;
  assert.equal((await app.api(route+'/tasks',s.token,{instruction:'输入你好，安卓并提交'})).status,201);
  let state;
  await until(async()=>{state=await(await app.api(route,s.token)).json();return state.task?.state==='awaiting_confirmation';});
  assert.deepEqual(typed,[]);assert.deepEqual(keys,[]);
  const task=state.task;
  assert.equal((await app.api(route+`/tasks/${task.id}/confirm`,s.approvalToken,{actionId:task.confirmation.actionId,approved:true})).status,200);
  await until(async()=>{state=await(await app.api(route,s.token)).json();return ['completed','failed'].includes(state.task?.state);});
  assert.equal(state.task.state,'completed',JSON.stringify(state.task));
  assert.deepEqual(typed,['你好，安卓 👋']);assert.deepEqual(keys,['input keyevent 66 2>&1'],'no scrcpy key injection here: Enter goes through the shell');assert.equal(captures.n,2);
  assert.equal(bodies.length,2);assert.match(JSON.parse(bodies[0].messages[1].content[0].text).observation.caption,/Android/);
  assert.deepEqual(providerRequests,['GET /v1/models','POST /v1/chat/completions','POST /v1/chat/completions']);
  assert.equal(state.deviceId,'android:AI_TEST');assert.equal(state.setup.state,'complete');
});

for (const scenario of ['changed', 'always changed', 'legacy', 'stop', 'confirmation']) {
  contract(`Android task frame guard: ${scenario}`, async t => {
    const {AndroidRelay} = await import('../web/android/relay.mjs');
    const {AndroidCommands} = await import('../web/android/core.mjs');
    const {FrameMailbox} = await import('../web/android/video.mjs');
    const mailbox = new FrameMailbox(), screen = {width:576,height:1280,pixel:0};
    mailbox.configure(); mailbox.publish(screen);
    const bodies = [], inputs = [], reads = [], touches = [];
    const provider = http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async (req,res) => {
      let body = ''; for await (const part of req) body += part;
      bodies.push(body);
      if (scenario === 'stop') return;
      if ((bodies.length === 1 && scenario !== 'confirmation') || scenario === 'always changed') {
        screen.pixel++; mailbox.publish(screen);
      }
      const action = bodies.length === 3 && scenario !== 'always changed' ? {type:'done',message:'Verified'} :
        {type:'action',tool:'phone_tap',args:{x:10*bodies.length,y:20},reason:'Select row',requiresConfirmation:scenario === 'confirmation' && bodies.length === 1};
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({choices:[{message:{content:JSON.stringify(action)}}]}));
    }));
    await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
    t.after(()=>{provider.closeAllConnections();provider.close();});
    const app = await harness(t,{LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'fixture-only',AI_OBSERVATION:'image'});
    const selected = {platform:'android',serialNumber:'GUARD_TEST',vendorId:1256,productId:1234};
    const s = await app.session({device:selected}); canvas(t,fixtureImageBase64);
    const commands = new AndroidCommands({deviceId:s.deviceId,
      video:{mailbox,snapshot:async()=>({bitmap:{...screen,close(){}},epoch:mailbox.epoch,
        viewport:{width:1080,height:2400,orientation:0},sourceFormat:'h264-stream'})},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window'))return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
        if(cmd.startsWith('dumpsys input'))return 'Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 1080, 2400]';
        if(cmd.startsWith('uiautomator'))return inputLayout('Row','');
        if(cmd.startsWith('input '))inputs.push(cmd);
        return '';
      },
    });
    const ws = new WebSocket(s.relayUrl,{origin});
    const relay = new AndroidRelay(ws,s.deviceId,async(request,signal,lang)=>{
      if (request.op === 'observe') reads.push(signal);
      if (request.op === 'tap') touches.push(signal.frameGuard);
      const result = await commands.execute(request,signal,lang);
      if (scenario === 'legacy') delete result.frameGuard;
      return result;
    });
    t.after(()=>relay.close()); await once(ws,'open');
    ws.send(encodeFrame({type:1,payload:jsonPayload(selected)})); await relay.ready; await ready(app,s);
    const route = `/api/sessions/${s.id}`;
    const start = guard => app.api(route+'/tasks',s.token,{instruction:'Select a row from the list',frameGuard:guard});
    assert.equal((await start('yes')).status,400);
    const created = await start(true); assert.equal(created.status,201,await created.clone().text());
    if (scenario === 'confirmation') {
      await until(()=>reads[0]?.watchPaused);
      const task = (await (await app.api(route,s.token)).json()).task;
      assert.equal(task.state,'awaiting_confirmation');
      assert.deepEqual(inputs,[]);
      screen.pixel++; mailbox.publish(screen);
      const approved = await app.api(`${route}/tasks/${task.id}/confirm`,s.approvalToken,{actionId:task.confirmation.actionId,approved:true});
      assert.equal(approved.status,200);
    }
    if (scenario === 'stop') {
      await until(()=>bodies.length === 1);
      const task = (await (await app.api(route,s.token)).json()).task;
      assert.equal((await app.api(`${route}/tasks/${task.id}/stop`,s.token,{})).status,200);
    }
    let task;
    await until(async()=>{task=(await (await app.api(route,s.token)).json()).task;return ['stopped','completed','failed'].includes(task?.state);});
    assert.equal(task.state,['changed','confirmation'].includes(scenario) ? 'completed' : scenario === 'stop' ? 'stopped' : 'failed',JSON.stringify(task));
    assert.deepEqual(inputs,['changed','confirmation'].includes(scenario) ? ['input tap 38 38 2>&1'] : []);
    if (scenario === 'legacy') {assert.equal(bodies.length,0); return;}
    assert.equal(bodies.length,scenario === 'stop' ? 1 : 3);
    assert.equal(new Set(reads.map(r=>r.frameGuard)).size,reads.length);
    assert.deepEqual(touches,reads.slice(0,touches.length).map(r=>r.frameGuard));
    for (const read of reads) {
      assert.ok(read.frameGuard);
      assert.ok(!bodies.join('').includes(read.frameGuard));
      assert.ok(!JSON.stringify(task).includes(read.frameGuard));
    }
    await until(()=>reads.every(r=>r.aborted));
  });
}
