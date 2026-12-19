import { readFileSync } from 'node:fs';
import test from "node:test";
import assert from "node:assert/strict";
import wasm from "../web/wasm.mjs";

const { HarmonyDevice } = wasm;
const enc = new TextEncoder();
const dec = new TextDecoder();

// ---- minimal HDC wire helpers for a fake hdcd (see platforms/harmony/src/proto.rs) ----
function varint(out, v) {
  v = BigInt(v);
  do { let b = Number(v & 0x7fn); v >>= 7n; if (v) b |= 0x80; out.push(b); } while (v);
}
function protoEncode(fields) {
  const out = [];
  for (const [num, value] of fields) {
    if (typeof value === "number") { if (value) { varint(out, num << 3); varint(out, value); } }
    else { const b = enc.encode(value); if (b.length) { varint(out, (num << 3) | 2); varint(out, b.length); out.push(...b); } }
  }
  return Uint8Array.from(out);
}
function protoDecode(bytes) {
  const fields = {}; let i = 0;
  const rv = () => { let v = 0n, s = 0n; for (;;) { const b = bytes[i++]; v |= BigInt(b & 0x7f) << s; s += 7n; if (!(b & 0x80)) return Number(v); } };
  while (i < bytes.length) {
    const tag = rv(); const num = tag >> 3, wire = tag & 7;
    if (wire === 0) fields[num] = rv();
    else if (wire === 2) { const len = rv(); fields[num] = dec.decode(bytes.subarray(i, i + len)); i += len; }
    else throw new Error("wire " + wire);
  }
  return fields;
}
function frame(sessionId, channel, command, payload) {
  const protect = protoEncode([[1, channel], [2, command], [4, 9]]);
  const body = new Uint8Array(11 + protect.length + payload.length);
  const dv = new DataView(body.buffer);
  body.set([0x48, 0x57, 0, 0, 1]); dv.setUint16(5, protect.length); dv.setUint32(7, payload.length);
  body.set(protect, 11); body.set(payload, 11 + protect.length);
  const usb = new Uint8Array(11 + body.length); const uv = new DataView(usb.buffer);
  usb.set([0x55, 0x42, 1]); uv.setUint32(3, sessionId); uv.setUint32(7, body.length); usb.set(body, 11);
  return usb;
}
const tlv = (pairs) => pairs.map(([k, v]) => k.padEnd(16) + String(v.length).padEnd(16) + v).join("");

/** A fake WebUSB USBDevice exposing the HDC interface, backed by a simulated HarmonyOS NEXT hdcd that requires
 * RSA-PSS-SHA512 authentication (verified with WebCrypto against the host's SPKI public key). */
