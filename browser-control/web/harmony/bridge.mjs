// Browser-side WebUSB transparent relay for HarmonyOS NEXT (OpenHarmony HDC).
// The browser only opens the HDC USB interface (class 0xff, subclass 0x50, protocol 0x01)
// and forwards raw bulk IN/OUT transfers to the gateway's pure-Rust HDC protocol engine.

const HDC_CLASS = 0xff;
const HDC_SUBCLASS = 0x50;
const HDC_PROTOCOL = 0x01;

const FRAME_HELLO = 1;
const FRAME_PING = 8;
const FRAME_PONG = 9;
const FRAME_USB_OUT = 18;
const FRAME_USB_IN = 19;
const FRAME_USB_STATUS = 20;

const RELAY_PROTOCOL = "ictl.relay";
const MAX_READ_BYTES = 65536;
const HANDSHAKE_TIMEOUT_MS = 90000;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

export function harmonyUID(raw) {
  const s = String(raw || "").replace(/\0+$/, "").replace(/^harmony:/, "");
  if (!s || s.length > 128 || !/^[A-Za-z0-9_.:-]+$/.test(s)) {
    throw new Error("无效的 HarmonyOS 设备序列号");
  }
  return `harmony:${s}`;
}

function encodeFrame(kind, requestId, streamId, payloadBytes) {
  const body = payloadBytes instanceof Uint8Array ? payloadBytes : new Uint8Array(payloadBytes || 0);
  const out = new Uint8Array(16 + body.byteLength);
  const view = new DataView(out.buffer);
  out[0] = 1;
  out[1] = kind;
  view.setUint32(4, requestId >>> 0, false);
  view.setUint32(8, streamId >>> 0, false);
  view.setUint32(12, body.byteLength >>> 0, false);
  out.set(body, 16);
  return out;
}

function decodeFrame(buffer) {
  const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
  if (bytes.byteLength < 16 || bytes[0] !== 1 || bytes[2] !== 0 || bytes[3] !== 0) {
    throw new Error("Invalid relay header");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const size = view.getUint32(12, false);
  if (bytes.byteLength !== 16 + size) {
    throw new Error("Invalid relay length");
  }
  return {
    kind: bytes[1],
    requestId: view.getUint32(4, false),
    streamId: view.getUint32(8, false),
    payload: bytes.subarray(16),
  };
}

function findHdcInterface(device) {
  for (const config of device.configurations || []) {
    for (const iface of config.interfaces || []) {
      for (const alt of iface.alternates || []) {
        if (
          alt.interfaceClass === HDC_CLASS &&
          alt.interfaceSubclass === HDC_SUBCLASS &&
          alt.interfaceProtocol === HDC_PROTOCOL
        ) {
          const epIn = (alt.endpoints || []).find((e) => e.direction === "in" && e.type === "bulk");
          const epOut = (alt.endpoints || []).find((e) => e.direction === "out" && e.type === "bulk");
          if (epIn && epOut) {
            return {
              configurationValue: config.configurationValue,
              interfaceNumber: iface.interfaceNumber,
              alternateSetting: alt.alternateSetting,
              epIn: epIn.endpointNumber,
              epOut: epOut.endpointNumber,
              maxPacketSize: epOut.packetSize || 512,
            };
          }
        }
      }
    }
  }
  return null;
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
    claimedInterface: null,
    ws: null,
  };
}

export const getPairRecord = async () => undefined;
export const putPairRecord = async () => {};

