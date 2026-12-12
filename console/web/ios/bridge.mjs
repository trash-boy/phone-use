import { apiUrl } from "../mount.mjs";
// iPhone/iPad in the page (v2, docs/v2-browser-stack.md): WebUSB → usbmux → lockdown pairing → CoreDevice
// tunnel → services, all in Rust/WASM (`IosDevice`/`IosSession`, console/wasm/src/ios, platforms/ios).
// The gateway only sends phone_use_protocol requests (frame 14) and receives responses (frame 15), as for Android
// and HarmonyOS; no usbmux byte crosses the WAN.
import wasm from "../wasm.mjs";
import { healthPublisher } from "./health.mjs";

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
    return { ok: true };
  } catch (error) {
    const reason = error?.message || String(error);
    log("Developer disk image not mounted", reason);
    return { ok: false, error: reason };
  }
}

function ensureOpen(target) {
  if (target.closed) throw new Error("连接已取消");
}

function sendEvent(socket, deviceId, event) {
  if (socket.readyState === 1) socket.send(encodeFrame(17, 0, { deviceId, event }));
}

const sha256 = async (bytes) =>
  [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))].map((b) => b.toString(16).padStart(2, "0")).join("");

/** The WebDriverAgent runner signed for this phone by the gateway (`wdaSign`, up to ~5 min the first time), as
 * `{bundleId, teamId, expiresMs, bytes()}` */
async function signedRunner(relay, { registryApiUrl, token, force = false }) {
  let signed;
  try {
    signed = await relay.service({ service: "wdaSign", ...(force ? { force: true } : {}) });
  } catch (error) {
    const message = error?.message || String(error);
    if (message.startsWith("apple_signin_required")) {
      throw new Error("iOS 26 及以下需要先登录 Apple ID 给 WebDriverAgent 签名：在「设备」页的 Apple ID 里登录后重新连接");
    }
    throw new Error(`WebDriverAgent 签名失败：${message}`);
  }
  return {
    bundleId: signed.bundleId,
    teamId: signed.bundleId.split(".").pop(),
    expiresMs: Date.parse(signed.expiresAt),
    async bytes() {
      const response = await fetch(apiUrl(signed.url, registryApiUrl), { headers: { Authorization: `Bearer ${token}` } });
      if (!response.ok) throw new Error(`下载 WebDriverAgent 失败：HTTP ${response.status}`);
      const bytes = new Uint8Array(await response.arrayBuffer());
      if (signed.sha256 && (await sha256(bytes)) !== signed.sha256) throw new Error("下载的 WebDriverAgent 校验失败");
      return bytes;
    },
  };
}

export const WDA_ENV = { USE_IP: "127.0.0.1" };

/** iOS 17–26: developer disk image, WebDriverAgent signed by the gateway, installed when missing or older than the
 * gateway's signature, started in the background (or the running one adopted). Returns the runner's bundle id */
export async function prepareWda({ setup, relay, registryApiUrl, token, progress, log, onDdi = () => {} }) {
  progress("mounting", "正在挂载开发者镜像");
  onDdi(await ensureDeveloperImage(setup, relay, log));
  progress("signing", "正在准备 WebDriverAgent 签名（首次可能需要几分钟）");
  let runner = await signedRunner(relay, { registryApiUrl, token });
  const install = async (why) => {
    progress("installing", `正在安装 WebDriverAgent（${why}）`);
    const bytes = await runner.bytes();
    await setup.installIpa(bytes, (f) => progress("installing", `正在安装 WebDriverAgent ${Math.round(f * 100)}%`));
  };
  const app = await setup.appInstalled(runner.bundleId, { teamId: runner.teamId });
  let installed = false;
  if (!app.installed) {
    await install("首次安装");
    installed = true;
  } else if (!app.profile || app.profile.expiresMs + 60_000 < runner.expiresMs) {
    await install("签名已更新");
    installed = true;
  }
  if (!installed) {
    const running = await setup.processes(runner.bundleId).catch(() => []);
    if (running.length) {
      log("Adopted running WebDriverAgent", String(running[0].pid));
      return runner.bundleId;
    }
  }
  progress("launching", "正在启动 WebDriverAgent");
  try {
    await setup.launchInBackground(runner.bundleId, WDA_ENV);
  } catch (error) {
    if (installed) {
      throw new Error(
        `启动 WebDriverAgent 失败：${error?.message || error}。第一次安装的话，请在手机「设置 › 通用 › VPN 与设备管理」里信任你的 Apple ID 开发者，然后重新连接`,
      );
    }
    // an installed runner the phone refuses: most likely its certificate was revoked. Sign again once
    log("WebDriverAgent launch refused, re-signing", error?.message || String(error));
    runner = await signedRunner(relay, { registryApiUrl, token, force: true });
    await install("重新签名");
    try {
      await setup.launchInBackground(runner.bundleId, WDA_ENV);
    } catch (again) {
      throw new Error(
        `启动 WebDriverAgent 失败：${again?.message || again}。请在手机「设置 › 通用 › VPN 与设备管理」里信任你的 Apple ID 开发者，然后重新连接`,
      );
    }
  }
  return runner.bundleId;
}

