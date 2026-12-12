import test from "node:test";
import assert from "node:assert/strict";
const mod = await import("../web/client.mjs").catch(() => ({}));
const UID = "00008140-001234567890ABCD";
const target = () => ({
  hello: {
    serialNumber: "00008140001234567890abcd",
    vendorId: 1452,
    productId: 1,
    productName: "iPhone",
  },
  device: {},
});
const deferred = () => {
  let resolve;
  const promise = new Promise((r) => (resolve = r));
  return { promise, resolve };
};
function fixture(overrides = {}) {
  assert.equal(
    typeof mod.BrowserClient,
    "function",
    "BrowserClient must exist",
  );
  const calls = [];
  const relay = { close: () => calls.push(["relay.close"]) };
  const sdk = {
    requestUSBAccess: () => {
      calls.push(["choose"]);
      return Promise.resolve(target());
    },
    getPairRecord: async (uid) => {
      calls.push(["lookup", uid]);
      return { udid: UID, pairRecordBase64: "xml" };
    },
    putPairRecord: async (record) => calls.push(["store", record]),
    pairDevice: async (options) => {
      calls.push(["pair", options]);
      return { relay, pairRecord: { udid: UID, pairRecordBase64: "xml" } };
    },
    closeDeviceRelayTarget: async () => calls.push(["usb.close"]),
    ...overrides.sdk,
  };
  const fetchImpl =
    overrides.fetchImpl ??
    (async (url, options = {}) => {
      calls.push(["fetch", url, options]);
      return {
        ok: true,
        status: 200,
        json: async () =>
          options.method === "POST"
            ? {
                id: "session",
                deviceId: UID,
                token: "SESSION_SECRET",
                approvalToken: "APPROVAL_SECRET",
                relayUrl: "ws://cloud/ios/device/ws?token=SESSION_SECRET",
              }
            : { state: "connected", ready: true },
      };
    });
  return {
    client: new mod.BrowserClient({
      sdk,
      fetchImpl,
      uuid: () => "request-1",
      cleanupTimeoutMs: overrides.cleanupTimeoutMs ?? 5000,
      usbEvents: overrides.usbEvents ?? null,
    }),
    calls,
    relay,
  };
}
test('stopping continuous preview sends an authenticated DELETE without disconnecting the phone', async t => {
  const {client, calls, relay} = fixture();
  t.after(() => client.disconnect());
  await client.connect({apiBase: 'http://cloud', accessToken: 'token'});
  relay.continuousPreviewEnabled = true;
  relay.previewSuspendedUntil = 999999;
  await client.stopPreview();
  assert.equal(relay.continuousPreviewEnabled, false);
  assert.equal(relay.previewSuspendedUntil, 0);
  assert.ok(calls.some(c => c[0] === 'fetch' && c[1].endsWith('/preview/stream') && c[2].method === 'DELETE'));
  assert.ok(!calls.some(c => c[0] === 'relay.close'));
});
test('task creation transmits the selected model once and keeps the omitted-model default compatible', async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: 'http://cloud', accessToken: 'token' });
  await client.startTask('look at screen', 'other/vision');
  assert.deepEqual(JSON.parse(calls.filter(c => c[0] === 'fetch').at(-1)[2].body), { instruction: 'look at screen', model: 'other/vision' });
  await client.startTask('default task');
  assert.deepEqual(JSON.parse(calls.filter(c => c[0] === 'fetch').at(-1)[2].body), { instruction: 'default task' });
  await client.disconnect();
});
test("chooser synchronous; canonical identity and session token reach SDK pair exactly once", async () => {
  const { client, calls } = fixture();
  const pending = client.connect({
    apiBase: "http://cloud",
    accessToken: "CONTROL_SECRET",
  });
  assert.deepEqual(calls, [["choose"]]);
  await pending;
  assert.equal(
    JSON.parse(calls.find((c) => c[0] === "fetch")[2].body).device.serialNumber,
    UID,
  );
  const pair = calls.filter((c) => c[0] === "pair");
  assert.equal(pair.length, 1);
  assert.equal(pair[0][1].token, "SESSION_SECRET");
  assert.equal(pair[0][1].registryApiUrl, "http://cloud");
  assert.ok(!JSON.stringify(client.snapshot()).includes("SECRET"));
  await client.command("phone_press_button", { button: "home" });
  assert.equal(
    JSON.parse(calls.filter((c) => c[0] === "fetch").at(-1)[2].body).deviceId,
    UID,
  );
  await client.disconnect();
  assert.ok(calls.some((c) => c[2]?.method === "DELETE"));
});
test("failed command sends once without automatic mutation retry", async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  client.fetchImpl = async (url, options) => {
    calls.push(["failed", url, options]);
    throw new Error("network lost");
  };
  await assert.rejects(
    client.command("phone_tap", { x: 1, y: 2 }),
    /network lost/,
  );
  assert.equal(calls.filter((c) => c[0] === "failed").length, 1);
  await client.disconnect();
});
test("pair failure closes USB and deletes session with visible claim error", async () => {
  const { client, calls } = fixture({
    sdk: {
      pairDevice: async () => {
        throw new Error("Unable to claim interface");
      },
    },
  });
  await assert.rejects(
    client.connect({ apiBase: "http://cloud", accessToken: "token" }),
    /Unable to claim interface/,
  );
  assert.match(client.snapshot().error, /Unable to claim interface/);
  assert.ok(calls.some((c) => c[0] === "usb.close"));
  assert.ok(calls.some((c) => c[2]?.method === "DELETE"));
});
test("active signing owner explains how to release the original session and closes local USB", async () => {
  const { client, calls } = fixture({
    fetchImpl: async () => ({ ok: false, status: 409, json: async () => ({ error: 'Native signing state has an active owner' }) }),
  });
  await assert.rejects(client.connect({ apiBase: 'http://cloud', accessToken: 'token' }), /另一个会话.*断开连接/);
  assert.match(client.snapshot().error, /原工作台/);
  assert.ok(calls.some(call => call[0] === 'usb.close'));
  assert.equal(calls.filter(call => call[0] === 'pair').length, 0);
});
test("cancel chooser closes its late target without creating session", async () => {
  const chooser = deferred();
  const { client, calls } = fixture({
    sdk: { requestUSBAccess: () => chooser.promise },
  });
  const pending = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await client.disconnect();
  chooser.resolve(target());
  await pending;
  assert.equal(calls.filter((c) => c[0] === "fetch").length, 0);
  assert.ok(calls.some((c) => c[0] === "usb.close"));
  assert.equal(client.snapshot().phase, "offline");
});
test("cancel creation deletes late session without pairing", async () => {
  const creation = deferred();
  const calls = [];
  const { client } = fixture({
    fetchImpl: async (url, options) => {
      calls.push([url, options]);
      return options.method === "POST"
        ? creation.promise
        : { ok: true, json: async () => ({}) };
    },
  });
  const pending = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
  creation.resolve({
    ok: true,
    json: async () => ({ id: "late", deviceId: UID, token: "SESSION_SECRET" }),
  });
  await pending;
  assert.ok(
    calls.some((c) => c[0].endsWith("/late") && c[1]?.method === "DELETE"),
  );
  assert.equal(client.snapshot().phase, "offline");
});
test("cancel pair closes late relay and ignores stale completion", async () => {
  const pair = deferred();
  const { client, calls, relay } = fixture({
    sdk: { pairDevice: () => pair.promise },
  });
  const pending = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
  pair.resolve({ relay, pairRecord: { udid: UID, pairRecordBase64: "xml" } });
  await pending;
  assert.ok(calls.some((c) => c[0] === "relay.close"));
  assert.ok(!calls.some((c) => c[0] === "store"));
  assert.equal(client.snapshot().phase, "offline");
});
test("task bodies exact", async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  await client.startTask("打开设置");
  await client.confirmTask("task", "action", true);
  const confirmCall = calls.find(c => c[0] === "fetch" && String(c[1]).endsWith("/confirm"));
  assert.equal(confirmCall[2].headers.Authorization, "Bearer APPROVAL_SECRET");
  assert.ok(!client.mcpClaudeCommand().includes("APPROVAL_SECRET"));
  assert.ok(!JSON.stringify(client.snapshot()).includes("APPROVAL_SECRET"));
  await client.stopTask("task");
  assert.deepEqual(
    calls
      .filter((c) => c[0] === "fetch" && c[2]?.method === "POST")
      .slice(1)
      .map((c) => JSON.parse(c[2].body)),
    [
      { instruction: "打开设置" },
      { actionId: "action", approved: true },
      {},
    ],
  );
  assert.ok(!JSON.stringify(client.snapshot()).includes("secret-2fa"));
  await client.disconnect();
});
test("late state read after cancellation cannot revive UI; unavailable read disables readiness", async () => {
  const { client } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  const response = deferred();
  client.fetchImpl = async () => response.promise;
  const pending = client.refresh();
  const closing = client.disconnect();
  response.resolve({
    ok: true,
    json: async () => ({ id: "session", state: "connected", ready: true }),
  });
  await pending;
  await closing;
  assert.equal(client.snapshot().phase, "offline");
  assert.equal(client.snapshot().session, null);
});
test("session read failure marks device unavailable; SDK progress exposes no raw log details", async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  calls
    .find((c) => c[0] === "pair")[1]
    .log("Claiming usbmux interface", "SECRET_RAW_SERIAL");
  assert.equal(client.snapshot().transportStatus, "正在申请 USB 接口访问");
  assert.ok(!JSON.stringify(client.snapshot()).includes("SECRET_RAW_SERIAL"));
  client.fetchImpl = async () => {
    throw new Error("server offline");
  };
  await assert.rejects(client.refresh(), /server offline/);
  assert.equal(client.snapshot().session.ready, false);
  assert.equal(client.snapshot().session.state, "unavailable");
  await client.disconnect();
});
test("failed status poll clears ready to prevent stale manual controls", async () => {
  const { client } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  await client.refresh();
  client.fetchImpl = async () => {
    throw new Error("offline");
  };
  await assert.rejects(client.refresh());
  assert.equal(client.snapshot().session.ready, false);
  assert.equal(client.snapshot().session.state, "unavailable");
  await client.disconnect();
});
test("older status response cannot overwrite a newer active task", async () => {
  const { client } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  const older = deferred(),
    newer = deferred();
  let n = 0;
  client.fetchImpl = async () => (++n === 1 ? older.promise : newer.promise);
  const p1 = client.refresh(),
    p2 = client.refresh();
  newer.resolve({
    ok: true,
    json: async () => ({
      id: "session",
      ready: true,
      state: "connected",
      task: { id: "active", state: "thinking" },
    }),
  });
  await p2;
  older.resolve({
    ok: true,
    json: async () => ({
      id: "session",
      ready: true,
      state: "connected",
      task: null,
    }),
  });
  await p1;
  assert.equal(client.snapshot().session.task?.id, "active");
  client.fetchImpl = async () => ({ ok: true, json: async () => ({}) });
  await client.disconnect();
});
test("disconnect publishes offline and closes USB before held DELETE; old cleanup cannot clear new session", async () => {
  const deletion = deferred();
  const { client, calls } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  await client.refresh();
  const originalFetch = client.fetchImpl;
  client.fetchImpl = async (url, options) =>
    options.method === "DELETE"
      ? deletion.promise
      : originalFetch(url, options);
  const closing = client.disconnect();
  assert.equal(client.snapshot().phase, "offline");
  assert.equal(client.snapshot().session, null);
  assert.ok(calls.some((c) => c[0] === "usb.close"));
  await new Promise((r) => setImmediate(r)); // USB custody settles separately from held DELETE.
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  assert.equal(client.snapshot().phase, "connected");
  deletion.resolve({ ok: true, json: async () => ({}) });
  await closing;
  assert.equal(client.snapshot().phase, "connected");
  assert.ok(client.snapshot().session);
  await client.disconnect();
});
test("cancelled late creation is deleted while a newer connection remains owned", async () => {
  const creation = deferred(),
    lateDeletion = deferred();
  let post = 0;
  const { client } = fixture({
    fetchImpl: async (url, options) => {
      if (options.method === "POST" && url.endsWith("/sessions"))
        return ++post === 1
          ? creation.promise
          : {
              ok: true,
              json: async () => ({
                id: "new",
                deviceId: UID,
                token: "NEW_SECRET",
              }),
            };
      if (options.method === "DELETE" && url.endsWith("/late"))
        return lateDeletion.promise;
      return { ok: true, json: async () => ({}) };
    },
  });
  const previous = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  creation.resolve({
    ok: true,
    json: async () => ({ id: "late", deviceId: UID, token: "OLD_SECRET" }),
  });
  await new Promise((r) => setImmediate(r));
  assert.equal(client.snapshot().session.id, "new");
  lateDeletion.resolve({ ok: true, json: async () => ({}) });
  await previous;
  assert.equal(client.snapshot().phase, "connected");
  assert.equal(client.snapshot().session.id, "new");
  await client.disconnect();
});
test("DELETE cleanup is bounded and attempted once even when fetch ignores abort", async () => {
  const deletion = deferred();
  let deletes = 0;
  const { client } = fixture({ cleanupTimeoutMs: 20 });
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  client.fetchImpl = async () => {
    deletes++;
    return deletion.promise;
  };
  const closing = client.disconnect();
  try {
    assert.equal(
      await Promise.race([
        closing.then(() => true),
        new Promise((r) => setTimeout(() => r(false), 80)),
      ]),
      true,
      "cleanup must finish within its configured bound",
    );
    assert.equal(deletes, 1);
  } finally {
    deletion.resolve({ ok: true, json: async () => ({}) });
    await closing;
  }
});
test("late creation cleanup never closes an already-released USB target again", async () => {
  const creation = deferred();
  let n = 0;
  const releases = [];
  const { client } = fixture({
    sdk: {
      closeDeviceRelayTarget: async (target) => {
        if (target) releases.push(target);
      },
    },
    fetchImpl: async (url, options) =>
      options.method === "POST" && ++n === 1
        ? creation.promise
        : {
            ok: true,
            json: async () => ({ id: "new", deviceId: UID, token: "NEW" }),
          },
  });
  const previous = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
  const released = releases[0];
  creation.resolve({
    ok: true,
    json: async () => ({ id: "old", deviceId: UID, token: "OLD" }),
  });
  await previous;
  assert.equal(releases.filter((target) => target === released).length, 1);
  await client.disconnect();
});
test("fetch uses Window-compatible receiver for default and injected browser-branded functions", async (t) => {
  const original = globalThis.fetch;
  function brandedFetch() {
    assert.equal(
      this,
      globalThis,
      "native Window.fetch receiver must be globalThis",
    );
    return Promise.resolve({
      ok: true,
      json: async () => ({ aiReady: false, model: null }),
    });
  }
  globalThis.fetch = brandedFetch;
  t.after(() => {
    globalThis.fetch = original;
  });
  assert.deepEqual(await new mod.BrowserClient().config(), {
    aiReady: false,
    model: null,
  });
  assert.deepEqual(
    await new mod.BrowserClient({ fetchImpl: brandedFetch }).config(),
    { aiReady: false, model: null },
  );
});
test("cancelled SDK pair keeps same-device custody until late pairing and final actual SDK close settle", async () => {
  const { closeDeviceRelayTarget } = await import("../web/ios/bridge.mjs");
  const oldPair = deferred();
  let pairs = 0,
    choices = 0,
    closes = 0;
  const device = {
    opened: false,
    close: async () => {
      closes++;
      device.opened = false;
    },
  };
  const targets = [];
  const { client } = fixture({
    sdk: {
      requestUSBAccess: async () => {
        choices++;
        const next = { ...target(), device };
        targets.push(next);
        return next;
      },
      pairDevice: async (options) => {
        device.opened = true;
        if (++pairs === 1) return oldPair.promise;
        return {
          relay: { close() {} },
          pairRecord: { udid: UID, pairRecordBase64: "xml" },
          target: options.target,
        };
      },
      closeDeviceRelayTarget,
    },
  });
  const previous = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
  assert.equal(client.snapshot().phase, "offline");
  assert.equal(client.snapshot().session, null);
  await assert.rejects(
    client.connect({ apiBase: "http://cloud", accessToken: "token" }),
    /等待|释放|处理中/,
  );
  assert.equal(choices, 1, "unsafe reconnect must not even open chooser");
  assert.equal(client.snapshot().cleanupPending, true);
  device.opened = true;
  oldPair.resolve({
    relay: { close() {} },
    pairRecord: { udid: UID, pairRecordBase64: "xml" },
    target: targets[0],
  });
  await previous;
  assert.equal(device.opened, false);
  assert.equal(client.snapshot().cleanupPending, false);
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  const afterNew = closes;
  await new Promise((r) => setImmediate(r));
  assert.equal(device.opened, true);
  assert.equal(
    closes,
    afterNew,
    "old cleanup cannot close new shared USBDevice",
  );
  await client.disconnect();
});
test("USB custody outlives bounded DELETE wait when SDK close is still pending", async () => {
  const usbClose = deferred();
  const { client } = fixture({
    cleanupTimeoutMs: 20,
    sdk: { closeDeviceRelayTarget: () => usbClose.promise },
  });
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  await client.disconnect();
  assert.equal(client.snapshot().phase, "offline");
  assert.equal(client.snapshot().cleanupPending, true);
  await assert.rejects(
    client.connect({ apiBase: "http://cloud", accessToken: "token" }),
    /等待|释放|处理中/,
  );
  usbClose.resolve();
  await new Promise((r) => setImmediate(r));
  assert.equal(client.snapshot().cleanupPending, false);
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  await client.disconnect();
});
function usbEventsFixture() {
  const listeners = new Set();
  return {
    listeners,
    addEventListener: (type, handler) => {
      if (type === "disconnect") listeners.add(handler);
    },
    removeEventListener: (type, handler) => listeners.delete(handler),
    disconnect: (device) => {
      for (const handler of [...listeners]) handler({ device });
    },
  };
}
test("USB listeners belong to selected attempts, ignore unrelated and stale events, and remove on cancel", async () => {
  const usbEvents = usbEventsFixture();
  const { client } = fixture({ usbEvents });
  assert.equal(
    usbEvents.listeners.size,
    0,
    "constructing a client must not install listeners",
  );
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  assert.equal(usbEvents.listeners.size, 1);
  usbEvents.disconnect({ serialNumber: "00008140001234567890EEEE" });
  assert.equal(client.snapshot().phase, "connected");
  const stale = [...usbEvents.listeners][0];
  await client.disconnect();
  assert.equal(usbEvents.listeners.size, 0);
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  stale({ device: { serialNumber: UID } });
  assert.equal(
    client.snapshot().phase,
    "connected",
    "stale callback cannot close a newer attempt",
  );
  usbEvents.disconnect({ serialNumber: "00008140001234567890abcd\0\0" });
  assert.equal(client.snapshot().phase, "offline");
  assert.equal(client.snapshot().session, null);
  assert.equal(usbEvents.listeners.size, 0);
  await new Promise((r) => setImmediate(r));
  await client.disconnect();
});
test("USB listener is removed after pairing failure and during pending cancellation", async () => {
  const events = usbEventsFixture();
  const failing = fixture({
    usbEvents: events,
    sdk: {
      pairDevice: async () => {
        throw new Error("fixture pair error");
      },
    },
  }).client;
  await assert.rejects(
    failing.connect({ apiBase: "http://cloud", accessToken: "token" }),
  );
  assert.equal(events.listeners.size, 0);
  const pair = deferred();
  const client = fixture({
    usbEvents: events,
    sdk: { pairDevice: () => pair.promise },
  }).client;
  const pending = client.connect({
    apiBase: "http://cloud",
    accessToken: "token",
  });
  await new Promise((r) => setImmediate(r));
  assert.equal(events.listeners.size, 1);
  await client.disconnect();
  assert.equal(events.listeners.size, 0);
  pair.resolve({
    relay: { close() {} },
    pairRecord: { udid: UID, pairRecordBase64: "xml" },
  });
  await pending;
  assert.equal(events.listeners.size, 0);
});

