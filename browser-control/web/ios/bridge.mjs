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