function fakeDevice({ layout, onRead = null, onProbe = null, refuse = 0, haltSurvivesReopen = false, startBroken = false, clearHaltWorks = true, startOpened = false, clearHaltResets = false, answer = "allow", resetOnAsk = false, screen = null, streams = true, onInput = null, foreground = () => "com.huawei.hmos.settings", lockStatus = () => '' }) {
  const inbox = []; const waiters = []; const commands = [];
  let stream = new Uint8Array(0); let publicKey = null; let sessionId = 0; let opened = startOpened; let claimed = null;
  // like a real phone after "unauthorized": its USB function resets, so the open pipe fails until reopened
  // (on Windows a halted endpoint even stays halted across close/open, until clearHalt)
  let broken = startBroken; let unauthorized = 0; let cleared = 0; let asking = false;
  const liveChannels = new Set(); const closedChannels = [];
  const challenge = "harmony-challenge-token-01234567";
  // like the real phone: when the pipe breaks, the pending transferIn fails too
  const breakPipe = () => { broken = true; for (const w of waiters.splice(0)) w.reject(new DOMException("Failed to execute 'transferIn' on 'USBDevice': A transfer error has occurred.", "NetworkError")); };
  const push = (bytes) => { const w = waiters.shift(); if (w) w.resolve(bytes); else inbox.push(bytes); };
  const reply = (hs, auth, buf) => push(frame(sessionId, 0, 1, protoEncode([[1, "OHOS HDC"], [2, auth], [3, hs[3]], [4, hs[4] || ""], [5, buf], [6, "Ver: 3.0.0e"]])));
  async function onMessage(channel, command, payload) {
    if (command === 1) {
      // like hdcd, blocked on its "Allow USB debugging?" dialog: other handshakes go unanswered
      if (asking) return;
      const hs = protoDecode(payload); sessionId = hs[3];
      const auth = hs[2] || 0;
      if (auth === 0) reply(hs, 3, tlv([["authtype", "1"]]));
      else if (auth === 3) {
        const pem = hs[5].split("\x0C")[1];
        const der = Buffer.from(pem.replace(/-----[^-]+-----|\s/g, ""), "base64");
        publicKey = await crypto.subtle.importKey("spki", der, { name: "RSA-PSS", hash: "SHA-512" }, false, ["verify"]);
        if (refuse > 0) {
          refuse--; unauthorized++;
          reply(hs, 4, tlv([["emgmsg", "[E000002]:The device unauthorized."], ["daemonauthstatus", "DAEMON_UNAUTH"]]));
          if (resetOnAsk) setTimeout(breakPipe, 10); // its USB resets while it asks (the user then allows for ever)
          else if (answer !== "never") {
            // the user taps: hdcd goes on with this very session
            asking = true;
            setTimeout(() => {
              asking = false;
              if (answer === "allow") reply(hs, 2, challenge);
              else reply(hs, 4, tlv([["emgmsg", "[E000003]:The device unauthorized. The user denied the access."], ["daemonauthstatus", "DAEMON_UNAUTH"]]));
            }, 100);
          } else asking = true;
        } else reply(hs, 2, challenge);
      } else if (auth === 2) {
        const ok = await crypto.subtle.verify({ name: "RSA-PSS", saltLength: 64 }, publicKey, Buffer.from(hs[5], "base64"), enc.encode(challenge));
        reply(hs, ok ? 4 : 5, ok ? tlv([["devname", "Mate70Pro"], ["daemonauthstatus", "SUCCESS"]]) : "bad signature");
      }
    } else if (command === 2) {
      // the page closed a channel: a capture loop on it stops
      if (liveChannels.delete(channel)) closedChannels.push(channel);
    } else if (command === 1001) {
      const cmd = dec.decode(payload).replace(/\0$/, ""); commands.push(cmd);
      let out = "ok\n";
      // the live capture loop: framed JPEGs on this channel until the page closes it
      if (cmd.includes("ICTLFRAME") && streams) {
        liveChannels.add(channel);
        const pump = () => {
          if (!liveChannels.has(channel)) return;
          const bytes = screen ? Uint8Array.from([...enc.encode(`ICTLFRAME ${screen.length}\n`), ...screen]) : enc.encode("ICTLFAIL\n");
          push(frame(sessionId, channel, 10, bytes));
          setTimeout(pump, 30);
        };
        pump();
        return;
      }
      if (onRead && (cmd.includes('snapshot_display') || cmd.includes('dumpLayout'))) {
        const image = cmd.includes('snapshot_display');
        const bytes = image ? screen : enc.encode(JSON.stringify(layout));
        onRead(image ? 'image' : 'tree', () => {
          push(frame(sessionId,channel,10,bytes));
          push(frame(sessionId,channel,2,Uint8Array.of(0)));
        });
        return;
      }
      if (cmd.includes("snapshot_display") && screen) {
        push(frame(sessionId, channel, 10, screen));
        push(frame(sessionId, channel, 2, Uint8Array.of(0)));
        return;
      }
      if (cmd.startsWith("uitest uiInput") && onInput) {
        const complete = () => {
          push(frame(sessionId, channel, 10, enc.encode("ok\n")));
          push(frame(sessionId, channel, 2, Uint8Array.of(0)));
        };
        const result = await onInput(cmd, complete);
        if (result === null) return;
        out = result ?? out;
      }
      if (cmd.includes("dumpLayout")) out = JSON.stringify(layout);
      else if (cmd === "aa dump -l") out = `Mission ID #1\n  app name [${foreground()}]\n  state #FOREGROUND\n`;
      else if (cmd.startsWith('hidumper -s 3704')) out = lockStatus();
      else if (cmd.includes("snapshot_display")) out = "fail";
      if (onProbe && (cmd === 'aa dump -l' || cmd.startsWith('hidumper -s 3704'))) {
        onProbe(cmd === 'aa dump -l' ? 'app' : 'lock', () => {
          push(frame(sessionId, channel, 10, enc.encode(out)));
          push(frame(sessionId, channel, 2, Uint8Array.of(0)));
        });
        return;
      }
      push(frame(sessionId, channel, 10, enc.encode(out)));
      push(frame(sessionId, channel, 2, Uint8Array.of(0)));
    }
  }
  async function parse() {
    for (;;) {
      if (stream.length < 11) return;
      const dv = new DataView(stream.buffer, stream.byteOffset);
      const option = stream[2], size = dv.getUint32(7);
      if (option & 2 || size === 0) { stream = stream.subarray(11); continue; }
      if (stream.length < 11 + size) return;
      const body = stream.subarray(11, 11 + size); stream = stream.subarray(11 + size);
      const bv = new DataView(body.buffer, body.byteOffset);
      const headSize = bv.getUint16(5), dataSize = bv.getUint32(7);
      const protect = protoDecode(body.subarray(11, 11 + headSize));
      await onMessage(protect[1] || 0, protect[2] || 0, body.subarray(11 + headSize, 11 + headSize + dataSize));
    }
  }
  const device = {
    vendorId: 0x12d1, productId: 0x5000, serialNumber: "MATE70PRO", productName: "Mate 70 Pro",
    get opened() { return opened; },
    configuration: null,
    configurations: [{ configurationValue: 1, interfaces: [{ interfaceNumber: 2, alternates: [{ alternateSetting: 0,
      interfaceClass: 0xff, interfaceSubclass: 0x50, interfaceProtocol: 0x01,
      endpoints: [{ endpointNumber: 1, direction: "in", type: "bulk", packetSize: 512 }, { endpointNumber: 2, direction: "out", type: "bulk", packetSize: 512 }] }] }] }],
    async open() { opened = true; if (!haltSurvivesReopen) broken = false; stream = new Uint8Array(0); },
    // a real phone's hdcd resets its USB function when a healthy pipe gets CLEAR_FEATURE(HALT)
    async clearHalt(direction) { if (direction === "out") { cleared++; if (clearHaltResets && !broken) breakPipe(); else if (clearHaltWorks) broken = false; } },
    async close() { opened = false; liveChannels.clear(); for (const w of waiters.splice(0)) w.reject(new DOMException("closed", "NetworkError")); },
    async selectConfiguration(v) { this.configuration = this.configurations.find((c) => c.configurationValue === v); },
    async claimInterface(n) { claimed = n; },
    async releaseInterface() { claimed = null; },
    async transferOut(ep, data) {
      assert.equal(ep, 2);
      if (broken) { breakPipe(); throw new DOMException("Failed to execute 'transferOut' on 'USBDevice': A transfer error has occurred.", "NetworkError"); }
      const bytes = new Uint8Array(data);
      const next = new Uint8Array(stream.length + bytes.length); next.set(stream); next.set(bytes, stream.length); stream = next;
      await parse(); return { status: "ok", bytesWritten: bytes.length };
    },
    transferIn(ep) {
      assert.equal(ep, 1);
      const ready = inbox.shift();
      const data = (bytes) => ({ status: "ok", data: new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength) });
      if (ready) return Promise.resolve(data(ready));
      return new Promise((resolve, reject) => waiters.push({ resolve: (b) => resolve(data(b)), reject }));
    },
  };
  return { device, commands, claimed: () => claimed, unauthorized: () => unauthorized, cleared: () => cleared,
    setScreen: (bytes) => { screen = bytes; }, liveLoops: () => liveChannels.size, stoppedLoops: () => closedChannels.length };
}

