// iPhone/iPad in the page (v2, docs/v2-browser-stack.md): WebUSB → usbmux → lockdown pairing → CoreDevice
// tunnel → services, all in Rust/WASM (`IosDevice`/`IosSession`, crates/ictl-web/src/ios, crates/ictl-ios).
// The gateway only sends ictl_protocol requests (frame 14) and receives responses (frame 15), as for Android
// and HarmonyOS; no usbmux byte crosses the WAN.
import wasm from "../wasm.mjs";

const { IosDevice, AndroidRelay, encodeFrame, canonicalUID, iosPairRecord, iosStorePairRecord } = wasm;

const toBase64 = (bytes) => {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
};
const fromBase64 = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

export async function requestUSBAccess({ log = () => {} } = {}) {
  if (!globalThis.isSecureContext || !globalThis.navigator?.usb) {
    throw new Error("请在 HTTPS 或 localhost 使用支持 WebUSB 的 Chrome 或 Edge");
  }
  log("Selecting USB device");
  // IosDevice.requestDevice calls navigator.usb.requestDevice before its first await: the click's user
  // activation is kept.
  const ios = await IosDevice.requestDevice();
  const usb = ios.usb;
  if (!usb?.serialNumber) throw new Error("未选择 iPhone/iPad");
  log("Selected USB device");
  return {
    device: usb,
    ios,
    hello: {
      platform: "ios",
      // the gateway knows the phone by its canonical UDID (00008150-000D7510368A401C)
      serialNumber: canonicalUID(usb.serialNumber),
      vendorId: usb.vendorId,
      productId: usb.productId,
      productName: usb.productName || "iPhone",
    },
    closed: false,
    abort: new AbortController(),
    session: null,
    relay: null,
  };
}

// Pair records live in this browser (localStorage, by UDID) and are mirrored to the gateway with the session
// so another browser can reuse them.
export async function getPairRecord(udid) {
  const bytes = iosPairRecord(udid);
  return bytes ? { udid, pairRecordBase64: toBase64(bytes) } : undefined;
}

export async function putPairRecord(record) {
  if (record?.udid && record.pairRecordBase64) iosStorePairRecord(record.udid, fromBase64(record.pairRecordBase64));
}

// The developer disk image (iOS 26+ takes the cryptex one, iOS 17–18 the classic personalized one; iOS 27 needs it
// for its developer services, WDA on iOS 17–26 for its background launch; the phone forgets it at every restart).
// The page can't reach GitHub or Apple itself (CORS, plain-HTTP TSS): both go through the gateway's `fetch` service,
// in parts of at most 640 KiB. The files are kept in this browser's Cache Storage afterwards.
const DDI_ROOT = "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/main/PersonalizedImages";
export const DDI_CRYPTEX = "Xcode_iOS_DDI_Cryptex";
export const DDI_PERSONALIZED = "Xcode_iOS_DDI_Personalized";
const DDI_CACHE = "phone-use-ddi-v1";
const FETCH_PART = 640 * 1024;
const TSS_URL = "http://gs.apple.com/TSS/controller?action=2";

async function viaGateway(relay, call) {
  const result = await relay.service({ service: "fetch", ...call });
  if (result.status < 200 || result.status >= 300) throw new Error(`${call.url}: HTTP ${result.status}`);
  return { ...result, body: fromBase64(result.bodyBase64 || "") };
}

/** `path` in the upstream DDI directory `dir` (`DDI_CRYPTEX`, the default, or `DDI_PERSONALIZED`) */
export async function ddiFile(relay, path, log = () => {}, dir = DDI_CRYPTEX) {
  if (dir !== DDI_CRYPTEX && dir !== DDI_PERSONALIZED) throw new Error(`unknown developer disk image directory ${dir}`);
  const url = `${DDI_ROOT}/${dir}/${path.split("/").map(encodeURIComponent).join("/")}`;
  const cache = globalThis.caches ? await globalThis.caches.open(DDI_CACHE).catch(() => null) : null;
  const hit = await cache?.match(url);
  if (hit) return new Uint8Array(await hit.arrayBuffer());
  const part = (start) => viaGateway(relay, { url, headers: { range: `bytes=${start}-${start + FETCH_PART - 1}` } });
  // The first part tells the size; the rest go 3 at a time (the gateway serves 4 calls per session at once:
  // one is left for anything else)
  const first = await part(0);
  let bytes;
  if (first.status === 200) {
    bytes = first.body;
  } else {
    const total = Number(String(first.headers?.["content-range"] || "").split("/")[1]);
    if (!Number.isFinite(total) || total <= 0 || total > 64 * 1024 * 1024 || first.body.length === 0) {
      throw new Error(`${url}: bad partial response`);
    }
    bytes = new Uint8Array(total);
    bytes.set(first.body, 0);
    const starts = [];
    for (let s = first.body.length; s < total; s += FETCH_PART) starts.push(s);
    let done = first.body.length;
    const worker = async () => {
      for (let s = starts.shift(); s !== undefined; s = starts.shift()) {
        const next = await part(s);
        if (next.status !== 206 || s + next.body.length > total) throw new Error(`${url}: bad partial response`);
        bytes.set(next.body, s);
        done += next.body.length;
        log(`Downloading developer disk image ${path}`, `${Math.round((done / total) * 100)}%`);
      }
    };
    await Promise.all([worker(), worker(), worker()]);
    if (done !== total) throw new Error(`${url}: incomplete download`);
  }
  await cache?.put(url, new Response(bytes)).catch(() => {});
  return bytes;
}

