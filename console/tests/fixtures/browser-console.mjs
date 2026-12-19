import "/web/viewer-live.mjs";
import init, { mount } from "/pkg/phone_use_console.js";
await init();
const UID = "00008140-001234567890ABCD";
const canvas = document.createElement("canvas");
canvas.width = 100;
canvas.height = 200;
canvas.getContext("2d").fillRect(0, 0, 100, 200);
const fixture = (window.fixture = {
  calls: [],
  ai: {
    aiReady: !window.fixtureNoPlanner,
    snapshotGuide: true,
    snapshotText: true,
    observationMode: 'hybrid',
    model: "fixture/default",
    models: ["fixture/default", "fixture/other"],
  },
  state: {
    id: "session",
    deviceId: UID,
    state: "connected",
    ready: true,
    daemon: { state: { state: "ready" } },
    setup: {
      state: "complete",
      transcript: "Fixture setup output",
      exitCode: 0,
    },
    task: null,
    conversation: [],
  },
  image: {
    deviceId: UID,
    imageBase64: canvas.toDataURL("image/jpeg").split(",")[1],
    caption: "Explicit fixture",
    coordinateMapping: {offsetX:0,offsetY:0,scaleX:1,scaleY:1},
    timings: { screenshotMs: 123 },
    elementsError: "Fixture tree unavailable",
  },
});
let releaseConfirm, releasePair, releasePreview, releaseCommand;
fixture.releaseConfirm = () => releaseConfirm?.();
fixture.releasePair = () => releasePair?.();
fixture.releasePreview = () => releasePreview?.();
fixture.releaseCommand = () => releaseCommand?.();
const sdk = {
  requestUSBAccess() {
    fixture.calls.push({
      choose: true,
      active: navigator.userActivation.isActive,
    });
    return Promise.resolve({
      hello: {
        serialNumber: UID,
        vendorId: 1452,
        productId: 4776,
        productName: "Explicit browser fixture",
      },
      device: {},
    });
  },
  getPairRecord: async () => undefined,
  putPairRecord: async () => {},
  async pairDevice({ target, log }) {
    if (fixture.transportLogs) log("Connected WebSocket relay");
    fixture.target = target;
    if (fixture.localLive) {
      target.session = {
        get view() { return fixture.liveView ?? null; },
        startLive(canvas, onSize) {
          fixture.liveCanvas = canvas;
          fixture.drawLive = (width, height) => {
            canvas.width = width; canvas.height = height;
            canvas.getContext('2d').fillRect(0, 0, width, height);
            onSize(width, height);
            canvas.__ictlFrameAt = performance.now();
          };
          fixture.drawLive(...fixture.livePixels);
        },
        stopLive() {},
        async retryWda() { fixture.calls.push({ retryWda: true }); return true; },
      };
    }
    fixture.pairStarted = true;
    if (fixture.holdPair)
      await new Promise((resolve) => (releasePair = resolve));
    return { relay: { close() {} } };
  },
  closeDeviceRelayTarget: async () => {},
};
function recordTask() {
  if (fixture.manualConversation) return;
  const task = fixture.state.task;
  if (!task) return;
  const conversation = fixture.state.conversation;
  if (!conversation.some(m => m.kind === 'start' && m.taskId === task.id)) {
    conversation.push({ id: `user-${task.id}`, role: 'user', kind: 'start', text: task.instruction, taskId: task.id });
  }
  for (const [index, step] of (task.steps || []).entries()) {
    const message = { ...step, number: step.number ?? index + 1, role: 'assistant', kind: 'action', text: step.reason, taskId: task.id };
    const messageIndex = conversation.findIndex(m => m.id === step.id);
    if (messageIndex < 0) conversation.push(message); else conversation[messageIndex] = message;
  }
  if (['failed', 'stopped', 'completed'].includes(task.state) && !conversation.some(m => m.id === `end-${task.id}`)) {
    conversation.push({id: `end-${task.id}`, role: task.state === 'completed' ? 'assistant' : 'system', kind: task.state,
      text: task.error || task.message || (task.state === 'stopped' ? '任务已停止' : task.state), taskId: task.id, task});
  }
}
// Local agent fixture deliberately uses a different model and routes from gateway tasks.
fixture.localRecords = window.fixtureLocalTasks || [];
fixture.localLogs = {};
fixture.localStreams = new Map();
fixture.emitLocal = (id, event, data) => {
  const task = fixture.localRecords.find(t => t.id === id);
  if (event === 'state') task.state = data.state;
  if (event === 'confirm' && task.state !== 'takeover') task.state = 'waiting';
  if (event === 'done') task.state = data.ok ? 'completed' : data.stopped ? 'cancelled' : 'failed';
  (fixture.localLogs[id] ||= []).push({ event, data });
  for (const controller of fixture.localStreams.get(id) || []) {
    controller.enqueue(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
    if (event === 'done') controller.close();
  }
  if (event === 'done') fixture.localStreams.delete(id);
};
const fetchImpl = async (url, options = {}) => {
  const body = options.body ? JSON.parse(options.body) : null;
  fixture.calls.push({ url, method: options.method, body, headers: options.headers, credentials: options.credentials, redirect: options.redirect });
  const reply = (data) =>
    new Response(JSON.stringify(data), {
      headers: { "Content-Type": "application/json" },
    });
  const localDaemon = () => fixture.localDaemon || {state:'NeedsSigning',state_text:'Needs WDA setup',device:{udid:fixture.state.deviceId,name:'Local fixture'},
    devices:[{udid:fixture.state.deviceId,name:'Local fixture',controlled:true},{udid:'android:SECOND',name:'Second phone',controlled:false}],
    auto:false,fixed:false,auto_unlock:true,adb_available:true,hdc_available:false,native:false,signed_in:true,
    device_profile:{Expires:2000000000},profile_expires:2000000000,wda_supervisor:{phase:'failed'},control:{phase:'ActorOwned',generation:7,inFlight:0,contactHeld:false}};
  if (url === '/api/daemon') return reply(localDaemon());
  if (url === '/api/status') {
    if (fixture.holdSetupStatus) return new Promise(resolve => { fixture.releaseSetupStatus=()=>resolve(reply({foreground:'STALE FOREGROUND',locked:true})); });
    return reply({foreground:'Fixture App',locked:false,route:'wda',wda_ready:false});
  }
  if (url === '/api/info') return reply({
    udid:fixture.state.deviceId, width:100, height:200,
    ...(window.fixtureRole && {login:{name:'fixture-user', role:window.fixtureRole}}),
  });
  if (/\/api\/apple(?:\/|$)/.test(url)) {
    if (fixture.appleReply) return fixture.appleReply(url, options);
    return new Response(JSON.stringify({signedIn:false}), {status:fixture.appleStatus || 200, headers:{'Content-Type':'application/json'}});
  }
  if (url.endsWith('/api/fleet')) return reply({devices:fixture.state.localAttached ? [fixture.state] : []});
  if (url === '/api/select') {
    if (fixture.rejectSetup) return reply({ok:false,message:'Device is not connected',failure:{delivery:'not_sent',stage:'preflight'}});
    if (body.device !== 'auto') {
      fixture.state.deviceId=body.device;
      fixture.state.id='fixture-local-next';
      fixture.state.platform=body.device.startsWith('android:')?'android':'ios';
    }
    fixture.localDaemon=null;
    return reply({ok:true,message:'Selection updated'});
  }
  if (url === '/api/sign') {
    if (fixture.rejectSetup) return reply({ok:false,message:'Fixture setup refused'});
    if (fixture.holdSign) return new Promise(resolve => { fixture.releaseSign=()=>resolve(reply({ok:true,message:'WDA installed'})); });
    return reply({ok:true,message:'WDA installed'});
  }
  if (url === '/api/wda-retry') {
    if (body.generation !== localDaemon().control.generation) return reply({ok:false,message:'generation mismatch'});
    return reply({ok:true,message:'WDA recovery requested'});
  }
  if (url === '/api/agent/backends') return reply({backends:[{id:'claude',name:'Claude Code',available:true},{id:'codex',name:'Codex',available:true},{id:'future',name:'Future agent',available:true}]});
  if (url === '/api/agent/tasks') {
    if (options.method === 'POST') {
      const task = {id:`local-${fixture.localRecords.length + 1}`,title:body.prompt,owner:body.agent,apps:body.apps,udid:fixture.state.deviceId,state:'running',started:Date.now()};
      fixture.localRecords.push(task);
      return reply({ok:true,id:task.id});
    }
    return reply({tasks:fixture.localRecords});
  }
  if (/^\/api\/agent\/tasks\/[^/]+\/events$/.test(url)) {
    const id = url.split('/')[4];
    const task = fixture.localRecords.find(t => t.id === id);
    let controller;
    const body = new ReadableStream({start(c) {
      controller = c;
      c.enqueue(new TextEncoder().encode(`event: task\ndata: ${JSON.stringify(task)}\n\n`));
      for (const {event,data} of fixture.localLogs[id] || []) c.enqueue(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
      if (['running','paused','waiting','takeover'].includes(task.state)) {
        if (!fixture.localStreams.has(id)) fixture.localStreams.set(id,new Set());
        fixture.localStreams.get(id).add(c);
      } else c.close();
    }});
    options.signal?.addEventListener('abort', () => { fixture.localStreams.get(id)?.delete(controller); try { controller.error(new DOMException('Aborted','AbortError')); } catch {} }, {once:true});
    return new Response(body,{headers:{'Content-Type':'text/event-stream'}});
  }
  if (url.startsWith('/api/agent/tasks/')) {
    if (fixture.rejectLocalControl) return new Response(JSON.stringify({message:'Fixture process fence refused'}),{status:409});
    const [, , , , id, action] = url.split('/');
    const task = fixture.localRecords.find(t => t.id === id);
    if (action === 'stop') fixture.emitLocal(id,'done',{ok:false,stopped:true,summary:'Stopped by fixture'});
    else if (action !== 'confirm') fixture.emitLocal(id,'state',{state:({pause:'paused',resume:'running',takeover:'takeover',handback:'running'})[action]});
    else fixture.emitLocal(id,'step',{id:body.step,status:body.approve?'ok':'rejected'});
    return reply({ok:true});
  }
  if (url === '/api/reconcile') {
    if (body.generation !== fixture.localDaemon?.control.generation) return new Response(JSON.stringify({message:'generation mismatch'}),{status:409});
    fixture.localDaemon.control.phase='HumanOwned';
    return reply({ok:true});
  }
  if (url.startsWith('/api/updates')) {
    if (options.method === 'POST') fixture.updateChecks = (fixture.updateChecks || 0) + 1;
    return reply({publisher:'fixture', running_version:'0.5.0', installed_version:'0.5.0', daemon_version:'0.5.0',
      availability:'available', available_version:'0.5.1', upgrade_command:'phone-use update', release_url:'https://example.com/release', checking:false, ...fixture.updateReport});
  }
  if (url === '/api/alert') return reply(fixture.alertReply ?? {alert:{text:'Fixture permission prompt', buttons:[
    {label:'允许',x:25,y:60,width:50},{label:'不允许',x:25,y:80,width:50}]}});
  const appData = {apps:[{name:'Fixture App',bundle_id:'test.fixture'}, ...(body?.args?.include_system || url.includes('system=1') ? [{name:'Settings',bundle_id:'com.apple.Preferences'}] : [])]};
  const elementData = fixture.panelElements || {elements:[{type:'Button',label:'Save',x:1,y:2,width:20,height:10},{type:'Text',label:'Save',x:1,y:20,width:20,height:10}]};
  if (url.startsWith('/api/apps')) return reply(appData);
  if (url.startsWith('/api/elements')) return reply(elementData);
  if (url.endsWith('/command') && fixture.state.localAttached && !fixture.commandReply) {
    const data = body.tool === 'phone_list_apps' ? appData : body.tool === 'phone_list_elements' ? elementData : {};
    if (fixture.holdNextCommand) {
      fixture.holdNextCommand = false; fixture.heldCommand = url;
      return new Promise(resolve => (releaseCommand = () => resolve(reply({kind:'text',text:'fixture',data}))));
    }
    return reply({kind:'text',text:'fixture',data});
  }
  if (url.endsWith("/api/config")) return fixture.fetchConfig?.(url, options) ?? reply(fixture.ai);
  if (url.endsWith("/api/sessions") && (options.method ?? "GET") === "GET") {
    fixture.tokens = [...(fixture.tokens || []), options.headers?.Authorization];
    if (fixture.rejectToken) return new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 });
    return reply([]);
  }
  if (url.endsWith("/api/sessions") && options.method === "POST") {
    fixture.sessionCount = (fixture.sessionCount || 0) + 1;
    fixture.state.id = `session-${fixture.sessionCount}`;
    fixture.state.platform = body.device.platform || "ios";
    fixture.state.deviceId = body.device.serialNumber;
    fixture.image.deviceId = body.device.serialNumber;
    return reply({
      id: fixture.state.id,
      deviceId: body.device.serialNumber,
      token: "explicit-fixture-token",
      ...(fixture.enableReview ? {approvalToken:'fixture-human-review'} : {}),
    });
  }
  if (url.endsWith("/preview/stream") && fixture.enableStream) {
    return reply({ url: `/api/sessions/${fixture.state.id}/preview/mjpeg/browser-fixture` });
  }
  if (fixture.expiredImage && url.includes('/attachments/') && options.method === 'DELETE') {
    return new Response(JSON.stringify({error:'image expired'}),{status:404});
  }
  if (url.endsWith('/confirmation-preview')) {
    fixture.reviewSignal=options.signal;
    const data={...body,remainingMs:30000,width:100,height:200,mime:'image/jpeg',imageBase64:fixture.image.imageBase64,
      mark:{kind:'swipe',at:{x:25,y:140},to:{x:30,y:40}},...fixture.reviewResult};
    if(fixture.holdReview)return new Promise(resolve=>{fixture.releaseReview=()=>resolve(reply(data));});
    return reply(data);
  }
  if (url.endsWith('/guide-text')) {
    const line=(text,y,confidence=0.95)=>({text,confidence,imagePolygon:[[10,y],[80,y],[80,y+12],[10,y+12]]});
    const result={width:100,height:200,truncated:false,lines:[line('设置',10),line('更多设置',50),line('Phone 123',100),line('设置',190),line('设置',140,0.21)],...fixture.textResult};
    fixture.textSignal=options.signal;
    if(fixture.holdText) return new Promise(resolve=>{fixture.releaseText=()=>resolve(reply(result));});
    return reply(result);
  }
  if (url.endsWith('/guide')) {
    fixture.guideSignal = options.signal;
    const result = fixture.guideResult || {width:100,height:200,message:'选择第二行',mark:{kind:'tap',at:{x:25,y:60}}};
    if (fixture.holdGuide) return new Promise(resolve => {fixture.releaseGuide=()=>resolve(reply(result));});
    return reply(result);
  }
  if (url.endsWith("/attachments") && options.method === "POST") {
    return reply({ id: `image-${fixture.calls.length}`, name: body.name, mimeType: body.mimeType, size: atob(body.dataBase64).length });
  }
  // Older gateways have no screen.jpg route: the default reply below is JSON,
  // which the client must treat as unsupported and fall back to imageBase64.
  if (url.endsWith("/screen.jpg") && fixture.serveScreenJpeg) {
    const etag = `"frame-${fixture.frames}-fresh"`;
    if (options.headers['If-Match'] !== etag) return new Response(null, { status: 412 });
    const bytes = Uint8Array.from(atob(fixture.image.imageBase64), (c) => c.charCodeAt(0));
    return new Response(bytes, { headers: { ETag: etag, "Content-Type": "image/jpeg", "Cache-Control": "no-store" } });
  }
  if (/\/preview(\?image=0)?$/.test(url)) {
    if (fixture.failPreview) return new Response('{}', { status: 503 });
    if (fixture.liveCanvas) fixture.liveCanvas.__ictlFrameAt = performance.now();
    if (fixture.holdNextPreview) {
      fixture.holdNextPreview = false;
      const stale = document.createElement("canvas");
      stale.width = 100;
      stale.height = 200;
      stale.getContext("2d").fillStyle = "#f00";
      stale.getContext("2d").fillRect(0, 0, 100, 200);
      fixture.staleSource = stale.toDataURL("image/jpeg");
      const held = {
        ...fixture.image,
        imageBase64: fixture.staleSource.split(",")[1],
      };
      fixture.heldPreview = url;
      return new Promise(
        (resolve) => (releasePreview = () => resolve(reply(held))),
      );
    }
    if (fixture.freezeImage) return reply(fixture.image);
    fixture.frames = (fixture.frames || 0) + 1;
    canvas.getContext("2d").fillStyle = fixture.frames % 2 ? "#234" : "#567";
    canvas.getContext("2d").fillRect(0, 0, 100, 200);
    fixture.image.imageBase64 = canvas.toDataURL("image/jpeg").split(",")[1];
    if (url.endsWith('?image=0') && typeof fixture.serveScreenJpeg === 'boolean') {
      return reply({ ...fixture.image, imageBase64: undefined, frameRevision: fixture.frames, frameETag: `"frame-${fixture.frames}-fresh"` });
    }
    return reply(fixture.image);
  }
  if (url.endsWith("/command")) {
    if (fixture.deferredCommands) {
      return new Promise(resolve => fixture.deferredCommands.push(result => resolve(reply(result))));
    }
    if (fixture.holdNextCommand) {
      fixture.holdNextCommand = false;
      fixture.heldCommand = url;
      return new Promise(
        (resolve) =>
          (releaseCommand = () => resolve(reply(fixture.commandReply || { kind: "text", text: "{}" }))),
      );
    }
    return reply(fixture.commandReply || { kind: "text", text: "{}" });
  }
  if (url.endsWith("/setup/input")) return reply({});
  if (url.endsWith("/setup")) {
    fixture.state.setup.state = "running";
    return reply(fixture.state.setup);
  }
  if (url.endsWith('/messages') && fixture.state.task && !['completed','failed','stopped'].includes(fixture.state.task.state)) {
    const task = fixture.state.task;
    const replying = task.state === 'awaiting_reply';
    fixture.state.conversation.push({id: `message-${fixture.calls.length}`, role:'user', kind: replying ? 'reply' : 'steer', text:body.instruction, taskId:task.id});
    if (!replying) task.instruction = body.instruction;
    task.state = 'thinking';
    task.question = null;
    return reply(task);
  }
  if (url.endsWith("/tasks") || url.endsWith('/messages')) {
    fixture.state.task = {
      id: "task",
      instruction: body.instruction,
      model: body.model,
      state: "awaiting_confirmation",
      steps: [
        {
          id: "step",
          tool: "phone_type_text",
          reason: "Explicit fixture confirmation",
          state: "awaiting_confirmation",
        },
      ],
      timings: { observationMs: 100, modelMs: 200, actionMs: 300 },
      confirmation: {
        actionId: "action",
        tool: "phone_type_text",
        args: { text: "消息", submit: true },
        reason: "发送前确认",
      },
    };
    recordTask();
    const uploaded = fixture.calls.filter(c => c.url?.endsWith("/attachments") && c.body);
    fixture.state.conversation.find(m => m.kind === "start").attachments = uploaded.map(c => ({name:c.body.name,url:`data:${c.body.mimeType};base64,${c.body.dataBase64}`}));
    if (fixture.holdMessage) await new Promise(resolve => {fixture.releaseMessage = resolve;});
    return reply(fixture.state.task);
  }
  if (url.endsWith("/instruction")) {
    const task = fixture.state.task;
    fixture.state.task = {
      ...task,
      instruction: body.instruction,
      instructionUpdates: [
        ...(task.instructionUpdates || []),
        { instruction: body.instruction, previous: task.instruction, afterStep: task.steps.length },
      ],
    };
    return reply(fixture.state.task);
  }
  if (url.endsWith("/confirm")) {
    if (fixture.holdConfirm)
      await new Promise((resolve) => (releaseConfirm = resolve));
    return reply(fixture.state.task);
  }
  if (url.endsWith("/stop")) {
    fixture.state.task = {
      ...fixture.state.task,
      state: "stopped",
      confirmation: null,
    };
    return reply(fixture.state.task);
  }
  if (options.method === "DELETE") return reply({});
  recordTask();
  return reply(fixture.state);
};
// The embedded workbench opens an existing session, without WebUSB registration.
// Its very first snapshot must include the immutable local-attachment metadata.
if (window.__PHONE_USE_CONSOLE__ && location.pathname === '/console/session/fixture-local') {
  Object.assign(fixture.state, { id: 'fixture-local', productName: 'Fixture iPhone', platform: 'ios', localAttached: true, canOperate: window.fixtureRole !== 'view', canApprove: window.fixtureRole === 'owner' });
}
mount({
  sdk,
  harmonySdk: {
    ...sdk,
    async requestUSBAccess() {
      return {device: {}, hello: {platform: 'harmony', serialNumber: 'harmony:fixture-hdc',
        vendorId: 4817, productId: 1, productName: 'Explicit HarmonyOS fixture'}};
    },
  },
  androidSdk: {
    ...sdk,
    requestUSBAccess() {
      fixture.calls.push({
        choose: true,
        active: navigator.userActivation.isActive,
      });
      return Promise.resolve({
        hello: {
          serialNumber: "fixture-android",
          vendorId: 1256,
          productId: 1,
          productName: "Explicit Android fixture",
        },
        device: {},
      });
    },
  },
  fetchImpl,
});