const layout = {
  attributes: { type: "root", bounds: "[0,0][1260,2720]" },
  children: [{ attributes: { type: "Button", text: "搜索", bounds: "[100,200][300,260]" } }],
};

test("HarmonyDevice authenticates over WebUSB and answers gateway requests in the page", { timeout: 60000 }, async () => {
  const { device, commands, claimed } = fakeDevice({ layout });
  const logs = []; let closed = 0;
  const harmony = await HarmonyDevice.open(device, { deviceId: "harmony:MATE70PRO", log: (m) => logs.push(m), onClose: () => closed++ });
  assert.equal(harmony.deviceName, "Mate70Pro");
  assert.equal(claimed(), 2);
  assert.ok(logs.includes("Android authorization"), logs.join("|"));
  const signal = new AbortController().signal;

  const status = await harmony.execute({ op: "status" }, signal);
  assert.equal(status.kind, "text"); assert.match(status.text, /com\.huawei\.hmos\.settings/);

  const els = await harmony.execute({ op: "list_elements", filter: "", limit: 10 }, signal);
  assert.equal(els.kind, "text"); assert.equal(els.data.type, "elements");
  assert.deepEqual([els.data.elements[0].x, els.data.elements[0].y], [47, 94]);

  const tapped = await harmony.execute({ op: "tap_element", text: "搜索", index: 0 }, signal);
  assert.equal(tapped.outcome.delivery, "sent");
  assert.ok(commands.includes("uitest uiInput click 200 230"), commands.join("\n"));
  const tap = await harmony.execute({ op: "tap", x: 100, y: 200 }, signal);
  assert.equal(tap.kind, "text");
  assert.ok(commands.includes("uitest uiInput click 212 425"), commands.join("\n"));

  assert.equal((await harmony.execute({ op: "touch", phase: "down" }, signal)).kind, "error");
  // Node has no OffscreenCanvas and the fake phone returns no JPEG: an error response, not a rejection.
  assert.equal((await harmony.execute({ op: "screenshot", region: null }, signal)).kind, "error");

  const aborted = new AbortController(); aborted.abort(new Error("stop"));
  await assert.rejects(harmony.execute({ op: "press_button", button: "home" }, aborted.signal), /stop/);

  await harmony.close();
  assert.equal(harmony.closed, true);
  assert.equal(device.opened, false);
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(closed, 1);
  assert.equal((await harmony.execute({ op: "status" }, signal)).kind, "error");
});

test("HarmonyDevice reports a missing HDC interface without claiming anything", async () => {
  const { device } = fakeDevice({ layout });
  device.configurations[0].interfaces[0].alternates[0].interfaceSubclass = 0x42;
  await assert.rejects(HarmonyDevice.open(device, { deviceId: "harmony:MATE70PRO" }), /HDC USB 接口/);
  await assert.rejects(HarmonyDevice.open(device, { deviceId: "android:X" }), /Invalid HarmonyOS device id/);
});

