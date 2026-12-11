import "/web/viewer-live.mjs";
import init, { mount } from "/pkg/ictl_web.js";
await init();
const UID = "00008140-001234567890ABCD";
const canvas = document.createElement("canvas");
canvas.width = 100;
canvas.height = 200;
canvas.getContext("2d").fillRect(0, 0, 100, 200);
const fixture = (window.fixture = {
  calls: [],
  ai: {
    aiReady: true,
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
  async pairDevice({ target }) {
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
const fetchImpl = async (url, options = {}) => {
  const body = options.body ? JSON.parse(options.body) : null;
  fixture.calls.push({ url, method: options.method, body, headers: options.headers });
  const reply = (data) =>
    new Response(JSON.stringify(data), {
      headers: { "Content-Type": "application/json" },
    });
  if (url.startsWith('/api/updates')) {
    if (options.method === 'POST') fixture.updateChecks = (fixture.updateChecks || 0) + 1;
    return reply({publisher:'fixture', running_version:'0.5.0', installed_version:'0.5.0', daemon_version:'0.5.0',
      availability:'available', available_version:'0.5.1', upgrade_command:'phone-use update', release_url:'https://example.com/release', checking:false});
  }
  if (url === '/api/alert') return reply(fixture.alertReply ?? {alert:{text:'Fixture permission prompt', buttons:[
    {label:'允许',x:25,y:60,width:50},{label:'不允许',x:25,y:80,width:50}]}});
  const appData = {apps:[{name:'Fixture App',bundle_id:'test.fixture'}, ...(body?.args?.include_system || url.includes('system=1') ? [{name:'Settings',bundle_id:'com.apple.Preferences'}] : [])]};
  const elementData = {elements:[{type:'Button',label:'Save',x:1,y:2,width:20,height:10},{type:'Text',label:'Save',x:1,y:20,width:20,height:10}]};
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
  if (url.endsWith("/api/config")) return reply(fixture.ai);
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
    });
  }
  if (url.endsWith("/preview/stream") && fixture.enableStream) {
    return reply({ url: `/api/sessions/${fixture.state.id}/preview/mjpeg/browser-fixture` });
  }
  if (url.endsWith("/attachments") && options.method === "POST") {
    return reply({ id: `image-${fixture.calls.length}`, name: body.name, mimeType: body.mimeType, size: atob(body.dataBase64).length });
  }
  // Older gateways have no screen.jpg route: the default reply below is JSON,
  // which the client must treat as unsupported and fall back to imageBase64.
  if (url.endsWith("/screen.jpg") && fixture.serveScreenJpeg) {
    const bytes = Uint8Array.from(atob(fixture.image.imageBase64), (c) => c.charCodeAt(0));
    return new Response(bytes, { headers: { "Content-Type": "image/jpeg", "Cache-Control": "no-store" } });
  }
  if (/\/preview(\?image=0)?$/.test(url)) {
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
    return reply(fixture.image);
  }
  if (url.endsWith("/command")) {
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
  Object.assign(fixture.state, { id: 'fixture-local', platform: 'ios', localAttached: true, canOperate: window.fixtureRole !== 'view', canApprove: window.fixtureRole === 'owner' });
}
mount({
  sdk,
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
