import assert from 'node:assert/strict';
import { fixtureImageBase64 } from './fixtures/screen-image.mjs';
import { once } from 'node:events';
import { crc32, deflateSync } from 'node:zlib';
import { mkdtemp, readFile, rm, symlink } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import http from 'node:http';
import WebSocket from 'ws';
import { decodeFrame, encodeFrame, jsonPayload, parsePayload } from './support/relay-protocol.mjs';
import { contract, origin, token, until, harness, ready, fixtureApiHandler, fixturePath } from './helpers/rust-gateway.mjs';

// Android sessions driven through the browser ADB relay, answered by the shared executor (phone-use-android via WASM).

// The page's pixels in Node: a video that always has a frame, and a canvas whose JPEG is `base64`
const video = counter => ({ mailbox: {}, snapshot: async () => {
  if (counter) counter.n++;
  return { bitmap: { width: 576, height: 1280, close() {} }, viewport: { width: 1080, height: 2400, orientation: 0 }, sourceBytes: 1000, sourceFormat: 'h264-stream' };
} });
// A grayscale fixture at the actual requested render size, including odd edges.
function blankScreen(width, height) {
  const u32 = value => { const b = Buffer.alloc(4); b.writeUInt32BE(value); return b; };
  const chunk = (name, data) => {
    const bytes = Buffer.concat([Buffer.from(name), data]);
    return Buffer.concat([u32(data.length), bytes, u32(crc32(bytes))]);
  };
  return Buffer.concat([
    Buffer.from('89504e470d0a1a0a', 'hex'),
    chunk('IHDR', Buffer.concat([u32(width), u32(height), Buffer.from([8,0,0,0,0])])),
    chunk('IDAT', deflateSync(Buffer.alloc((width+1)*height))), chunk('IEND', Buffer.alloc(0)),
  ]).toString('base64');
}
function canvas(t, base64) {
  const previous = globalThis.OffscreenCanvas;
  globalThis.OffscreenCanvas = class {
    constructor(width, height) { this.width = width; this.height = height; }
    getContext() { return {
      drawImage: source => {this.pixel = source.pixel; this.contactChanged = source.contactChanged;}, clearRect() {},
      getImageData: (_x,_y,w,h) => {
        const data=new Uint8ClampedArray(w*h*4).fill(this.pixel);
        // The full-screen thumbnail is unchanged. Only the native contact patch differs.
        if(this.contactChanged && w===64 && h===64)data[0]^=255;
        return {data};
      },
    }; }
    async convertToBlob() {
      const data = typeof base64 === 'function' ? base64(this.width, this.height) : base64;
      const bytes = Uint8Array.from(Buffer.from(data, 'base64'));
      return { size: bytes.length, arrayBuffer: async () => bytes.buffer };
    }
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

for (const scenario of ['matched','already open','ocr','ocr failure','hybrid','hybrid without proof','wrong app','slow launch','lost proof','focus changed','stale pixels','legacy','unknown','compound','negative','unverified retry','stop before launch']) {
  contract(`guarded local navigation: ${scenario}`,async t=>{
    const {AndroidRelay}=await import('../web/android/relay.mjs');
    const {AndroidCommands}=await import('../web/android/core.mjs');
    const {FrameMailbox}=await import('../web/android/video.mjs');
    const mailbox=new FrameMailbox(), screen={width:390,height:844,pixel:1};
    mailbox.configure();mailbox.publish(screen);
    const model=[], ops=[], reads=[], writes=[];
    const provider=http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async(req,res)=>{
      let body='';for await(const chunk of req)body+=chunk;model.push(body);
      const result=scenario==='unverified retry' ? {type:'action',tool:'phone_launch_app',args:{app:'com.android.settings'},reason:'Retry'} : {type:'done',message:'Planner checked'};
      res.setHeader('Content-Type','application/json');res.end(JSON.stringify({choices:[{message:{content:JSON.stringify(result)}}]}));
    }));
    await new Promise(r=>provider.listen(0,'127.0.0.1',r));
    t.after(()=>{provider.closeAllConnections();provider.close();});
    const mode=scenario.startsWith('ocr')?'ocr':scenario.startsWith('hybrid')?'hybrid':'image';
    const app=await harness(t,{LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'fixture-only',AI_OBSERVATION:mode,
      FIXTURE_OCR_ERROR:scenario==='ocr failure'?'screen':''});
    const device={platform:'android',serialNumber:'NAV_TEST',vendorId:1256,productId:1234};
    const s=await app.session({device});canvas(t,fixtureImageBase64);
    let foreground=scenario==='already open'?'com.android.settings':'com.example.start', checks=0;
    const hold=Promise.withResolvers();t.after(()=>hold.resolve());
    const commands=new AndroidCommands({deviceId:s.deviceId,
      video:{mailbox,snapshot:async()=>({bitmap:{...screen,close(){}},epoch:mailbox.epoch,viewport:{width:390,height:844,orientation:0},sourceFormat:'h264-stream'})},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window')) {
          if(writes.length && ++checks===2) {
            if(scenario==='focus changed')foreground='com.example.cover';
            if(scenario==='stale pixels'){screen.pixel++;mailbox.publish(screen);}
          }
          return `mCurrentFocus=Window{42 u0 ${foreground}/.Main}`;
        }
        if(cmd.startsWith('cmd package resolve-activity'))return 'com.android.settings/.Settings';
        if(cmd.startsWith('am start')){writes.push(cmd);foreground=['wrong app','slow launch','lost proof'].includes(scenario)?'com.example.cover':'com.android.settings';return 'Status: ok';}
        if(cmd.startsWith('uiautomator'))return inputLayout('Settings','');
        if(cmd.startsWith('input ')||cmd.startsWith('monkey'))writes.push(cmd);
        return '';
      }});
    const ws=new WebSocket(s.relayUrl,{origin});
    const relay=new AndroidRelay(ws,s.deviceId,async(request,signal,lang)=>{
      ops.push(request.op);
      if(request.op==='observe') {
        reads.push({limit:request.limit,guard:signal.frameGuard,probe:!!signal.probeForeground});
        if(scenario==='stop before launch')await hold.promise;
        if(scenario==='slow launch' && reads.length===3)foreground='com.android.settings';
        if(['legacy','unverified retry','hybrid without proof'].includes(scenario) || (scenario==='lost proof' && reads.length===3))delete signal.probeForeground;
      }
      const result=await commands.execute(request,signal,lang);
      if(scenario==='unknown' && request.op==='launch_app')return {kind:'text',text:'Unknown',delivery:'unknown'};
      return result;
    });
    t.after(()=>relay.close());await once(ws,'open');ws.send(encodeFrame({type:1,payload:jsonPayload(device)}));await relay.ready;await ready(app,s);
    const route=`/api/sessions/${s.id}`;
    const instruction=scenario==='compound'?'打开设置并查看版本':scenario==='negative'?'不要打开设置':'打开设置';
    const created=await app.api(route+'/tasks',s.token,{instruction,frameGuard:true});
    assert.equal(created.status,201,await created.clone().text());
    if(scenario==='stop before launch') {
      await until(()=>reads.length===1);
      const {task}=await(await app.api(route,s.token)).json();
      assert.equal((await app.api(`${route}/tasks/${task.id}/stop`,s.token,{})).status,200);
      hold.resolve();
    }
    let task;await until(async()=>{task=(await(await app.api(route,s.token)).json()).task;return ['failed','completed','stopped'].includes(task?.state)});
    if(scenario==='stop before launch') {
      assert.equal(task.state,'stopped');assert.deepEqual(writes,[]);assert.equal(model.length,0);return;
    }
    if(['compound','negative'].includes(scenario)) {
      assert.equal(model.length,1);assert.deepEqual(ops,['observe']);assert.deepEqual(writes,[]);return;
    }
    if(scenario==='ocr failure') {
      assert.equal(task.state,'failed');assert.match(task.error,/OCR/);
      assert.deepEqual(ops,['observe']);assert.deepEqual(writes,[]);assert.equal(model.length,0);return;
    }
    if(scenario==='already open') {
      assert.equal(task.state,'completed');assert.equal(task.timings.localDecision,'foreground');
      assert.deepEqual(ops,['observe']);assert.deepEqual(writes,[]);assert.equal(model.length,0);
      return;
    }
    assert.equal(writes.length,1);assert.match(writes[0],/com.android.settings/);
    assert.equal(task.steps[0].timings.localDecision,'navigation');
    if(scenario==='unknown') {assert.equal(task.state,'failed');assert.equal(model.length,0);return;}
    if(['wrong app','slow launch','lost proof'].includes(scenario)) {
      assert.deepEqual(ops,['observe','launch_app','observe','observe']);
      assert.equal(new Set(reads.map(r=>r.guard)).size,3);
      assert.equal(model.length,0);
      assert.equal(task.state,scenario==='slow launch'?'completed':'failed');
      return;
    }
    assert.deepEqual(ops,['observe','launch_app','observe']);
    assert.deepEqual(reads.map(r=>[r.limit,r.probe]),[[0,true],[0,true]]);
    assert.ok(reads[0].guard && reads[1].guard && reads[0].guard!==reads[1].guard);
    const ocrCalls=(app.logs().match(/event=ocr_recognition /g)||[]).length;
    if(scenario==='hybrid')assert.equal(ocrCalls,0);
    if(scenario==='hybrid without proof')assert.equal(ocrCalls,1);
    if(scenario==='ocr')assert.equal(ocrCalls,2);
    if(['matched','ocr','hybrid'].includes(scenario)) {
      assert.equal(task.state,'completed',JSON.stringify(task));assert.equal(model.length,0);
      assert.equal(task.timings.localDecision,'foreground');assert.match(task.message,/设置在前台/);
    } else {
      assert.equal(model.length,1);assert.ok(!model[0].includes('observedApp'));
      assert.equal(task.state,scenario==='unverified retry'?'failed':'completed');
    }
  });
}