test('task attachments are uploaded and sent by ID while text-only calls stay compatible', async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: 'http://cloud', accessToken: 'token' });
  await client.uploadAttachment('photo.png', 'image/png', 'eA==');
  let last = calls.filter(c => c[0] === 'fetch').at(-1);
  assert.match(last[1], /\/attachments$/);
  assert.deepEqual(JSON.parse(last[2].body), { name: 'photo.png', mimeType: 'image/png', dataBase64: 'eA==' });
  await client.startTask('use this picture', undefined, ['image-id']);
  last = calls.filter(c => c[0] === 'fetch').at(-1);
  assert.deepEqual(JSON.parse(last[2].body), { instruction: 'use this picture', attachments: ['image-id'] });
  await client.deleteAttachment('image-id');
  last = calls.filter(c => c[0] === 'fetch').at(-1);
  assert.match(last[1], /\/attachments\/image-id$/); assert.equal(last[2].method, 'DELETE');
  await client.disconnect();
});

test("USB diagnostics log both arguments and summarize every failed claim candidate", async t => {
  const logs = [];
  t.mock.method(console, 'info', (...args) => logs.push(args));
  const details = ['configuration 1, interface 0: NetworkError: busy', 'configuration 5, interface 1: SecurityError: access denied'];
  const { client } = fixture({ sdk: { requestUSBAccess: async ({ log }) => {
    log('Claiming usbmux interface', 'configuration 1, interface 0');
    for (const detail of details) log('USB interface claim failed', detail);
    throw new Error('Could not get exclusive USB access to the iPhone');
  } } });
  await assert.rejects(client.connect({ apiBase: 'http://cloud', accessToken: 'token' }), /USB 接口候选失败原因/);
  assert.deepEqual(logs.at(-1), ['[usb]', 'USB interface claim failed', details[1]]);
  for (const detail of details) assert.ok(client.snapshot().error.includes(detail));
  assert.equal(client.snapshot().transportStatus, '此接口暂不可用，SDK 正在尝试其他接口');
});

