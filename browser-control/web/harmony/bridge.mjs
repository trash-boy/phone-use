// HarmonyOS NEXT in the page: WebUSB HDC, authentication and every device command run in Rust/WASM
// (`HarmonyDevice`, crates/ictl-web/src/harmony + crates/ictl-hdc). The gateway only sends
// ictl_protocol requests (frame 14) and receives responses (frame 15), exactly as for Android.
import wasm from "../wasm.mjs";

const HDC_CLASS = 0xff;
const HDC_SUBCLASS = 0x50;
const HDC_PROTOCOL = 0x01;

const { HarmonyDevice, AndroidRelay, encodeFrame } = wasm;

export function harmonyUID(raw) {
  const s = String(raw || "").replace(/\0+$/, "").replace(/^harmony:/, "");
  if (!s || s.length > 128 || !/^[A-Za-z0-9_.:-]+$/.test(s)) {
    throw new Error("无效的 HarmonyOS 设备序列号");
  }
  return `harmony:${s}`;
}

export async function requestUSBAccess({ log = () => {} } = {}) {
  if (!globalThis.isSecureContext || !globalThis.navigator?.usb) {
    throw new Error("请在 HTTPS 或 localhost 使用支持 WebUSB 的 Chrome");
  }
  log("Selecting USB device");
  // No await before invoking the chooser: preserve the click's user activation.
  const device = await globalThis.navigator.usb.requestDevice({
    filters: [{ classCode: HDC_CLASS, subclassCode: HDC_SUBCLASS, protocolCode: HDC_PROTOCOL }],
  });
  if (!device) throw new Error("未选择 HarmonyOS USB 调试设备");
  const serialNumber = harmonyUID(device.serialNumber);
  log("Selected USB device");
  return {
    device,
    hello: {
      platform: "harmony",
      serialNumber,
      vendorId: device.vendorId,
      productId: device.productId,
      productName: device.productName || "HarmonyOS NEXT",
    },
    closed: false,
    abort: new AbortController(),
    harmony: null,
    relay: null,
  };
}

export const getPairRecord = async () => undefined;
export const putPairRecord = async () => {};

const harmonyName = (harmony) => harmony?.deviceName || "";

function ensureOpen(target) {
  if (target.closed) throw new Error("连接已取消");
}

export async function pairDevice({ registryApiUrl, token, target, log = () => {} }) {
  try {
    ensureOpen(target);
    log("Opening HarmonyOS USB device");
    // Claims the HDC interface and authenticates; the phone may ask "Allow USB debugging" (up to 120 s).
    target.harmony = await HarmonyDevice.open(target.device, {
      deviceId: target.hello.serialNumber,
      executionCore: (() => {
        try { return globalThis.localStorage?.getItem("PHONE_USE_HDC_EXECUTION_CORE") === "1"; }
        catch { return false; }
      })(),
      log,
      signal: target.abort.signal,
      onClose: () => target.relay?.close(),
    });
    ensureOpen(target);
    log("HarmonyOS HDC ready", harmonyName(target.harmony));
    // the USB descriptor names a HarmonyOS phone after its host ("localhost"): its marketing name is better
    if (harmonyName(target.harmony)) target.hello.productName = harmonyName(target.harmony);
    // the page's live screen (client.localSession()): frames drawn straight from the phone, as Android's video
    const live = target.harmony;
    target.session = {
      startLive: (canvas, onSize, onEnd, onStats) => live.startLive(canvas, onSize, onEnd, onStats),
      stopLive: () => live.stopLive(),
    };
    const url = new URL("/device/ws", registryApiUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    // The session token travels as a WebSocket subprotocol, not in the URL.
    const socket = new WebSocket(url, ["ictl.relay", `ictl.token.${token}`]);
    const harmony = target.harmony;
    const relay = new AndroidRelay(socket, target.hello.serialNumber, (request, abort) => harmony.execute(request, abort), {
      log,
      onClose: () => void closeDeviceRelayTarget(target),
    });
    target.relay = relay;
    socket.addEventListener("open", () => {
      if (target.closed) { relay.close(); return; }
      socket.send(encodeFrame(1, 0, target.hello));
      log("Connected WebSocket relay");
    }, { once: true });
    await relay.ready;
    ensureOpen(target);
    // The gateway holds requests until the device says it's ready (frame 17 event)
    socket.send(encodeFrame(17, 0, { deviceId: target.hello.serialNumber, event: { type: "ready" } }));
    return { relay };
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
  const harmony = target.harmony;
  target.harmony = null;
  target.session = null;
  if (harmony) {
    try { await harmony.close(); } catch {}
  } else if (target.device?.opened) {
    try { await target.device.close(); } catch {}
  }
}