test("HarmonyDevice waits on the same session for the user to allow USB debugging", { timeout: 60000 }, async () => {
  const { device, unauthorized, cleared } = fakeDevice({ layout, refuse: 1 });
  const usb = { getDevices: async () => [device] };
  Object.defineProperty(globalThis.navigator, "usb", { value: usb, configurable: true });
  try {
    const logs = [];
    const harmony = await HarmonyDevice.open(device, { deviceId: "harmony:MATE70PRO", log: (m) => logs.push(m) });
    assert.equal(unauthorized(), 1);
    assert.equal(cleared(), 0); // a healthy pipe is never cleared
    assert.ok(!logs.some((m) => String(m).includes("reconnecting")), logs.join("|")); // no new session while it asks
    assert.equal(harmony.deviceName, "Mate70Pro");
    assert.ok(logs.some((m) => String(m).includes("允许 USB 调试")), logs.join("|"));
    assert.equal((await harmony.execute({ op: "status" }, new AbortController().signal)).kind, "text");
    await harmony.close();

    // the user refuses: reported at once
    const denied = fakeDevice({ layout, refuse: 1, answer: "deny" });
    Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [denied.device] }, configurable: true });
    const started = Date.now();
    await assert.rejects(HarmonyDevice.open(denied.device, { deviceId: "harmony:MATE70PRO" }), /拒绝.*E000003/);
    assert.ok(Date.now() - started < 3000);

    // the phone resets its USB while asking and comes back as a new USBDevice (same serial)
    const first = fakeDevice({ layout, refuse: 1, resetOnAsk: true });
    const again = fakeDevice({ layout });
    Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [again.device] }, configurable: true });
    const reenumerated = await HarmonyDevice.open(first.device, { deviceId: "harmony:MATE70PRO" });
    assert.equal(first.unauthorized(), 1);
    assert.equal(again.claimed(), 2);
    assert.equal((await reenumerated.execute({ op: "status" }, new AbortController().signal)).kind, "text");
    await reenumerated.close();
    assert.equal(again.device.opened, false);

    // cancelling while the phone still asks stops waiting
    const { device: asking } = fakeDevice({ layout, refuse: 1000, answer: "never" });
    Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [asking] }, configurable: true });
    const abort = new AbortController();
    setTimeout(() => abort.abort(), 500);
    await assert.rejects(HarmonyDevice.open(asking, { deviceId: "harmony:MATE70PRO", signal: abort.signal }), /取消/);
  } finally {
    delete globalThis.navigator.usb;
  }
});

test("HarmonyDevice recovers a USB pipe an earlier session left broken", { timeout: 60000 }, async () => {
  // a phone whose hdcd resets its USB on clearHalt (seen live): a fresh pipe is used as is
  const phone = fakeDevice({ layout, clearHaltResets: true });
  Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [phone.device] }, configurable: true });
  const healthy = await HarmonyDevice.open(phone.device, { deviceId: "harmony:MATE70PRO" });
  assert.equal(phone.cleared(), 0);
  assert.equal((await healthy.execute({ op: "status" }, new AbortController().signal)).kind, "text");
  await healthy.close();

  // halted OUT endpoint that survives closing the device (Windows): cleared once reopening didn't help
  const halted = fakeDevice({ layout, startBroken: true, haltSurvivesReopen: true });
  Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [halted.device] }, configurable: true });
  try {
    const first = await HarmonyDevice.open(halted.device, { deviceId: "harmony:MATE70PRO" });
    assert.equal(first.deviceName, "Mate70Pro");
    assert.equal(halted.cleared(), 1); // only after two plain reopens failed
    await first.close();

    // still open from an earlier session, with a pipe only reopening fixes: the failed handshake reopens it once
    // (its pending read fails with the write: that is not an unplugged phone, onClose waits for a working session)
    const stuck = fakeDevice({ layout, startBroken: true, clearHaltWorks: false, startOpened: true });
    Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [stuck.device] }, configurable: true });
    const logs = []; let closes = 0;
    const second = await HarmonyDevice.open(stuck.device, { deviceId: "harmony:MATE70PRO", log: (m) => logs.push(String(m)), onClose: () => closes++ });
    assert.equal(second.deviceName, "Mate70Pro");
    assert.ok(logs.some((m) => m.includes("reopening the device")), logs.join("|"));
    assert.equal(stuck.cleared(), 0);
    assert.equal(closes, 0);
    assert.equal((await second.execute({ op: "status" }, new AbortController().signal)).kind, "text");
    await second.close();
    await new Promise((r) => setTimeout(r, 50));
    assert.equal(closes, 1);

    // a pipe that never recovers is reported with the browser's error after the bounded retries
    const dead = fakeDevice({ layout, startBroken: true, haltSurvivesReopen: true, clearHaltWorks: false });
    Object.defineProperty(globalThis.navigator, "usb", { value: { getDevices: async () => [dead.device] }, configurable: true });
    await assert.rejects(HarmonyDevice.open(dead.device, { deviceId: "harmony:MATE70PRO" }), /transfer error/);
  } finally {
    delete globalThis.navigator.usb;
  }
});

/** A JPEG header the phone's screenshot parser reads the size from (the drawing is stubbed). */
function jpegOf(width, height) {
  return Uint8Array.from([0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, height >> 8, height & 255, width >> 8, width & 255,
    0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xff, 0xd9]);
}