for(const scenario of ['match','decline','duplicate tree','duplicates','uncertain','misaligned','truncated','wrong app','disabled','overlay','stale','legacy','repeat','launch then tap','already settings','launch mismatch','launch decline']) {
  contract(`local Settings row: ${scenario}`,async t=>{
    const {AndroidRelay}=await import('../web/android/relay.mjs');
    const {AndroidCommands}=await import('../web/android/core.mjs');
    const {FrameMailbox}=await import('../web/android/video.mjs');
    const screen={width:390,height:844,pixel:1}, mailbox=new FrameMailbox();
    mailbox.configure();mailbox.publish(screen);
    const calls=[],writes=[],reads=[];
    const provider=http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async(req,res)=>{
      let body='';for await(const chunk of req)body+=chunk;calls.push(body);
      const result=scenario==='repeat'?{type:'action',tool:'phone_tap',args:{x:70,y:120},reason:'Repeat'}:{type:'done',message:'Checked'};
      res.setHeader('Content-Type','application/json');res.end(JSON.stringify({choices:[{message:{content:JSON.stringify(result)}}]}));
    }));
    await new Promise(r=>provider.listen(0,'127.0.0.1',r));
    t.after(()=>{provider.closeAllConnections();provider.close();});
    const app=await harness(t,{LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'fixture-only',AI_OBSERVATION:'hybrid',FIXTURE_NAV_ROW:scenario});
    const device={platform:'android',serialNumber:'ROW_TEST',vendorId:1256,productId:1234};
    const s=await app.session({device});canvas(t,fixtureImageBase64);
    const sequence=scenario.startsWith('launch ')||scenario==='already settings';
    let launches=0;
    let pkg=scenario==='wrong app'||scenario.startsWith('launch ')?'com.example.fake':'com.android.settings';
    const row=y=>`<node package="com.android.settings" class="android.widget.TextView" clickable="true" enabled="${scenario!=='disabled'}" text="关于手机" bounds="[20,${y}][120,${y+60}]"/>`;
    const overlay=scenario==='overlay'?'<window id="2" layer="2" type="TYPE_SYSTEM" bounds="[20,90][120,150]"/>':'';
    const xml=`<displays><display id="0"><window id="1" layer="1" type="TYPE_APPLICATION" bounds="[0,0][390,844]"><hierarchy>${row(90)}${scenario==='duplicate tree'?row(200):''}</hierarchy></window>${overlay}</display></displays>`;
    const commands=new AndroidCommands({deviceId:s.deviceId,
      video:{mailbox,snapshot:async()=>({bitmap:{...screen,close(){}},epoch:mailbox.epoch,viewport:{width:390,height:844,orientation:0},sourceFormat:'h264-stream'})},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window'))return `mCurrentFocus=Window{42 u0 ${pkg}/.Main}`;
        if(cmd.startsWith('cmd package resolve-activity'))return 'com.android.settings/.Settings';
        if(cmd.startsWith('am start')){launches++;if(scenario!=='launch mismatch')pkg='com.android.settings';return 'Status: ok';}
        if(cmd.startsWith('dumpsys input'))return 'Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 390, 844]';
        if(cmd.startsWith('uiautomator'))return xml;
        if(cmd.startsWith('input '))writes.push(cmd);
        return '';
      }});
    const ws=new WebSocket(s.relayUrl,{origin});
    const relay=new AndroidRelay(ws,s.deviceId,async(req,signal,lang)=>{
      if(req.op==='observe')reads.push(signal);
      if(scenario==='legacy')delete signal.navigationLabel;
      return commands.execute(req,signal,lang);
    });
    t.after(()=>relay.close());await once(ws,'open');ws.send(encodeFrame({type:1,payload:jsonPayload(device)}));await relay.ready;await ready(app,s);
    const route=`/api/sessions/${s.id}`;
    const instruction=sequence?'打开设置，然后点击「关于手机」':'在设置中点击「关于手机」';
    const created=await app.api(route+'/tasks',s.token,{instruction,frameGuard:true,autoConfirm:true});
    assert.equal(created.status,201,await created.clone().text());
    const state=async()=>(await(await app.api(route,s.token)).json()).task;
    let task;await until(async()=>{task=await state();return ['awaiting_confirmation','completed','failed'].includes(task?.state)});
    assert.deepEqual(writes,[]);assert.equal(calls.length,0);
    assert.equal(launches,Number(scenario.startsWith('launch ')));
    if(scenario==='launch mismatch') {assert.equal(task.state,'failed');assert.equal(task.totalSteps,1);return;}
    if(!sequence&&!['match','decline','stale','repeat'].includes(scenario)){
      assert.equal(task.state,'failed',JSON.stringify(task));assert.equal(task.totalSteps,0);return;
    }
    assert.equal(task.state,'awaiting_confirmation',JSON.stringify(task));
    assert.equal(task.confirmation.canPreview,true);
    assert.deepEqual(task.confirmation.args,{x:70,y:120});
    assert.equal(reads[Number(sequence)].navigationLabel,'关于手机');
    assert.equal(new Set(reads.map(r=>r.frameGuard)).size,reads.length);
    const decline=scenario.endsWith('decline');
    if(scenario==='stale'){screen.pixel++;mailbox.publish(screen);}
    const response=await app.api(`${route}/tasks/${task.id}/confirm`,s.approvalToken,{actionId:task.confirmation.actionId,approved:!decline});
    assert.equal(response.status,200);
    await until(async()=>{task=await state();return ['stopped','failed','completed'].includes(task?.state)});
    const sent=['match','repeat','launch then tap','already settings'].includes(scenario);
    assert.equal(task.state,decline?'stopped':scenario==='match'||sequence?'completed':'failed',JSON.stringify(task));
    assert.deepEqual(writes,sent?['input tap 70 120 2>&1']:[]);
    assert.equal(calls.length,sent?1:0);
    if(sent){
      assert.equal(reads.length,2+Number(sequence));assert.equal(new Set(reads.map(r=>r.frameGuard)).size,reads.length);
      assert.equal(task.steps[launches].timings.localDecision,'target');
      assert.ok(!/observedTarget|navigationLabel|observedApp/.test(calls[0]));
    }
  });
}

