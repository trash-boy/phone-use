import { apiUrl } from "../mount.mjs";
import { Adb, AdbDaemonTransport } from "@yume-chan/adb";
import AdbWebCredentialStore from "@yume-chan/adb-credential-web";
import { AdbScrcpyClient } from "@yume-chan/adb-scrcpy";
import { ReadableStream } from "@yume-chan/stream-extra";
import { AndroidCommands, inputViewport } from "./core.mjs";
import { AndroidVideoCapture } from "./video.mjs";
import { createAndroidScrcpyOptions } from "./options.mjs";
import { AndroidRelay, encodeFrame } from "./relay.mjs";

const SERVER_HASH = "7e70323ba7f259649dd4acce97ac4fefbae8102b2c6d91e2e7be613fd5354be0";
const SERVER_PATH = "/data/local/tmp/ictl-scrcpy-3.3.3.jar";
// Browser SDK construction remains here; the device's behaviour is the Rust executor's (phone-use-android, via WASM).
import wasm from "../wasm.mjs";
export const { readBytes, runShell } = wasm;
function ensureOpen(target) {
  if (target.closed || target.abort.signal.aborted) throw new Error("Android connection cancelled");
}

// Pairing only. No executor or relay exists yet, so a failed video handshake
// can be retried without ever replaying device input. The caller constructs
// a new scid, stream and decoder on each attempt.
export async function startAndroidControl(target, supportsVideo, open, log) {
  const attempts = supportsVideo ? [true, true, false] : [false];
  for (const [index, video] of attempts.entries()) {
    ensureOpen(target);
    try {
      await open(video);
      ensureOpen(target);
      return;
    } catch (error) {
      const capture = target.video, client = target.scrcpy;
      target.video = null;
      target.scrcpy = null;
      try { capture?.close(); } finally { await client?.close(); }
      ensureOpen(target);
      if (!video) throw error;
      if (index === 0) {
        log("Android video startup retry");
        await new Promise(resolve => setTimeout(resolve, 120));
      } else {
        log("Android video fallback");
      }
    }
  }
}
export async function pairDevice({ registryApiUrl, token, target, log = () => {} }) {
  try {
    ensureOpen(target); log("Claiming usbmux interface");
    const connection = await target.selected.connect();
    ensureOpen(target); log("Claimed usbmux interface");
    log("Android authorization");
    const transport = await AdbDaemonTransport.authenticate({ serial: target.selected.serial, connection, credentialStore: new AdbWebCredentialStore("Phone Control") });
    target.adb = new Adb(transport);
    ensureOpen(target);
    const signal = target.abort.signal;
    const version = await target.adb.getProp("ro.build.version.sdk");
    ensureOpen(target);
    if (Number(version) < 26 || !Number.isFinite(Number(version))) throw new Error("当前 Android 控制需要 Android 8 或更高版本");
    const reader = typeof __ANDROID_WINDOW_READER__ === "string" && Number(version) >= 34 &&
      window.confirm(navigator.language.startsWith("zh")
        ? "允许在这台 Android 设备上临时运行 WindowReader 加速读取界面元素吗？它通过 USB 调试执行随此版本附带的 DEX，不安装应用。取消可继续使用系统读屏。"
        : "Allow the bundled WindowReader DEX to run temporarily over USB debugging for faster UI reads on this device? No app will be installed. Cancel to use Android's standard reader.");
    ensureOpen(target);
    const response = await fetch(new URL("./vendor/scrcpy-server-v3.3.3.bin", import.meta.url), { signal });
    if (!response.ok) throw new Error("无法读取 Android 控制组件");
    const server = new Uint8Array(await response.arrayBuffer());
    const hash = [...new Uint8Array(await crypto.subtle.digest("SHA-256", server))].map((n) => n.toString(16).padStart(2, "0")).join("");
    if (hash !== SERVER_HASH) throw new Error("Android 控制组件校验失败");
    ensureOpen(target);
    log("Android control startup");
    await startAndroidControl(target, AndroidVideoCapture.isSupported, async video => {
      const options = createAndroidScrcpyOptions({ video });
      const path = SERVER_PATH.replace(".jar", `-${options.value.scid}.jar`);
      await AdbScrcpyClient.pushServer(target.adb, new ReadableStream({ start(controller) { controller.enqueue(server); controller.close(); } }), path);
      ensureOpen(target);
      target.scrcpy = await AdbScrcpyClient.start(target.adb, path, options);
      ensureOpen(target);
      if (!target.scrcpy.controller) throw new Error("Android 输入控制通道不可用");
      void target.scrcpy.output.pipeTo(new WritableStream({ write() {} })).catch(() => {});
      if (video) {
        const stream = await target.scrcpy.videoStream;
        ensureOpen(target);
        target.video = new AndroidVideoCapture({ video: stream, controller: target.scrcpy.controller,
          // Transfer only the geometry needed for pre- and post-capture checks.
          readViewport: async abort => inputViewport(await runShell(target.adb, "dumpsys input | grep Viewport", abort, 3000)), signal });
        await target.video.ready(signal);
        log("Android video ready");
      }
    }, log);
    // The shared Android executor (phone-use-android, as a native node runs it) on this page's ADB, video and control
    const commands = new AndroidCommands({
      deviceId: target.hello.serialNumber, adb: target.adb, video: target.video, controller: target.scrcpy.controller,
      ...(reader && {
        windowReaderDex: __ANDROID_WINDOW_READER__,
        async openWindowReader(command, abort) {
          const process = await target.adb.subprocess.shellProtocol.spawn(command, abort);
          // An aborted ADB stream rejects exited, including a late spawn.
          process.exited.catch(() => {});
          if (abort.aborted || target.closed) {
            await process.kill();
            throw new Error("WindowReader cancelled");
          }
          return process;
        },
      }),
    });
    // The page's live view draws scrcpy's decoded video here, without the gateway; `view` maps its pixels
    if (target.video) {
      const video = target.video;
      target.session = {
        startLive: async (canvas, onSize, onEnd) => video.startLive(canvas, onSize, onEnd),
        stopLive: async () => video.stopLive(),
        get view() { return commands.view; },
      };
    }
    const url = apiUrl("/device/ws", registryApiUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    // The session token travels as a WebSocket subprotocol, not in the URL, so it
    // cannot end up in proxy or access logs. The gateway selects `ictl.relay`.
    const socket = new WebSocket(url, ["ictl.relay", `ictl.token.${token}`]);
    const relay = new AndroidRelay(socket, target.hello.serialNumber, (request, abort, lang) => commands.execute(request, abort, lang), { log, onClose: () => void closeDeviceRelayTarget(target) });
    target.relay = relay;
    socket.addEventListener("open", () => {
      if (target.closed) { relay.close(); return; }
      socket.send(encodeFrame(1, 0, target.hello)); log("Connected WebSocket relay");
    }, { once: true });
    void target.adb.disconnected.then(() => relay.close(), () => relay.close());
    void target.scrcpy.exited.then(() => relay.close(), () => relay.close());
    await relay.ready;
    ensureOpen(target);
    log("Android ready");
    return { relay };
  } catch (error) {
    await closeDeviceRelayTarget(target);
    throw error;
  }
}
export async function closeDeviceRelayTarget(target) {
  target.closed = true; target.session = null;
  target.abort.abort(); target.relay?.close(); target.video?.close();
  await Promise.allSettled([target.device?.close(), target.adb?.close(), target.scrcpy?.close()]);
}