test("HarmonyDevice streams a live screen from one capture loop until stopped, beside commands", { timeout: 60000 }, async () => {
  const phone = fakeDevice({ layout, screen: jpegOf(1260, 2720) });
  const harmony = await HarmonyDevice.open(phone.device, { deviceId: "harmony:MATE70PRO" });
  const draws = []; const sizes = []; const stats = []; let ended = 0;
  const canvas = { width: 0, height: 0, getContext: () => ({ drawImage: (...args) => draws.push(args.slice(1)) }) };
  const bitmaps = [];
  globalThis.createImageBitmap = async (blob) => {
    assert.equal(blob.type, "image/jpeg");
    const bitmap = { closed: false, close() { this.closed = true; } };
    bitmaps.push(bitmap);
    return bitmap;
  };
  const waitFor = async (check, ms = 8000) => {
    const until = Date.now() + ms;
    while (!check() && Date.now() < until) await new Promise((r) => setTimeout(r, 20));
    assert.ok(check(), String(check));
  };
  try {
    await harmony.startLive(canvas, (w, h) => sizes.push([w, h]), () => ended++, (fps, mode) => stats.push([fps, mode]));
    // the canvas is in screenshot coordinates: 1260x2720 shown at a 1280 px long edge
    assert.deepEqual([canvas.width, canvas.height], [593, 1280]);
    assert.deepEqual(sizes, [[593, 1280]]);
    await waitFor(() => draws.length >= 5);
    assert.deepEqual(draws[0], [0, 0, 593, 1280]);
    assert.ok(bitmaps.slice(0, -1).every((b) => b.closed));
    // one loop on the phone, scaled there to the canvas size; no command per frame
    const loops = phone.commands.filter((c) => c.includes("ICTLFRAME"));
    assert.equal(loops.length, 1, phone.commands.join("\n"));
    assert.ok(loops[0].includes("a='-w 593 -h 1280'"), loops[0]);
    assert.equal(phone.liveLoops(), 1);
    // commands go on meanwhile
    assert.equal((await harmony.execute({ op: "status" }, new AbortController().signal)).kind, "text");
    await waitFor(() => stats.length >= 1, 6000);
    assert.equal(stats[0][1], "stream");
    assert.ok(stats[0][0] > 0, String(stats[0]));
    await harmony.stopLive();
    // the loop is closed on the phone
    await waitFor(() => phone.stoppedLoops() === 1 && phone.liveLoops() === 0);
    const stopped = draws.length;
    await new Promise((r) => setTimeout(r, 300));
    assert.equal(draws.length, stopped);
    assert.equal(ended, 0);

    // a privacy screen (captures fail): the live screen ends by itself
    await harmony.startLive(canvas, () => {}, () => ended++);
    phone.setScreen(null);
    await waitFor(() => ended === 1);
    await waitFor(() => phone.liveLoops() === 0);
  } finally {
    delete globalThis.createImageBitmap;
    await harmony.close();
  }
});

test("HarmonyDevice falls back to one screenshot after another where the capture loop can't run", { timeout: 60000 }, async () => {
  const phone = fakeDevice({ layout, screen: jpegOf(1260, 2720), streams: false });
  const harmony = await HarmonyDevice.open(phone.device, { deviceId: "harmony:MATE70PRO" });
  const draws = []; const stats = [];
  const canvas = { width: 0, height: 0, getContext: () => ({ drawImage: (...args) => draws.push(args.slice(1)) }) };
  globalThis.createImageBitmap = async () => ({ close() {} });
  try {
    await harmony.startLive(canvas, () => {}, () => {}, (fps, mode) => stats.push(mode));
    const until = Date.now() + 15000;
    while ((draws.length < 3 || !stats.length) && Date.now() < until) await new Promise((r) => setTimeout(r, 50));
    assert.ok(draws.length >= 3, `frames drawn: ${draws.length}`);
    assert.equal(stats[0], "screenshots");
    assert.ok(phone.commands.some((c) => c.includes("snapshot_display -f $f -w 593 -h 1280") && !c.includes("ICTLFRAME")));
    await harmony.stopLive();
  } finally {
    delete globalThis.createImageBitmap;
    await harmony.close();
  }
});

const x1Fixture = JSON.parse(readFileSync(new URL('../../core/execution/tests/fixtures/x1.json', import.meta.url), 'utf8'));
for (const c of x1Fixture.cancellation) test(`X1 HDC/WASM cancellation: ${c.name}`, { timeout: 60000 }, async () => {
  const abort = new AbortController(); let completeLate;
  const phone = fakeDevice({ layout, screen: jpegOf(1260, 2720), streams: false, onInput: async (_cmd, complete) => {
    if (['cancel', 'duplicate'].includes(c.fault)) abort.abort();
    if (c.fault === 'duplicate') abort.abort();
    if (c.fault === 'lost') return null; // Lost receipt: no clean process-exit response.
    if (['timeout', 'late'].includes(c.fault)) { completeLate = complete; return null; }
    return 'ok';
  }});
  const harmony = await HarmonyDevice.open(phone.device, { deviceId: 'harmony:MATE70PRO' });
  try {
    // ensure_view only needs the original JPEG dimensions; drawing errors do not invent coordinates.
    await harmony.execute({ op: 'screenshot' }, new AbortController().signal);
    if (c.fault === 'before') abort.abort();
    const work = harmony.execute({ op: 'tap', x: 20, y: 20, count: 3 }, abort.signal);
    if (c.fault === 'before') await assert.rejects(work);
    else {
      const r = await work;
      assert.equal(r.failure.delivery, c.delivery, JSON.stringify(r));
    }
    assert.equal(phone.commands.filter(s => s.startsWith('uitest uiInput')).length, c.writes);
    if (completeLate) { completeLate(); await new Promise(resolve => setImmediate(resolve)); }
    if (c.blocked) {
      const r = await harmony.execute({ op: 'tap', x: 20, y: 20 }, new AbortController().signal);
      assert.equal(r.error.code, 'OPERATION_NEEDS_RECONCILIATION');
      assert.equal(phone.commands.filter(s => s.startsWith('uitest uiInput')).length, 1);
    }
  } finally { await harmony.close(); }
});

test('P0B HDC cancellation after dispatch preserves structured terminal receipt', { timeout: 60000 }, async () => {
  const abort = new AbortController();
  const phone = fakeDevice({ layout, screen: jpegOf(1260, 2720), streams: false,
    onInput: async () => { abort.abort(); return 'ok'; } });
  const harmony = await HarmonyDevice.open(phone.device, { deviceId: 'harmony:MATE70PRO' });
  try {
    await harmony.execute({ op: 'screenshot' }, new AbortController().signal);
    const r = await harmony.execute({ op: 'tap', x: 20, y: 20, count: 3 }, abort.signal);
    assert.equal(r.failure.delivery, 'sent');
    assert.equal(phone.commands.filter(s => s.startsWith('uitest uiInput')).length, 1);
  } finally { await harmony.close(); }
});