for (const scenario of ['launch','launch reader','launch reader incomplete','launch lost','launch alert','launch mismatch','launch other home','launch missing proof',
  'reader disabled','reader overflow','reader overlay','reader moved',
  'success','result band','display grew','narrow margin','compact','window reader','cancel preview','contact changed','wrong raster','wrong scale','legacy full','wrong app','popup','disabled','moved','wrong digit','stale','lost reply','no receipt','envelope only','not cleared','wrong result','wrong OCR','new window','rotation','cancel']) {
  contract(`guarded local calculator: ${scenario}`,async t=>{
    const {AndroidRelay}=await import('../web/android/relay.mjs');
    const {AndroidCommands}=await import('../web/android/core.mjs');
    const {FrameMailbox}=await import('../web/android/video.mjs');
    const changedReader=scenario.startsWith('reader ');
    const incomplete=scenario==='launch reader incomplete';
    const reader=incomplete||changedReader||['window reader','launch reader','cancel preview'].includes(scenario);
    const cancelled=['cancel','cancel preview'].includes(scenario);
    const large=reader||['compact','contact changed','wrong raster','wrong scale','legacy full'].includes(scenario);
    const bandWorker=['result band','display grew','narrow margin'].includes(scenario);
    const launch=scenario.startsWith('launch');
    const discovery=['launch other home','launch missing proof'].includes(scenario);
    const success=['launch','launch reader','success','result band','narrow margin','compact','window reader','legacy full'].includes(scenario);
    let launches=0, launcherGuard;
    let foreground=launch?(scenario==='launch other home'?'com.miui.home.fake':'com.miui.home'):
      scenario==='wrong app'?'com.example':'com.miui.calculator';
    const height=large?1001:844;
    const mailbox=new FrameMailbox(), screen={width:390,height,pixel:1};
    const rasters=[];
    mailbox.configure();mailbox.publish(screen);
    canvas(t,large?(w,h)=>{
      rasters.push([w,h]);
      return blankScreen(w+(scenario==='wrong raster'&&w===98?1:0),h);
    }:fixtureImageBase64);
    const reads=[],taps=[],pressed=[],bodies=[];
    const provider=http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async(req,res)=>{
      for await(const part of req)bodies.push(part);
      res.writeHead(500);res.end();
    }));
    await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
    t.after(()=>{provider.closeAllConnections();provider.close()});
    const worker={};
    if(bandWorker){
      const dir=await mkdtemp(join(tmpdir(),'calculator-ocr-'));
      t.after(()=>rm(dir,{recursive:true,force:true}));
      worker.OCR_WORKER=join(dir,'phone-use-ocr');
      await symlink(fixturePath('ocr-worker.mjs'),worker.OCR_WORKER);
    }
    const app=await harness(t,{...worker,LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'local-only',AI_OBSERVATION:'hybrid',FIXTURE_CALCULATOR:scenario==='wrong OCR'?'7':'6'});
    const device={platform:'android',serialNumber:'CALC_TEST',vendorId:1256,productId:1234};
    const s=await app.session({device});
    const keys=['AC','±','%','÷','7','8','9','×','4','5','6','-','1','2','3','+','0','00','.','='];
    const labels=['123',scenario==='not cleared'?'123':'0',scenario==='wrong digit'?'8':'2','2×','2×3',scenario==='wrong result'?'5':'6'];
    const layout=()=>{
      const change=changedReader&&pressed.length===1?scenario.slice('reader '.length):scenario;
      const rows=keys.map((key,i)=>{
        const x=45+(i%4)*98+(pressed.length===1&&change==='moved'?5:0),y=200+Math.floor(i/4)*120;
        return `<node package="com.miui.calculator" class="android.widget.Button" text="${key}" enabled="${change!=='disabled'||key!=='2'}" clickable="true" bounds="[${x-36},${y-35}][${x+36},${y+35}]"/>`;
      });
      if(incomplete)rows.splice(6); // Foreground has changed, but the keypad is still loading.
      // Keep the original controls intact. A newly truncated listing must
      // still veto the entire panel even though the next key is in range.
      if(change==='overflow')rows.push('<node text="other" bounds="[10,116][20,130]"/>'.repeat(60));
      const bottom=scenario==='narrow margin'||(scenario==='display grew'&&pressed.length===5)?160:115;
      const popup=change==='overlay'?'<window type="TYPE_SYSTEM" layer="5" bounds="[110,530][175,600]"/>':
        scenario==='popup'?'<window type="TYPE_SYSTEM" layer="5" bounds="[0,150][88,240]"/>':'';
      return `<displays><display id="0"><window type="TYPE_APPLICATION" layer="1" bounds="[0,0][390,${height}]"><hierarchy><node class="android.widget.TextView" package="com.miui.calculator" enabled="true" text="${labels[pressed.length]}" bounds="[10,15][380,${bottom}]"/>${rows.join('')}</hierarchy></window>${popup}</display></displays>`;
    };
    const events=[];
    let opened=0, closed=0, fallback=0;
    const started=Promise.withResolvers(), hold=Promise.withResolvers();
    t.after(()=>{started.resolve();hold.resolve()});
    const options=reader?{
      windowReaderDex:Buffer.from('dex\nfixture').toString('base64'),
      async openWindowReader(_command,abort){
        opened++;
        let out;
        const stdout=new ReadableStream({start(controller){out=controller;}});
        abort.addEventListener('abort',()=>{closed++;out.close()});
        const stdin=new WritableStream({write(request){
          const op=Buffer.from(request).toString();events.push(op);
          if(op==='P'){started.resolve();return;}
          const body=Buffer.from(layout()),size=Buffer.alloc(4);
          size.writeUInt32BE(body.length);out.enqueue(Buffer.concat([size,body]));
        }});
        return {stdin,stdout};
      }
    }:{};
    const commands=new AndroidCommands({deviceId:s.deviceId,...options,
      video:{mailbox,snapshot:async()=>{
        if(reader&&reads.length===2){
          await started.promise;
          if(scenario==='cancel preview')await hold.promise;
          events.push('frame');
        }
        return {bitmap:{...screen,close(){}},epoch:mailbox.epoch,viewport:{width:390,height,orientation:scenario==='rotation'&&pressed.length?2:0},sourceFormat:'h264-stream'};
      }},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window'))return `mCurrentFocus=Window{${scenario==='new window'&&pressed.length?43:42} u0 ${foreground}/.Main}`;
        if(cmd.startsWith('cmd package resolve-activity'))return 'com.miui.calculator/.Main';
        if(cmd.startsWith('am start')){
          launches++;
          if(reader){
            await new Promise(resolve=>setImmediate(resolve));
            assert.equal(opened,1);
            assert.deepEqual(events,[]);
          }
          if(scenario!=='launch mismatch')foreground='com.miui.calculator';
          return 'Status: ok';
        }
        if(cmd.startsWith('dumpsys input'))return `Viewport INTERNAL: displayId=0, valid=true, orientation=${scenario==='rotation'&&pressed.length?2:0}, logicalFrame=[0, 0, 390, ${height}]`;
        if(cmd.startsWith('uiautomator')){fallback++;return layout();}
        if(cmd.startsWith('input '))pressed.push(cmd);
        return '';
      }});
    const checkpoint=async()=>JSON.parse(await readFile(join(app.dir,'runtime','task-history-v1.json'),'utf8'))[0];
    const ws=new WebSocket(s.relayUrl,{origin});
    const relay=new AndroidRelay(ws,s.deviceId,async(req,signal,lang)=>{
      assert.equal(!!signal.warmWindowReader,req.op==='launch_app');
      if(req.op==='observe'&&launch&&!launcherGuard){
        assert.equal(req.limit,0);
        assert.ok(signal.probeForeground&&signal.inputBlocked&&!signal.calculatorPanel);
        launcherGuard=signal.frameGuard;
        const result=await commands.execute(req,signal,lang);
        if(scenario==='launch missing proof')delete result.observedApp;
        return result;
      }
      if(req.op==='launch_app'){
        assert.ok(launcherGuard&&!launches&&!fallback&&!opened);
        assert.equal(req.app,'com.miui.calculator');
        const result=await commands.execute(req,signal,lang);
        if(scenario==='launch lost')return {kind:'error',message:'lost',failure:{delivery:'unknown',stage:'reply'}};
        if(scenario==='launch alert')result.outcome={alert_reported:true};
        return result;
      }
      if(req.op==='observe'){
        reads.push(signal.frameGuard);
        if(discovery){
          assert.ok(req.limit>0&&!signal.calculatorPanel&&!signal.probeForeground);
          return commands.execute(req,signal,lang);
        }
        if(scenario==='compact'&&reads.length>1){
          const row=await checkpoint();
          assert.deepEqual([row.state,row.totalSteps,row.lastStep],['observing',reads.length-1,'succeeded']);
        }
        assert.ok(signal.calculatorPanel&&signal.inputBlocked&&signal.probeForeground&&req.limit>0);
        assert.equal(!!signal.calculatorPreview,large&&reads.length>1&&reads.length<6);
        if(scenario==='legacy full')delete signal.calculatorPreview;
        if(scenario==='cancel'&&reads.length===2)await hold.promise;
      }
      if(req.op==='tap'){
        taps.push(signal.frameGuard);
        if(scenario==='compact'){
          const row=await checkpoint();
          assert.deepEqual([row.state,row.totalSteps,row.lastStep],['executing',taps.length,'executing']);
        }
        if(scenario==='contact changed'&&taps.length===2){screen.contactChanged=true;mailbox.publish(screen);}
        if(scenario==='stale'){screen.pixel++;mailbox.publish(screen);}
      }
      const result=await commands.execute(req,signal,lang);
      if(req.op==='observe'&&scenario==='wrong scale'&&reads.length===2){
        const image=JSON.parse(result.text);
        image.coordinateMapping.scaleY=4;
        result.text=JSON.stringify(image);
      }
      if(req.op==='tap'&&scenario==='lost reply')return {kind:'error',message:'lost',failure:{delivery:'unknown',stage:'reply'}};
      if(req.op==='tap'&&scenario==='no receipt')return {kind:'text',text:'ok'};
      if(req.op==='tap'&&scenario==='envelope only')return {kind:'text',text:'ok',delivery:'sent'};
      return result;
    });
    t.after(()=>relay.close());await once(ws,'open');ws.send(encodeFrame({type:1,payload:jsonPayload(device)}));await relay.ready;await ready(app,s);
    const route=`/api/sessions/${s.id}`;
    const instruction=launch?'打开计算器，清零，计算 2×3':'在计算器中清零并计算 2×3';
    const start=await app.api(route+'/tasks',s.token,{instruction,frameGuard:true,autoConfirm:true});
    assert.equal(start.status,201,await start.clone().text());
    const state=async()=>(await(await app.api(route,s.token)).json()).task;
    if(cancelled){
      await until(()=>reader?events.includes('P'):reads.length===2);const active=await state();
      assert.equal((await app.api(`${route}/tasks/${active.id}/stop`,s.token,{})).status,200);
      if(reader)await until(()=>closed>0);
      hold.resolve();
    }
    let task;await until(async()=>{task=await state();return ['completed','failed','stopped'].includes(task?.state)});
    assert.equal(task.state,success?'completed':cancelled?'stopped':'failed',JSON.stringify(task));
    if(launch){
      assert.ok(launcherGuard&&!reads.includes(launcherGuard));
      assert.equal(launches,discovery?0:1);
      assert.equal(fallback,reader?0:reads.length);
      if(discovery){
        // The model fixture fails deliberately. Only a fresh full read may reach it.
        assert.ok(bodies.length>0);
        assert.doesNotMatch(Buffer.concat(bodies).toString(),/observedApp|frameGuard|calculatorPanel/);
        assert.deepEqual([reads.length,taps.length,pressed.length],[1,0,0]);
        return;
      }
      assert.equal(reads.length,success?6:incomplete||scenario==='launch mismatch'?1:0);
    }
    if(reader){
      assert.equal(fallback,0);
      assert.equal(opened,1);
      const expectedReads=incomplete?'W':cancelled?'WP':changedReader?'WPF':'WPFPFPFPFW';
      assert.deepEqual(events.filter(e=>e!=='frame').join(''),expectedReads);
      if(!cancelled&&!incomplete)assert.deepEqual(events.slice(0,4),['W','P','frame','F']);
    }
    const stage=({'wrong app':'foreground_mismatch','launch mismatch':'foreground_mismatch','popup':'panel_missing',
      'launch reader incomplete':'panel_missing',
      'new window':'context_changed','rotation':'context_changed','not cleared':'prefix_mismatch',
      'wrong digit':'prefix_mismatch','wrong result':'result_mismatch','wrong OCR':'result_ocr',
      'display grew':'result_ocr','moved':'keys_changed'})[scenario];
    const diagnostics=app.logs().split('\n').filter(line=>line.startsWith('event=calculator_check_failed'));
    if(stage)assert.deepEqual(diagnostics,[`event=calculator_check_failed stage=${stage}`]);
    if(changedReader){
      assert.deepEqual(diagnostics,[`event=calculator_check_failed stage=${scenario==='reader moved'?'keys_changed':'panel_missing'}`]);
      assert.deepEqual([reads.length,taps.length],[2,1]);
    }
    if(success)assert.deepEqual(diagnostics,[]);
    if(['envelope only','no receipt','lost reply'].includes(scenario))assert.equal(task.steps[0].state,'uncertain');
    if(large&&success){
      const full=[390,height],middle=scenario==='legacy full'?full:[98,251];
      assert.deepEqual(rasters,[...(launch?[full]:[]),full,middle,middle,middle,middle,full]);
    }
    assert.equal(bodies.length,0);assert.equal(new Set(reads).size,reads.length);
    assert.deepEqual(taps,reads.slice(0,taps.length));
    const expected=['45 200','143 560','339 320','241 560','339 680'].map(p=>`input tap ${p} 2>&1`);
    if(scenario==='contact changed')assert.equal(taps.length,2);
    if(bandWorker || scenario==='success'){
      const partial=bandWorker&&scenario!=='narrow margin';
      assert.equal((app.logs().match(/event=ocr_recognition .*partial=true/g)||[]).length,Number(partial));
      assert.equal((app.logs().match(/event=ocr_recognition /g)||[]).length,1);
    }
    const n=success?5:changedReader?1:({'display grew':5,'cancel preview':1,'contact changed':1,'wrong raster':1,'wrong scale':1,'wrong result':5,'wrong OCR':5,'wrong digit':2,'moved':1,'lost reply':1,'no receipt':1,'envelope only':1,'not cleared':1,'new window':1,'rotation':1,'cancel':1})[scenario]??0;
    assert.deepEqual(pressed,expected.slice(0,n));
    if(success){
      assert.match(task.message,/2 × 3 = 6/);assert.equal(reads.length,6);
      assert.equal((app.logs().match(/event=ocr_recognition /g)||[]).length,1);
      assert.ok(task.steps.every(step=>step.timings.localDecision==='calculator'));
    }
    assert.doesNotMatch(JSON.stringify(task),/observedCalculator|calculatorPanel|panelEvidence|frameGuard|warmWindowReader/);
  });
}