test("a successful claim clears earlier diagnostics from unrelated connection errors", async t => {
  t.mock.method(console, 'info', () => {});
  const { client } = fixture({ sdk: { requestUSBAccess: async ({ log }) => {
    log('USB interface claim failed', 'configuration 1, interface 0: busy');
    log('Claimed usbmux interface', 'configuration 5, interface 1');
    throw new Error('later failure');
  } } });
  await assert.rejects(client.connect({ apiBase: 'http://cloud', accessToken: 'token' }), /later failure/);
  assert.ok(!client.snapshot().error.includes('configuration 1'));
});

test("iOS developer disk image files download through the gateway in 640 KiB ranges, 3 at a time, and reassemble", async () => {
  const { ddiFile } = await import("../web/ios/bridge.mjs");
  const file = Uint8Array.from({ length: 640 * 1024 * 4 + 1234 }, (_, i) => (i * 7) % 251);
  const calls = []; let inFlight = 0, most = 0;
  const relay = {
    async service(call) {
      calls.push(call); inFlight++; most = Math.max(most, inFlight);
      await new Promise((r) => setTimeout(r, 5));
      inFlight--;
      const [, a, b] = call.headers.range.match(/bytes=(\d+)-(\d+)/).map(Number);
      const body = file.subarray(a, Math.min(b + 1, file.length));
      return { status: 206, headers: { "content-range": `bytes ${a}-${a + body.length - 1}/${file.length}` }, bodyBase64: Buffer.from(body).toString("base64") };
    },
  };
  const got = await ddiFile(relay, "Image.dmg");
  assert.deepEqual(Buffer.from(got), Buffer.from(file));
  assert.equal(calls.length, 5);
  assert.ok(most <= 3, `at most 3 parts at once, saw ${most}`);
  assert.ok(calls.every((c) => c.service === "fetch" && c.url.endsWith("/Xcode_iOS_DDI_Cryptex/Image.dmg")));
  const small = { async service() { return { status: 200, headers: {}, bodyBase64: Buffer.from("tiny").toString("base64") }; } };
  assert.equal(Buffer.from(await ddiFile(small, "Image.dmg.root_hash")).toString(), "tiny");
  const missing = { async service() { return { status: 404, headers: {}, bodyBase64: "" }; } };
  await assert.rejects(ddiFile(missing, "nope"), /HTTP 404/);
});