test('HarmonyOS guarded observation overlaps screenshot and tree without confusing reply order or rotation', {timeout:30000}, async t => {
  let imagePending=false, overlap=false, mode='normal';
  const tree=structuredClone(layout);
  const phone=fakeDevice({layout:tree,screen:jpegOf(1260,2720),onRead(kind,complete){
    if(kind==='image') imagePending=true;
    else if(imagePending) overlap=true;
    const delay=mode==='normal'?(kind==='image'?120:180):(kind==='image'?40:1);
    setTimeout(()=>{if(kind==='image')imagePending=false;complete()},delay);
  }});
  const harmony=await HarmonyDevice.open(phone.device,{deviceId:'harmony:MATE70PRO'});
  t.after(()=>harmony.close());
  for (const key of ['createImageBitmap','OffscreenCanvas']) {
    const saved=Object.getOwnPropertyDescriptor(globalThis,key);
    t.after(()=>{if(saved)Object.defineProperty(globalThis,key,saved);else delete globalThis[key]});
  }
  globalThis.createImageBitmap=async()=>({close(){}});
  globalThis.OffscreenCanvas=class {getContext(){return {drawImage(){}}} async convertToBlob(){return new Blob([Uint8Array.of(255,1,217)])}};
  const signal=id=>Object.assign(new AbortController().signal,{frameGuard:id,controlGeneration:1});
  const read=(id,limit=80)=>harmony.execute({op:'observe',limit,snapshot_timeout_ms:1000},signal(id));
  const tap=id=>harmony.execute({op:'tap',x:100,y:200},signal(id));
  const started=performance.now();
  const obs=await read('first');const observed=performance.now()-started;
  assert.match(JSON.parse(obs.text).elementsText,/搜索/);
  assert.equal((await tap('first')).kind,'text');
  t.diagnostic(`simulated HDC observe=${Math.round(observed)}ms guarded cycle=${Math.round(performance.now()-started)}ms`);
  assert.ok(overlap,'start both read-only channels before the screenshot reply');
  mode='tree first';
  assert.match(JSON.parse((await read('next')).text).elementsText,/搜索/);
  const count=()=>phone.commands.filter(c=>c.includes('dumpLayout')).length;
  const before=count();await read('pixel',0);assert.equal(count(),before);
  tree.attributes.bounds='[0,0][2720,1260]';
  const mismatch=await read('rotated');
  assert.equal(mismatch.kind,'error');
  assert.equal((await tap('rotated')).failure.delivery,'not_sent');
  assert.equal(phone.commands.filter(c=>c.startsWith('uitest uiInput')).length,1);
});

test('HarmonyOS cancels both observation channels and ignores late image and layout replies', {timeout:30000}, async t=>{
  const pending=new Map(),ready=Promise.withResolvers();
  const phone=fakeDevice({layout,screen:jpegOf(1260,2720),onRead(kind,complete){
    pending.set(kind,complete);
    if(pending.size===2)ready.resolve();
  }});
  const harmony=await HarmonyDevice.open(phone.device,{deviceId:'harmony:MATE70PRO'});
  t.after(()=>harmony.close());
  const abort=new AbortController(),images=[];
  const s=Object.assign(abort.signal,{frameGuard:'cancel',controlGeneration:1,onObservationImage:v=>images.push(v)});
  const work=harmony.execute({op:'observe',limit:80,snapshot_timeout_ms:2000},s);
  await ready.promise;
  abort.abort();
  assert.equal((await work).kind,'error');
  pending.get('tree')();pending.get('image')();
  const next=Object.assign(new AbortController().signal,{frameGuard:'cancel',controlGeneration:1});
  assert.equal((await harmony.execute({op:'tap',x:10,y:25},next)).failure.delivery,'not_sent');
  assert.equal((await harmony.execute({op:'status'},new AbortController().signal)).kind,'text');
  assert.deepEqual(images,[]);
  assert.equal(phone.commands.filter(c=>c.startsWith('uitest uiInput')).length,0);
});