export async function pairDevice({ registryApiUrl, token, target, log = () => {} }) {
  const { device, hello } = target;
  if (target.closed) throw new Error("连接已取消");

  log("Opening HarmonyOS USB device");
  if (!device.opened) {
    await device.open();
  }
  const match = findHdcInterface(device);
  if (!match) {
    throw new Error("未找到 HarmonyOS HDC USB 接口（请确认已在手机开启开发者选项与 USB 调试，并关闭本机 hdc）");
  }
  if (!device.configuration || device.configuration.configurationValue !== match.configurationValue) {
    await device.selectConfiguration(match.configurationValue);
  }
  try {
    await device.claimInterface(match.interfaceNumber);
  } catch (err) {
    log("USB interface claim failed", err?.message || String(err));
    throw new Error("无法独占鸿蒙 USB 调试接口：请先退出本机 hdc / DevEco Studio 并关闭其他占用标签页");
  }
  target.claimedInterface = match.interfaceNumber;
  if (match.alternateSetting !== 0) {
    await device.selectAlternateInterface(match.interfaceNumber, match.alternateSetting);
  }

  const base = new URL(registryApiUrl);
  base.protocol = base.protocol === "https:" ? "wss:" : "ws:";
  base.pathname = "/device/ws";
  base.search = "";
  base.hash = "";

  const ws = new WebSocket(base.toString(), [RELAY_PROTOCOL, `ictl.token.${token}`]);
  ws.binaryType = "arraybuffer";
  target.ws = ws;

  let writeChain = Promise.resolve();
  const enqueueUsbOut = (bytes) => {
    // Copy slice so transferOut owns a detached Uint8Array buffer.
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    writeChain = writeChain.then(async () => {
      if (target.closed || !device.opened) return;
      const res = await device.transferOut(match.epOut, copy);
      if (res.status !== "ok") {
        throw new Error(`USB transferOut status: ${res.status}`);
      }
    }).catch((err) => {
      if (!target.closed) {
        log("USB write error", err?.message || String(err));
        try { ws.close(1011, "usb_write_error"); } catch {}
      }
    });
  };

  const pumpUsbIn = async () => {
    try {
      while (!target.closed && ws.readyState === WebSocket.OPEN) {
        const res = await device.transferIn(match.epIn, MAX_READ_BYTES);
        if (target.closed) break;
        if (res.status === "stall") {
          await device.clearHalt("in", match.epIn);
          continue;
        }
        if (res.status !== "ok") {
          throw new Error(`USB transferIn status: ${res.status}`);
        }
        if (res.data && res.data.byteLength > 0 && ws.readyState === WebSocket.OPEN) {
          const chunk = new Uint8Array(res.data.buffer, res.data.byteOffset, res.data.byteLength);
          ws.send(encodeFrame(FRAME_USB_IN, 0, 0, chunk));
        }
      }
    } catch (err) {
      if (!target.closed && ws.readyState === WebSocket.OPEN) {
        log("USB read error", err?.message || String(err));
        try { ws.close(1011, "usb_read_error"); } catch {}
      }
    }
  };

  let settled = false;
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        reject(new Error("等待鸿蒙设备 HDC 握手与 USB 调试授权超时，请在手机弹窗点击允许后重试"));
      }
    }, HANDSHAKE_TIMEOUT_MS);

    const fail = (err) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    };

    const onAbort = () => fail(new Error("连接已取消"));
    target.abort.signal.addEventListener("abort", onAbort, { once: true });

    ws.addEventListener("open", () => {
      const helloPayload = encoder.encode(JSON.stringify({ ...hello, maxPacketSize: match.maxPacketSize }));
      ws.send(encodeFrame(FRAME_HELLO, 0, 0, helloPayload));
      void pumpUsbIn();
    });

    ws.addEventListener("message", (event) => {
      try {
        const frame = decodeFrame(event.data);
        if (frame.kind === FRAME_USB_OUT) {
          enqueueUsbOut(frame.payload);
        } else if (frame.kind === FRAME_PING) {
          if (ws.readyState === WebSocket.OPEN) {
            ws.send(encodeFrame(FRAME_PONG, frame.requestId, 0, encoder.encode("null")));
          }
        } else if (frame.kind === FRAME_USB_STATUS) {
          const status = JSON.parse(decoder.decode(frame.payload));
          if (status.error) {
            fail(new Error(status.error));
          } else if (status.ready === true && !settled) {
            settled = true;
            clearTimeout(timer);
            target.abort.signal.removeEventListener("abort", onAbort);
            resolve();
          } else if (status.message) {
            log(status.message);
          }
        }
      } catch (err) {
        fail(err);
      }
    });

    ws.addEventListener("error", () => fail(new Error("与服务器的中继连接异常")));
    ws.addEventListener("close", () => {
      if (!settled) {
        fail(new Error("设备中继连接在握手完成前关闭"));
      } else if (!target.closed) {
        log("Relay socket closed");
      }
    });
  });

  const relay = {
    close: async () => closeDeviceRelayTarget(target),
  };
  return { relay, pairRecord: undefined };
}

export async function closeDeviceRelayTarget(target) {
  if (!target) return;
  target.closed = true;
  try { target.abort?.abort(); } catch {}
  if (target.ws) {
    const ws = target.ws;
    target.ws = null;
    try { ws.close(1000, "client_close"); } catch {}
  }
  const device = target.device;
  if (device && device.opened) {
    if (target.claimedInterface !== null && target.claimedInterface !== undefined) {
      const iface = target.claimedInterface;
      target.claimedInterface = null;
      try { await device.releaseInterface(iface); } catch {}
    }
    try { await device.close(); } catch {}
  }
}