test("iOS 17–18 developer disk image files come from the personalized directory, other directories are refused", async () => {
  const { ddiFile, DDI_PERSONALIZED, DDI_CRYPTEX } = await import("../web/ios/bridge.mjs");
  const urls = [];
  const relay = { async service(call) { urls.push(call.url); return { status: 200, headers: {}, bodyBase64: Buffer.from("x").toString("base64") }; } };
  await ddiFile(relay, "Image.dmg.trustcache", () => {}, DDI_PERSONALIZED);
  await ddiFile(relay, "Image.dmg.trustcache", () => {}, DDI_CRYPTEX);
  assert.deepEqual(urls, [
    "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages/Xcode_iOS_DDI_Personalized/Image.dmg.trustcache",
    "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages/Xcode_iOS_DDI_Cryptex/Image.dmg.trustcache",
  ]);
  await assert.rejects(ddiFile(relay, "Image.dmg", () => {}, "../../other"), /unknown developer disk image directory/);
  assert.equal(urls.length, 2);
});

test("iOS 17–26: WebDriverAgent is signed by the gateway, installed when missing or older, adopted or launched", async () => {
  const { prepareWda } = await import("../web/ios/bridge.mjs");
  const ipa = new Uint8Array([1, 2, 3, 4]);
  const digest = [...new Uint8Array(await crypto.subtle.digest("SHA-256", ipa))].map((b) => b.toString(16).padStart(2, "0")).join("");
  const expiresAt = "2026-12-11T00:00:00Z";
  const run = async ({ app, running = [], launch = async () => 42, sign } = {}) => {
    const calls = [];
    const relay = {
      async service(call) {
        calls.push(["service", call.service, call.force ?? false]);
        if (sign) return sign(call);
        return { bundleId: "com.facebook.WebDriverAgentRunner.xctrunner.TEAM123", expiresAt, size: 4, sha256: digest, url: "/api/sessions/s/wda.ipa" };
      },
    };
    const setup = {
      ensureDdi: async () => { calls.push(["ddi"]); return null; },
      appInstalled: async (bundle, opts) => { calls.push(["installed?", bundle, opts.teamId]); return app; },
      installIpa: async (bytes, progress) => { calls.push(["install", [...bytes].join()]); progress(1); },
      processes: async () => running,
      launchInBackground: async (bundle, env) => { calls.push(["launch", bundle, env.USE_IP]); return launch(); },
    };
    const previous = globalThis.fetch;
    globalThis.fetch = async (url, init) => { calls.push(["fetch", String(url), init.headers.Authorization]); return new Response(ipa); };
    try {
      const steps = [];
      const bundle = await prepareWda({ setup, relay, registryApiUrl: "https://gw.test/", token: "tok", progress: (s) => steps.push(s), log: () => {} });
      return { bundle, calls, steps };
    } finally { globalThis.fetch = previous; }
  };
  const fresh = await run({ app: { installed: false } });
  assert.equal(fresh.bundle, "com.facebook.WebDriverAgentRunner.xctrunner.TEAM123");
  assert.deepEqual(fresh.calls.map((c) => c[0]), ["ddi", "service", "installed?", "fetch", "install", "launch"]);
  assert.equal(fresh.calls[2][2], "TEAM123");
  assert.deepEqual(fresh.calls[3], ["fetch", "https://gw.test/api/sessions/s/wda.ipa", "Bearer tok"]);
  assert.equal(fresh.calls.at(-1)[2], "127.0.0.1");

  const current = { installed: true, profile: { expiresMs: Date.parse(expiresAt) } };
  const adopted = await run({ app: current, running: [{ pid: 7 }] });
  assert.deepEqual(adopted.calls.map((c) => c[0]), ["ddi", "service", "installed?"]);
  const launched = await run({ app: current });
  assert.deepEqual(launched.calls.map((c) => c[0]), ["ddi", "service", "installed?", "launch"]);
  const older = await run({ app: { installed: true, profile: { expiresMs: Date.parse(expiresAt) - 86_400_000 } } });
  assert.ok(older.calls.some((c) => c[0] === "install"));

  let launches = 0;
  const revoked = await run({ app: current, launch: async () => { if (launches++ === 0) throw new Error("refused"); return 9; } });
  assert.deepEqual(revoked.calls.filter((c) => c[0] === "service").map((c) => c[2]), [false, true], "re-signed with force after a refused launch");
  assert.ok(revoked.calls.some((c) => c[0] === "install"));

  await assert.rejects(
    run({ app: { installed: false }, sign: () => { throw new Error("apple_signin_required: sign in first"); } }),
    /登录 Apple ID/,
  );
  await assert.rejects(run({ app: { installed: false }, launch: async () => { throw new Error("refused"); } }), /信任/);
});
test("a failed HarmonyOS pairing uploads its connection log before the session is deleted", async () => {
  const calls = [];
  const harmonySdk = {
    requestUSBAccess: ({ log }) => {
      log("Selecting USB device");
      return Promise.resolve({
        hello: { platform: "harmony", serialNumber: "harmony:4GHGL25C14000071", vendorId: 0x12d1, productId: 0x1101 },
        device: {},
      });
    },
    getPairRecord: async () => undefined,
    putPairRecord: async () => {},
    pairDevice: async ({ log }) => {
      log("Claiming usbmux interface");
      log("HDC handshake reply", "auth_type=4 buf=\"DAEMON_UNAUTH\"");
      await new Promise((r) => setTimeout(r, 0));
      throw new Error("Failed to execute 'transferOut' on 'USBDevice': A transfer error has occurred.");
    },
    closeDeviceRelayTarget: async () => calls.push(["usb.close"]),
  };
  const fetchImpl = async (url, options = {}) => {
    calls.push(["fetch", url, options]);
    return {
      ok: true,
      status: 200,
      json: async () =>
        url.endsWith("/api/sessions") ? { id: "session", deviceId: "harmony:4GHGL25C14000071", token: "SESSION_SECRET" } : {},
    };
  };
  const client = new mod.BrowserClient({ sdk: {}, harmonySdk, fetchImpl, uuid: () => "r", cleanupTimeoutMs: 5000 });
  await assert.rejects(client.connect({ apiBase: "http://cloud", accessToken: "token", platform: "harmony" }), /transferOut/);
  await new Promise((r) => setTimeout(r, 10));
  const fetches = calls.filter((c) => c[0] === "fetch");
  const uploads = fetches.filter((c) => c[1] === "http://cloud/api/sessions/session/client-log");
  assert.ok(uploads.length >= 1, JSON.stringify(fetches.map((c) => c[1])));
  for (const u of uploads) {
    assert.equal(u[2].method, "POST");
    assert.equal(u[2].headers.Authorization, "Bearer SESSION_SECRET");
  }
  const lines = uploads.flatMap((u) => JSON.parse(u[2].body).lines.map((l) => l.text));
  for (const want of ["Selecting USB device", "Claiming usbmux interface", "HDC handshake reply auth_type=4", "pairDevice failed: Failed to execute 'transferOut'"]) {
    assert.ok(lines.some((l) => l.includes(want)), `${want} missing from ${JSON.stringify(lines)}`);
  }
  assert.equal(new Set(lines).size, lines.length, "no line is sent twice");
  const failedAt = fetches.findIndex((c) => c[1].endsWith("/client-log") && c[2].body.includes("pairDevice failed"));
  const deletedAt = fetches.findIndex((c) => c[2].method === "DELETE");
  assert.ok(failedAt >= 0 && deletedAt > failedAt, "the failure reaches the gateway before the session is deleted");
});