test('HarmonyOS guarded foreground overlaps the lock read and rejects stale evidence', {timeout:30000}, async t=>{
  let app='com.huawei.hmos.settings', locked=false, mode='normal';
  let apps=0, locks=0, pending=0, overlap=false;
  const held=[], both=Promise.withResolvers();
  const phone=fakeDevice({layout,screen:jpegOf(1260,2720),foreground:()=>app,
    lockStatus:()=>`isScreenLocked: ${locked}`,onProbe(kind,complete){
      if(kind==='app' && ++apps===1){complete();return;} // initial context
      if(kind==='lock')locks++;
      if(++pending===2)overlap=true;
      if(mode==='cancel'){
        held.push(complete);
        if(held.length===2)both.resolve();
        return;
      }
      const delay=mode==='normal'?(kind==='app'?60:80):(kind===mode?160:1);
      setTimeout(()=>{
        pending--;complete();
        if(mode==='lock'&&kind==='app')app='com.example.other';
        if(mode==='app'&&kind==='lock')locked=true;
      },delay);
    }});
  const h=await HarmonyDevice.open(phone.device,{deviceId:'harmony:MATE70PRO'});
  t.after(()=>h.close());
  for(const key of ['createImageBitmap','OffscreenCanvas']){
    const prior=Object.getOwnPropertyDescriptor(globalThis,key);
    t.after(()=>{if(prior)Object.defineProperty(globalThis,key,prior);else delete globalThis[key]});
  }
  globalThis.createImageBitmap=async()=>({close(){}});
  globalThis.OffscreenCanvas=class{getContext(){return {drawImage(){}}}async convertToBlob(){return new Blob([Uint8Array.of(255,1,217)])}};
  const observe=async scenario=>{
    mode=scenario;app='com.huawei.hmos.settings';locked=false;apps=locks=pending=0;overlap=false;
    const sig=Object.assign(new AbortController().signal,{frameGuard:scenario,controlGeneration:1,probeForeground:true,inputBlocked:true});
    const start=performance.now();
    const r=await h.execute({op:'observe',limit:0,snapshot_timeout_ms:0},sig);
    assert.equal(r.kind,'text');
    t.diagnostic(`HDC ${scenario} time=${Math.round(performance.now()-start)}ms app=${apps} lock=${locks} overlap=${overlap}`);
    return r.observedApp;
  };
  assert.equal(await observe('normal'),'com.huawei.hmos.settings');
  assert.ok(overlap);
  assert.deepEqual([apps,locks],[2,1]);
  assert.equal(await observe('lock'),undefined);
  assert.deepEqual([apps,locks],[3,1]);
  assert.equal(await observe('app'),undefined);
  assert.deepEqual([apps,locks],[2,2]);
  mode='cancel';apps=0;locked=false;
  const controller=new AbortController();
  const signal=Object.assign(controller.signal,{frameGuard:'cancel',controlGeneration:1,probeForeground:true,inputBlocked:true});
  const current=h.execute({op:'observe',limit:0,snapshot_timeout_ms:0},signal);
  await both.promise;
  controller.abort();
  assert.equal((await current).observedApp,undefined);
  for(const complete of held)complete();
  const tap=await h.execute({op:'tap',x:10,y:25},Object.assign(new AbortController().signal,{frameGuard:'cancel',controlGeneration:1}));
  assert.equal(tap.failure.delivery,'not_sent');
  assert.equal(phone.commands.filter(c=>c.startsWith('uitest uiInput')).length,0);
});

test('HarmonyOS calculator panel requires fresh unlocked HDC evidence and unique enabled keys',async t=>{
  const keys=['AC','7','8','9','×','4','5','6','1','2','3','0','='];
  const tree=structuredClone(layout);
  tree.children=keys.map((text,i)=>{
    const x=90+(i%4)*290,y=620+Math.floor(i/4)*350;
    return {attributes:{type:'Button',text,bounds:`[${x},${y}][${x+180},${y+200}]`,enabled:'true',clickable:'true'}};
  });
  tree.children.push({attributes:{type:'Text',text:'42',bounds:'[25,60][1200,350]'}});
  let locked=false;
  const phone=fakeDevice({layout:tree,screen:jpegOf(1260,2720),foreground:()=> 'com.huawei.hmos.calculator',lockStatus:()=>`isScreenLocked: ${locked}`});
  const h=await HarmonyDevice.open(phone.device,{deviceId:'harmony:MATE70PRO'});
  t.after(()=>h.close());
  for(const key of ['createImageBitmap','OffscreenCanvas']){
    const prior=Object.getOwnPropertyDescriptor(globalThis,key);
    t.after(()=>{if(prior)Object.defineProperty(globalThis,key,prior);else delete globalThis[key]});
  }
  globalThis.createImageBitmap=async()=>({close(){}});
  globalThis.OffscreenCanvas=class{getContext(){return {drawImage(){}}}async convertToBlob(){return new Blob([Uint8Array.of(255,1,217)])}};
  let n=0;
  const observe=async()=>{
    const sig=Object.assign(new AbortController().signal,{frameGuard:`k${++n}`,controlGeneration:1,calculatorPanel:true,probeForeground:true,inputBlocked:true});
    const result=await h.execute({op:'observe',limit:80,snapshot_timeout_ms:1000},sig);
    assert.equal(result.kind,'text');return {app:result.observedApp,panel:sig.panelEvidence};
  };
  const ok=await observe();assert.equal(ok.app,'com.huawei.hmos.calculator');assert.equal(ok.panel.keys.length,13);assert.equal(ok.panel.display.label,'42');
  tree.children[1].attributes.enabled='false';assert.equal((await observe()).panel,undefined);
  tree.children[1].attributes.enabled='true';locked=true;assert.equal((await observe()).app,undefined);
  assert.equal(phone.commands.filter(c=>c.startsWith('uitest uiInput')).length,0);
});