for (const scenario of ['overlap','fallback','fast tree','stop during tree']) {
  contract(`guarded hybrid observation pipeline: ${scenario}`, async t => {
    const {AndroidRelay} = await import('../web/android/relay.mjs');
    const {AndroidCommands} = await import('../web/android/core.mjs');
    const {FrameMailbox} = await import('../web/android/video.mjs');
    const bodies = [], frames = [], inputs = [];
    const provider = http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async(req,res)=>{
      let body = ''; for await (const part of req) body += part;
      bodies.push(body);
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({choices:[{message:{content:JSON.stringify({type:'done',message:'Checked'})}}]}));
    }));
    await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
    t.after(()=>{provider.closeAllConnections();provider.close();});
    const app = await harness(t,{LLM_BASE_URL:`http://127.0.0.1:${provider.address().port}/v1`,LLM_MODEL:'fixture',LLM_API_KEY:'fixture-only',AI_OBSERVATION:'hybrid'});
    const device = {platform:'android',serialNumber:'PIPELINE_TEST',vendorId:1256,productId:1234};
    const s = await app.session({device}); canvas(t,fixtureImageBase64);
    const mailbox = new FrameMailbox(), screen = {width:390,height:844};
    mailbox.configure();mailbox.publish(screen);
    const tree = Promise.withResolvers();
    t.after(()=>tree.resolve());
    let waiting = false;
    const commands = new AndroidCommands({deviceId:s.deviceId,
      video:{mailbox,snapshot:async()=>{
        if(scenario==='fast tree') {
          await tree.promise;
          await new Promise(resolve=>setImmediate(resolve));
        }
        return {bitmap:{...screen,close(){}},epoch:mailbox.epoch,
          viewport:{...screen,orientation:0},sourceFormat:'h264-stream'};
      }},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window'))return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
        if(cmd.startsWith('uiautomator')){waiting=true;await tree.promise;return inputLayout('Fresh row','');}
        if(cmd.startsWith('input '))inputs.push(cmd);
        return '';
      },
    });
    const ws = new WebSocket(s.relayUrl,{origin});
    const send = ws.send.bind(ws);
    ws.send = bytes=>{const f=decodeFrame(bytes); if([15,20].includes(f.type))frames.push(f);return send(bytes);};
    const relay = new AndroidRelay(ws,s.deviceId,async(request,signal,lang)=>{
      if(scenario==='fallback') delete signal.onObservationImage;
      return commands.execute(request,signal,lang);
    });
    t.after(()=>relay.close()); await once(ws,'open');
    ws.send(encodeFrame({type:1,payload:jsonPayload(device)})); await relay.ready; await ready(app,s);
    const route = `/api/sessions/${s.id}`;
    const created=await app.api(route+'/tasks',s.token,{instruction:'Inspect the current row',frameGuard:true});
    assert.equal(created.status,201,await created.clone().text());
    await until(()=>waiting);
    const reads = () => app.logs().match(/event=ocr_recognition /g)?.length ?? 0;
    if(scenario === 'overlap' || scenario === 'stop during tree') {
      await until(()=>reads()>0);
      assert.deepEqual(frames.map(f=>f.type),[20]);
      assert.equal(JSON.parse(parsePayload(frames[0].payload).text).imageBase64,fixtureImageBase64);
    }
    assert.deepEqual(bodies,[]);
    if(scenario==='stop during tree') {
      const {task}=await (await app.api(route,s.token)).json();
      assert.equal((await app.api(`${route}/tasks/${task.id}/stop`,s.token,{})).status,200);
    }
    tree.resolve();
    let task;
    await until(async()=>{task=(await (await app.api(route,s.token)).json()).task;return ['completed','failed','stopped'].includes(task?.state);});
    assert.deepEqual(inputs,[]);
    if(scenario==='stop during tree') {
      await relay.chain;
      assert.equal(task.state,'stopped');assert.deepEqual(bodies,[]);return;
    }
    assert.equal(task.state,'completed',JSON.stringify(task));
    assert.equal(reads(),1);
    assert.equal(bodies.length,1);
    assert.match(bodies[0],/Fresh row/);assert.match(bodies[0],/Fixture screen/);
    assert.equal(bodies[0].split(fixtureImageBase64).length,2);
    assert.equal(Object.hasOwn(task.timings,'imageOverlapMs'),scenario==='overlap');
    assert.deepEqual(frames.map(f=>f.type),scenario==='overlap'?[20,15]:[15]);
    const body=JSON.parse(parsePayload(frames.at(-1).payload).result.text);
    assert.equal(body.imageBase64,scenario==='overlap'?null:fixtureImageBase64);
  });
}