test("creating a session keeps the browser pairing credentials local", async () => {
  const { client, calls } = fixture();
  await client.connect({ apiBase: "http://cloud", accessToken: "token" });
  const create = calls.find(c => c[0] === "fetch" && c[2].method === "POST");
  assert.deepEqual(Object.keys(JSON.parse(create[2].body)), ["device"]);
  assert.ok(!create[2].body.includes("pairRecord"));
  await client.disconnect();
});

test('U1 preserves explicit HTTP delivery facts while redacting the error message', async t => {
  for (const delivery of ['not_sent', 'unknown', 'sent']) {
    const {client} = fixture({fetchImpl: async (url) => {
      if (url.endsWith('/command')) return {ok:false,status:409,json:async()=>({error:'not accepted',executionError:{delivery,code:'CANCELLED',stage:'preflight'}})};
      return {ok:true,status:200,json:async()=>({id:'session',deviceId:UID,token:'SESSION_SECRET'})};
    }});
    t.after(() => client.disconnect());
    await client.connect({apiBase:'http://cloud',accessToken:'token'});
    await assert.rejects(client.command('phone_tap',{x:1,y:2}), error => error.status === 409 && error.delivery === delivery);
  }
});

test('P2 disconnect clears prior principal recovery timings',async()=>{
  const {client}=fixture();
  await client.connect({accessToken:'controller'});
  assert.ok(client.snapshot().recoveryTimings);
  await client.disconnect();
  assert.equal(client.snapshot().recoveryTimings,null);
});