test('HarmonyOS frame guard checks active HDC screenshots, app identity, stream history and stale references', { timeout: 30000 }, async t => {
  let app = 'com.example.one', pixel = 1, lock = '';
  const navigationLayout=structuredClone(layout);
  Object.assign(navigationLayout.children[0].attributes,{text:'关于手机',clickable:'true',enabled:'true'});
  const phone = fakeDevice({layout:navigationLayout, screen:jpegOf(1260,2720),foreground:()=>app,lockStatus:()=>lock});
  const harmony = await HarmonyDevice.open(phone.device, {deviceId:'harmony:MATE70PRO'});
  t.after(async()=>{await harmony.close();});
  for (const name of ['createImageBitmap','OffscreenCanvas']) {
    const prior = Object.getOwnPropertyDescriptor(globalThis,name);
    t.after(()=>{if (prior) Object.defineProperty(globalThis,name,prior); else delete globalThis[name];});
  }
  globalThis.createImageBitmap = async () => ({pixel,close(){}});
  globalThis.OffscreenCanvas = class {
    getContext() {return {
      drawImage: source => {this.pixel=source.pixel;}, clearRect:()=>{this.pixel=0;},
      getImageData: (_x,_y,w,h) => ({data:new Uint8ClampedArray(w*h*4).fill(this.pixel)}),
    };}
    async convertToBlob(){return new Blob([Uint8Array.of(255,this.pixel,217)]);}
  };
  let reference = 0, changes = 0;
  const signal = (generation=1) => Object.assign(new AbortController().signal,{frameGuard:`obs-${reference}`,controlGeneration:generation,onSceneChanged:()=>changes++});
  const inputs = () => phone.commands.filter(cmd=>cmd.startsWith('uitest uiInput'));
  const read = async (op='observe') => {
    reference++;
    const req = op==='observe' ? {op,limit:0,snapshot_timeout_ms:0} : {op,region:[0,0,100,100]};
    const result = await harmony.execute(req,signal());
    assert.equal(result.frameGuard,`obs-${reference}`,JSON.stringify(result));
  };
  const tap = (s=signal()) => harmony.execute({op:'tap',x:100,y:200},s);
  const blocked = async s => {
    const before = inputs().length;
    const result = await tap(s);
    assert.equal(result.error?.code,'CONTEXT_CHANGED',JSON.stringify(result));
    assert.deepEqual(result.failure,{delivery:'not_sent',stage:'preflight'});
    assert.equal(inputs().length,before);
  };
  const probe = async () => harmony.execute({op:'observe',limit:0,snapshot_timeout_ms:0},Object.assign(signal(),{probeForeground:true}));
  assert.equal((await probe()).observedApp,undefined,'unknown lock status cannot verify navigation');
  lock='isScreenLocked: true';
  assert.equal((await probe()).observedApp,undefined);
  for(const invalid of ['isScreenLocked: false\nisLocked: true','isScreenLocked: falsehood','isScreenLocked: unknown (default false)']){
    lock=invalid;
    assert.equal((await probe()).observedApp,undefined,'ambiguous lock reports cannot verify navigation');
  }
  lock='isScreenLocked: false';
  assert.equal((await probe()).observedApp,app);
  assert.equal(inputs().length,0);
  const parts = [];
  const published = Object.assign(signal(), {navigationLabel:'关于手机',probeForeground:true,onObservationImage:body=>parts.push(JSON.parse(body))});
  const full = await harmony.execute({op:'observe',limit:80,snapshot_timeout_ms:1000},published);
  assert.equal(parts.length,1);
  assert.ok(!parts[0].elementsText);
  assert.equal(published.navigationTarget?.label,'关于手机');
  assert.equal(published.navigationTarget.x,47);
  assert.equal(full.observedApp,app);
  assert.ok(!full.text.includes('navigationTarget'));
  const observation = JSON.parse(full.text);
  for(const key of ['imageBase64','caption','coordinateMapping','deviceId']) assert.deepEqual(parts[0][key],observation[key]);
  pixel++; await blocked(Object.assign(signal(),{onObservationImage:published.onObservationImage}));
  assert.equal(parts.length,1,'verification screenshot stays local');
  await read(); pixel++; await blocked();
  await read(); app='com.example.two'; await blocked();
  await read(); await blocked(signal(2));
  await read(); const old = signal(); await read(); await blocked(old);
  await read('screenshot'); assert.equal((await tap()).kind,'text'); await blocked();
  assert.equal(inputs().length,1);
  const canvas = {pixel:0,width:0,height:0,getContext:()=>({drawImage:img=>{canvas.pixel=img.pixel;}})};
  await harmony.startLive(canvas,()=>{},()=>{});
  await read();
  const waitPixel = async value => {
    const until = performance.now()+3000;
    while(canvas.pixel!==value && performance.now()<until) await new Promise(r=>setTimeout(r,15));
    assert.equal(canvas.pixel,value);
  };
  const before = pixel;
  pixel++; await waitPixel(pixel);
  await new Promise(resolve=>setTimeout(resolve,180));
  pixel=before; await waitPixel(pixel); await blocked();
  assert.equal(changes,0,'minor changes still block the touch without interrupting the planner');
  await read(); pixel=240; await waitPixel(pixel);
  const deadline = performance.now()+3000;
  while (!changes && performance.now()<deadline) await new Promise(r=>setTimeout(r,15));
  assert.equal(changes,1,'major live transition interrupts the planner');
  await blocked();
  await read(); assert.equal((await tap()).kind,'text');
  await read(); await harmony.stopLive();
  assert.equal(phone.liveLoops(),0, 'stopLive resolves only after closing the channel');
  assert.equal(phone.stoppedLoops(),1);
  await blocked();
  assert.equal(inputs().length,2);
  assert.equal(phone.commands.filter(c=>c.includes('ICTLFRAME')).length,1);
  await harmony.startLive(canvas,()=>{},()=>{});
  await harmony.close();
  assert.equal(phone.stoppedLoops(),2,'close must also retire an active live channel before releasing USB');
});