for (const scenario of ['changed', 'always changed', 'legacy', 'stop', 'confirmation', 'interrupted', 'storm', 'early', 'live review', 'expired during capture']) {
  contract(`Android task frame guard: ${scenario}`, async t => {
    const {AndroidRelay} = await import('../web/android/relay.mjs');
    const {AndroidCommands} = await import('../web/android/core.mjs');
    const {FrameMailbox} = await import('../web/android/video.mjs');
    const mailbox = new FrameMailbox(), screen = {width:576,height:1280,pixel:0};
    mailbox.configure(); mailbox.publish(screen);
    const bodies = [], inputs = [], reads = [], touches = [];
    const early = scenario === 'early' || scenario === 'expired during capture';
    const provider = http.createServer(fixtureApiHandler(['POST /v1/chat/completions'],async (req,res) => {
      let body = ''; for await (const part of req) body += part;
      bodies.push(body);
      if (scenario === 'stop') return;
      if ((scenario === 'interrupted' && bodies.length === 1) || scenario === 'storm') {
        // Deliberately never answer. Re-observing requires an event, not a
        // rejected gesture or a model timeout. Publish after the sample window.
        await new Promise(resolve => setTimeout(resolve, 130));
        screen.pixel ^= 255; mailbox.publish(screen); mailbox.publish(screen);
        return;
      }
      if ((bodies.length === 1 && !early && !['confirmation','live review'].includes(scenario)) || scenario === 'always changed') {
        screen.pixel++; mailbox.publish(screen);
      }
      const action = early || (bodies.length === 3 && scenario !== 'always changed') ? {type:'done',message:'Verified'} :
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
      video:{mailbox,snapshot:async()=>{
        const bitmap={...screen,close(){}};
        if(scenario==='expired during capture' && reads.length===1){screen.pixel++;mailbox.publish(screen);}
        return {bitmap,epoch:mailbox.epoch,viewport:{width:1080,height:2400,orientation:0},sourceFormat:'h264-stream'};
      }},
      shell:async cmd=>{
        if(cmd.startsWith('dumpsys window'))return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
        if(cmd.startsWith('dumpsys input'))return 'Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 1080, 2400]';
        if(cmd.startsWith('uiautomator'))return inputLayout(scenario === 'live review' ? 'Allow' : 'Row','');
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
      if (scenario === 'early' && reads.length === 1) {
        signal.onSceneChanged(); signal.onSceneChanged();
      }
      return result;
    });
    t.after(()=>relay.close()); await once(ws,'open');
    ws.send(encodeFrame({type:1,payload:jsonPayload(selected)})); await relay.ready; await ready(app,s);
    const route = `/api/sessions/${s.id}`;
    const start = guard => app.api(route+'/tasks',s.token,{instruction:'Select a row from the list',frameGuard:guard,autoConfirm:scenario === 'live review'});
    assert.equal((await start('yes')).status,400);
    const created = await start(true); assert.equal(created.status,201,await created.clone().text());
    if (scenario === 'live review') {
      await until(()=>reads[0]?.watchPaused || inputs.length > 0);
      const task = (await (await app.api(route,s.token)).json()).task;
      assert.equal(task.state,'awaiting_confirmation');
      assert.match(task.confirmation.reason,/授权.*模型说明：Select row/);
      assert.ok(!task.confirmation.reason.includes('Allow'));
      assert.deepEqual(inputs,[]);
      const declined = await app.api(`${route}/tasks/${task.id}/confirm`,s.approvalToken,{actionId:task.confirmation.actionId,approved:false});
      assert.equal(declined.status,200);
      await until(()=>reads[0].aborted);
      assert.deepEqual(touches,[]);
      return;
    }
    if (scenario === 'confirmation') {
      await until(()=>reads[0]?.watchPaused);
      const task = (await (await app.api(route,s.token)).json()).task;
      assert.equal(task.state,'awaiting_confirmation');
      assert.deepEqual(inputs,[]);
      assert.equal(task.confirmation.canPreview,true);
      assert.ok(!JSON.stringify(task).includes(fixtureImageBase64));
      const preview=`${route}/confirmation-preview`;
      const ids={taskId:task.id,actionId:task.confirmation.actionId};
      assert.equal((await app.api(preview,s.token,ids)).status,403);
      assert.equal((await app.api(preview,s.approvalToken,{...ids,actionId:'stale'})).status,409);
      assert.equal((await app.api(preview,s.approvalToken,{...ids,taskId:'other'})).status,409);
      assert.equal((await app.api(preview,s.approvalToken,{...ids,approved:true})).status,400);
      screen.pixel++; mailbox.publish(screen);
      const response=await app.api(preview,s.approvalToken,ids);
      assert.equal(response.status,200);assert.equal(response.headers.get('cache-control'),'no-store');
      const image=await response.json();
      assert.equal(image.actionId,ids.actionId);assert.equal(image.taskId,ids.taskId);
      assert.deepEqual(image.mark,{kind:'tap',at:{x:10,y:20}});
      assert.equal(image.imageBase64,fixtureImageBase64);
      assert.equal(image.mime,'image/png');assert.ok(image.remainingMs>0 && image.remainingMs<=30000);
      assert.equal(reads.length,1);assert.deepEqual(touches,[]);assert.deepEqual(inputs,[]);
      const approved = await app.api(`${route}/tasks/${task.id}/confirm`,s.approvalToken,{actionId:task.confirmation.actionId,approved:true});
      assert.equal(approved.status,200);
      assert.equal((await app.api(preview,s.approvalToken,ids)).status,409);
    }
    if (scenario === 'stop') {
      await until(()=>bodies.length === 1);
      const task = (await (await app.api(route,s.token)).json()).task;
      assert.equal((await app.api(`${route}/tasks/${task.id}/stop`,s.token,{})).status,200);
    }
    let task;
    await until(async()=>{task=(await (await app.api(route,s.token)).json()).task;return ['stopped','completed','failed'].includes(task?.state);});
    const tapped = ['changed','confirmation','interrupted'].includes(scenario);
    assert.equal(task.state,tapped || early ? 'completed' : scenario === 'stop' ? 'stopped' : 'failed',JSON.stringify(task));
    assert.deepEqual(inputs,tapped ? ['input tap 38 38 2>&1'] : []);
    if (scenario === 'legacy') {assert.equal(bodies.length,0); return;}
    assert.equal(bodies.length,scenario==='stop'||early ? 1 : 3);
    assert.equal(new Set(reads.map(r=>r.frameGuard)).size,reads.length);
    if (scenario === 'interrupted' || early) {
      assert.equal(task.timings.sceneInterrupts,1);
      assert.deepEqual(touches,tapped ? [reads[1].frameGuard] : []);
      assert.equal(reads.length,tapped ? 3 : 2);
    } else if (scenario === 'storm') {
      assert.match(task.error,/Screen kept changing/);
      assert.deepEqual(touches,[]);
    } else {
      assert.deepEqual(touches,reads.slice(0,touches.length).map(r=>r.frameGuard));
    }
    for (const read of reads) {
      assert.ok(read.frameGuard);
      assert.ok(!bodies.join('').includes(read.frameGuard));
      assert.ok(!JSON.stringify(task).includes(read.frameGuard));
    }
    await until(()=>reads.every(r=>r.aborted));
  });
}