async function signTss(relay, body) {
  const reply = await viaGateway(relay, {
    url: TSS_URL,
    method: "POST",
    headers: { "content-type": 'text/xml; charset="utf-8"' },
    bodyBase64: toBase64(body),
  });
  return new TextDecoder().decode(reply.body);
}

/** Mounts the developer disk image if the phone has none; failures are logged, the session goes on (requests then
 * report what is missing). `session` is an `IosSession` (iOS 27+, cryptex only: calls `fetchFile(path)`) or an
 * `IosSetup` (iOS 17–26, picks the image: calls `fetchFile(path, dir)`) */
export async function ensureDeveloperImage(session, relay, log) {
  try {
    const version = await session.ensureDdi(
      (path, dir) => ddiFile(relay, path, log, dir ?? DDI_CRYPTEX),
      (body) => signTss(relay, body),
      () => log("Mounting developer disk image"),
    );
    if (version) log("Mounted developer disk image", version);
  } catch (error) {
    log("Developer disk image not mounted", error?.message || String(error));
  }
}

function ensureOpen(target) {
  if (target.closed) throw new Error("连接已取消");
}

export async function pairDevice({ registryApiUrl, token, target, log = () => {} }) {
  try {
    ensureOpen(target);
    target.ios.onStatus((text) => log(text));
    log("Claiming usbmux interface");
    // Pairs if needed (the phone shows "Trust This Computer"), then opens the control session's tunnel.
    const session = await target.ios.openSession({});
    target.session = session;
    ensureOpen(target);
    const info = await target.ios.info();
    log("Claimed usbmux interface", `${info.name || ""} iOS ${info.productVersion || ""}`.trim());
    const url = new URL("/device/ws", registryApiUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    // The session token travels as a WebSocket subprotocol, not in the URL.
    const socket = new WebSocket(url, ["ictl.relay", `ictl.token.${token}`]);
    const relay = new AndroidRelay(socket, target.hello.serialNumber, (request, abort) => session.execute(request, abort), {
      log,
      onClose: () => void closeDeviceRelayTarget(target),
    });
    target.relay = relay;
    socket.addEventListener("open", () => {
      if (target.closed) { relay.close(); return; }
      socket.send(encodeFrame(1, 0, { ...target.hello, udid: info.udid, productVersion: info.productVersion, name: info.name }));
      log("Connected WebSocket relay");
    }, { once: true });
    await relay.ready;
    ensureOpen(target);
    await ensureDeveloperImage(session, relay, log);
    ensureOpen(target);
    // The gateway holds requests until the device says it's ready (frame 17 event)
    socket.send(encodeFrame(17, 0, { deviceId: target.hello.serialNumber, event: { type: "ready", detail: { name: info.name || null, productVersion: info.productVersion || null } } }));
    log("iOS control ready");
    const pairRecord = info.udid ? await getPairRecord(info.udid) : undefined;
    return { relay, pairRecord };
  } catch (error) {
    await closeDeviceRelayTarget(target);
    throw error;
  }
}

export async function closeDeviceRelayTarget(target) {
  if (!target) return;
  target.closed = true;
  try { target.abort?.abort(); } catch {}
  try { target.relay?.close(); } catch {}
  const session = target.session;
  target.session = null;
  try { await session?.close(); } catch {}
  if (target.ios) {
    try { await target.ios.disconnect(); } catch {}
  } else if (target.device?.opened) {
    try { await target.device.close(); } catch {}
  }
}