export async function pairDevice({ registryApiUrl, token, target, log = () => {} }) {
  try {
    ensureOpen(target);
    target.ios.onStatus((text) => log(text));
    log("Claiming usbmux interface");
    // Pairs if needed (the phone shows "Trust This Computer"); no control session yet: which one depends on iOS
    const setup = await target.ios.openSetup({});
    target.setup = setup;
    ensureOpen(target);
    const info = await target.ios.info();
    const major = Number.parseInt(String(info.productVersion || setup.productVersion || "0"), 10) || 0;
    log("Claimed usbmux interface", `${info.name || ""} iOS ${info.productVersion || ""}`.trim());
    if (major && major < 17) throw new Error(`这台设备是 iOS ${info.productVersion}，需要 iOS 17 及以上`);
    const url = apiUrl("/device/ws", registryApiUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    // The session token travels as a WebSocket subprotocol, not in the URL.
    const socket = new WebSocket(url, ["ictl.relay", `ictl.token.${token}`]);
    const relay = new AndroidRelay(
      socket,
      target.hello.serialNumber,
      (request, abort) => (target.session ? target.session.execute(request, abort) : Promise.reject(new Error("iPhone 还在准备"))),
      { log, onClose: () => void closeDeviceRelayTarget(target) },
    );
    target.relay = relay;
    target.socket = socket;
    socket.addEventListener("open", () => {
      if (target.closed) { relay.close(); return; }
      socket.send(encodeFrame(1, 0, { ...target.hello, udid: info.udid, productVersion: info.productVersion, name: info.name }));
      log("Connected WebSocket relay");
    }, { once: true });
    await relay.ready;
    ensureOpen(target);
    const deviceId = target.hello.serialNumber;
    const progress = (step, message) => {
      log(message);
      const state = step === "launching" || step === "connecting" ? "wda_starting" : step === "pin" ? "needs_automation_pin" : "setup";
      sendEvent(socket, deviceId, { type: "state", state, message });
    };
    let ddi = { ok: false, error: "Developer disk image has not been checked" };
    if (major >= 27) {
      await setup.close();
      target.setup = null;
      const session = await target.ios.openSession({});
      target.session = session;
      ensureOpen(target);
      progress("mounting", "正在检查开发者镜像");
      ddi = await ensureDeveloperImage(session, relay, log);
    } else {
      const bundleId = await prepareWda({ setup, relay, registryApiUrl, token, progress, log, onDdi: (health) => { ddi = health; } });
      ensureOpen(target);
      await setup.close();
      target.setup = null;
      progress("connecting", "正在连接 WebDriverAgent");
      target.session = await openWdaSession(target.ios, {
        progress, log, isClosed: () => target.closed,
        restart: wdaRestartWorker({ ios: target.ios, bundleId, isClosed: () => target.closed }),
      });
    }
    ensureOpen(target);
    const publish = healthPublisher((event) => {
      if (!target.closed) sendEvent(socket, deviceId, {
        ...event, detail: { ...event.detail, name: info.name || null, productVersion: info.productVersion || null },
      });
    }, ddi, { announceReady: true });
    // Includes the current status and subsequent maintenance/request health changes.
    installDeveloperImageRetry(target.session, ddi, async () => {
      ensureOpen(target);
      const retrySetup = await target.ios.openSetup();
      try { return await ensureDeveloperImage(retrySetup, relay, log); }
      finally { await retrySetup.close(); }
    }, publish);
    await target.session.onHealth(publish);
    const health = publish(await target.session.status());
    log(health.type === "ready" ? "iOS control ready" : "iOS control degraded", health.message || "");
    const pairRecord = info.udid ? await getPairRecord(info.udid) : undefined;
    return { relay, pairRecord };
  } catch (error) {
    try {
      if (target.socket) sendEvent(target.socket, target.hello.serialNumber, { type: "state", state: "failed", message: String(error?.message || error).slice(0, 500) });
    } catch {}
    await closeDeviceRelayTarget(target);
    throw error;
  }
}

/** Human Retry owns the DDI prerequisite too. Keep the health publisher's DDI object current. */
export function installDeveloperImageRetry(session, ddi, mount, publish) {
  const retry = session.retryWda.bind(session);
  let pending;
  session.retryWda = () => pending ??= (async () => {
    if (!ddi.ok) {
      Object.assign(ddi, await mount());
      if (!ddi.ok) { publish(await session.status()); throw new Error(ddi.error); }
      delete ddi.error;
    }
    const result = await retry();
    publish(await session.status());
    return result;
  })().finally(() => { pending = null; });
}

/** The WDA control session (iOS 17–26), once WDA answers. While it doesn't, `progress` tells why (after a restart
 * the phone asks for its passcode to enable UI Automation); gives up after `waitMs` */
export async function openWdaSession(ios, { progress, log, isClosed = () => false, waitMs = 180_000, restart }) {
  const session = await ios.openSession({ wda: { readyWaitMs: 20_000, restart } });
  // The host supervisor owns the wait/restart budget and must remain observable, including Failed/Retry.
  if (restart) return session;
  const deadline = Date.now() + waitMs;
  let last = "";
  for (;;) {
    const status = await session.status();
    if (status?.state === "ready") return session;
    if (isClosed()) {
      await session.close().catch(() => {});
      throw new Error("连接已取消");
    }
    const message =
      status?.deviceState === "needs_automation_pin"
        ? "请在手机上输入锁屏密码，允许「UI 自动化」（手机重启后需要一次）"
        : `等待 WebDriverAgent 就绪${status?.error ? `：${status.error}` : ""}`;
    if (message !== last) {
      progress(status?.deviceState === "needs_automation_pin" ? "pin" : "launching", message);
      last = message;
    }
    if (Date.now() > deadline) {
      await session.close().catch(() => {});
      throw new Error(`WebDriverAgent 没有就绪：${status?.error || "超时"}`);
    }
    log("WebDriverAgent not ready yet", status?.error || status?.state || "");
    await new Promise((r) => setTimeout(r, 1000));
    await session.prepare(5000).catch(() => false);
  }
}

// One supervisor attempt. The setup worker owns its tunnel and late cleanup even when its subscriber closes.
// It never receives a command or input to replay and does not call prepareWda/signing again.
export function wdaRestartWorker(options) {
  let pending = null;
  return async (signal) => {
    // A timed-out subscriber cannot create another physical worker while the old Promise cleans up.
    while (pending) await pending.catch(() => {});
    if (signal?.aborted || options.isClosed?.()) throw new Error("WDA restart cancelled");
    const work = restartWda({ ...options, signal });
    pending = work;
    try { return await work; } finally { if (pending === work) pending = null; }
  };
}

export async function restartWda({ ios, bundleId, signal, isClosed = () => false }) {
  const hostClosed = isClosed;
  isClosed = () => hostClosed() || signal?.aborted;
  if (isClosed()) throw new Error("WDA host closed");
  const setup = await ios.openSetup({});
  try {
    if (isClosed()) throw new Error("WDA host closed");
    const processes = await setup.processes(bundleId);
    for (const process of processes) {
      if (isClosed()) throw new Error("WDA host closed");
      await setup.signal(process.pid, 9);
    }
    if (isClosed()) throw new Error("WDA host closed");
    await setup.launchInBackground(bundleId, WDA_ENV);
  } finally {
    await setup.close();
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
  const setup = target.setup;
  target.setup = null;
  try { await setup?.close(); } catch {}
  if (target.ios) {
    try { await target.ios.disconnect(); } catch {}
  } else if (target.device?.opened) {
    try { await target.device.close(); } catch {}
  }
}