function embeddedPage(t, pathname = "/console/") {
  const descriptors = Object.fromEntries(["location", "__PHONE_USE_CONSOLE__"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  Object.defineProperty(globalThis, "location", { configurable: true, value: { origin: "https://viewer", pathname } });
  Object.defineProperty(globalThis, "__PHONE_USE_CONSOLE__", { configurable: true, value: true });
  t.after(() => {
    for (const [key, descriptor] of Object.entries(descriptors)) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  });
}

test("screenImage pins a lean preview with If-Match and rejects changed or unbound bytes", async t => {
  embeddedPage(t, '/console/session/local-id');
  const tag = '"frame-5-fresh"';
  let replyTag = tag, status = 200;
  const client = new mod.BrowserClient({ fetchImpl: async (url, options) => {
    if (url.endsWith('/preview?image=0')) return Response.json({ deviceId: UID, frameETag: tag, frameRevision: 5 });
    if (url.endsWith('/screen.jpg')) {
      assert.equal(options.headers['If-Match'], tag);
      const headers = { 'Content-Type': 'image/jpeg' };
      if (replyTag) headers.ETag = replyTag;
      return new Response(new Uint8Array([255, 216, 255]), { status, headers });
    }
    return Response.json({ id: 'local-id', deviceId: UID, localAttached: true, ready: true, platform: 'ios' });
  }});
  await client.openSession('local-id');
  const meta = await client.screen(true);
  assert.equal(meta.frameETag, tag);
  const objectUrl = await client.screenImage(meta.frameETag);
  assert.match(objectUrl, /^blob:/);
  URL.revokeObjectURL(objectUrl);
  status = 412;
  await assert.rejects(client.screenImage(tag), e => e.status === 412 && !e.unsupported);
  status = 200;
  replyTag = '"frame-6-fresh"';
  await assert.rejects(client.screenImage(tag), e => e.status === 412 && !e.unsupported);
  replyTag = null; // An older gateway ignored If-Match: use atomic JSON instead.
  await assert.rejects(client.screenImage(tag), e => e.status === 412 && e.unsupported);
  await client.disconnect();
});

test("embedded local session uses cookies for every operation and disconnect never deletes its relay", async t => {
  embeddedPage(t, "/console/session/local-id");
  const calls = [];
  const session = { id: "local-id", deviceId: UID, platform: "ios", localAttached: true, ready: true, state: "connected", canOperate: true };
  const client = new mod.BrowserClient({ uuid: () => "command-id", fetchImpl: async (url, options) => {
    calls.push([url, options]);
    if (url.endsWith("/screen.jpg")) return new Response(new Uint8Array([255, 216, 255]), { headers: { "Content-Type": "image/jpeg" } });
    return { ok: true, status: 200, json: async () => session };
  }});
  await client.openSession("local-id");
  assert.equal(client.snapshot().session.localAttached, true);
  await client.config();
  await client.refresh();
  await client.screen(true);
  const objectUrl = await client.screenImage(); URL.revokeObjectURL(objectUrl);
  await client.command("phone_tap", { x: 1, y: 2 });
  await client.startTask("look at screen");
  const messageContext = {sessionId: session.id, taskEpoch: "epoch", taskId: "job", revision: 2, intent: "steer"};
  client.update({session:{...session, messageContext}});
  await client.sendMessage("continue");
  assert.deepEqual(JSON.parse(calls.at(-1)[1].body).messageContext, messageContext);
  await client.uploadAttachment("image.png", "image/png", "aGVsbG8=");
  await client.deleteAttachment("image-id");
  await client.stopTask("task-id");
  await client.steerTask("task-id", "new instruction");
  await client.confirmTask("task-id", "action-id", true);
  await client.resumeTakeover("takeover-id", true, "");
  assert.equal(client.mcpEndpoint(), `https://viewer/console/api/sessions/local-id/mcp`);
  assert.equal(client.mcpClaudeCommand(), undefined);
  await client.disconnect();
  assert.ok(calls.length >= 14);
  for (const [url, options] of calls) {
    assert.ok(url.startsWith("/console/api/"), url);
    assert.equal(options.headers.Authorization, undefined, url);
  }
  assert.ok(!calls.some(([url, options]) => url === "/console/api/sessions/local-id" && options.method === "DELETE"));
});

test("embedded WebUSB registration uses cookie auth but keeps its returned capability", async t => {
  embeddedPage(t, "/console/connect");
  const { client, calls } = fixture();
  await client.connect({ platform: "ios" });
  const registration = calls.find(c => c[0] === "fetch" && c[1] === "/console/api/sessions");
  assert.ok(registration);
  assert.equal(registration[2].headers.Authorization, undefined);
  const pairing = calls.find(c => c[0] === "pair");
  assert.equal(pairing[1].registryApiUrl, "https://viewer/console");
  assert.equal(pairing[1].token, "SESSION_SECRET");
  await client.command("phone_tap", { x: 1, y: 2 });
  assert.equal(calls.filter(c => c[0] === "fetch").at(-1)[2].headers.Authorization, "Bearer APPROVAL_SECRET");
  await client.disconnect();
  assert.ok(calls.some(c => c[0] === "fetch" && c[1] === "/console/api/sessions/session" && c[2].method === "DELETE"));
});

test("opening a session without a capability refuses non-local metadata", async t => {
  embeddedPage(t);
  const client = new mod.BrowserClient({ fetchImpl: async () => ({ ok: true, json: async () => ({ id: "remote-id", localAttached: false }) }) });
  await assert.rejects(client.openSession("remote-id"), /专属访问令牌/);
});

test("the static /iphone deployment keeps origin-root APIs", async t => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "location");
  Object.defineProperty(globalThis, "location", { configurable: true, value: { origin: "https://viewer", pathname: "/iphone/" } });
  t.after(() => { if (descriptor) Object.defineProperty(globalThis, "location", descriptor); else delete globalThis.location; });
  const urls = [];
  const client = new mod.BrowserClient({ fetchImpl: async url => { urls.push(url); return { ok: true, json: async () => ({}) }; } });
  await client.config();
  assert.deepEqual(urls, ["/api/config"]);
});

test('F3c-2 embedded attachment follows fleet replacement, fences commands and never deletes local sessions', async t => {
  embeddedPage(t, '/console/session/local-old');
  const calls = [];
  let current = {id:'local-old',deviceId:UID,localAttached:true,platform:'ios',ready:true,state:'connected',canOperate:true};
  const client = new mod.BrowserClient({uuid:()=> 'request-id',fetchImpl:async (url,options) => {
    calls.push({url,options});
    if (url === '/console/api/fleet') return new Response(JSON.stringify({devices:[current]}));
    return new Response(JSON.stringify(current));
  }});
  t.after(()=>client.disconnect());
  await client.openSession('local-old');
  current={...current,id:'local-new',deviceId:'android:SECOND',platform:'android'};
  await client.refresh();
  assert.equal(client.snapshot().session.id,'local-new');
  assert.equal(client.snapshot().session.deviceId,'android:SECOND');
  await client.command('phone_press_button',{button:'home'});
  const command=calls.find(c=>c.url.endsWith('/command'));
  assert.equal(command.url,'/console/api/sessions/local-new/command');
  assert.equal(JSON.parse(command.options.body).deviceId,'android:SECOND');
  const fleet=calls.find(c=>c.url==='/console/api/fleet');
  assert.equal(fleet.options.credentials,'same-origin');
  assert.equal(fleet.options.redirect,'error');
  assert.equal(fleet.options.headers['X-Ictl-Device'],UID);
  assert.ok(calls.every(c=>!c.options.headers?.Authorization));
  await client.disconnect();
  assert.ok(!calls.some(c=>c.options.method==='DELETE'));
});

test('F3c-2 a local attachment survives the detach/register gap and stale fleet responses cannot replace a newer session', async t => {
  embeddedPage(t);
  let fleet = [];
  let hold;
  const old={id:'local-old',deviceId:UID,localAttached:true,platform:'ios',ready:true,state:'connected'};
  const next={...old,id:'local-new',deviceId:'harmony:SECOND',platform:'harmony'};
  const client = new mod.BrowserClient({fetchImpl:async(url)=> {
    if(url==='/console/api/fleet') {
      if(hold) return hold.promise;
      return new Response(JSON.stringify({devices:fleet}));
    }
    if(url.endsWith('/local-old')) return fleet.length ? new Response('{}',{status:404}) : new Response(JSON.stringify({...old,ready:false,state:'disconnected'}));
    return new Response(JSON.stringify(next));
  }});
  t.after(()=>client.disconnect());
  await client.openSession('local-old');
  await client.refresh();
  assert.equal(client.snapshot().session.id,'local-old','no registration yet, keep polling the local attachment');
  hold=deferred();
  const stale=client.refresh();
  await new Promise(resolve=>setImmediate(resolve));
  const pending=hold;hold=null;fleet=[next];
  await client.refresh();
  assert.equal(client.snapshot().session.id,'local-new');
  pending.resolve(new Response(JSON.stringify({devices:[{...next,id:'stale-local'}]})));
  await stale;
  assert.equal(client.snapshot().session.id,'local-new');
});

for (const messages of [undefined, [], [{ text: 'one' }, { text: 'two' }]]) {
test(`followup stop updates next send intent (messages: ${messages?.length ?? 'omitted'})`,async t=>{
  let sent;
  const {client}=fixture({fetchImpl:async (url,options={})=>{
    let value={id:'session',deviceId:UID,token:'fixture',relayUrl:'ws://cloud/ios/device/ws',state:'connected',ready:true};
    if(url.endsWith('/stop'))value={id:'task',state:'stopped',userMessages:messages};
    if(url.endsWith('/messages'))sent=JSON.parse(options.body);
    return {ok:true,status:200,json:async()=>value};
  }});
  t.after(()=>client.disconnect());
  await client.connect({apiBase:'http://cloud',accessToken:'token'});
  client.update({session:{...client.snapshot().session,id:'session',task:{id:'task',state:'thinking'},messageContext:{sessionId:'session',taskEpoch:'epoch',taskId:'task',revision:1,intent:'steer'}}});
  await client.stopTask('task');
  assert.equal(client.snapshot().session.task.state,'stopped');
  await client.sendMessage('new goal');
  assert.equal(sent.messageContext.intent,'start');
  assert.deepEqual(sent.messageContext, {sessionId:'session', taskEpoch:'epoch', taskId:'task', revision:messages?.length ?? 1, intent:'start'});
});
}
