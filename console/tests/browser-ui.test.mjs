import test, { before, after } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";
import { createServer, preview } from "vite";
import { toPhonePoint, pointerCommand } from "../web/interaction.mjs";

import { fleetFaultCases } from './fixtures/fleet-fault-cases.mjs';

let browser, dev, built, base, builtBase;
let streamFixtureBytes;
const root = new URL("..", import.meta.url).pathname;
const fixturePage = `<!doctype html>
<html lang="zh-CN">
  <head><link rel="stylesheet" href="/web/styles.css"></head>
  <body>
    <div id="root"></div>
    <script type="module" src="/__test__/fixture.mjs"></script>
  </body>
</html>`;
const fixtureScript = await readFile(
  new URL("./fixtures/browser-console.mjs", import.meta.url),
  "utf8",
);

before(async () => {
  const chrome =
    process.env.CHROME_BIN ||
    (process.platform === "darwin"
      ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
      : undefined);
  browser = await chromium.launch({
    headless: true,
    ...(chrome && existsSync(chrome) ? { executablePath: chrome } : {}),
  });
  dev = await createServer({
    root,
    configFile: new URL("../vite.config.mjs", import.meta.url).pathname,
    server: { host: "127.0.0.1", port: 0, strictPort: false },
    plugins: [
      {
        name: "explicit-browser-fixture",
        configureServer(server) {
          server.middlewares.use((req, res, next) => {
            if (req.url?.endsWith('/preview/mjpeg/browser-fixture') && streamFixtureBytes) {
              res.writeHead(200, { 'Content-Type': 'multipart/x-mixed-replace; boundary=fixture', 'Cache-Control': 'no-store' });
              // Keep this response's frame: a finished test clears streamFixtureBytes while the timer may still fire.
              const frame = streamFixtureBytes;
              const write = () => res.write(Buffer.concat([Buffer.from(`--fixture\r\nContent-Type: image/jpeg\r\nContent-Length: ${frame.length}\r\n\r\n`), frame, Buffer.from('\r\n')]));
              write(); const timer = setInterval(write, 100);
              res.on('close', () => clearInterval(timer));
              return;
            }
            if (req.url === "/__test__/fixture.mjs") {
              res.setHeader("Content-Type", "text/javascript");
              res.end(fixtureScript);
              return;
            }
            const attached = req.url === "/console/session/fixture-local" || req.url === "/console/connect";
            if (req.url !== "/__test__/console.html" && !attached) return next();
            res.setHeader("Content-Type", "text/html");
            res.end(attached
              ? fixturePage.replace('<head>', '<head><script>window.__PHONE_USE_CONSOLE__=true;</script>')
              : fixturePage);
          });
        },
      },
    ],
  });
  await dev.listen();
  base = `http://127.0.0.1:${dev.httpServer.address().port}`;
  built = await preview({
    root,
    configFile: new URL("../vite.config.mjs", import.meta.url).pathname,
    preview: { host: "127.0.0.1", port: 0, strictPort: false },
  });
  builtBase = `http://127.0.0.1:${built.httpServer.address().port}`;
});
after(async () => {
  await browser?.close();
  await dev?.close();
  if (built) await new Promise((resolve) => built.httpServer.close(resolve));
});
async function pageFor(t, fixture = true, { login = true, clock = false, reducedMotion = false, noPlanner = false } = {}) {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 1100 },
  });
  // Configuration can load before the login form. Set the fixture's backend before navigation.
  if (noPlanner) await page.addInitScript(()=>{window.fixtureNoPlanner=true;});
  // Install before navigation: every WASM performance.now stamp must use this clock.
  if (clock) await page.clock.install();
  if (reducedMotion) await page.emulateMedia({ reducedMotion: 'reduce' });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(
      errors,
      [],
      "browser must have no uncaught runtime errors",
    );
  });
  if (!fixture)
    await page.route("**/api/config", (route) =>
      route.fulfill({ json: { backend: "cc", aiReady: false, model: "sonnet", models: ["opus", "sonnet", "haiku"] } }),
    );
  await page.goto(fixture ? base + "/__test__/console.html" : builtBase + "/");
  await page.locator("#access-token").waitFor();
  if (login) await signIn(page);
  return page;
}
async function signIn(page, token = "explicit-fixture-controller") {
  await page.locator("#access-token").fill(token);
  await page.getByRole("button", { name: "进入", exact: true }).click();
  await page.locator(".topbar").waitFor();
}
const statusText = (page) => page.locator(".topbar .status-pill").textContent();
async function waitForStatus(page, text) {
  await page.waitForFunction((text) => document.querySelector(".topbar .status-pill")?.textContent.includes(text), text);
}
async function openTab(page, name) {
  await page.getByRole("tab", { name, exact: false }).click();
}
async function disconnect(page) {
  await openTab(page, "设备");
  await page.getByRole("button", { name: "断开连接", exact: true }).click();
  await openTab(page, "任务");
}
async function connect(page, platform = "ios", capture = true) {
  const label = { ios: "连接 iPhone", android: "连接 Android", harmony: "连接 HarmonyOS" }[platform];
  await page.getByRole("button", { name: label, exact: true }).click();
  await waitForStatus(page, "可以控制");
  if (capture && platform === "ios") {
    await page.getByRole('button', {name: '刷新屏幕', exact: true}).click();
    await page.waitForFunction(() => document.querySelector('.phone-frame')?.dataset.frameState === 'fresh');
    const review = page.getByRole('button', {name:'已核对新画面',exact:true});
    if (await review.isVisible()) await review.click();
    await waitForScreenReady(page);
  }
}
async function waitForScreenReady(page) {
  await page.waitForFunction(() => {
    const frame = document.querySelector('.phone-frame[data-frame-state="fresh"][data-input-state="ready"]');
    const image = frame?.querySelector('img.phone-screen:not([hidden])');
    return image?.complete && image.naturalWidth > 0 && image.getBoundingClientRect().height > 0;
  });
}
async function pausedScreen(t) {
  const page = await pageFor(t, true, { clock: true, reducedMotion: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await connect(page);
  // Freeze wall time independently of runner speed, then capture a current observation.
  // Connected on-demand observations stay valid; cached/unrefreshed stamps are tested separately.
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 60_000));
  const stamp = await page.locator('.phone-frame').getAttribute('data-frame-stamp');
  const source = await page.locator('img.phone-screen').getAttribute('src');
  await page.getByRole('button', { name: '刷新屏幕', exact: true }).click();
  await page.waitForFunction(({ stamp, source }) => {
    const frame = document.querySelector('.phone-frame');
    const image = frame?.querySelector('img.phone-screen');
    return frame?.dataset.frameStamp !== stamp && frame?.dataset.frameState !== 'loading'
      && image?.getAttribute('src') !== source && image?.complete && image.naturalWidth > 0;
  }, { stamp, source });
  await page.clock.runFor(20); // Publish the decoded frame through the 50Hz input tick.
  await waitForScreenReady(page);
  await page.locator('.phone-frame[data-dispatch-state="idle"]').waitFor();
  return page;
}
async function screenPoint(page) {
  const box = await page.locator('img.phone-screen').boundingBox();
  assert.ok(box && box.width > 0 && box.height > 0, 'the retained picture must remain visible');
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}
async function assertNoHorizontalOverflow(page) {
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true);
  assert.equal(await page.locator('.stage').evaluate(node => node.scrollWidth <= node.clientWidth), true,
    'input feedback must not create an internal horizontal scrollbar either');
}

test("production bootstrap gates on the access token, then offers every platform with honest offline controls", async (t) => {
  const page = await pageFor(t, false, { login: false });
  assert.equal(await page.getByRole("button", { name: "进入", exact: true }).isDisabled(), true);
  await signIn(page);
  await page.getByText("Claude 暂不可用，请检查 CC 桥接服务", { exact: true }).waitFor();
  assert.equal(await page.locator(".phone-screen").count(), 0);
  for (const name of ["连接 iPhone", "连接 Android", "连接 HarmonyOS"])
    assert.equal(await page.getByRole("button", { name, exact: true }).isEnabled(), true);
  assert.equal(await page.getByRole("button", { name: "主屏幕", exact: true }).count(), 0);
  assert.equal(await page.locator("#task-model").isDisabled(), true);
  await page.getByRole("button", { name: "回到主屏幕", exact: false }).click();
  assert.equal(
    await page.locator("#task-instruction").inputValue(),
    "回到主屏幕",
  );
  assert.equal(await page.locator("#task-instruction").isDisabled(), true);
  assert.equal(await page.getByRole('button', {name:'发送', exact:true}).isDisabled(), true);
});

test("a rejected access token stays on the login screen; an accepted one is used for the device session", async (t) => {
  const page = await pageFor(t, true, { login: false });
  await page.evaluate(() => (fixture.rejectToken = true));
  await page.locator("#access-token").fill("wrong-token");
  await page.getByRole("button", { name: "进入", exact: true }).click();
  await page.getByText("访问令牌无效", { exact: false }).waitFor();
  assert.equal(await page.locator(".topbar").count(), 0);
  await page.evaluate(() => (fixture.rejectToken = false));
  await signIn(page, "explicit-fixture-controller");
  assert.deepEqual(await page.evaluate(() => fixture.tokens), ["Bearer wrong-token", "Bearer explicit-fixture-controller"]);
  await connect(page, "android");
  const created = await page.evaluate(() => fixture.calls.find((c) => c.url?.endsWith("/api/sessions") && c.method === "POST"));
  assert.ok(created, "connecting creates a gateway session");
});

test("the external AI dialog shows masked commands and copies the full global and per-session commands", async (t) => {
  const page = await pageFor(t);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"], { origin: base });
  await page.getByRole("button", { name: "连接外部 AI", exact: true }).first().click();
  const dialog = page.getByRole("dialog", { name: "连接外部 AI", exact: true });
  await dialog.waitFor();
  const shown = await dialog.textContent();
  assert.match(shown, /claude mcp add --transport http phone 'http:\/\/127\.0\.0\.1:\d+\/mcp'/);
  assert.doesNotMatch(shown, /explicit-fixture-controller/);
  await dialog.getByRole("button", { name: "复制命令" }).first().click();
  await dialog.getByRole("button", { name: "已复制" }).waitFor();
  assert.match(await page.evaluate(() => navigator.clipboard.readText()), /\/mcp' --header 'Authorization: Bearer explicit-fixture-controller'$/);
  assert.equal(await dialog.getByRole("button", { name: "复制命令" }).last().isDisabled(), true);
  await page.keyboard.press("Escape");
  await connect(page, "android");
  await page.getByRole("button", { name: "连接外部 AI", exact: true }).first().click();
  assert.match(await dialog.textContent(), /\/api\/sessions\/session-1\/mcp/);
  assert.doesNotMatch(await dialog.textContent(), /explicit-fixture-token/);
  await dialog.getByRole("button", { name: "复制命令" }).last().click();
  await page.waitForFunction(async () => (await navigator.clipboard.readText()).includes("explicit-fixture-token"));
  assert.match(await page.evaluate(() => navigator.clipboard.readText()), /\/api\/sessions\/session-1\/mcp' --header 'Authorization: Bearer explicit-fixture-token'$/);
});

test("phone layout puts the screen above a tabbed bottom sheet without horizontal overflow", async (t) => {
  const page = await pageFor(t);
  await page.setViewportSize({ width: 390, height: 844 });
  await connect(page);
  await page.waitForFunction(() => getComputedStyle(document.querySelector('.stage')).flexBasis === '58%');
  const stage = await page.locator(".stage").boundingBox();
  const panel = await page.locator(".panel").boundingBox();
  assert.ok(stage.y < panel.y, "stage must sit above the panel on phones");
  assert.ok(panel.y + panel.height <= 844 + 1, "panel must stay inside the viewport");
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true);
  const screen = await page.locator(".phone-screen").boundingBox();
  assert.ok(screen.height > 150, "the phone screen keeps a usable size");
  await openTab(page, "MCP 活动");
  await page.getByRole("heading", { name: "外部 AI 实时调用", exact: true }).waitFor();
  await page.getByRole("button", { name: "展开面板", exact: true }).click();
  await page.waitForFunction(() => getComputedStyle(document.querySelector('.stage')).flexBasis === '30%');
  const expanded = await page.locator(".panel").boundingBox();
  assert.ok(expanded.y < panel.y, "expanding the sheet gives the panel more room");
});

test("a remembered token survives a reload; chat has a named log, one composer and a keyboard skip link", async (t) => {
  const page = await pageFor(t, true, { login: false });
  await page.locator("#access-token").fill("explicit-fixture-controller");
  await page.getByText("在此浏览器记住令牌", { exact: true }).click();
  await page.getByRole("button", { name: "进入", exact: true }).click();
  await page.locator(".topbar").waitFor();
  await page.reload();
  await page.locator(".topbar").waitFor();
  assert.equal(await page.locator("#access-token").count(), 0);
  assert.equal(await page.getByRole('region', {name:'与手机对话',exact:true}).count(), 1);
  assert.equal(await page.getByRole('log', {name:'聊天记录'}).count(), 1);
  assert.equal(await page.getByRole('form', {name:'发送消息'}).count(), 1);
  assert.equal(await page.getByLabel('消息',{exact:true}).count(), 1);
  await page.keyboard.press('Tab');
  const skip = page.getByRole('link', {name:'跳到工作台',exact:true});
  assert.equal(await skip.evaluate(node => node === document.activeElement), true);
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('main').evaluate(node => node === document.activeElement), true);
  await openTab(page, "设备");
  await page.getByRole("button", { name: "退出登录", exact: true }).click();
  await page.locator("#access-token").waitFor();
  assert.equal(await page.evaluate(() => localStorage.getItem("phone-use.access-token")), null);
});

test("desktop agent workspace shows execution above a composer reachable in the first viewport", async (t) => {
  const page = await pageFor(t);
  await page.setViewportSize({ width: 1440, height: 900 });
  const history = await page.getByRole("log", { name: "聊天记录", exact: true }).boundingBox();
  const composer = await page.getByRole("form", { name: "发送消息", exact: true }).boundingBox();
  assert.ok(history.y < composer.y, "execution should precede the docked task input");
  assert.ok(composer.y + composer.height <= 900, "task input should fit the first desktop viewport");
});

test("a full composer cannot cover Stop when attachments, options and enlarged text fill the workspace", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  const png = Buffer.from(await page.evaluate(() => {
    const canvas = document.createElement("canvas"); canvas.width = 16; canvas.height = 16;
    return canvas.toDataURL("image/png").split(",")[1];
  }), "base64");
  await page.getByLabel("添加任务图片").setInputFiles(Array.from({ length: 6 }, (_, i) => ({
    name: `reference-${i}.png`, mimeType: "image/png", buffer: png,
  })));
  await page.waitForFunction(() => document.querySelectorAll(".image-thumbnails img").length === 6);
  await page.locator(".task-options summary").click();
  await page.locator("#task-instruction").fill("查看设备");
  await page.locator("#task-instruction").evaluate(node => node.style.height = "260px");
  await page.waitForFunction(() => !document.querySelector(".send-button").disabled);
  await page.locator(".composer").evaluate(form => form.requestSubmit());
  await page.getByText("这一步需要你的确认", { exact: true }).waitFor();
  for (const state of [
    { width: 932, height: 430, font: "14px" },
    { width: 1440, height: 900, font: "28px" },
  ]) {
    await page.setViewportSize({ width: state.width, height: state.height });
    await page.evaluate(font => { document.documentElement.style.fontSize = font; window.scrollTo(0, 0); }, state.font);
    const stop = page.getByRole("button", { name: "停止任务", exact: true });
    assert.equal(await stop.evaluate(node => {
      const r = node.getBoundingClientRect();
      return document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2)?.closest("button") === node;
    }), true, "Stop must remain visible and receive pointer events");
  }
  await page.getByRole("button", { name: "停止任务", exact: true }).click();
  await page.getByText("任务已停止", { exact: false }).waitFor();
  assert.equal(await page.getByText("任务已停止", { exact: true }).count(), 1);
});

test("empty device guidance is not clipped by a phone frame at enlarged text sizes", async (t) => {
  const page = await pageFor(t);
  await connect(page, "ios", false);
  await page.evaluate(() => document.documentElement.style.fontSize = "28px");
  for (const viewport of [{ width: 932, height: 430 }, { width: 1440, height: 900 }]) {
    await page.setViewportSize(viewport);
    assert.equal(await page.locator(".empty-phone").evaluate(node => {
      const text = node.getBoundingClientRect();
      const frame = node.closest(".phone-frame").getBoundingClientRect();
      return text.top >= frame.top && text.bottom <= frame.bottom;
    }), true, "empty-state text must fit its container");
  }
});

test("mobile workspace keeps controls reachable and long confirmation content inside the viewport", async (t) => {
  const page = await pageFor(t);
  await page.setViewportSize({ width: 375, height: 812 });
  await connect(page, "android");
  await page.locator("#task-instruction").fill("检查设备");
  await page.getByRole("button", { name: "发送", exact: false }).click();
  await page.getByText("这一步需要你的确认", { exact: true }).waitFor();
  await page.evaluate(() => {
    fixture.state.task.confirmation.args.text = "https://example.test/" + "long-token".repeat(60);
    fixture.state.task.steps[0].reason = "检查目标：" + "long-token".repeat(60);
  });
  await page.waitForFunction(() => document.querySelector(".confirmation pre").textContent.includes("long-token"));
  for (const viewport of [{ width: 375, height: 812 }, { width: 812, height: 375 }, { width: 932, height: 430 }]) {
    await page.setViewportSize(viewport);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true);
    for (const label of ["停止任务", "确认这一步", "拒绝并停止", "刷新屏幕"]) {
      const box = await page.getByRole("button", { name: label, exact: true }).boundingBox();
      assert.ok(box.width >= 44 && box.height >= 44, `${label} must have a comfortable touch target`);
    }
  }
  await page.getByRole("button", { name: "停止任务", exact: true }).click();
  await page.getByText("任务已停止", { exact: false }).waitFor();
  assert.equal(await page.getByText("任务已停止", { exact: true }).count(), 1);
});

test("Android preview guidance only advertises available controls", async (t) => {
  const page = await pageFor(t);
  await connect(page, "android");
  assert.equal(await page.getByRole("button", { name: "实时画面", exact: true }).count(), 0);
  assert.doesNotMatch(await page.locator(".stage").textContent(), /实时画面/);
});

test("Rust gestures preserve letterbox mapping and use device-point bounds", () => {
  const rect = { left: 20, top: 10, width: 200, height: 200 };
  assert.deepEqual(toPhonePoint(120, 110, rect, 100, 200), { x: 50, y: 100 });
  assert.equal(toPhonePoint(25, 110, rect, 100, 200), null);
  const start = { point: { x: 1, y: 2 }, x: 0, y: 0, time: 0 };
  assert.equal(
    pointerCommand(start, { point: { x: 1, y: 2 }, x: 0, y: 0, time: 20000 })
      .args.seconds,
    10,
  );
  assert.equal(
    pointerCommand(start, { point: { x: 4, y: 5 }, x: 20, y: 20, time: 300 })
      .tool,
    "phone_tap",
  );
});

test("iPhone readiness gate keeps controls disabled until the phone is ready", async (t) => {
  const page = await pageFor(t);
  await page.evaluate(() => (fixture.state.daemon.state.state = "needs_trust"));
  await page.getByRole("button", { name: "连接 iPhone", exact: true }).click();
  await waitForStatus(page, "WDA 准备中");
  assert.equal(
    await page
      .getByRole("button", { name: "主屏幕", exact: true })
      .isDisabled(),
    true,
  );
  await page.evaluate(() => (fixture.state.daemon.state.state = "ready"));
  await page.waitForFunction(
    () => !document.querySelector(".hardware-buttons button").disabled,
  );
  const choices = await page.evaluate(() =>
    fixture.calls.filter((c) => c.choose),
  );
  assert.equal(choices.length, 1);
  assert.equal(choices[0].active, true);
});

test("Android ready UI provides back control and excludes Apple setup", async (t) => {
  const page = await pageFor(t);
  await connect(page, "android");
  assert.equal(
    await page.getByRole("button", { name: "返回", exact: true }).isEnabled(),
    true,
  );
  assert.equal(await page.locator(".setup-transcript").count(), 0);
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.waitForFunction(() =>
    fixture.calls.some((c) => c.body?.args?.button === "back"),
  );
});

test("recovering task shows the waiting message, uncertain step and usable Stop control", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: "task", instruction: "Inspect fixture screen", state: "recovering", confirmation: null,
      message: "正在等待 WDA 恢复，最多 120 秒。",
      steps: [{ id: "step", tool: "phone_tap", reason: "Inspect fixture target", state: "uncertain" }],
    };
  });
  await page.getByText("正在等待设备恢复", { exact: false }).waitFor();
  await page.getByText("正在等待 WDA 恢复，最多 120 秒。", { exact: true }).waitFor();
  await page.locator(".operation-card summary").click();
  assert.equal(await page.locator(".step-state").textContent(), "结果不确定");
  assert.equal(await page.locator("#task-instruction").isDisabled(), false);
  await page.getByRole("button", { name: "停止任务", exact: true }).click();
  await page.waitForFunction(() => document.querySelector(".chat-message.system")?.textContent.includes("任务已停止"));
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith("/stop")).length), 1);
});

test("running task accepts a goal update and shows the remaining plan", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: "task", instruction: "打开设置", state: "executing", confirmation: null, timings: {},
      plan: [{ tool: "phone_type_text", reason: "输入" }, { tool: "phone_wait_for", reason: "等待" }],
      steps: [
        { id: "step", tool: "phone_tap", reason: "点搜索框", state: "succeeded", planned: false },
        { id: "step-2", tool: "phone_press_button", reason: "回到主屏幕", state: "executing", planned: true },
      ],
    };
  });
  await page.locator('.operation-card summary').click();
  assert.match(await page.locator(".step-list li").nth(1).textContent(), /连续执行/);
  assert.doesNotMatch(await page.locator(".step-list li").nth(0).textContent(), /连续执行/);
  await page.locator("#task-instruction").fill("改为打开时钟");
  await page.getByRole("button", { name: "发送", exact: true }).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.url?.endsWith('/messages') && c.body?.instruction === '改为打开时钟'));
  await page.getByText('改为打开时钟', {exact:true}).waitFor();
  assert.equal(await page.locator('#task-instruction').inputValue(), '');
});

test("a failed task offers Continue, which starts a resuming task with the same model and auto-confirm", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: "task", instruction: "打开设置并搜索蓝牙", model: "fixture/other", autoConfirm: true, state: "failed",
      error: "连续 6 步操作后屏幕都没有变化", confirmation: null, steps: [],
    };
  });
  await page.getByRole("button", { name: "继续任务", exact: true }).click();
  await page.waitForFunction(() => fixture.calls.some((c) => c.url?.endsWith("/messages") && c.method === "POST"));
  const body = await page.evaluate(() => fixture.calls.filter((c) => c.url?.endsWith("/messages")).at(-1).body);
  assert.match(body.instruction, /继续完成上一个任务：打开设置并搜索蓝牙/);
  assert.match(body.instruction, /上次结束原因：连续 6 步操作后屏幕都没有变化/);
  assert.equal(body.model, "fixture/other");
  assert.equal(body.autoConfirm, true);
});

test("model selection, confirmation details and Stop remain independent of held confirm request", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.locator(".task-options summary").click();
  await page.locator("#task-model").selectOption("fixture/other");
  await page.locator("#task-instruction").fill("发送前确认");
  await page.getByRole("button", { name: "发送", exact: false }).click();
  await page.getByText("这一步需要你的确认", { exact: true }).waitFor();
  assert.equal(await page.locator("#task-model").isDisabled(), true);
  assert.equal(
    await page
      .getByRole("button", { name: "主屏幕", exact: true })
      .isDisabled(),
    true,
  );
  assert.match(
    await page.locator(".confirmation pre").textContent(),
    /"submit": true/,
  );
  assert.match(await page.locator('.ai-notice').textContent(), /fixture\/other/);
  await page.evaluate(() => (fixture.holdConfirm = true));
  await page.getByRole("button", { name: "确认这一步", exact: true }).click();
  await page.waitForFunction(() =>
    fixture.calls.some((c) => c.url?.endsWith("/confirm")),
  );
  assert.equal(
    await page
      .getByRole("button", { name: "停止任务", exact: true })
      .isEnabled(),
    true,
  );
  await page.getByRole("button", { name: "停止任务", exact: true }).click();
  await page.waitForFunction(() =>
    document.querySelector(".chat-message.system")?.textContent.includes("任务已停止"),
  );
  assert.equal(
    await page.evaluate(
      () => fixture.calls.filter((c) => c.url?.endsWith("/stop")).length,
    ),
    1,
  );
  await page.evaluate(() => fixture.releaseConfirm());
  await page.waitForTimeout(50);
  assert.match(await page.locator(".chat-message.system").textContent(), /任务已停止/);
});

test('double Escape stops only the current gateway task and ignores key repeat', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.locator('#task-instruction').fill('Inspect fixture');
  await page.getByRole('button', {name:'发送', exact:true}).click();
  await page.getByText('这一步需要你的确认', {exact:true}).waitFor();
  const stops = () => page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/stop')).length);
  await page.keyboard.down('Escape');
  await page.keyboard.down('Escape');
  await page.keyboard.up('Escape');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Escape');
  assert.equal(await stops(), 0);
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.querySelector('.chat-message.system')?.textContent.includes('任务已停止'));
  assert.equal(await stops(), 1);
});

test("screen refresh preserves image pointer capture and text focus while manual input dispatches once", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  const image = page.locator(".phone-screen");
  await image.waitFor();
  await page.waitForFunction(
    () => document.querySelector(".phone-screen")?.naturalWidth === 100,
  );
  await image.evaluate((node) => (window.capturedImage = node));
  const initialSource = await image.getAttribute("src");
  await page.locator("#phone-text").fill("中文输入");
  await page.locator("#phone-text").focus();
  await page.waitForTimeout(2100);
  assert.equal(
    await image.evaluate((node) => node === window.capturedImage),
    true,
  );
  assert.equal(await image.getAttribute("src"), initialSource, 'idle status polling must not capture');
  assert.equal(
    await page
      .locator("#phone-text")
      .evaluate((node) => node === document.activeElement),
    true,
  );
  await page.getByRole("button", { name: "输入", exact: true }).click();
  await page.waitForFunction(() =>
    fixture.calls.some((c) => c.body?.tool === "phone_type_text"),
  );
  assert.equal(await page.locator("#phone-text").inputValue(), "");
  assert.equal(
    await page.evaluate(
      () =>
        fixture.calls.filter((c) => c.body?.tool === "phone_type_text").length,
    ),
    1,
  );
  await page.waitForFunction(
    () => !document.querySelector("#phone-text").disabled,
  );
  await page.waitForFunction(source => document.querySelector('.phone-screen')?.getAttribute('src') !== source, initialSource);
  const box = await image.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  assert.notEqual(
    await page.locator(".screen-meta code").textContent(),
    "坐标随指针显示",
  );
  await page.mouse.down();
  await page.waitForTimeout(2100);
  assert.equal(
    await image.evaluate((node) => node === window.capturedImage),
    true,
  );
  await page.mouse.up();
  await page.waitForFunction(() =>
    fixture.calls.some((c) => c.body?.tool === "phone_long_press"),
  );
});

test("cancelled pending pairing shows USB custody wait until the SDK settles", async (t) => {
  const page = await pageFor(t);
  await page.evaluate(() => (fixture.holdPair = true));
  await page.getByRole("button", { name: "连接 iPhone", exact: true }).click();
  await page.waitForFunction(() => fixture.pairStarted);
  await page.getByRole("button", { name: "取消连接", exact: true }).click();
  const waiting = page.getByRole("button", { name: "等待 USB 释放", exact: true });
  await waiting.first().waitFor();
  assert.equal(await waiting.count(), 3);
  assert.equal(await waiting.first().isDisabled(), true);
  await page.evaluate(() => fixture.releasePair());
  await page
    .getByRole("button", { name: "连接 iPhone", exact: true })
    .waitFor();
});

test("a manual preview from a previous session cannot replace a reconnected same-device screen", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.locator(".phone-screen").waitFor();
  await page.evaluate(() => (fixture.holdNextPreview = true));
  await page.getByRole("button", { name: "刷新屏幕", exact: true }).click();
  await page.waitForFunction(() => fixture.heldPreview);
  await disconnect(page);
  await connect(page);
  await page.locator(".phone-screen").waitFor();
  assert.equal(await page.evaluate(() => fixture.state.id), "session-2");
  await page.evaluate(() => fixture.releasePreview());
  await page.waitForFunction(
    () => !document.querySelector("#phone-text").disabled,
  );
  assert.equal(
    await page
      .locator(".phone-screen")
      .evaluate((node) => node.src === fixture.staleSource),
    false,
  );
});

test("a delayed command from a previous session cannot start a screenshot request in the new session", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.locator(".phone-screen").waitFor();
  await page.evaluate(() => (fixture.holdNextCommand = true));
  await page.getByRole("button", { name: "主屏幕", exact: true }).click();
  await page.waitForFunction(() => fixture.heldCommand);
  await disconnect(page);
  await connect(page);
  await page.locator(".phone-screen").waitFor();
  const countBefore = await page.evaluate(
    () =>
      fixture.calls.filter(
        (c) => c.url?.includes("/session-2/") && /\/preview(\?image=0)?$/.test(c.url),
      ).length,
  );
  await page.evaluate(() => fixture.releaseCommand());
  await page.waitForFunction(
    () => !document.querySelector("#phone-text").disabled,
  );
  assert.equal(
    await page.evaluate(
      () =>
        fixture.calls.filter(
          (c) => c.url?.includes("/session-2/") && /\/preview(\?image=0)?$/.test(c.url),
        ).length,
    ),
    countBefore,
  );
});


test("task composer supports selecting, pasting, dropping and removing reference images", async t => {
  const page = await pageFor(t); await connect(page);
  const png = Buffer.from(await page.evaluate(() => {
    const canvas = document.createElement('canvas'); canvas.width = 16; canvas.height = 16;
    return canvas.toDataURL('image/png').split(',')[1];
  }), 'base64');
  await page.getByLabel('添加任务图片').setInputFiles({ name: 'reference.png', mimeType: 'image/png', buffer: png });
  await page.getByRole('img', { name: 'reference.png', exact: true }).waitFor();
  await page.evaluate(() => {
    const data = new DataTransfer();
    data.items.add(new File([Uint8Array.from(atob(document.querySelector('.image-thumbnails img').src.split(',')[1]), c => c.charCodeAt(0))], 'pasted.png', { type: 'image/png' }));
    document.querySelector('#task-instruction').dispatchEvent(new ClipboardEvent('paste', { bubbles: true, clipboardData: data }));
  });
  await page.getByRole('img', { name: 'pasted.png', exact: true }).waitFor();
  await page.evaluate(() => {
    const data = new DataTransfer();
    data.items.add(new File([Uint8Array.from(atob(document.querySelector('.image-thumbnails img').src.split(',')[1]), c => c.charCodeAt(0))], 'dropped.png', { type: 'image/png' }));
    document.querySelector('#task-instruction').dispatchEvent(new DragEvent('drop', { bubbles: true, dataTransfer: data }));
  });
  await page.getByRole('img', { name: 'dropped.png', exact: true }).waitFor();
  // A server-side expiry must not leave an irremovable thumbnail in the draft.
  await page.evaluate(() => { fixture.expiredImage = true; });
  await page.getByRole('button', { name: '移除图片' }).last().click();
  await page.waitForFunction(() => document.querySelectorAll('.image-thumbnails img').length === 2);
  await page.evaluate(() => { fixture.expiredImage = false; });
  await page.getByLabel('添加任务图片').setInputFiles({ name: 'remove.png', mimeType: 'image/png', buffer: png });
  await page.getByRole('img', { name: 'remove.png', exact:true }).waitFor();
  await page.getByRole('button', { name: '移除图片' }).last().click();
  await page.waitForFunction(() => document.querySelectorAll('.image-thumbnails img').length === 2);
  await page.locator('#task-instruction').fill('Use the supplied pictures');
  await page.getByRole('button', { name: /^发送$/ }).click();
  await page.waitForFunction(() => window.fixture.calls.some(c => c.url?.endsWith('/messages')));
  const body = await page.evaluate(() => window.fixture.calls.find(c => c.url?.endsWith('/messages')).body);
  assert.equal(body.attachments.length, 2);
  assert.ok(body.attachments.every(id => id.startsWith('image-')));
});


test('iPhone idle and readiness changes create no video or screenshot traffic; manual capture remains available', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => { fixture.enableStream = true; });
  await connect(page, 'ios', false);
  await page.getByRole('heading', {name: '设备截图', exact: true}).waitFor();
  await page.waitForFunction(() => fixture.calls.filter(c => c.url?.endsWith('/session-1')).length >= 4);
  assert.equal(await page.locator('.phone-screen').count(), 0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.includes('/preview')).length), 0);
  await page.evaluate(() => { fixture.state.daemon.state.state = 'wda_starting'; });
  await page.waitForFunction(() => document.querySelector('.topbar .status-pill').textContent.includes('WDA 准备中'));
  await page.evaluate(() => { fixture.state.daemon.state.state = 'ready'; });
  await page.waitForFunction(() => document.querySelector('.topbar .status-pill').textContent.includes('可以控制'));
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.includes('/preview')).length), 0);
  await page.getByRole('button', {name: '刷新屏幕', exact: true}).click();
  await page.waitForFunction(() => document.querySelector('.phone-screen')?.naturalWidth === 100);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => /\/preview(\?image=0)?$/.test(c.url ?? '')).length), 1);
  await page.locator('.screen-meta').filter({hasText: '最近一次截图（非实时）'}).waitFor();
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.includes('/preview/stream')).length), 0);
});

test('on-demand screenshots retain rotation and manual gestures without a continuous viewer', async t => {
  const page = await pageFor(t);
  await connect(page);
  const image = page.locator('.phone-screen');
  const box = await image.boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_tap'));
  const tap = await page.evaluate(() => fixture.calls.find(c => c.body?.tool === 'phone_tap').body);
  assert.ok(Math.abs(tap.args.x - 50) < 1); assert.ok(Math.abs(tap.args.y - 100) < 1);
  // Change the fixture's next image to landscape.
  await page.evaluate(() => {
    const canvas = document.createElement('canvas'); canvas.width = 200; canvas.height = 100;
    fixture.image.imageBase64 = canvas.toDataURL('image/jpeg').split(',')[1];
    fixture.freezeImage = true;
  });
  await page.getByRole('button', {name: '刷新屏幕', exact: true}).click();
  await page.waitForFunction(() => document.querySelector('.phone-frame')?.classList.contains('wide'));
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.includes('/preview/stream')).length), 0);
});

test('live view is decoded in the page: without the phone on this browser it explains and never asks the gateway', async t => {
  const page = await pageFor(t);
  await connect(page, 'ios', false);
  await page.getByRole('button', { name: '实时画面', exact: true }).click();
  await page.getByText('实时画面需要手机直接连在这个浏览器上', { exact: false }).first().waitFor();
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.includes('/preview/stream')).length), 0);
});

test('each task observation is shown without the user refreshing', async t => {
  const page = await pageFor(t);
  await connect(page, 'ios', false);
  const previews = () => page.evaluate(() => fixture.calls.filter(c => /\/preview(\?image=0)?$/.test(c.url ?? '')).length);
  assert.equal(await previews(), 0);
  await page.evaluate(() => {
    fixture.state.task = { id: 'task', instruction: 'Inspect', state: 'observing', observationId: 'o1', confirmation: null, steps: [] };
  });
  await page.locator('.chat-message').first().waitFor();
  assert.equal(await previews(), 0, 'no capture while the task is still observing');
  await page.evaluate(() => { fixture.state.task = { ...fixture.state.task, state: 'thinking' }; });
  await page.waitForFunction(() => fixture.calls.filter(c => /\/preview(\?image=0)?$/.test(c.url ?? '')).length === 1);
  await page.locator('.phone-screen').waitFor();
  await page.locator('.screen-meta').filter({ hasText: '任务最近一次观察' }).waitFor();
  await page.evaluate(() => { fixture.state.task = { ...fixture.state.task, state: 'executing' }; });
  await page.evaluate(() => { fixture.state.task = { ...fixture.state.task, state: 'thinking', observationId: 'o2' }; });
  await page.waitForFunction(() => fixture.calls.filter(c => /\/preview(\?image=0)?$/.test(c.url ?? '')).length === 2);
});

test('task timing distinguishes a local navigation from an AI round and shows actual overlap', async t=>{
  const page=await pageFor(t);await connect(page);
  await page.evaluate(()=>{
    fixture.state.task={id:'task',instruction:'打开设置',state:'observing',confirmation:null,observationId:'o2',
      steps:[{id:'s1',tool:'phone_launch_app',reason:'Open settings',state:'succeeded',
        timings:{localDecision:'navigation',observationMs:123,modelMs:0,actionMs:420,ocrRowsReused:8}},
        {id:'s2',tool:'phone_tap',reason:'Select row',state:'succeeded',timings:{modelMs:900,imageOverlapMs:115}},
        {id:'s3',tool:'phone_tap',reason:'General',state:'succeeded',timings:{modelMs:0,localDecision:'target'}}]};
  });
  await page.locator('.operation-card summary').click();
  await page.locator('.step-timing').first().waitFor();
  assert.deepEqual(await page.locator('.step-timing').allTextContents(),[
    '观察 0.12 秒 · 本地导航 · 操作 0.42 秒 · OCR 复用 8 行', '模型 0.90 秒 · 并行 115 毫秒', '本地双重定位']);
});

test('each task step shows its observation, model and action time', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: 'task', instruction: 'Inspect', state: 'thinking', confirmation: null, observationId: 'o2',
      timings: { observationMs: 700, modelMs: 4490 },
      steps: [
        { id: 's1', tool: 'phone_tap', reason: 'Open search', state: 'succeeded', timings: { observationMs: 904, modelMs: 3719, actionMs: 852 } },
        { id: 's2', tool: 'phone_type_text', reason: 'Search', state: 'executing', timings: null },
      ],
    };
  });
  await page.locator('.operation-card summary').click();
  await page.locator('.step-timing').first().waitFor();
  assert.equal(await page.locator('.step-timing').count(), 1, 'a step without timings shows none');
  assert.equal(await page.locator('.step-timing').textContent(), '观察 0.90 秒 · 模型 3.72 秒 · 操作 0.85 秒');
});

test('screenshots load from screen.jpg as object URLs, revoke the previous one, and fall back to base64 without the route', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => { fixture.serveScreenJpeg = true; });
  await connect(page);
  const image = page.locator('.phone-screen');
  const first = await image.getAttribute('src');
  assert.match(first, /^blob:/);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/screen.jpg')).length), 1);
  await page.getByRole('button', {name: '刷新屏幕', exact: true}).click();
  await page.waitForFunction(source => document.querySelector('.phone-screen')?.getAttribute('src') !== source, first);
  assert.match(await image.getAttribute('src'), /^blob:/);
  assert.equal(await page.evaluate(src => fetch(src).then(() => 'alive', () => 'revoked'), first), 'revoked');
  await page.waitForFunction(() => document.querySelector('.phone-screen')?.naturalWidth === 100);
  // Older gateway: the route answers JSON, so the base64 image is used and the
  // route is not requested again for this session.
  await page.evaluate(() => { fixture.serveScreenJpeg = false; });
  const jpegCalls = await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/screen.jpg')).length);
  for (let i = 0; i < 2; i++) {
    const before = await image.getAttribute('src');
    await page.getByRole('button', {name: '刷新屏幕', exact: true}).click();
    await page.waitForFunction(source => document.querySelector('.phone-screen')?.getAttribute('src') !== source, before);
    assert.match(await image.getAttribute('src'), /^data:image\/jpeg;base64,/);
    await page.waitForFunction(() => !document.querySelector('#phone-text').disabled);
  }
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/screen.jpg')).length), jpegCalls + 1);
});

test("a long task shows the total step count and each kept step's own number", async (t) => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: "task", instruction: "Long fixture task", state: "running", confirmation: null, totalSteps: 250,
      steps: [
        { id: "a", number: 249, tool: "phone_tap", reason: "Older kept step", state: "completed" },
        { id: "b", number: 250, tool: "phone_tap", reason: "Newest step", state: "running" },
      ],
    };
  });
  await page.locator(".step-count").filter({ hasText: "250 步" }).waitFor();
  await page.locator(".operation-card summary").click();
  assert.deepEqual(await page.locator(".step-number").allTextContents(), ["249", "250"]);
  // Older gateways: no totalSteps/number, so count and number by position.
  await page.evaluate(() => {
    fixture.state.task = { ...fixture.state.task, totalSteps: undefined,
      steps: fixture.state.task.steps.map(({ number, ...step }) => step) };
  });
  await page.locator(".step-count").filter({ hasText: "2 步" }).waitFor();
  assert.deepEqual(await page.locator(".step-number").allTextContents(), ["1", "2"]);
});

test('Enter sends, Shift+Enter and Chinese composition do not send', async t => {
  const page = await pageFor(t);
  await connect(page);
  const input = page.locator('#task-instruction');
  await input.fill('中文任务');
  await input.press('Shift+Enter');
  assert.match(await input.inputValue(), /\n/);
  for (const event of [{key:'Enter',isComposing:true}, {key:'Enter',keyCode:229}]) {
    await input.evaluate((node,event) => node.dispatchEvent(new KeyboardEvent('keydown',{bubbles:true,...event})),event);
  }
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/messages')).length),0);
  await input.press('Enter');
  await page.getByText('这一步需要你的确认',{exact:true}).waitFor();
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/messages')).length),1);
  assert.equal(await input.inputValue(),'');
});

test('an answer is sent through the same composer and keeps the original task goal', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {id:'task',instruction:'设置闹钟',state:'awaiting_reply',question:'几点？',steps:[]};
    fixture.state.conversation = [{id:'q',role:'assistant',kind:'ask',text:'几点？',taskId:'task'}];
  });
  await page.getByText('几点？',{exact:true}).waitFor();
  await page.locator('#task-instruction').fill('明早八点');
  await page.locator('#task-instruction').press('Enter');
  await page.getByText('明早八点',{exact:true}).waitFor();
  assert.equal(await page.evaluate(() => fixture.state.task.instruction),'设置闹钟');
  assert.equal(await page.evaluate(() => fixture.state.task.state),'thinking');
});

test('OCR readiness disables new messages, recovers without reload and keeps hybrid usable', async t => {
  const page = await pageFor(t, true, {clock:true});
  await page.clock.pauseAt(await page.evaluate(() => Date.now()+60000));
  const configure = values => page.evaluate(values => {
    fixture.ai = {...fixture.ai, backend:'codex', modelReady:true, bridgeReady:true, ...values};
  }, values);
  await configure({observationMode:'ocr',ocrRequired:true,ocrStatus:'checking',ocrReady:false,aiReady:false});
  await openTab(page,'设备');
  await page.locator('#server-url').fill('http://127.0.0.1:9999');
  await openTab(page,'任务');
  await page.clock.runFor(450);
  const editor = page.locator('#task-instruction');
  assert.ok(await editor.isDisabled());
  assert.ok(await page.getByText(/文字识别正在启动|OCR is starting/).isVisible());
  await configure({ocrStatus:'unavailable'});
  await page.clock.runFor(1600);
  assert.ok(await page.getByText(/检查网关的 OCR 程序|OCR worker and model files/).isVisible());
  assert.equal(await page.getByText(/Codex 暂不可用|Codex unavailable/).count(),0);
  await configure({ocrStatus:'ready',ocrReady:true,aiReady:true});
  await page.clock.runFor(10100);
  assert.ok(await editor.isEnabled());
  await editor.fill('keep my draft');
  await configure({observationMode:'hybrid',ocrRequired:false,ocrStatus:'unavailable',ocrReady:false});
  await page.clock.fastForward(61000);
  assert.ok(await editor.isEnabled());
  assert.equal(await editor.inputValue(),'keep my draft');
  assert.ok(await page.getByText(/混合模式将继续使用图片|Hybrid mode will continue/).isVisible());
});

for (const phase of ['fetch', 'body']) {
  test(`config refresh: stalled ${phase} cannot strand OCR checking or discard a draft`, async t => {
    const page = await pageFor(t, true, {clock:true, reducedMotion:true});
    if (phase === 'fetch') await connect(page);
    const editor = page.locator('#task-instruction');
    await editor.fill('unsent draft');
    await page.locator('#task-model').selectOption('fixture/other');
    await page.clock.pauseAt(await page.evaluate(() => Date.now() + 60_000));
    await page.evaluate(phase => {
      const checking = {...fixture.ai, aiReady:false, ocrRequired:true, ocrReady:false, ocrStatus:'checking'};
      fixture.signals = [];
      fixture.fetchConfig = (_, {signal}) => {
        const attempt = fixture.signals.push(signal);
        if (attempt === 1) return {ok:true, json:async () => checking};
        if (attempt === 2) {
          // Deliberately ignore abort, and allow a stale result to arrive after recovery.
          const stall = () => new Promise(resolve => {
            fixture.releaseConfig = () => resolve(phase === 'fetch' ? Response.json(checking) : checking);
          });
          return phase === 'fetch' ? stall() : {ok:true, json:stall};
        }
        return {ok:true, json:async () => ({...fixture.ai, ocrStatus:'ready', ocrReady:true})};
      };
    }, phase);
    await page.clock.fastForward(61_000);
    assert.ok(await page.getByText(/文字识别正在启动|OCR is starting/).isVisible());
    assert.ok(await editor.isDisabled());
    await page.clock.runFor(1_600);
    assert.ok(await page.evaluate(() => !!fixture.releaseConfig));
    if (phase === 'fetch') {
      await page.evaluate(() => { fixture.state.task = {id:'active', instruction:'current', state:'thinking', steps:[]}; });
    }
    await page.clock.fastForward(8_000);
    const aborted = () => page.evaluate(() => fixture.signals.map(signal => signal.aborted));
    assert.deepEqual(await aborted(), [false, true]);
    const error = page.locator('.composer .inline-error');
    assert.match(await error.textContent(), /无法读取服务器配置|server configuration/i);
    if (phase === 'fetch') {
      await page.getByRole('button', {name:'停止任务', exact:true}).click();
      assert.equal(await page.evaluate(() => fixture.state.task.state), 'stopped');
    } else {
      assert.ok(await editor.isDisabled());
    }
    await page.clock.runFor(2_100);
    await page.evaluate(() => fixture.releaseConfig());
    await page.clock.runFor(100);
    assert.deepEqual(await aborted(), [false, true, false]);
    assert.equal(await error.count(), 0);
    assert.ok(await editor.isEnabled());
    assert.equal(await editor.inputValue(), 'unsent draft');
    assert.equal(await page.locator('#task-model').inputValue(), 'fixture/other');
  });
}

test('config refresh: a new server or manual refresh supersedes pending results', async t => {
  const page = await pageFor(t, true, {clock:true, reducedMotion:true});
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 60_000));
  await page.evaluate(() => {
    fixture.pending = [];
    fixture.fetchConfig = (url, {signal}) => new Promise(resolve => {
      fixture.pending.push({url, signal, finish: backend => resolve(Response.json({...fixture.ai, backend}))});
    });
  });
  await page.clock.fastForward(61_000);
  await openTab(page, '设备');
  await page.locator('#server-url').fill('http://127.0.0.1:9999');
  await openTab(page, '任务');
  await page.clock.runFor(400);
  await page.evaluate(() => fixture.pending[1].finish('openai'));
  await page.locator('.task-options summary').click();
  const refresh = page.getByRole('button', {name:'刷新列表', exact:true});
  for (let i = 0; i < 2; i++) {
    await refresh.click();
    await page.clock.runFor(400);
  }
  assert.deepEqual(await page.evaluate(() => fixture.pending.map(p => p.signal.aborted)), [true, false, true, false]);
  assert.equal(await page.evaluate(() => fixture.pending[3].url), 'http://127.0.0.1:9999/api/config');
  await page.evaluate(() => fixture.pending[3].finish('codex'));
  await page.locator('.ai-notice').filter({hasText:'Codex'}).waitFor();
  await page.evaluate(() => { fixture.pending[0].finish('cc'); fixture.pending[2].finish('cc'); });
  await page.clock.runFor(500);
  assert.match(await page.locator('.ai-notice').textContent(), /^Codex/);
});

test('CC unavailable disables the input and hides provider catalog controls', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => { fixture.ai = {backend:'cc',aiReady:false,model:'sonnet',models:['opus','sonnet','haiku']}; });
  await page.locator('.task-options summary').click();
  // Trigger the shared config reload using a server address update.
  await openTab(page, '设备');
  await page.locator('#server-url').fill('http://127.0.0.1:9999');
  await openTab(page, '任务');
  await page.getByText('Claude 暂不可用，请检查 CC 桥接服务',{exact:true}).waitFor();
  assert.equal(await page.locator('#task-instruction').isDisabled(),true);
  assert.equal(await page.getByRole('button',{name:'刷新列表',exact:true}).count(),0);
});

test('reading older messages preserves scroll position when new messages arrive', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.conversation = Array.from({length:80}, (_,i) => ({id:`m-${i}`,role:'user',kind:'steer',text:`Earlier message ${i}`,taskId:'old'}));
  });
  await page.getByText('Earlier message 79',{exact:true}).waitFor();
  const log = page.locator('.chat-messages');
  await log.evaluate(node => { node.scrollTop = 0; node.dispatchEvent(new Event('scroll')); });
  await page.evaluate(() => fixture.state.conversation.push({id:'new-message',role:'assistant',kind:'completed',text:'New result',taskId:'old'}));
  await page.getByText('New result',{exact:true}).waitFor({state:'attached'});
  assert.equal(await log.evaluate(node => node.scrollTop),0);
});

test('chat copy follows cc, codex and openai backends', async t => {
  const page = await pageFor(t);
  for (const [index, [backend, name, unavailable]] of [
    ['cc', 'Claude', 'Claude 暂不可用，请检查 CC 桥接服务'],
    ['codex', 'Codex', 'Codex 暂不可用，请检查 Codex 桥接服务'],
    ['openai', 'AI', 'AI 尚未配置'],
  ].entries()) {
    await page.evaluate(backend => { fixture.ai = {...fixture.ai, backend, aiReady:false}; }, backend);
    await openTab(page, '设备');
    await page.locator('#server-url').fill(`http://127.0.0.1:${9900 + index}`);
    await openTab(page, '任务');
    await page.getByText(unavailable, {exact:true}).waitFor();
    assert.equal(await page.locator('#task-instruction').getAttribute('placeholder'), `告诉 ${name}，你想做什么…`);
    assert.equal(await page.locator('.chat-panel .empty-progress p').textContent(), `描述一个目标，${name} 会查看屏幕并一步步完成。`);
    assert.match(await page.locator('.ai-notice').textContent(), new RegExp(`^${name} · `));
  }
});

test("the device tab signs in to the gateway's Apple ID with a verification code and signs out", async (t) => {
  const page = await pageFor(t, false, { login: false });
  let state = { signedIn: false };
  const posted = [];
  await page.route("**/api/apple**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    assert.equal(request.headers().authorization, "Bearer explicit-fixture-controller");
    if (request.method() === "GET") return route.fulfill({ json: state });
    const body = request.postDataJSON();
    posted.push([path, body]);
    if (path.endsWith("/login")) { state = { signedIn: false, pending: "code" }; return route.fulfill({ json: { state: "needs_code" } }); }
    if (path.endsWith("/code") && body.code !== "123456") return route.fulfill({ status: 400, json: { error: "Apple rejected the sign-in" } });
    if (path.endsWith("/code")) { state = { signedIn: true, email: "me@example.com", team: "TEAM" }; return route.fulfill({ json: { state: "signed_in" } }); }
    if (path.endsWith("/logout")) { state = { signedIn: false }; return route.fulfill({ json: state }); }
    return route.fulfill({ status: 404, json: { error: "Route not found" } });
  });
  await signIn(page);
  await openTab(page, "设备");
  await page.getByRole("heading", { name: "Apple ID（iOS 26 及以下需要）" }).waitFor();
  const login = page.getByRole("button", { name: "登录 Apple ID", exact: true });
  assert.equal(await login.isDisabled(), true);
  await page.locator("#apple-email").fill("me@example.com");
  await page.locator("#apple-password").fill("pw-123");
  await login.click();
  await page.locator("#apple-code").waitFor();
  await setConsoleLanguage(page, 'en');
  await page.getByRole('button', {name:'Verify', exact:true}).waitFor();
  await assertEnglishChrome(page, '.device-panel');
  await setConsoleLanguage(page, 'zh');
  assert.deepEqual(posted[0], ["/api/apple/login", { email: "me@example.com", password: "pw-123" }]);
  await page.locator("#apple-code").fill("000000");
  await page.getByRole("button", { name: "验证", exact: true }).click();
  await page.getByText("Apple rejected the sign-in").waitFor();
  await page.locator("#apple-code").fill("123456");
  await page.getByRole("button", { name: "验证", exact: true }).click();
  await page.getByText("me@example.com", { exact: true }).waitFor();
  assert.deepEqual(posted.at(-1), ["/api/apple/code", { code: "123456" }]);
  await page.getByRole("button", { name: "退出 Apple ID", exact: true }).click();
  await page.locator("#apple-email").waitFor();
  assert.equal(posted.at(-1)[0], "/api/apple/logout");
});

test('U1 pointer capture cancellation never turns a cancelled press into an operation', async t => {
  for (const kind of ['pointercancel', 'lostpointercapture', 'blur', 'pagehide', 'hidden']) {
    await t.test(kind, async eventTest => {
      const page = await pausedScreen(eventTest);
      const image = page.locator('img.phone-screen');
      await image.evaluate(node => { window.retainedScreen = node; });
      const source = await image.getAttribute('src');
      const point = await screenPoint(page);
      await page.mouse.move(point.x, point.y); await page.mouse.down();
      const pending = page.locator('.input-mark[data-state="pending"]');
      await pending.waitFor();
      const operation = await pending.getAttribute('data-operation');
      await page.evaluate(kind => {
        const frame = document.querySelector('.phone-frame');
        const pointerId = Number(frame.dataset.activePointer);
        if (kind === 'hidden') {
          Object.defineProperty(document, 'hidden', { configurable: true, value: true });
          document.dispatchEvent(new Event('visibilitychange'));
        } else if (kind === 'pagehide') {
          // A BFCache suspension can return to this document. A final pagehide
          // disconnects and is tested separately; it cannot be followed by more input.
          window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }));
        } else if (kind === 'blur') window.dispatchEvent(new Event('blur'));
        else document.querySelector('img.phone-screen').dispatchEvent(new PointerEvent(kind, { pointerId }));
      }, kind);
      const cancelled = page.locator(`.input-mark[data-operation="${operation}"][data-state="not_sent"]`);
      await cancelled.waitFor({ state: 'attached' }); // NotSent deliberately fades to opacity 0.
      assert.equal(await page.locator('.phone-frame').getAttribute('data-active-pointer'), null);
      await page.mouse.up();
      await page.evaluate(kind => {
        if (kind === 'hidden') {
          delete document.hidden;
          document.dispatchEvent(new Event('visibilitychange'));
        } else if (kind === 'pagehide') window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
        else if (kind === 'blur') window.dispatchEvent(new Event('focus'));
      }, kind);
      await waitForScreenReady(page);
      assert.equal(await image.evaluate(node => node === window.retainedScreen), true, kind);
      assert.equal(await image.getAttribute('src'), source, kind);
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 0, kind);
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.method === 'DELETE').length), 0, kind);
    });
  }
  await t.test('final pagehide closes the session after cancelling input', async eventTest => {
    const page = await pausedScreen(eventTest);
    const point = await screenPoint(page);
    await page.mouse.move(point.x, point.y); await page.mouse.down();
    await page.locator('.input-mark[data-state="pending"]').waitFor();
    await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: false })));
    await page.getByRole('button', { name: '连接 iPhone', exact: true }).waitFor();
    await page.waitForFunction(() => fixture.calls.filter(c => c.method === 'DELETE').length === 1);
    await page.mouse.up();
    assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 0);
    assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.method === 'DELETE').length), 1);
  });
});
test('U1 retains one overlay through Pending/queued/receipt and shows Unknown without fabricating pixels', async t => {
  const page = await pausedScreen(t);
  const image = page.locator('img.phone-screen');
  await page.evaluate(() => { fixture.holdNextCommand = true; });
  const point = await screenPoint(page);
  await page.mouse.move(point.x, point.y); await page.mouse.down();
  const pending = page.locator('.input-mark[data-state="pending"]');
  await pending.waitFor();
  const operation = await pending.getAttribute('data-operation');
  await pending.evaluate(node => { window.inputMark = node; });
  await assertNoHorizontalOverflow(page);
  await page.mouse.up();
  await page.waitForFunction(() => fixture.heldCommand);
  await page.locator('.phone-frame[data-dispatch-state="busy"]').waitFor();
  const mark = page.locator(`.input-mark[data-operation="${operation}"]`);
  await page.locator(`.input-mark[data-operation="${operation}"][data-state="queued"]`).waitFor();
  assert.equal(await mark.evaluate(node => node === window.inputMark), true);
  assert.equal(await mark.count(), 1);
  const source = await image.getAttribute('src');
  await page.evaluate(() => {
    fixture.commandReply = { kind: 'error', failure: { delivery: 'unknown', stage: 'reply' }, message: 'fixture response lost' };
    fixture.releaseCommand();
  });
  await page.locator(`.input-mark[data-operation="${operation}"][data-state="unknown"]`).waitFor();
  await page.locator('.phone-frame[data-input-state="blocked"][data-dispatch-state="idle"]').waitFor();
  assert.match(await mark.textContent(), /先核对/);
  assert.equal(await mark.evaluate(node => node === window.inputMark), true);
  assert.equal(await mark.count(), 1);
  assert.equal(await image.getAttribute('src'), source);
  await assertNoHorizontalOverflow(page);
  const blockedPoint = await screenPoint(page);
  await page.mouse.click(blockedPoint.x, blockedPoint.y);
  assert.equal(await page.locator('.phone-frame').getAttribute('data-active-pointer'), null);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 1);
});
test('U1 expired screenshot remains visible, marked stale and cannot authorize a click', async t => {
  const page = await pausedScreen(t);
  const image = page.locator('img.phone-screen');
  await image.evaluate(node => { window.retainedScreen = node; });
  const source = await image.getAttribute('src');
  const remaining = await page.evaluate(() => Number(document.querySelector('.phone-frame').dataset.frameStamp) + 5000 - performance.now());
  assert.ok(remaining > 0 && remaining <= 5000, 'start with a decoded, fresh screenshot');
  await page.clock.runFor(Math.ceil(remaining) + 20);
  assert.equal(await page.locator('.phone-frame').getAttribute('data-frame-state'), 'fresh', 'current on-demand observation does not expire');
  // Identical src updates do not emit load again; only metadata/freshness changes.
  await image.evaluate(node => { window.sameSourceLoads = 0; node.addEventListener('load', () => window.sameSourceLoads++); });
  // Explicitly simulate an over-age cached response, not a current observation of a static screen.
  await page.evaluate(() => { fixture.freezeImage = true; fixture.image.frameAgeMs = 6000; fixture.image.capturedAt = 'unchanged-cached-capture'; });
  await page.getByRole('button', { name: '刷新屏幕', exact: true }).click();
  await page.clock.runFor(40);
  await page.locator('.phone-frame[data-frame-state="stale"][data-input-state="stale"]').waitFor();
  await page.locator('.frame-stale').filter({ hasText: '过期' }).waitFor();
  assert.equal(await page.evaluate(() => window.sameSourceLoads), 0, 'metadata-only refresh must not depend on a second load');
  assert.equal(await image.evaluate(node => node === window.retainedScreen), true);
  assert.equal(await image.getAttribute('src'), source);
  await assertNoHorizontalOverflow(page);
  const point = await screenPoint(page);
  await page.mouse.click(point.x, point.y);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 0);
});

test('U1 continuity: keyed steps/log updates keep nodes and inline notices never steal focus', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.locator('#task-instruction').fill('fixture');
  await page.getByRole('button', {name:'发送',exact:true}).click();
  const stepKey='chat:step:task:id:step';
  const step2Key='chat:step:task:id:step-2';
  const messageKey='chat:msg:id:step'; // Deliberately reuse the backend step ID in another entity type.
  const groupKey='chat:operations:task:chat%3Amsg%3Aid%3Auser-task';
  await page.locator(`[data-item-key="${stepKey}"]`).waitFor({state:'attached'});
  await page.evaluate(() => {
    fixture.manualConversation=true;
    const first=fixture.state.conversation.find(m=>m.id==='step');
    fixture.state.conversation=[
      fixture.state.conversation.find(m=>m.id==='user-task'),
      {...first,number:1},
      {...first,id:'step-2',number:2,text:'second step'},
      {id:'step',role:'assistant',kind:'message',text:'same raw ID, separate message'},
      {id:'tail',role:'assistant',kind:'message',text:'tail'},
    ];
  });
  const group=page.locator(`[data-item-key="${groupKey}"]`);
  await group.locator('summary').click();
  await page.locator(`[data-item-key="${step2Key}"]`).waitFor();
  for (const key of [stepKey,step2Key,messageKey,groupKey]) assert.equal(await page.locator(`[data-item-key="${key}"]`).count(),1);
  await page.evaluate(keys => {
    window.keyedNodes=new Map(keys.map(key=>[key,document.querySelector(`[data-item-key="${key}"]`)]));
    fixture.state.conversation.find(m=>m.kind==='action' && m.id==='step').state='executing';
  },[stepKey,step2Key,messageKey,groupKey]);
  await page.locator('#task-instruction').focus();
  await page.waitForFunction(key => document.querySelector(`[data-item-key="${key}"] .step-state`)?.textContent.includes('操作中'),stepKey);
  await page.evaluate(() => {
    const rows=fixture.state.conversation;
    const first=rows.find(m=>m.kind==='action' && m.id==='step');
    const second=rows.find(m=>m.kind==='action' && m.id==='step-2');
    fixture.state.conversation=[
      rows.find(m=>m.id==='user-task'),
      {...first,id:'step-0',number:0,text:'prepended step'},second,first,
      {...first,id:'step-3',number:3,text:'appended step'},
      rows.find(m=>m.id==='tail'),rows.find(m=>m.kind==='message' && m.id==='step'),
      {id:'appended',role:'assistant',kind:'message',text:'appended message'},
    ];
  });
  const stepOrder=['step-0','step-2','step','step-3'].map(id=>`chat:step:task:id:${id}`);
  await page.waitForFunction(keys => JSON.stringify([...document.querySelectorAll('.step-list li')].map(n=>n.dataset.itemKey))===JSON.stringify(keys),stepOrder);
  await page.locator('[data-item-key="chat:msg:id:appended"]').waitFor();
  assert.equal(await group.locator('details').evaluate(n=>n.open),true,'a new first step does not replace the folded card');
  assert.equal(await page.evaluate(() => [...keyedNodes].every(([key,node])=>node===document.querySelector(`[data-item-key="${key}"]`))),true);
  assert.equal(await page.evaluate(() => document.activeElement.id),'task-instruction');
  assert.equal(await page.locator('.confirmation').getAttribute('aria-live'),'polite');
  await page.evaluate(() => { fixture.state.mcpActivity={revision:1,events:[{id:1,status:'running',tool:'phone_screenshot',summary:'observe'},{id:2,status:'ok',tool:'phone_screenshot',summary:'second'}],takeover:null}; });
  await openTab(page,'MCP 活动');
  const session=await page.evaluate(()=>fixture.state.id);
  const logKey=`mcp:log:${session}:seq:1`, log2Key=`mcp:log:${session}:seq:2`;
  await page.locator(`[data-item-key="${logKey}"]`).waitFor();
  await page.locator(`[data-item-key="${log2Key}"]`).waitFor();
  await page.evaluate(keys => {
    window.logNodes=new Map(keys.map(key=>[key,document.querySelector(`[data-item-key="${key}"]`)]));
    const [first,second]=fixture.state.mcpActivity.events;
    fixture.state.mcpActivity.events=[second,{...first,status:'ok'},{...first,id:3,summary:'appended log'}];
    fixture.state.mcpActivity.revision=2;
  },[logKey,log2Key]);
  await page.waitForFunction(keys => JSON.stringify([...document.querySelectorAll('.mcp-item')].map(n=>n.dataset.itemKey))===JSON.stringify(keys),[3,1,2].map(id=>`mcp:log:${session}:seq:${id}`));
  await page.waitForFunction(key=>document.querySelector(`[data-item-key="${key}"] .mcp-status`)?.textContent==='完成',logKey);
  assert.equal(await page.evaluate(() => [...logNodes].every(([key,node])=>node===document.querySelector(`[data-item-key="${key}"]`))),true);
  assert.equal(await page.locator('[data-item-key]').evaluateAll(nodes=>new Set(nodes.map(n=>n.dataset.itemKey)).size===nodes.length),true,'all rendered entity namespaces are distinct');
});

test('U1 continuity: modal traps both Tab directions, Escape returns to its trigger', async t => {
  const page = await pageFor(t);
  const trigger = page.getByRole('button', {name:'连接外部 AI',exact:true}).first();
  await trigger.click();
  await page.locator('dialog[open]').waitFor();
  assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), '关闭');
  await page.keyboard.press('Shift+Tab');
  assert.equal(await page.evaluate(() => document.querySelector('dialog[open]').contains(document.activeElement)), true);
  for (let i=0;i<6;i++) await page.keyboard.press('Tab');
  assert.equal(await page.evaluate(() => document.querySelector('dialog[open]').contains(document.activeElement)), true);
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => !document.querySelector('dialog[open]'));
  assert.equal(await trigger.evaluate(n => n === document.activeElement), true);
});

test('U1 continuity: reading anchor survives prepends, height changes and refresh; reduced motion is immediate', async t => {
  const page = await pageFor(t, true, {reducedMotion:true});
  await connect(page);
  await page.evaluate(() => { fixture.state.conversation = Array.from({length:60}, (_,i) => ({id:`read-${i}`,role:'user',kind:'message',text:`Line ${i}\n`.repeat(4)})); });
  await page.locator('[data-item-key="chat:msg:id:read-59"]').waitFor();
  const list = page.locator('.chat-messages');
  await list.evaluate(n => { n.scrollTop = n.scrollHeight / 2; n.dispatchEvent(new Event('scroll')); });
  await page.waitForFunction(() => document.querySelector('.chat-messages')?.dataset.readingFollow === 'false');
  const anchor = await list.evaluate(n => { const a = [...n.querySelectorAll(':scope > [data-item-key]')].find(a => a.getBoundingClientRect().bottom > n.getBoundingClientRect().top); window.readAnchor = a; return {id:a.dataset.itemKey, offset:a.getBoundingClientRect().top-n.getBoundingClientRect().top}; });
  await page.evaluate(() => { fixture.state.conversation.unshift({id:'prepended',role:'user',kind:'message',text:'new\n'.repeat(20)}); fixture.state.conversation[1].text += 'changed\n'.repeat(30); });
  await page.locator('[data-item-key="chat:msg:id:prepended"]').waitFor();
  await page.waitForFunction(a => { const n = document.querySelector(`[data-item-key="${a.id}"]`), l = document.querySelector('.chat-messages'); return Math.abs(n.getBoundingClientRect().top-l.getBoundingClientRect().top-a.offset)<=2; }, anchor);
  assert.equal(await page.evaluate(() => readAnchor === document.querySelector(`[data-item-key="${readAnchor.dataset.itemKey}"]`)), true);
  await page.waitForFunction(() => document.querySelector('.chat-messages')?.dataset.readingSaved === 'true');
  await page.reload();
  await page.locator('#access-token').waitFor();
  await signIn(page);
  await page.locator('[data-recovery-stage="reconnect"]').waitFor();
  assert.equal(await page.locator('[data-recovery-stage]').getAttribute('aria-live'), 'polite');
  await connect(page); // reviewing the fresh frame dismisses the recovery notice
  await page.evaluate(() => { fixture.state.conversation = Array.from({length:60}, (_,i) => ({id:`read-${i}`,role:'user',kind:'message',text:`Line ${i}\n`.repeat(4)})); });
  await page.waitForFunction(a => document.querySelector('.chat-messages')?.dataset.readingRestored === 'true' && Math.abs(document.querySelector(`[data-item-key="${a.id}"]`).getBoundingClientRect().top-document.querySelector('.chat-messages').getBoundingClientRect().top-a.offset)<=2, anchor);
  assert.equal(await page.locator('[data-recovery-stage]').count(), 0);
  assert.equal(await page.locator('.sheet-handle').evaluate(n => getComputedStyle(n).animationDuration), '0s');
});

fleetFaultCases(() => ({browser,base}));

test('fleet isolates a stale card and clears the receipt warning when storage recovers', async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  let delayed = true;
  await page.route('**/api/fleet', route => route.fulfill({ json: { devices: [
    { id: 'slow', deviceId: 'a', platform: 'ios', stale: delayed, ready: !delayed, productName: 'A' },
    { id: 'ok', deviceId: 'b', platform: 'android', ready: true, productName: 'B',
      task: { id: 'job', state: 'stopped', instruction: 'inspect', steps: [], persisted: !delayed, recoveryPending: delayed } },
  ] } }));
  await page.addInitScript(() => localStorage.setItem('phone-use.access-token', JSON.stringify({token:'fixture-controller', expiresAt:Date.now()+86400000})));
  await page.goto(base + '/console');
  const slow = page.locator('[data-session-id="slow"]');
  const ok = page.locator('[data-session-id="ok"]');
  await slow.getByText(/状态暂不可用|Status temporarily unavailable/).waitFor();
  const warning = ok.getByRole('alert').filter({ hasText: /回执尚未保存|receipt has not been saved/ });
  await warning.waitFor();
  assert.equal(await slow.getByRole('checkbox').isDisabled(), true);
  assert.equal(await ok.getByRole('checkbox').isEnabled(), true);
  delayed = false;
  await warning.waitFor({ state: 'hidden' });
  assert.equal(await slow.getByRole('checkbox').isEnabled(), true);
});

test('fleet keeps polling across repeated frame-age ticks without waiting for garbage collection', async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  await page.clock.install();
  await page.addInitScript(() => {
    localStorage.setItem('phone-use.access-token', JSON.stringify({token:'fixture-controller', expiresAt:Date.now()+86400000}));
    const fetch = window.fetch.bind(window);
    window.fleetPolls = 0;
    window.fetch = (url, init) => {
      if (new URL(url, location.href).pathname !== '/api/fleet') return fetch(url, init);
      const id = `session-${++window.fleetPolls}`;
      return Promise.resolve(Response.json({devices:[{id, deviceId:'d1', platform:'ios', ready:true}]}));
    };
  });
  await page.goto(base + '/console');
  await page.locator('.fleet-card').waitFor();
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 60_000));
  const before = await page.evaluate(() => window.fleetPolls);
  await page.clock.runFor(20_000);
  const after = await page.evaluate(() => window.fleetPolls);
  assert.ok(after - before >= 9, `only ${after - before} fleet polls in 20 seconds`);
  assert.equal(await page.locator('.fleet-card').getAttribute('data-session-id'), `session-${after}`);
});

test('U1 continuity: fleet reorder and a new session preserve card identity and selection survives reconnect', async t => {
  const page = await browser.newPage(); t.after(() => page.close());
  const step=(id,number,at)=>({id,number,tool:'phone_screenshot',reason:id,state:'succeeded',startedAt:`2026-12-09T00:00:${at}Z`});
  const log=(id,at)=>({id,tool:'phone_screenshot',summary:`log ${id}`,status:'ok',startedAt:`2026-12-09T00:00:${at}Z`});
  let devices = [{id:'s1',deviceId:'d1',platform:'ios',productName:'one',ready:true},{id:'s2',deviceId:'d2',platform:'ios',productName:'two',ready:true}].map(d=>({...d,
    task:{id:'task',state:'completed',instruction:'inspect',steps:[step('step',1,'10'),step('step-2',2,'20')]},
    mcpActivity:{events:[log(1,'05'),log(2,'06')]},
  }));
  await page.route('**/api/fleet', r => r.fulfill({json:{devices}}));
  await page.addInitScript(() => localStorage.setItem('phone-use.access-token',JSON.stringify({token:'fixture-controller',expiresAt:Date.now()+86400000})));
  await page.goto(base + '/console');
  await page.locator('.fleet-card').nth(1).waitFor();
  const card=page.locator('[data-device-key="fleet:device:ios:d1"]');
  await card.locator('.fleet-mcp summary').click();
  await card.getByRole('checkbox').check();
  const keys=['fleet:step:ios:d1:task:id:step','fleet:step:ios:d1:task:id:step-2',
    'fleet:log:ios:d1:s1:seq:1','fleet:log:ios:d1:s1:seq:2',
    'feed:step:ios:d1:task:id:step','feed:log:ios:d1:s1:seq:1'];
  for(const key of keys) { await page.locator(`[data-item-key="${key}"]`).waitFor(); assert.equal(await page.locator(`[data-item-key="${key}"]`).count(),1); }
  await page.evaluate(keys=>{
    window.cards=[...document.querySelectorAll('.fleet-card')];
    window.fleetRows=new Map(keys.map(key=>[key,document.querySelector(`[data-item-key="${key}"]`)]));
  },keys);
  const [first,second]=devices;
  devices=[{...first,task:{...first.task,steps:[first.task.steps[1],step('step-3',3,'30'),step('step',1,'40')]},
    mcpActivity:{events:[first.mcpActivity.events[1],first.mcpActivity.events[0],log(3,'50')]}},second];
  await page.waitForFunction(expected=>JSON.stringify([...document.querySelectorAll('[data-device-key="fleet:device:ios:d1"] .fleet-steps li')].map(n=>n.dataset.itemKey))===JSON.stringify(expected),['step','step-3','step-2'].map(id=>`fleet:step:ios:d1:task:id:${id}`));
  await page.waitForFunction(()=>document.querySelector('.fleet-feed-list li')?.dataset.itemKey==='feed:log:ios:d1:s1:seq:3');
  await page.locator('[data-item-key="fleet:log:ios:d1:s1:seq:3"]').waitFor();
  await page.waitForFunction(keys=>JSON.stringify([...document.querySelectorAll('[data-device-key="fleet:device:ios:d1"] .fleet-mcp li')].map(n=>n.dataset.itemKey))===JSON.stringify(keys),[3,1,2].map(id=>`fleet:log:ios:d1:s1:seq:${id}`));
  assert.equal(await page.evaluate(()=>[...fleetRows].every(([key,node])=>node===document.querySelector(`[data-item-key="${key}"]`))),true,'card steps/logs and aggregate feed reuse each entity after reorder and append');
  assert.equal(await page.locator('[data-item-key]').evaluateAll(nodes=>new Set(nodes.map(n=>n.dataset.itemKey)).size===nodes.length),true,'the same task/step/log IDs on two phones have distinct namespaces');
  devices = [{...devices[1],ready:false},{...devices[0],id:'s3'}];
  await page.waitForFunction(() => document.querySelector('[data-session-id="s3"]') && document.querySelector('[data-item-key="fleet:log:ios:d1:s3:seq:1"]'));
  assert.equal(await page.evaluate(() => cards[0] === document.querySelector('[data-session-id="s3"]')), true);
  assert.deepEqual(await page.locator('.fleet-card').evaluateAll(ns => ns.map(n => n.dataset.sessionId)), ['s3','s2']);
  assert.equal(await card.getByRole('checkbox').isChecked(),true);
  assert.equal(await page.evaluate(() => document.activeElement===cards[0].querySelector('input')),true);
  assert.equal(await page.locator('[data-item-key="fleet:log:ios:d1:s1:seq:1"]').count(),0);
  assert.equal(await page.evaluate(()=>fleetRows.get('fleet:log:ios:d1:s1:seq:1')===document.querySelector('[data-item-key="fleet:log:ios:d1:s3:seq:1"]')),false,'a new session cannot reuse a previous session numeric log identity');
});

test('U1 continuity: geometry commits on decoded pixels in the same container; reduced motion has no frame animation', async t => {
  const page=await pageFor(t,true,{reducedMotion:true});
  await connect(page);
  await page.evaluate(() => { window.frameNode=document.querySelector('.phone-frame'); window.imageNode=document.querySelector('img.phone-screen'); });
  const image=page.locator('img.phone-screen');
  const box=await image.boundingBox();
  await page.mouse.move(box.x+box.width/2,box.y+box.height/2); await page.mouse.down();
  await page.waitForFunction(() => document.querySelector('.phone-frame')?.dataset.activePointer);
  await page.evaluate(() => {
    const c=document.createElement('canvas'); c.width=200;c.height=100;
    c.getContext('2d').fillRect(0,0,200,100);
    fixture.image.imageBase64=c.toDataURL('image/jpeg').split(',')[1]; fixture.freezeImage=true;
  });
  const source=await image.getAttribute('src');
  await page.getByRole('button',{name:'刷新屏幕',exact:true}).evaluate(n=>n.click());
  await page.waitForFunction(src => { const n=document.querySelector('img.phone-screen'); return n.src!==src && n.complete && n.naturalWidth===200 && document.querySelector('.phone-frame')?.dataset.inputState==='ready'; },source);
  await page.mouse.up();
  assert.equal(await page.evaluate(() => frameNode===document.querySelector('.phone-frame') && imageNode===document.querySelector('img.phone-screen')),true);
  assert.equal(await image.evaluate(n=>n.getAnimations().length),0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c=>c.url?.endsWith('/command')).length),0,'old pointerUp never becomes a new-geometry tap');
  await page.locator('#task-instruction').focus();
  await page.keyboard.type('keyboard remains in browser'); await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => fixture.calls.filter(c=>c.url?.endsWith('/command')).length),0);
});

test('U1 continuity: storage contains only UI context and inline takeover keeps browser focus', async t => {
  const page=await pageFor(t);
  await connect(page);
  await page.locator('#task-instruction').fill('SECRET-DRAFT-DO-NOT-STORE');
  await page.locator('#task-instruction').focus();
  await page.evaluate(() => { fixture.state.mcpActivity={revision:1,events:[],takeover:{id:'takeover1',reason:'Please verify'}}; });
  await page.locator('.takeover').waitFor();
  assert.equal(await page.evaluate(() => document.activeElement.id),'task-instruction');
  assert.equal(await page.locator('.takeover').getAttribute('aria-live'),'polite');
  await page.waitForFunction(() => Object.keys(sessionStorage).some(k=>k.startsWith('phone-use.ui.v1.') && JSON.parse(sessionStorage.getItem(k)).connected));
  const stored=await page.evaluate(() => JSON.stringify({...sessionStorage}));
  assert.equal(stored.includes('SECRET-DRAFT-DO-NOT-STORE'),false);
  assert.equal(stored.includes('explicit-fixture-controller'),false);
  assert.equal(stored.includes('explicit-fixture-token'),false);
  assert.equal(stored.includes('imageBase64'),false);
  await openTab(page,'设备');
  await page.getByRole('button',{name:'退出登录',exact:true}).click();
  await page.locator('#access-token').waitFor();
  await page.waitForFunction(() => !Object.keys(sessionStorage).some(k=>k.startsWith('phone-use.ui.v1.')));
});


test('P0B a decoded still is usable before the next 20ms tick, never while loading',async t=>{
  const page=await pausedScreen(t);
  const point=await screenPoint(page);
  // Hold the load notification until the input loop has seen the new,
  // pending source. Then deliver it between two ticks with wall time frozen.
  await page.evaluate(()=>{
    const image=document.querySelector('img.phone-screen');
    image.addEventListener('load',e=>{
      e.stopImmediatePropagation();
      fixture.resumeLoad=()=>image.dispatchEvent(new Event('load'));
    },{capture:true,once:true});
  });
  await page.mouse.click(point.x,point.y);
  await page.clock.runFor(40);
  await page.waitForFunction(()=>!!fixture.resumeLoad);
  await page.clock.runFor(20);
  const frame=page.locator('.phone-frame');
  assert.equal(await frame.getAttribute('data-input-state'),'loading');
  await page.mouse.click(point.x,point.y);
  const count=()=>page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/command')).length);
  assert.equal(await count(),1);
  await page.evaluate(()=>fixture.resumeLoad());
  assert.equal(await frame.getAttribute('data-input-state'),'ready');
  await page.mouse.click(point.x,point.y);
  await page.clock.runFor(40);
  assert.equal(await count(),2);
});

test('P0B notice changes preserve screen placement and repeated clicks survive cancellation', async t => {
  const page = await pausedScreen(t);
  const image = page.locator('img.phone-screen');
  const original = await image.boundingBox();
  const point = await screenPoint(page);
  await page.mouse.move(point.x, point.y); await page.mouse.down();
  await page.evaluate(() => window.dispatchEvent(new Event('blur')));
  await page.mouse.up();
  assert.match(await page.locator('.input-notice').textContent(), /取消/);
  assert.equal((await image.boundingBox()).y, original.y);
  for (let i = 0; i < 3; i++) {
    await page.mouse.click(point.x, point.y);
    await page.clock.runFor(40);
    await page.locator('.phone-frame[data-dispatch-state="idle"]').waitFor();
  }
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 3);
  await assertNoHorizontalOverflow(page);
});

for (const command of ['hardware', 'text']) test(`P0B ${command} Unknown blocks all input and preserves failed text draft`, async t => {
  const page = await pausedScreen(t);
  await page.evaluate(() => { fixture.commandReply = { kind: 'error', message: 'lost', failure: { delivery: 'unknown', stage: 'reply' } }; });
  if (command === 'text') {
    await page.locator('#phone-text').fill('keep this draft');
    await page.locator('.text-control button').click();
  } else await page.locator('.hardware-buttons button').first().click();
  await page.locator('.phone-frame[data-input-state="blocked"][data-dispatch-state="idle"]').waitFor();
  assert.equal(await page.locator('.hardware-buttons button:enabled').count(), 0);
  assert.equal(await page.locator('.text-control button').isDisabled(), true);
  if (command === 'text') assert.equal(await page.locator('#phone-text').inputValue(), 'keep this draft');
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 1);
});

test('P0B initial WDA failure exposes its reason and Retry on the main stage', async t => {
  const page = await pausedScreen(t);
  await page.evaluate(() => {
    fixture.state.ready = false;
    fixture.target.session = { async retryWda() { fixture.calls.push({ retryWda: true }); return true; } };
    fixture.state.health = { capabilities: { entries: { wda: { reason: 'runner signature expired', constraints: { phase: 'failed' } } } } };
  });
  await page.clock.runFor(2000);
  await page.locator('.stage').getByRole('button', { name: '重试 WDA', exact: true }).waitFor();
  assert.match(await page.locator('.stage').textContent(), /runner signature expired/);
  await page.locator('.stage').getByRole('button', { name: '重试 WDA', exact: true }).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.retryWda));
  await assertNoHorizontalOverflow(page);
});


for (const platform of ['ios', 'android']) test(`P0B ${platform} LOCAL_LIVE maps its first frame and rotated frame`, async t => {
  const page = await pageFor(t, true, { clock: true, reducedMotion: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(platform => {
    fixture.localLive = true;
    fixture.liveView = platform === 'ios' ? { width: 390, height: 844 } : null;
    fixture.livePixels = platform === 'ios' ? [1170, 2532] : [100, 200];
  }, platform);
  await connect(page, platform, false);
  const canvas = page.locator('canvas.phone-screen');
  await canvas.waitFor();
  await page.clock.runFor(100);
  await page.locator('.phone-frame[data-frame-state="fresh"]').waitFor();
  await page.getByRole('combobox', { name: '手势模式' }).selectOption('tap');
  const expected = platform === 'ios' ? [390, 844] : [100, 200];
  assert.equal(await page.locator('svg.touch-overlay').getAttribute('viewBox'), `0 0 ${expected.join(' ')}`);
  let box = await canvas.boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.clock.runFor(100);
  let args = await page.evaluate(() => fixture.calls.find(c => c.url?.endsWith('/command')).body.args);
  const tolX = Math.ceil(expected[0] / box.width) + 1, tolY = Math.ceil(expected[1] / box.height) + 1;
  assert.ok(Math.abs(args.x - expected[0] / 2) <= tolX && Math.abs(args.y - expected[1] / 2) <= tolY);
  await page.evaluate(() => fixture.drawLive(fixture.livePixels[1], fixture.livePixels[0]));
  await page.clock.runFor(100);
  assert.equal(await page.locator('svg.touch-overlay').getAttribute('viewBox'), `0 0 ${expected[1]} ${expected[0]}`);
  if (platform === 'android') {
    await page.clock.runFor(60_000); // Healthy scrcpy need not encode an unchanged screen.
    assert.equal(await page.locator('.phone-frame').getAttribute('data-frame-state'), 'fresh');
  }
  box = await canvas.boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.clock.runFor(100);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 2);
  await assertNoHorizontalOverflow(page);
});


test('P0B an arriving screenshot stays admissible after a delayed image load', async t => {
  const page = await pageFor(t, true, { clock: true, reducedMotion: true });
  await page.evaluate(() => {
    fixture.holdImageLoad = true;
    fixture.delayedImageLoads = 0;
    // Keep the DOM decode facts pending even when Chrome decodes this tiny data URL from cache.
    for (const key of ['complete', 'naturalWidth', 'naturalHeight']) {
      const descriptor = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, key);
      Object.defineProperty(HTMLImageElement.prototype, key, { ...descriptor, get() {
        if (fixture.holdImageLoad && this.matches('img.phone-screen')) return key === 'complete' ? false : 0;
        return descriptor.get.call(this);
      } });
    }
    document.addEventListener('load', event => {
      if (fixture.holdImageLoad && event.target.matches?.('img.phone-screen')) {
        fixture.delayedImageLoads++;
        event.stopImmediatePropagation();
      }
    }, true);
  });
  await connect(page, 'ios', false);
  await page.getByRole('button', { name: '刷新屏幕', exact: true }).click();
  await page.waitForFunction(() => fixture.delayedImageLoads > 0);
  await page.clock.runFor(100); // Several input ticks see the timestamp before DOM load is published.
  assert.equal(await page.locator('.phone-frame').getAttribute('data-frame-state'), 'loading');
  await page.evaluate(() => {
    fixture.holdImageLoad = false;
    document.querySelector('img.phone-screen').dispatchEvent(new Event('load'));
  });
  await page.clock.runFor(40);
  await page.locator('.phone-frame[data-frame-state="fresh"][data-input-state="ready"]').waitFor();
});

test('P2 fleet token storage requires opt-in, expires, and clears on unauthorized', async t => {
  const page=await browser.newPage(); t.after(()=>page.close());
  let status=200;
  await page.route('**/api/fleet',r=>r.fulfill({status,json:{devices:[]}}));
  await page.goto(base+'/console');
  await page.locator('#fleet-token').fill('SECRET');
  await page.getByRole('button',{name:'进入',exact:true}).click();
  await page.locator('.topbar').waitFor();
  assert.equal(await page.evaluate(()=>localStorage.getItem('phone-use.access-token')),null);
  await page.getByRole('button',{name:'退出',exact:true}).click();
  await page.locator('#fleet-token').fill('REMEMBERED');
  await page.getByRole('checkbox',{name:'记住令牌'}).check();
  await page.getByRole('button',{name:'进入',exact:true}).click();
  await page.locator('.topbar').waitFor();
  const saved=await page.evaluate(()=>JSON.parse(localStorage.getItem('phone-use.access-token')));
  assert.equal(saved.token,'REMEMBERED');
  assert.ok(saved.expiresAt>Date.now() && saved.expiresAt<=Date.now()+30*86400000);
  status=401;
  await page.locator('#fleet-token').waitFor();
  assert.equal(await page.evaluate(()=>localStorage.getItem('phone-use.access-token')),null);
  status=200;
  await page.evaluate(()=>localStorage.setItem('phone-use.access-token',JSON.stringify({token:'EXPIRED',expiresAt:Date.now()-1})));
  await page.reload();
  await page.locator('#fleet-token').waitFor();
  assert.equal(await page.evaluate(()=>localStorage.getItem('phone-use.access-token')),null);
});

test('P2 fleet command preserves drafts on early return and ignores IME Enter',async t=>{
  const page=await browser.newPage(); t.after(()=>page.close());
  await page.route('**/api/fleet',r=>r.fulfill({json:{devices:[{id:'s1',deviceId:'d1',platform:'ios',ready:true}]}}));
  let requests=0,release;
  await page.route('**/api/fleet/tasks',async r=>{requests++; await new Promise(resolve=>release=resolve);await r.fulfill({json:{results:[]}});});
  await page.goto(base+'/console');
  await page.locator('#fleet-token').fill('controller');await page.getByRole('button',{name:'进入',exact:true}).click();
  const input=page.locator('#fleet-instruction'); await input.fill('DRAFT');
  await input.press('Control+Enter');assert.equal(await input.inputValue(),'DRAFT');
  await page.locator('.fleet-card input[type=checkbox]').check();
  await input.dispatchEvent('keydown',{key:'Enter',ctrlKey:true,isComposing:true});
  assert.equal(requests,0);assert.equal(await input.inputValue(),'DRAFT');
  await input.press('Control+Enter');
  await page.waitForFunction(()=>document.querySelector('#fleet-instruction')?.value==='');
  await input.fill('SECOND');await input.press('Control+Enter');assert.equal(await input.inputValue(),'SECOND');
  release();
});

test('P2 first connection has no recovery banner and principal change clears recovery and draft',async t=>{
  const page=await pageFor(t);
  await connect(page);
  assert.equal(await page.locator('[data-recovery-stage]').count(),0);
  await page.locator('#task-instruction').fill('PREVIOUS-PRINCIPAL-DRAFT');
  await disconnect(page);
  await page.locator('[data-recovery-stage]').waitFor();
  await openTab(page,'设备');
  await page.getByRole('button',{name:'退出登录',exact:true}).click();
  await signIn(page,'OTHER_PRINCIPAL');
  assert.equal(await page.locator('#task-instruction').inputValue(),'');
  assert.equal(await page.locator('[data-recovery-stage]').count(),0);
  assert.equal(await page.locator('.toasts').textContent().catch(()=>''),'');
  await connect(page);
  assert.equal(await page.locator('[data-recovery-stage]').count(),0);
});


test('F3a embedded local screen uses viewer fallbacks and session commands in display points', async t => {
  const page = await pageFor(t, true, { login: false, clock: true, reducedMotion: true });
  const media = [];
  const jpeg = Buffer.from(await page.evaluate(() => fixture.image.imageBase64), 'base64');
  await page.route('**/api/info?*', route => route.fulfill({ json: {
    udid: '00008140-001234567890ABCD', device_video: true, video: 'encoder', feed_open: true,
    width: 50, height: 100, display: { id: 'display-points', width: 50, height: 100, rotation: 0 },
  } }));
  await page.route('**/video?*', route => {
    media.push(route.request());
    return route.fulfill({ status: 404 });
  });
  await page.route('**/stream?*', route => {
    media.push(route.request());
    return route.fulfill({ contentType: 'image/jpeg', body: jpeg });
  });
  // Open an already attached daemon session, just as the fleet's link does.
  // WebUSB connect publishes a provisional non-local snapshot and intentionally
  // disables idle iOS screenshots; changing later responses cannot model attach.
  await page.goto(base + '/console/session/fixture-local');
  await waitForStatus(page, '可以控制');
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.choose).length), 0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/api/sessions') && c.method === 'POST').length), 0);
  assert.ok(await page.evaluate(() => fixture.calls.some(c => c.url?.endsWith('/api/sessions/fixture-local') && c.method === 'GET')));
  const canvas = page.locator('canvas.phone-screen');
  await canvas.waitFor();
  await page.waitForFunction(() => document.querySelector('canvas.phone-screen')?.width === 100);
  await page.clock.runFor(100);
  await page.locator('.phone-frame[data-frame-state="fresh"][data-input-state="ready"]').waitFor();
  assert.equal(await page.locator('svg.touch-overlay').getAttribute('viewBox'), '0 0 50 100');
  assert.equal(media.length, 3);
  assert.equal(new URL(media[0].url()).searchParams.get('src'), 'device');
  assert.equal(new URL(media[1].url()).searchParams.get('src'), null);
  assert.equal(new URL(media[2].url()).pathname, '/stream');
  for (const r of media) assert.equal(new URL(r.url()).searchParams.get('udid'), '00008140-001234567890ABCD');
  await page.getByRole('combobox', { name: '手势模式' }).selectOption('tap');
  const box = await canvas.boundingBox();
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.clock.runFor(100);
  let commands = await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')));
  assert.equal(commands.length, 1);
  assert.equal(commands[0].body.tool, 'phone_tap');
  assert.equal(commands[0].body.deviceId, '00008140-001234567890ABCD');
  assert.ok(Math.abs(commands[0].body.args.x - 25) < 1 && Math.abs(commands[0].body.args.y - 50) < 1);
  await page.getByRole('combobox', { name: '手势模式' }).selectOption('swipe');
  await page.mouse.move(box.x + box.width / 2, box.y + box.height * .75);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height * .25, { steps: 4 });
  await page.mouse.up();
  await page.clock.runFor(100);
  commands = await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')));
  assert.equal(commands.length, 2); assert.equal(commands[1].body.tool, 'phone_swipe');
  assert.ok(Math.abs(commands[1].body.args.from_y - 75) < 1 && Math.abs(commands[1].body.args.to_y - 25) < 1);
  await page.evaluate(() => { fixture.state.canOperate = false; });
  await page.clock.runFor(1100);
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await page.clock.runFor(100);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 2);
  const previews = await page.evaluate(() => fixture.calls.filter(c => /\/preview(\?|$)/.test(c.url || '')).length);
  await page.clock.runFor(3000);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => /\/preview(\?|$)/.test(c.url || '')).length), previews, 'live view suppresses periodic screenshots');
  await page.getByRole('button', { name: '停止实时', exact: true }).click();
  await page.clock.runFor(2000);
  assert.equal(await canvas.count(), 0, 'stopping disposes the viewer canvas');
  assert.equal(await page.getByRole('button', { name: '实时画面', exact: true }).getAttribute('aria-pressed'), 'false');
  await page.locator('img.phone-screen:not([hidden])').waitFor();
  await page.waitForFunction(() => {
    const image = document.querySelector('img.phone-screen:not([hidden])');
    return image?.complete && image.naturalWidth > 0;
  });
  assert.equal(media.length, 3, 'stopping does not automatically restart live video');
  assert.ok(await page.evaluate(() => fixture.calls.filter(c => /\/preview(\?|$)/.test(c.url || '')).length) > previews, 'view-only screenshot polling resumes');
});

async function attachedPanelPage(t, role = 'operate') {
  const page = await pageFor(t);
  await page.addInitScript(role => { window.fixtureRole = role; }, role);
  await page.route('**/api/info*', async route => {
    const udid = await page.evaluate(headers => {
      (fixture.mediaInfo ||= []).push(headers['x-ictl-device']);
      return fixture.state.deviceId;
    },route.request().headers());
    await route.fulfill({json:{udid,width:100,height:200,video:null,device_video:false}});
  });
  await page.route('**/stream?*', route => route.fulfill({status:404,body:'fixture'}));
  await page.goto(base + '/console/session/fixture-local');
  await waitForStatus(page, '可以控制');
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.choose).length), 0);
  assert.ok(await page.evaluate(() => fixture.calls.some(c => c.url?.endsWith('/api/sessions/fixture-local') && c.method === 'GET')));
  return page;
}

test('F3b attached panels list/filter apps and elements and pin every action', async t => {
  const page = await attachedPanelPage(t);
  const alert = page.getByRole('alertdialog', {name:'系统弹窗'});
  await alert.waitFor();
  await alert.getByRole('button', {name:'允许',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_tap'));
  await openTab(page,'设备');
  const apps = page.getByRole('region',{name:'应用',exact:true});
  const elements = page.getByRole('region',{name:'元素',exact:true});
  await apps.getByRole('checkbox',{name:'包含系统 App'}).check();
  await apps.getByRole('button',{name:'读取 App',exact:true}).click();
  await apps.getByText('Settings',{exact:true}).waitFor();
  await page.locator('#local-app-query').fill('test.fixture');
  assert.equal(await apps.getByRole('button',{name:'启动',exact:true}).count(),1);
  await apps.getByRole('button',{name:'启动',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_launch_app'));
  await apps.getByRole('button',{name:'结束',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_terminate_app'));
  await elements.getByRole('button',{name:'读取元素',exact:true}).click();
  await elements.getByText('2 个元素',{exact:true}).waitFor();
  await page.locator('#local-element-query').fill('Text');
  await elements.getByRole('button',{name:'点它',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_tap_element'));
  const commands = await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')));
  assert.ok(commands.every(c => c.url === '/console/api/sessions/fixture-local/command' && c.body.deviceId === '00008140-001234567890ABCD'));
  assert.deepEqual(commands.find(c => c.body.tool === 'phone_tap_element').body.args,{text:'Save',index:1});
  assert.deepEqual(commands.filter(c => c.body.tool === 'phone_list_apps').map(c=>c.body.args.include_system),[false,true]);
  assert.ok(commands.every(c => !c.headers?.Authorization));
  assert.deepEqual(commands.find(c=>c.body.tool === 'phone_launch_app').body.args,{app:'test.fixture'});
  await page.getByLabel('版本更新').locator('summary').click();
  await page.getByRole('button',{name:'检查更新',exact:true}).click();
  await page.waitForFunction(() => fixture.updateChecks === 1);
  assert.equal(await page.evaluate(() => fixture.calls.find(c => c.url === '/api/updates/check').headers['X-Ictl-Device']), '00008140-001234567890ABCD');
});

test('F3b view visitors read panels and alerts without enabling device mutations', async t => {
  const page = await attachedPanelPage(t,'view');
  const alert = page.getByRole('alertdialog',{name:'系统弹窗'});
  await alert.waitFor();
  assert.equal(await alert.getByRole('button',{name:'允许',exact:true}).isDisabled(),true);
  assert.equal(await alert.getByRole('button',{name:'不允许',exact:true}).isDisabled(),true);
  await openTab(page,'设备');
  await page.getByRole('button',{name:'读取 App',exact:true}).click();
  const apps = page.getByRole('region',{name:'应用',exact:true});
  await apps.getByText('Fixture App',{exact:true}).waitFor();
  assert.equal(await apps.getByRole('button',{name:'启动',exact:true}).isDisabled(),true);
  assert.equal(await apps.getByRole('button',{name:'结束',exact:true}).isDisabled(),true);
  await page.getByRole('button',{name:'读取元素',exact:true}).click();
  const elements = page.getByRole('region',{name:'元素',exact:true});
  await elements.getByText('2 个元素',{exact:true}).waitFor();
  assert.equal(await elements.getByRole('button',{name:'点它',exact:true}).first().isDisabled(),true);
  await page.getByLabel('版本更新').locator('summary').click();
  assert.equal(await page.getByRole('button',{name:'检查更新',exact:true}).isDisabled(),true);
  const calls = await page.evaluate(() => fixture.calls);
  assert.equal(calls.filter(c => c.url?.endsWith('/command')).length,0);
  for (const route of ['/api/apps?system=0','/api/elements?filter=','/api/alert']) {
    assert.equal(calls.find(c => c.url === route).headers['X-Ictl-Device'],'00008140-001234567890ABCD');
  }
});

test('F3b delayed panel results are discarded after attachment identity changes', async t => {
  const page = await attachedPanelPage(t);
  await openTab(page,'设备');
  await page.evaluate(() => {fixture.holdNextCommand = true;});
  await page.getByRole('button',{name:'读取 App',exact:true}).click();
  await page.waitForFunction(() => fixture.heldCommand);
  await page.evaluate(() => {fixture.state.deviceId = '00008140-0000000000000001';});
  await page.waitForFunction(() => document.querySelector('.info-list')?.textContent.includes('fixture-local'));
  // Allow the ordinary session poll to publish the changed snapshot before releasing the command.
  await page.waitForFunction(() => document.querySelector('[aria-label="应用"]')?.textContent.includes('读取已安装的 App。'));
  await page.evaluate(() => fixture.releaseCommand());
  await page.getByRole('button',{name:'读取 App',exact:true}).waitFor();
  await page.waitForFunction(() => !document.querySelector('[aria-label="应用"]')?.textContent.includes('正在读取 App'));
  assert.equal(await page.getByRole('region',{name:'应用',exact:true}).getByRole('button',{name:'启动',exact:true}).count(),0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.body?.tool === 'phone_launch_app').length),0);
});

test('F3b standalone browser-owned sessions do not request or show host panels', async t => {
  const page = await pageFor(t);
  await connect(page);
  await openTab(page,'设备');
  assert.equal(await page.getByRole('region',{name:'应用',exact:true}).count(),0);
  assert.equal(await page.getByLabel('版本更新').count(),0);
  assert.equal(await page.getByRole('alertdialog',{name:'系统弹窗'}).count(),0);
  assert.equal(await page.locator('#viewer-zoom').count(),0);
  assert.equal(await page.getByRole('button',{name:'回车',exact:true}).count(),0);
  assert.equal(await page.getByRole('checkbox',{name:'弱网模式'}).count(),0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => /^\/api\/(updates|alert|apps|elements)/.test(c.url || '')).length),0);
});


test('F3b owner can dismiss alerts and use URL/name/wait tools through pinned commands', async t => {
  const page = await attachedPanelPage(t,'owner');
  await page.getByRole('alertdialog',{name:'系统弹窗'}).getByRole('button',{name:'不允许',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_tap'));
  await openTab(page,'设备');
  await page.locator('#local-url').fill('https://example.com');
  await page.getByRole('button',{name:'打开链接',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_open_url'));
  await page.locator('#local-element-name').fill('Save');
  await page.getByRole('button',{name:'按名称点击',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_tap_element'));
  await page.getByRole('button',{name:'等待 5 秒',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_wait_for'));
  const commands = await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')));
  assert.deepEqual(commands.map(c=>c.body.tool),['phone_tap','phone_open_url','phone_tap_element','phone_wait_for']);
  assert.deepEqual(commands[0].body.args,{x:25,y:80});
  assert.deepEqual(commands[2].body.args,{text:'Save'});
  assert.deepEqual(commands[3].body.args,{text:'Save',timeout:5});
  assert.ok(commands.every(c=>c.body.deviceId === '00008140-001234567890ABCD'));
});

test('F3c local task backend/scope creation, live controls, confirmation and rerun stay on the local model', async t => {
  const page = await attachedPanelPage(t);
  await page.getByRole('region',{name:'本机 Agent 任务',exact:true}).waitFor();
  const panel = page.getByRole('region',{name:'本机 Agent 任务',exact:true});
  assert.equal(await panel.locator('#task-model').count(),0);
  await page.locator('#local-task-backend').selectOption('codex');
  await panel.getByText('允许操作的 App：',{exact:false}).click();
  await panel.getByRole('button',{name:'读取范围 App',exact:true}).click();
  await panel.getByRole('checkbox',{name:'Settings · com.apple.Preferences',exact:true}).check();
  await page.locator('#local-scope-query').fill('test.fixture');
  await panel.getByRole('checkbox',{name:'Fixture App · test.fixture',exact:true}).check();
  await page.locator('#local-task-instruction').fill('Inspect scoped settings');
  await page.locator('#local-task-instruction').press('Enter');
  const task = panel.locator('[data-local-task="local-1"]');
  await task.waitFor();
  await page.waitForFunction(() => fixture.localStreams.has('local-1'));
  const created = await page.evaluate(() => fixture.calls.find(c => c.url === '/api/agent/tasks' && c.method === 'POST'));
  assert.deepEqual(created.body,{prompt:'Inspect scoped settings',agent:'codex',apps:['com.apple.Preferences','test.fixture']});
  await page.evaluate(() => fixture.emitLocal('local-1','step',{id:41,thought:'Reading scoped screen',status:'running'}));
  await task.getByText('Reading scoped screen',{exact:true}).waitFor();
  await task.getByRole('button',{name:'暂停',exact:true}).click();
  await task.getByRole('button',{name:'继续',exact:true}).click();
  await page.evaluate(() => {fixture.rejectLocalControl=true;});
  await task.getByRole('button',{name:'接管',exact:true}).click();
  await panel.getByRole('alert').filter({hasText:'Fixture process fence refused'}).waitFor();
  assert.equal(await task.getByRole('button',{name:'交还 AI',exact:true}).count(),0,'rejected control must not optimistically change state');
  await page.evaluate(() => {fixture.rejectLocalControl=false; fixture.emitLocal('local-1','confirm',{step:42,action:'Send fixture message',detail:'Check before sending'});});
  await task.getByText('Check before sending',{exact:true}).waitFor();
  await task.getByRole('button',{name:'接管',exact:true}).click();
  await task.getByRole('button',{name:'交还 AI',exact:true}).waitFor();
  await task.getByRole('button',{name:'批准并执行',exact:true}).click();
  await task.getByRole('button',{name:'交还 AI',exact:true}).click();
  await task.getByRole('button',{name:'停止本机任务',exact:true}).click();
  await task.getByText('Stopped by fixture',{exact:true}).waitFor();
  const writes = await page.evaluate(() => fixture.calls.filter(c => c.url?.startsWith('/api/agent/tasks/') && c.method==='POST'));
  assert.deepEqual(writes.map(c => c.url.split('/').at(-1)),['pause','resume','takeover','takeover','confirm','handback','stop']);
  assert.deepEqual(writes.find(c=>c.url.endsWith('/confirm')).body,{step:42,approve:true});
  assert.ok(writes.every(c=>c.headers['X-Ictl-Device']==='00008140-001234567890ABCD' && c.credentials==='same-origin' && c.redirect==='error' && !c.headers.Authorization));
  assert.equal(await page.evaluate(() => fixture.calls.some(c => /\/console\/api\/sessions\/.*\/(tasks|messages)/.test(c.url))),false);
  await task.getByRole('button',{name:'重新执行',exact:true}).click();
  const rerunTask = panel.locator('[data-local-task="local-2"]');
  await rerunTask.waitFor();
  const rerunRequest = await page.evaluate(() => fixture.calls.filter(c => c.url==='/api/agent/tasks' && c.method==='POST').at(-1));
  assert.deepEqual(rerunRequest.body,created.body,'rerun starts a new local task with its backend and scope');
  await rerunTask.getByRole('button',{name:'停止本机任务',exact:true}).click();
  await rerunTask.getByText('Stopped by fixture',{exact:true}).waitFor();
  // Every advertised backend uses the same creation path, including new backend IDs.
  await page.locator('#local-task-backend').selectOption('future');
  await page.locator('#local-task-instruction').fill('Future backend task');
  await panel.getByRole('button',{name:'发送本机任务',exact:true}).click();
  const future = panel.locator('[data-local-task="local-3"]');
  await future.waitFor();
  await future.getByRole('button',{name:'停止本机任务',exact:true}).click();
  await future.getByText('Stopped by fixture',{exact:true}).waitFor();
  await task.getByRole('button',{name:'删除记录',exact:true}).click();
  await task.getByRole('button',{name:'确认删除',exact:true}).click();
  await task.waitFor({state:'detached'});
  await page.reload();
  await panel.waitFor();
  await future.waitFor();
  assert.equal(await task.count(),0,'deleted browser record is not re-imported from daemon history');
  await panel.getByRole('button',{name:'清空本机记录',exact:true}).click();
  await panel.getByRole('button',{name:'确认清空',exact:true}).click();
  await future.waitFor({state:'detached'});
  assert.equal(await page.evaluate(() => fixture.calls.some(c => c.method==='DELETE' && c.url.startsWith('/api/agent/'))),false);
});

test('F3c adopts tasks started elsewhere, read-only role cannot create/control, and reconciles current generation', async t => {
  const page = await attachedPanelPage(t,'view');
  await page.evaluate(() => fixture.localRecords.push({id:'external-1',owner:'phone-use task run',title:'External local task',udid:fixture.state.deviceId,state:'running',started:Date.now(),apps:[]}));
  const panel = page.getByRole('region',{name:'本机 Agent 任务',exact:true});
  const task = panel.locator('[data-local-task="external-1"]');
  await task.waitFor();
  await page.waitForFunction(() => fixture.localStreams.has('external-1'));
  await page.evaluate(() => fixture.emitLocal('external-1','confirm',{step:9,action:'External confirmation',detail:'Read only question'}));
  await task.getByText('Read only question',{exact:true}).waitFor();
  for (const name of ['批准并执行','拒绝','接管','停止本机任务']) assert.equal(await task.getByRole('button',{name,exact:true}).isDisabled(),true);
  assert.equal(await page.locator('#local-task-instruction').isDisabled(),true);
  assert.equal(await page.locator('#local-task-backend').isDisabled(),true);
  assert.equal(await panel.getByRole('button',{name:'发送本机任务',exact:true}).isDisabled(),true);
  assert.equal(await task.getByRole('button',{name:'重新执行',exact:true}).count(),0);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.method==='POST' && c.url.startsWith('/api/agent/')).length),0);
  await page.evaluate(() => fixture.emitLocal('external-1','state',{state:'paused'}));
  assert.equal(await task.getByRole('button',{name:'继续',exact:true}).isDisabled(),true);
  await page.evaluate(() => fixture.emitLocal('external-1','state',{state:'takeover'}));
  assert.equal(await task.getByRole('button',{name:'交还 AI',exact:true}).isDisabled(),true);
  await page.evaluate(() => fixture.emitLocal('external-1','done',{ok:true,summary:'External summary'}));
  await task.getByText('External summary',{exact:true}).waitFor();
  assert.equal(await task.getByRole('button',{name:'重新执行',exact:true}).count(),0);
  const operate = await attachedPanelPage(t);
  await operate.evaluate(() => {fixture.localDaemon={control:{phase:'NeedsReconciliation',generation:123,inFlight:0,contactHeld:false}};});
  const reconcile=operate.getByRole('button',{name:'核对并恢复本机控制',exact:true});
  await reconcile.waitFor();
  // The button must read the latest generation at click time, not use its polling snapshot.
  await operate.evaluate(() => {fixture.localDaemon.control.generation=124;});
  await reconcile.click();
  await operate.waitForFunction(() => fixture.calls.some(c=>c.url==='/api/reconcile'));
  const request=await operate.evaluate(() => fixture.calls.find(c=>c.url==='/api/reconcile'));
  assert.deepEqual(request.body,{generation:124});
  assert.equal(request.headers['X-Ictl-Device'],'00008140-001234567890ABCD');
  assert.equal(request.redirect,'error');
});

test('F3c ordinary gateway sessions retain gateway task UI without host task requests', async t => {
  const page=await pageFor(t);
  await connect(page);
  await page.locator('#task-model').waitFor();
  assert.equal(await page.locator('#local-task-backend').count(),0);
  assert.equal(await page.evaluate(() => fixture.calls.some(c=>c.url?.startsWith('/api/agent/') || c.url==='/api/reconcile')),false);
});

test('F3c embedded non-local browser session keeps its gateway model and mounted messages route', async t => {
  const page=await pageFor(t);
  await page.goto(base + '/console/connect');
  await connect(page);
  await page.locator('#task-model').selectOption('fixture/other');
  await page.locator('#task-instruction').fill('Gateway task on browser-owned session');
  await page.getByRole('button',{name:'发送',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c=>c.url==='/console/api/sessions/session-1/messages'));
  assert.equal(await page.locator('#local-task-backend').count(),0);
  assert.equal(await page.evaluate(() => fixture.calls.some(c=>c.url?.startsWith('/api/agent/') || c.url==='/api/reconcile')),false);
});

test('F3c-2 local checklist and setup preserve role, cookies, fresh generation and device fences', async t => {
  const page = await attachedPanelPage(t);
  await openTab(page,'设备');
  const setup = page.getByRole('region',{name:'本机设备设置',exact:true});
  await setup.getByText('Fixture App',{exact:true}).waitFor();
  assert.match(await setup.textContent(), /自动解锁已配置是/);
  assert.match(await setup.textContent(), /Android ADB 可用是/);
  assert.match(await setup.textContent(), /HarmonyOS HDC 可用否/);
  assert.match(await setup.textContent(), /2033-/);
  await page.evaluate(() => { fixture.holdSign=true; });
  await setup.getByRole('button',{name:'签名并安装 WDA',exact:true}).click();
  await setup.getByText(/正在签名并安装 WebDriverAgent/).waitFor();
  assert.equal(await setup.getByRole('button',{name:'重试 WDA',exact:true}).isDisabled(),true);
  await page.evaluate(() => fixture.releaseSign());
  await setup.getByText('WDA installed',{exact:true}).waitFor();
  // The rendered generation was 7; a retry reads the daemon again at click time.
  await page.evaluate(() => { fixture.localDaemon={...fixture.localDaemon, state:'WdaFailed', device:{udid:fixture.state.deviceId},wda_supervisor:{phase:'failed'},control:{generation:99}}; });
  await setup.getByRole('button',{name:'重试 WDA',exact:true}).click();
  await setup.getByText('WDA recovery requested',{exact:true}).waitFor();
  const calls = await page.evaluate(() => fixture.calls.filter(c => /^\/api\/(sign|wda-retry|daemon|status|info)$/.test(c.url)));
  assert.deepEqual(calls.find(c=>c.url==='/api/wda-retry').body,{generation:99});
  for (const call of calls) {
    assert.equal(call.headers['X-Ictl-Device'],'00008140-001234567890ABCD');
    assert.equal(call.credentials,'same-origin');
    assert.equal(call.redirect,'error');
    assert.equal(call.headers.Authorization,undefined);
  }
});

test('F3c-2 selection follows the new attachment and restarts the pinned live screen; auto and rejection stay explicit', async t => {
  const page = await attachedPanelPage(t);
  await openTab(page,'设备');
  const setup = page.getByRole('region',{name:'本机设备设置',exact:true});
  await setup.getByText('Fixture App',{exact:true}).waitFor();
  await page.evaluate(() => { fixture.rejectSetup=true; });
  await page.locator('#local-device-select').selectOption('android:SECOND');
  await setup.getByText('Device is not connected',{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>fixture.state.id),'fixture-local');
  await page.evaluate(() => { fixture.rejectSetup=false; });
  await page.locator('#local-device-select').selectOption('');
  await page.locator('#local-device-select').selectOption('android:SECOND');
  await page.waitForFunction(()=>document.querySelector('.info-list')?.textContent.includes('fixture-local-next'));
  assert.match(page.url(),/\/console\/session\/fixture-local-next$/);
  await page.waitForFunction(()=>fixture.calls.some(c=>c.url==='/api/status'&&c.headers['X-Ictl-Device']==='android:SECOND'));
  // viewer-live uses the real fetch; its info request must also move to the new ID.
  await page.waitForFunction(()=>fixture.mediaInfo?.includes('android:SECOND'));
  await setup.getByRole('button',{name:'自动选择',exact:true}).click();
  await page.waitForFunction(()=>fixture.calls.some(c=>c.url==='/api/select'&&c.body.device==='auto'));
  const calls = await page.evaluate(()=>fixture.calls.filter(c=>c.url==='/api/select'));
  assert.deepEqual(calls[1].body,{device:'android:SECOND',exact:true});
  assert.equal(calls.at(-1).headers['X-Ictl-Device'],'android:SECOND');
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>c.choose).length),0);
});

test('F3c-2 view checklist is readable but selection, signing and recovery stay disabled', async t => {
  const page = await attachedPanelPage(t,'view');
  await openTab(page,'设备');
  const setup=page.getByRole('region',{name:'本机设备设置',exact:true});
  await setup.getByText('Fixture App',{exact:true}).waitFor();
  for (const name of ['自动选择','签名并安装 WDA','重试 WDA']) assert.equal(await setup.getByRole('button',{name,exact:true}).isDisabled(),true);
  assert.equal(await page.locator('#local-device-select').isDisabled(),true);
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>/^\/api\/(select|sign|wda-retry)$/.test(c.url||'')).length),0);
});

test('F3c-2 fixed host selection and delayed setup reads do not leak across devices', async t => {
  const page = await attachedPanelPage(t);
  await page.evaluate(()=>{fixture.holdSetupStatus=true;});
  await openTab(page,'设备');
  await page.waitForFunction(()=>fixture.releaseSetupStatus);
  await page.evaluate(()=>{fixture.state.deviceId='android:SECOND';fixture.state.id='fixture-local-next';fixture.holdSetupStatus=false;});
  await page.waitForFunction(()=>document.querySelector('.info-list')?.textContent.includes('fixture-local-next'));
  await page.evaluate(()=>fixture.releaseSetupStatus());
  await page.getByRole('region',{name:'本机设备设置',exact:true}).getByText('Fixture App',{exact:true}).waitFor();
  assert.equal(await page.getByText('STALE FOREGROUND',{exact:true}).count(),0);
  await page.evaluate(()=>{fixture.localDaemon={device:{udid:fixture.state.deviceId},fixed:true,devices:[],control:{generation:8}};});
  await page.getByText('设备已由主机配置固定，不能切换。',{exact:true}).waitFor();
  assert.equal(await page.locator('#local-device-select').isDisabled(),true);
});

test('F3c-3 text, Enter-only and submit shortcuts keep the pinned command and role fences', async t => {
  const page = await attachedPanelPage(t);
  const input = page.locator('#phone-text');
  await input.fill('Draft retained');
  await page.evaluate(() => {fixture.holdNextCommand=true;});
  await page.getByRole('button', {name:'回车',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_type_text'));
  await page.waitForFunction(() => fixture.heldCommand && document.querySelector('#phone-text')?.disabled === true);
  assert.equal(await input.inputValue(), 'Draft retained');
  // Request admission precedes completion. A real user cannot focus this disabled
  // input; locator.press() does not wait for editability like fill()/click() do.
  await input.evaluate(el => el.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true})));
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length),1);
  await page.evaluate(() => fixture.releaseCommand());
  await page.waitForFunction(() => document.querySelector('#phone-text')?.disabled === false);
  await input.press('Enter');
  await page.waitForFunction(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length === 2);
  await input.fill('Submit this');
  await input.press('Control+Enter');
  await page.waitForFunction(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length === 3);
  await input.fill('IME draft');
  await input.evaluate(el => el.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',isComposing:true,bubbles:true,cancelable:true})));
  assert.equal(await input.inputValue(),'IME draft');
  await page.getByRole('button', {name:'输入并回车',exact:true}).click();
  await page.waitForFunction(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length === 4);
  const calls = await page.evaluate(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text'));
  assert.deepEqual(calls.map(c=>c.body.args),[
    {text:'',submit:true}, {text:'Draft retained',submit:false}, {text:'Submit this',submit:true}, {text:'IME draft',submit:true},
  ]);
  assert.ok(calls.every(c=>c.url==='/console/api/sessions/fixture-local/command' && c.body.deviceId==='00008140-001234567890ABCD' && !c.headers.Authorization));
  // Finish the last command so the next disabled state proves role revocation.
  await page.waitForFunction(() => document.querySelector('#phone-text')?.disabled === false);
  await page.evaluate(() => {fixture.state.canOperate=false;});
  await page.waitForFunction(() => document.querySelector('#phone-text').disabled);
  assert.equal(await page.getByRole('button',{name:'回车',exact:true}).isDisabled(),true);
  assert.equal(await page.getByRole('button',{name:'输入并回车',exact:true}).isDisabled(),true);
});

test('F3c-3 viewer canvas taps stay exact at every zoom, actual size and fit; low bandwidth reconnects', async t => {
  const page = await pageFor(t,true,{login:false,clock:true,reducedMotion:true});
  const jpeg = Buffer.from(await page.evaluate(()=>fixture.image.imageBase64),'base64');
  const feeds=[];
  await page.route('**/api/info*',route=>route.fulfill({json:{
    udid:'00008140-001234567890ABCD',width:50,height:100,feed_open:true,
    display:{id:'zoom-display',width:50,height:100,rotation:0},
  }}));
  await page.route('**/stream?*',route=>{feeds.push(route.request().url());return route.fulfill({contentType:'image/jpeg',body:jpeg});});
  await page.goto(base+'/console/session/fixture-local');
  const canvas=page.locator('canvas.phone-screen');
  await canvas.waitFor();
  await page.waitForFunction(()=>document.querySelector('canvas.phone-screen')?.width===100);
  await page.clock.runFor(100);
  await page.getByRole('combobox',{name:'手势模式'}).selectOption('tap');
  const values=['0.5','0.67','0.75','0.9','1','1.1','1.25','1.5','1.75','2','fit'];
  for (const zoom of values) {
    await page.locator('#viewer-zoom').selectOption(zoom);
    await page.clock.runFor(100);
    const b=await canvas.boundingBox();
    if(zoom!=='fit') assert.ok(Math.abs(b.width-50*Number(zoom))<0.1,`zoom ${zoom}: measured point width`);
    await page.mouse.click(b.x+b.width*.4,b.y+b.height*.6);
    await page.clock.runFor(100);
    const calls=await page.evaluate(()=>fixture.calls.filter(c=>c.body?.tool==='phone_tap'));
    assert.equal(calls.length,values.indexOf(zoom)+1,`zoom ${zoom}: one tap`);
    assert.deepEqual(calls.at(-1).body.args,{x:20,y:60},`zoom ${zoom}: exact phone points`);
  }
  await page.getByRole('button',{name:'实际大小',exact:true}).click();
  assert.equal(await page.locator('#viewer-zoom').inputValue(),'1');
  await page.getByRole('button',{name:'适应',exact:true}).click();
  assert.equal(await page.locator('#viewer-zoom').inputValue(),'fit');
  const low=page.getByRole('checkbox',{name:'弱网模式'});
  await low.check();
  await page.clock.runFor(100);
  await page.waitForFunction(()=>localStorage.getItem('ictl.lowBandwidth')==='1');
  await page.waitForFunction(()=>document.querySelector('canvas.phone-screen')?.width===100);
  assert.equal(new URL(feeds.at(-1)).searchParams.get('low'),'1');
  assert.ok(feeds.every(f=>new URL(f).searchParams.get('udid')==='00008140-001234567890ABCD'));
  await low.uncheck();
  await page.clock.runFor(100);
  await page.waitForFunction(()=>localStorage.getItem('ictl.lowBandwidth')==='0');
  await page.waitForFunction(()=>document.querySelector('canvas.phone-screen')?.width===100);
  assert.equal(new URL(feeds.at(-1)).searchParams.get('low'),null);
});

test('F3c-3 read-only element rows outline device points on hover and keyboard focus', async t => {
  const page=await attachedPanelPage(t,'view');
  await openTab(page,'设备');
  const panel=page.getByRole('region',{name:'元素',exact:true});
  await panel.getByRole('button',{name:'读取元素',exact:true}).click();
  await panel.getByText('2 个元素',{exact:true}).waitFor();
  const rows=panel.locator('li');
  await rows.first().hover();
  const outline=page.locator('.element-highlight');
  await outline.waitFor();
  assert.deepEqual(await outline.evaluate(el=>['x','y','width','height'].map(k=>el.getAttribute(k))),['1','2','20','10']);
  await page.mouse.move(0,0);
  await outline.waitFor({state:'detached'});
  await rows.last().focus();
  await outline.waitFor();
  assert.equal(await outline.getAttribute('y'),'20');
  assert.equal(await outline.evaluate(el=>getComputedStyle(el.closest('svg')).pointerEvents),'none');
  await page.locator('#local-element-query').fill('Button');
  await outline.waitFor({state:'detached'});
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/command')).length),0);
});

test('F3c-3 update details, copy fallback and persistent appearance/language do not reconnect a session', async t => {
  const page=await attachedPanelPage(t);
  await page.evaluate(()=>{fixture.updateReport={
    release_notes:'# Release\n\n- **Fix** [`tap`](https://example.com)', policy:'auto-patch', install_method:'managed',pinned:false,
    last_success_at:1700000000,published_at:'2026-12-11',retry_after:Date.now()/1000+3600,
    installed_version:'0.5.1',last_update:{target_version:'0.5.1',status:'restored',detail:'fixture restored'},
  };});
  const updates=page.getByLabel('版本更新');
  await updates.locator('summary').click();
  await updates.getByRole('button',{name:'检查更新',exact:true}).click();
  await updates.getByText('Fix tap',{exact:true}).waitFor();
  // Update metadata must not precede/shadow the device's session info-list.
  assert.equal(await page.locator('.info-list').first().evaluate(el => el.matches('.device-panel > .info-list')),true);
  assert.match(await page.locator('.device-panel > .info-list').textContent(),/fixture-local/);
  assert.equal(await updates.locator('dl.update-facts').count(),1);
  assert.match(await updates.textContent(),/空闲时自动安装补丁版/);
  assert.match(await updates.textContent(),/升级失败，已恢复旧版本.*fixture restored/);
  assert.match(await updates.textContent(),/版本不一致/);
  assert.match(await updates.textContent(),/phone-use update policy manual/);
  await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.copiedCommand=text;}}}));
  await updates.getByRole('button',{name:'复制升级命令',exact:true}).click();
  await updates.getByText('已复制',{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>window.copiedCommand),'phone-use update');
  await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async()=>{throw Error('denied');}}}));
  await updates.getByRole('button',{name:'复制升级命令',exact:true}).click();
  await updates.getByText('请选中命令并手动复制。',{exact:true}).waitFor();
  await updates.locator('summary').click();
  await page.locator('#phone-text').fill('preserve my draft');
  await page.locator('.console-preferences summary').click();
  await page.locator('#console-theme').selectOption('dark');
  await page.locator('#console-text-size').selectOption('xlarge');
  await page.locator('#console-language').selectOption('en');
  await page.getByRole('button',{name:'Enter',exact:true}).waitFor();
  assert.equal(await page.locator('html').getAttribute('lang'),'en');
  assert.equal(await page.locator('html').getAttribute('data-scheme'),'dark');
  assert.equal(await page.locator('html').evaluate(el=>getComputedStyle(el).fontSize),'20px');
  assert.equal(await page.locator('#phone-text').inputValue(),'preserve my draft');
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/api/sessions')&&c.method==='POST').length),0);
  await page.reload();
  await page.locator('#phone-text').waitFor();
  assert.equal(await page.locator('html').getAttribute('data-scheme'),'dark');
  assert.equal(await page.locator('html').getAttribute('data-text-size'),'xlarge');
  await page.getByRole('button',{name:'Enter',exact:true}).waitFor();
  await page.locator('.console-preferences summary').click();
  await page.locator('#console-language').selectOption('zh');
  await page.getByRole('button',{name:'回车',exact:true}).waitFor();
});


async function setConsoleLanguage(page, lang) {
  await page.locator('.console-preferences').evaluate(node => { node.open = true; });
  await page.locator('#console-language').selectOption(lang);
  const documentLang = lang === 'zh' ? 'zh-CN' : lang;
  await page.waitForFunction(expected => document.documentElement.lang === expected, documentLang);
}
async function assertEnglishChrome(page, selector) {
  const chrome = await page.locator(selector).evaluate(node => {
    const copy = node.cloneNode(true);
    copy.querySelectorAll('#console-language option[value="zh"]').forEach(node => node.remove());
    return copy.textContent + [...copy.querySelectorAll('*')].flatMap(node =>
      ['aria-label', 'placeholder', 'title', 'alt'].map(attr => node.getAttribute(attr) || '')).join(' ');
  });
  assert.doesNotMatch(chrome, /[\u4e00-\u9fff]/u, 'tested console chrome is fully English');
}

test('follow-up: attached task/device labels and app/element statuses translate live', async t => {
  const page = await attachedPanelPage(t);
  await page.evaluate(() => fixture.localRecords.push({id:'translation-task',owner:'external-runner',title:'Inspect fixture',
    udid:fixture.state.deviceId,state:'takeover',started:Date.now(),apps:['test.fixture']}));
  const task = page.locator('[data-local-task="translation-task"]');
  await task.getByText('执行步骤（0）', {exact:true}).waitFor();
  await setConsoleLanguage(page, 'en');
  await task.getByText('Execution steps (0)', {exact:true}).waitFor();
  await task.getByText('Apps only: test.fixture', {exact:true}).waitFor();
  assert.match(await task.textContent(), /external-runner · external task/);
  await assertEnglishChrome(page, '.local-tasks');
  await setConsoleLanguage(page, 'zh');
  await task.getByText('执行步骤（0）', {exact:true}).waitFor();
  await openTab(page, '设备');
  await page.getByText('读取已安装的 App。', {exact:true}).waitFor();
  await page.getByText('读取当前界面的元素。', {exact:true}).waitFor();
  await setConsoleLanguage(page, 'en');
  await page.getByText('Read installed apps.', {exact:true}).waitFor();
  await page.getByText('Read elements on the current screen.', {exact:true}).waitFor();
  const rows = page.locator('.device-panel > .info-list dt');
  assert.deepEqual(await rows.allTextContents(), ['System','Name','Serial number','Session','Server']);
  await page.getByRole('button', {name:'Disconnect',exact:true}).waitFor();
  await assertEnglishChrome(page, '.device-panel');
  assert.equal(await page.locator('#console-language option[value="zh"]').textContent(), '中文');

  const apps = page.getByRole('region',{name:'Apps',exact:true});
  const elements = page.getByRole('region',{name:'Elements',exact:true});
  await page.evaluate(() => { fixture.holdNextCommand = true; });
  await apps.getByRole('button',{name:'Read apps',exact:true}).click();
  await apps.getByText('Reading apps…',{exact:true}).waitFor();
  await setConsoleLanguage(page, 'zh');
  await page.getByText('正在读取 App…',{exact:true}).waitFor();
  await page.waitForFunction(() => fixture.heldCommand);
  await page.evaluate(() => fixture.releaseCommand());
  await page.getByText('1 个 App',{exact:true}).waitFor();
  await setConsoleLanguage(page, 'en');
  await apps.getByText('1 app',{exact:true}).waitFor();
  await apps.getByRole('checkbox',{name:'Include system apps'}).check();
  await apps.getByText('Read apps again.',{exact:true}).waitFor();
  await page.evaluate(() => {fixture.holdNextCommand=true;fixture.heldCommand=null;
    fixture.panelElements={elements:[{type:'Button',label:'Save',x:1,y:2,width:20,height:10}],incomplete:true};});
  await elements.getByRole('button',{name:'Read elements',exact:true}).click();
  await elements.getByText('Reading elements…',{exact:true}).waitFor();
  await setConsoleLanguage(page, 'zh');
  await page.getByText('正在读取元素…',{exact:true}).waitFor();
  await page.waitForFunction(() => fixture.heldCommand);
  await page.evaluate(() => fixture.releaseCommand());
  await page.getByText('1 个元素 · 列表不完整',{exact:true}).waitFor();
  await setConsoleLanguage(page, 'en');
  await elements.getByText('1 element · incomplete list',{exact:true}).waitFor();
  await assertEnglishChrome(page, '.device-panel');
  await elements.getByRole('button',{name:'Tap',exact:true}).click();
  await elements.getByText('The screen may have changed. Read elements again.',{exact:true}).waitFor();
  await setConsoleLanguage(page, 'zh');
  await page.getByText('界面可能已变化，请重新读取。',{exact:true}).waitFor();
  assert.deepEqual(await rows.allTextContents(), ['系统','名称','序列号','会话','服务器']);
  await page.getByRole('button',{name:'断开连接',exact:true}).waitFor();
});

test('follow-up: daemon attachments never request Apple admin, including on Device', async t => {
  for (const role of ['operate','view','owner']) {
    await t.test(role, async t => {
      const page = await attachedPanelPage(t, role);
      await openTab(page, '设备');
      await page.locator('#local-device-select').waitFor();
      assert.equal(await page.locator('.apple-panel').count(), 0);
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => /\/api\/apple(?:$|\/)/.test(c.url || '')).length), 0);
    });
  }
});

const appleCalls = page => page.evaluate(() =>
  fixture.calls.filter(c => /\/api\/apple(?:\/|$)/.test(c.url || '')));
const settlePage = page => page.evaluate(() =>
  new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));

test('embedded WebUSB Apple setup uses the host cookie role and skips non-owners', async t => {
  for (const role of ['owner', 'operate', 'view', 'unknown']) {
    await t.test(role, async t => {
      const page = await pageFor(t, true, {login:false});
      await page.addInitScript(role => { window.fixtureRole = role === 'unknown' ? undefined : role; }, role);
      await page.goto(base + '/console/connect');
      await openTab(page, 'MCP');
      if (role === 'unknown') await page.evaluate(() => { fixture.appleStatus = 403; });
      assert.deepEqual(await appleCalls(page), []);
      assert.equal(await page.evaluate(() => fixture.calls.some(c => c.url === '/api/info')), false);
      await openTab(page, '设备');
      await page.waitForFunction(() => fixture.calls.some(c => c.url === '/api/info'));
      const roleProbe = await page.evaluate(() => fixture.calls.find(c => c.url === '/api/info'));
      assert.equal(roleProbe.credentials, 'same-origin');
      assert.equal(roleProbe.redirect, 'error');
      assert.equal(roleProbe.headers?.Authorization, undefined);
      if (role === 'owner') {
        await page.locator('#apple-email').waitFor();
        assert.deepEqual((await appleCalls(page)).map(c => [c.method, c.url]), [['GET', '/console/api/apple']]);
        await page.evaluate(() => {
          fixture.appleReply = (url, options) => {
            if (url.endsWith('/login') && options.method === 'POST') {
              fixture.applePending = true;
              return Response.json({state:'needs_code'});
            }
            return Response.json({signedIn:false, pending:fixture.applePending ? 'code' : null});
          };
        });
        await page.locator('#apple-email').fill('owner@example.com');
        await page.locator('#apple-password').fill('fixture-password');
        await page.getByRole('button', {name:'登录 Apple ID', exact:true}).click();
        await page.locator('#apple-code').waitFor();
        const posted = (await appleCalls(page)).filter(c => c.method === 'POST');
        assert.deepEqual(posted.map(c => c.url), ['/console/api/apple/login']);
        assert.equal(posted[0].credentials, 'same-origin');
        assert.equal(posted[0].headers.Authorization, undefined);
      } else {
        if (role === 'unknown') await page.waitForFunction(() => fixture.calls.some(c => c.url === '/console/api/apple'));
        await settlePage(page);
        assert.equal(await page.locator('.apple-panel').count(), 0);
        assert.equal((await appleCalls(page)).length, role === 'unknown' ? 1 : 0);
      }
    });
  }
});

test('Apple setup skips known non-iOS devices', async t => {
  const page = await pageFor(t);
  await connect(page, 'android', false);
  await openTab(page, '设备');
  await settlePage(page);
  assert.deepEqual(await appleCalls(page), []);
  assert.equal(await page.locator('.apple-panel').count(), 0);
});

test('a delayed Apple 403 for server A cannot hide server B or show its old state during a switch', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => {
    fixture.releaseApple = {};
    fixture.appleReply = url => new Promise(resolve => {
      const server = new URL(url, location.origin).hostname;
      fixture.releaseApple[server] = (status, body) => resolve(Response.json(body, {status}));
    });
  });
  await openTab(page, '设备');
  await page.locator('#server-url').fill('https://apple-a.example');
  await page.waitForFunction(() => fixture.releaseApple['apple-a.example']);
  await page.locator('#server-url').fill('https://apple-b.example');
  await page.waitForFunction(() => fixture.releaseApple['apple-b.example']);
  assert.equal(await page.locator('.apple-panel').count(), 0, 'waits for the current server');
  await page.evaluate(() => fixture.releaseApple['apple-b.example'](200, {signedIn:true,email:'b@example.com'}));
  await page.getByText('b@example.com', {exact:true}).waitFor();
  await page.evaluate(() => fixture.releaseApple['apple-a.example'](403, {error:'Forbidden'}));
  await settlePage(page);
  assert.equal(await page.getByText('b@example.com', {exact:true}).isVisible(), true);

  await page.locator('#server-url').fill('https://apple-c.example');
  await page.waitForFunction(() => fixture.releaseApple['apple-c.example']);
  assert.equal(await page.getByText('b@example.com', {exact:true}).count(), 0);
  assert.equal(await page.locator('.apple-panel').count(), 0, 'no stored account displayed during authorization');
  await page.evaluate(() => fixture.releaseApple['apple-c.example'](200, {signedIn:false}));
  await page.locator('#apple-email').waitFor();
  assert.equal((await appleCalls(page)).every(c => c.method === 'GET'), true);
});

test('a delayed Apple login cannot mutate a different token or replay the action', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => {
    fixture.appleReply = (_url, options) => options.method === 'GET'
      ? Response.json({signedIn:false})
      : new Promise(resolve => { fixture.finishAppleLogin = () => resolve(Response.json({state:'signed_in'})); });
  });
  await openTab(page, '设备');
  await page.locator('#apple-email').fill('a@example.com');
  await page.locator('#apple-password').fill('fixture-password');
  await page.getByRole('button', {name:'登录 Apple ID', exact:true}).click();
  await page.waitForFunction(() => fixture.finishAppleLogin);
  await page.getByRole('button', {name:'退出登录', exact:true}).click();
  await signIn(page, 'fixture-token-b');
  await openTab(page, '设备');
  await page.locator('#apple-email').waitFor();
  assert.equal(await page.locator('#apple-email').inputValue(), '');
  assert.equal(await page.locator('#apple-password').inputValue(), '');
  const callsForB = await appleCalls(page);
  assert.equal(callsForB.at(-1).headers.Authorization, 'Bearer fixture-token-b');
  await page.evaluate(() => fixture.finishAppleLogin());
  await settlePage(page);
  assert.deepEqual(await appleCalls(page), callsForB, 'the old action neither replays nor refreshes the new panel');
  assert.equal(callsForB.filter(c => c.method === 'POST').length, 1);
  assert.equal(await page.getByText('Apple ID 已登录', {exact:true}).count(), 0);
  assert.equal(await page.locator('#apple-email').isVisible(), true);
});

test('follow-up: Apple admin loads only on Device and hides for canAdmin false or HTTP 403', async t => {
  for (const mode of ['canAdmin', '403']) {
    await t.test(mode, async t => {
      const page = await pageFor(t);
      await page.evaluate(mode => {fixture.appleStatus=mode==='403'?403:200;
        if(mode==='canAdmin') fixture.state.canAdmin=false;}, mode);
      await connect(page);
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/api/apple')).length), 0);
      await openTab(page, 'MCP');
      await page.locator('#mcp-heading').waitFor();
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/api/apple')).length), 0);
      await openTab(page, '设备');
      if (mode === '403') await page.waitForFunction(() => fixture.calls.some(c => c.url?.endsWith('/api/apple')));
      await page.locator('.apple-panel').waitFor({state:'detached'});
      assert.equal(await page.locator('#apple-email').count(), 0);
      assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/api/apple')).length), mode==='403'?1:0);
    });
  }
});


test('follow-up: browser USB device rows, Apple chrome and transport labels translate live', async t => {
  const page = await pageFor(t);
  await page.evaluate(() => { fixture.transportLogs = true; });
  await connect(page);
  await openTab(page, '设备');
  const rows = page.locator('.device-panel > .info-list dt');
  assert.deepEqual(await rows.allTextContents(), ['系统','名称','序列号','会话','链路','服务器']);
  await setConsoleLanguage(page, 'en');
  assert.deepEqual(await rows.allTextContents(), ['System','Name','Serial number','Session','Transport','Server']);
  await page.getByRole('button',{name:'Disconnect',exact:true}).waitFor();
  await page.getByRole('button',{name:'Sign in to Apple ID',exact:true}).waitFor();
  await assertEnglishChrome(page, '.device-panel');
  await setConsoleLanguage(page, 'zh');
  await page.getByRole('button',{name:'断开连接',exact:true}).waitFor();
  assert.deepEqual(await rows.allTextContents(), ['系统','名称','序列号','会话','链路','服务器']);
});

test('starter suggestions translate their labels and insert the displayed language live', async t => {
  const page = await pageFor(t);
  await connect(page, 'ios', false);
  const suggestions = page.locator('.suggestions button');
  const composer = page.locator('#task-instruction');
  const zh = ['打开设置，查看系统版本', '打开时钟，查看已有闹钟', '回到主屏幕'];
  const en = ['Open Settings and check the system version', 'Open Clock and check existing alarms', 'Back to the Home Screen'];
  assert.deepEqual(await suggestions.allTextContents(), zh);
  for (const [lang, labels] of [['en', en], ['zh', zh]]) {
    await setConsoleLanguage(page, lang);
    await page.locator('.console-preferences').evaluate(node => { node.open = false; });
    for (const label of labels) {
      await page.getByRole('button', {name:label, exact:true}).click();
      assert.equal(await composer.inputValue(), label);
    }
  }
});

test('fleet selected count follows actual recipients when a device becomes stale', async t => {
  const page = await browser.newPage(); t.after(()=>page.close());
  let slow=false, sent=[];
  await page.route('**/api/fleet', route=>route.fulfill({json:{devices:[
    {id:'a',deviceId:'one',platform:'ios',ready:true,productName:'A'},
    {id:'b',deviceId:'two',platform:'android',ready:!slow,stale:slow,productName:'B'}]}}));
  await page.route('**/api/fleet/tasks',route=>{sent=route.request().postDataJSON().sessions;return route.fulfill({json:{results:sent.map(session=>({session,ok:true}))}})});
  await page.addInitScript(()=>localStorage.setItem('phone-use.access-token',JSON.stringify({token:'fixture-controller',expiresAt:Date.now()+86400000})));
  await page.goto(base+'/console');
  await page.locator('.fleet-card').nth(1).waitFor();
  await page.locator('.fleet-command-row input').first().check();
  await page.locator('#fleet-instruction').fill('inspect');
  slow=true;
  await page.locator('[data-session-id="b"] .fleet-meta').filter({hasText:/状态暂不可用|Status temporarily unavailable/}).waitFor({timeout:9000});
  const button=page.locator('.fleet-command-row button[type=submit]');
  const label=await button.innerText();
  assert.equal(await button.isEnabled(), true);
  await button.click();
  await page.locator('.fleet-ok').waitFor({timeout:5000});
  const message=await page.locator('.fleet-ok').innerText();
  assert.deepEqual(sent,['a']);
  assert.equal(Number(label.match(/\d+/)[0]),sent.length,`shown=${label}, recipients=${sent.join(',')}, final=${message}`);
});


test('fleet stop all reaches the server even when the batch has not returned a task ID', async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  let epoch = 'before', release;
  const requests = [];
  await page.route('**/api/fleet', route => route.fulfill({json: {
    taskEpoch: epoch, devices: [{id:'a', deviceId:'one', platform:'ios', ready:true}]
  }}));
  await page.route('**/api/fleet/tasks', async route => {
    requests.push(route.request().postDataJSON());
    if (requests.length === 1) await new Promise(resolve => { release = resolve; });
    await route.fulfill({json:{results:[{session:'a',ok:true}]}});
  });
  await page.route('**/api/fleet/stop-all', route => {
    assert.equal(route.request().method(), 'POST');
    assert.deepEqual(route.request().postDataJSON(), {});
    epoch = 'after';
    return route.fulfill({status:202,json:{taskEpoch:epoch,stopRequested:1}});
  });
  await page.addInitScript(() => localStorage.setItem('phone-use.access-token',JSON.stringify({token:'fixture-controller',expiresAt:Date.now()+86400000})));
  await page.goto(base + '/console');
  await page.locator('.fleet-card input[type=checkbox]').check();
  const submit = page.locator('.fleet-command-row button[type=submit]');
  const input = page.locator('#fleet-instruction');
  await input.fill('first');
  const first = page.waitForRequest(r => r.url().endsWith('/api/fleet/tasks'));
  await submit.click();
  await first;
  await page.getByRole('button',{name:/全部停止|Stop all/}).click();
  await page.locator('.fleet-ok').filter({hasText:/已请求停止|Stop requested/}).waitFor();
  const late = page.waitForResponse(r => r.url().endsWith('/api/fleet/tasks'));
  release();
  await late;
  await input.fill('next');
  await submit.click();
  await page.locator('.fleet-ok').filter({hasText:/已下达给|Sent to/}).waitFor();
  assert.deepEqual(requests.map(body => body.taskEpoch), ['before','after']);
});

for (const sentImage of [false, true]) {
  test(`a late message acknowledgement preserves the next draft image (initial attachment: ${sentImage})`, async t => {
    const page = await pageFor(t);
    await connect(page);
    const buffer = Buffer.from(await page.evaluate(() => {
      fixture.holdMessage = true;
      const c = document.createElement('canvas');
      c.width = c.height = 4;
      return c.toDataURL('image/png').split(',')[1];
    }), 'base64');
    const add = async name => {
      await page.getByLabel('添加任务图片').setInputFiles({name, mimeType: 'image/png', buffer});
      await page.locator(`.image-thumbnails img[alt="${name}"]`).waitFor();
    };
    const editor = page.locator('#task-instruction');
    const send = page.locator('.send-button');
    if (sentImage) await add('first.png');
    await editor.fill('first draft');
    await send.click();
    await page.waitForFunction(() => typeof fixture.releaseMessage === 'function');
    assert.equal(await send.isDisabled(), true);
    await editor.fill('second draft');
    // Re-entering identical text is still a new edit.
    const expected = sentImage ? 'first draft' : 'second draft';
    if (sentImage) await editor.fill(expected);
    await add('next.png');
    await page.evaluate(() => fixture.releaseMessage());
    await page.waitForFunction(() => !document.querySelector('.send-button').disabled);
    const sent = await page.evaluate(() => fixture.calls.find(c => c.url?.endsWith('/messages')).body.attachments ?? []);
    assert.equal(sent.length, sentImage ? 1 : 0);
    assert.equal(await editor.inputValue(), expected);
    assert.deepEqual(await page.locator('.image-thumbnails img').evaluateAll(nodes => nodes.map(n => n.alt)), ['next.png']);
  });
}

async function fleetDraft(t, submit, ids = ['one']) {
  const page = await browser.newPage();
  t.after(() => page.close());
  const devices = ids.map(id => ({id, deviceId: id, platform: 'android', ready: true}));
  await page.route('**/api/fleet', route => route.fulfill({json: {devices}}));
  await page.route('**/api/fleet/tasks', submit);
  await page.addInitScript(() => localStorage.setItem('phone-use.access-token', JSON.stringify({token:'fixture-controller',expiresAt:Date.now()+86400000})));
  await page.goto(base + '/console');
  await page.locator('.fleet-card').nth(ids.length - 1).waitFor();
  await page.locator('.fleet-command-row input').first().check();
  const editor = page.locator('#fleet-instruction');
  await editor.fill('unsent draft');
  const started = page.waitForRequest(r => r.url().endsWith('/api/fleet/tasks'));
  await page.locator('.fleet-command-row button[type=submit]').click();
  await started;
  return {editor, alert: page.locator('.fleet-command [role=alert]')};
}

test('a rejected fleet submission preserves the unsent instruction', async t => {
  const {editor, alert} = await fleetDraft(t, route => route.fulfill({status:409,json:{error:'Fleet changed after stop all; refresh before submitting'}}));
  await alert.filter({hasText:/Fleet changed after stop all/}).waitFor();
  assert.equal(await editor.inputValue(), 'unsent draft');
});

for (const confirmed of [false,true]) {
  test(`fleet OCR refusal restores a draft only with a preflight receipt (${confirmed})`, async t => {
    const code = 'CAPABILITY_UNAVAILABLE';
    const {editor,alert} = await fleetDraft(t, route => route.fulfill({status:503,json:{
      error:'OCR unavailable', code, ...(confirmed ? {executionError:{code,stage:'preflight',delivery:'not_sent'}} : {}),
    }}));
    await alert.waitFor();
    assert.match(await alert.innerText(), confirmed ? /OCR unavailable/ : /群控结果未知|outcome unknown/);
    assert.equal(await editor.inputValue(),confirmed ? 'unsent draft' : '');
  });
}

for (const draft of ['new text', '']) {
  test(`a delayed fleet rejection cannot replace a newer draft (${JSON.stringify(draft)})`, async t => {
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const {editor, alert} = await fleetDraft(t, async route => {
      await held;
      await route.fulfill({status:409, json:{error:'Rejected'}});
    });
    await editor.fill('new text');
    if (!draft) await editor.fill('');
    release();
    await alert.filter({hasText:'Rejected'}).waitFor();
    assert.equal(await editor.inputValue(), draft);
  });
}

for (const started of [0, 1]) {
  test(`fleet per-device refusals restore the draft only if no task started (started: ${started})`, async t => {
    const {editor, alert} = await fleetDraft(t, route => {
      const ids = route.request().postDataJSON().sessions;
      assert.deepEqual(ids, ['one', 'two']);
      const results = ids.map((session, i) => i < started ? {session, ok: true} : {session, ok: false, status: 409, error: 'Device busy'});
      return route.fulfill({json: {results}});
    }, ['one', 'two']);
    await alert.filter({hasText:'Device busy'}).waitFor();
    assert.equal(await editor.inputValue(), started ? '' : 'unsent draft');
  });
}

test('unknown fleet delivery warns instead of restoring or resending the command', async t => {
  let attempts = 0;
  const {editor, alert} = await fleetDraft(t, route => { attempts++; return route.abort('failed'); });
  await alert.filter({hasText:/群控结果未知|Fleet submission outcome unknown/}).waitFor();
  assert.equal(await editor.inputValue(), '');
  assert.equal(attempts, 1);
});

test('followup fleet marks invalidated frame',async t=>{
  const page=await browser.newPage();t.after(()=>page.close());page.setDefaultTimeout(8000);
  await page.route('**/api/fleet',r=>r.fulfill({json:{devices:[{id:'a',deviceId:'one',ready:true,platform:'ios',frameRevision:1,frameAgeMs:1,frameFresh:false}]}}));
  await page.route('**/frame.jpg',r=>r.fulfill({contentType:'image/png',body:Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64')}));
  await page.addInitScript(()=>localStorage.setItem('phone-use.access-token',JSON.stringify({token:'fixture',expiresAt:Date.now()+86400000})));
  await page.goto(base+'/console');
  await page.waitForFunction(()=>document.querySelector('.fleet-frame img')?.naturalWidth>0);
  assert.equal(await page.locator('.fleet-frame .frame-stale').isVisible(),true);
});

for (const revisions of [true, false]) {
test(`followup older full preview cannot replace newer frame (revisions: ${revisions})`,async t=>{
  const page=await pageFor(t);page.setDefaultTimeout(7000);await connect(page);
  await page.evaluate(revisions=>{fixture.holdNextPreview=true;if(revisions)fixture.image.frameRevision=10;fixture.state.mcpActivity={revision:1,events:[],takeover:null};},revisions);
  await page.waitForFunction(()=>fixture.heldPreview);
  await page.evaluate(revisions=>{
    const canvas=document.createElement('canvas');canvas.width=200;canvas.height=100;
    fixture.image.imageBase64=canvas.toDataURL('image/jpeg').split(',')[1];
    if(revisions)fixture.image.frameRevision=11;
    fixture.freezeImage=true;
  },revisions);
  await page.getByRole('button',{name:'刷新屏幕',exact:true}).click();
  const width=()=>document.querySelector('.phone-screen')?.naturalWidth;
  await page.waitForFunction(()=>document.querySelector('.phone-screen')?.naturalWidth===200);
  await page.evaluate(()=>fixture.releasePreview());
  await page.waitForTimeout(300);
  assert.equal(await page.evaluate(width),200,'older portrait image replaces landscape frame 11');
});
}
async function fleetWall(t, { legacy = false } = {}) {
  const page = await browser.newPage();
  t.after(() => page.close());
  const devices = [
    { id: 'a', busy: true, task: { id: 'first', state: 'thinking' } },
    { id: 'b', busy: false, task: null },
    { id: 'c', taskRegistered: true, task: null },
    { id: 'd', busy: true, taskRegistered: true, task: {
      id: 'pending', state: 'awaiting_confirmation', confirmation: { actionId: 'one', tool: 'phone_tap', reason: 'Inspect' },
    } },
    { id: 'e', busy: true },
    { id: 'f', mcpActivity: { control: { phase: 'HumanOwned' } } },
  ].map(device => ({ deviceId: device.id, ready: true, platform: 'ios', ...device }));
  const snapshot = legacy ? { devices } : { taskEpoch: 'original', registeredTasks: 1, devices };
  await page.route('**/api/fleet', route => route.fulfill({ json: snapshot }));
  await page.addInitScript(() => localStorage.setItem('phone-use.access-token', JSON.stringify({
    token: 'fixture', expiresAt: Date.now() + 86400000,
  })));
  await page.goto(base + '/console');
  await page.locator('.fleet-card').nth(devices.length - 1).waitFor();
  return page;
}

test('fleet selection excludes active, reserved, busy and human-controlled devices but keeps task controls', async t => {
  const page = await fleetWall(t);
  await page.route('**/api/fleet/tasks', route => route.fulfill({ status: 409, json: { error: 'test' } }));
  const pending = page.locator('[data-session-id="d"]');
  await pending.locator('.fleet-confirm').waitFor();
  assert.equal(await pending.locator('.fleet-confirm button').first().isEnabled(), true);
  assert.equal(await pending.getByRole('button', { name: '停止', exact: true }).isEnabled(), true);
  for (const id of ['a', 'c', 'd', 'e', 'f']) {
    assert.equal(await page.locator(`[data-session-id="${id}"] .fleet-name input`).isDisabled(), true);
  }
  await page.locator('.fleet-command-row input').first().check();
  await page.locator('#fleet-instruction').fill('test');
  const sent = page.waitForRequest(r => r.url().endsWith('/api/fleet/tasks'));
  await page.locator('.fleet-command-row button[type=submit]').click();
  assert.deepEqual((await sent).postDataJSON().sessions, ['b']);
});

test('legacy fleet stop targets only known tasks and warns about unconfirmed results', async t => {
  const page = await fleetWall(t, { legacy: true });
  const stops = [];
  await page.route('**/api/**/stop*', route => {
    const path = new URL(route.request().url()).pathname;
    stops.push(path);
    assert.equal(route.request().method(), 'POST');
    assert.deepEqual(route.request().postDataJSON(), {});
    const id = path.includes('/first/') ? 'first' : 'wrong-task';
    return route.fulfill({ json: { id, state: 'stopped' } });
  });
  await page.getByRole('button', { name: /全部停止|Stop all/ }).click();
  const alert = page.locator('.fleet-command [role=alert]');
  await alert.waitFor();
  assert.match(await alert.innerText(), /只能停止已知任务.*已确认停止 1 个，1 个未确认|only known tasks.*1 confirmed stopped, 1 unconfirmed/);
  assert.deepEqual(stops.sort(), ['/api/sessions/a/tasks/first/stop', '/api/sessions/d/tasks/pending/stop']);
  assert.equal(await page.locator('.fleet-ok').count(), 0);
});

for (const invalid of [true, false]) {
  test(`fleet stop ${invalid ? 'malformed reply' : 'failure'} remains visible after late submission success`, async t => {
    const page = await fleetWall(t);
    let release;
    const held = new Promise(resolve => { release = resolve; });
    await page.route('**/api/fleet/tasks', async route => {
      await held;
      await route.fulfill({ json: { results: [{ session: 'b', ok: true }] } });
    });
    const stops = [];
    await page.route('**/api/**/stop*', route => {
      stops.push(new URL(route.request().url()).pathname);
      return route.fulfill(invalid
        ? { status: 200, contentType: 'text/html', body: '<html>Missing route</html>' }
        : { status: 503, json: { error: 'Stop unavailable' } });
    });
    await page.locator('[data-session-id="b"] .fleet-name input').check();
    await page.locator('#fleet-instruction').fill('test');
    const sent = page.waitForRequest(r => r.url().endsWith('/api/fleet/tasks'));
    await page.locator('.fleet-command-row button[type=submit]').click();
    await sent;
    await page.getByRole('button', { name: /全部停止|Stop all/ }).click();
    const notice = page.locator('.fleet-command p[role]');
    await notice.waitFor();
    assert.equal(await notice.getAttribute('role'), 'alert', await notice.innerText());
    const warning = await notice.innerText();
    assert.match(warning, invalid ? /未收到有效的停止回执|No valid stop receipt/ : /Stop unavailable/);
    release();
    await page.locator('.fleet-ok').filter({ hasText: /已下达给|Sent to/ }).waitFor();
    assert.equal(await page.locator('.fleet-command [role=alert]').innerText(), warning);
    assert.deepEqual(stops, ['/api/fleet/stop-all']);
  });
}

async function submitManualText(page, text) {
  const draft = page.locator('#phone-text');
  await draft.fill(text);
  await page.getByRole('button', { name: '输入', exact: true }).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'phone_type_text'));
  return draft;
}

for (const [name, outcome, blocked, expected] of [
  ['restores a draft when explicitly not sent', { delivery: 'not_sent' }, false, 'unsent draft'],
  ['preserves text for review and blocks input when delivery is unknown', { delivery: 'unknown' }, true, 'unsent draft'],
  ['blocks on an unknown side effect without offering sent text again', { delivery: 'sent', side_effect_delivery: 'unknown' }, true, ''],
]) {
  test(`manual text ${name}`, async t => {
    const page = await pageFor(t);
    await connect(page);
    await page.evaluate(outcome => {
      fixture.commandReply = { kind: 'text', text: 'executor response', outcome };
    }, outcome);
    const draft = await submitManualText(page, 'unsent draft');
    const frame = page.locator('.phone-frame[data-dispatch-state="idle"]');
    await frame.waitFor();
    assert.equal(await frame.getAttribute('data-input-state'), blocked ? 'blocked' : 'ready');
    assert.equal(await draft.inputValue(), expected);
    assert.equal(await draft.isDisabled(), blocked);
    assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length), 1);
  });
}

test('a previous session tap cannot settle the next tap with the same operation ID', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => { fixture.deferredCommands = []; });
  const tap = async count => {
    const point = await screenPoint(page);
    await page.mouse.click(point.x, point.y);
    await page.waitForFunction(n => fixture.deferredCommands.length === n, count);
    return page.locator('.input-mark').getAttribute('data-operation');
  };
  const first = await tap(1);
  await disconnect(page);
  await connect(page);
  assert.equal(await tap(2), first);
  await page.evaluate(async () => {
    fixture.deferredCommands[0]({ kind: 'text', text: 'first session ok', outcome: { delivery: 'sent' } });
    await new Promise(requestAnimationFrame);
  });
  assert.equal(await page.locator('.input-mark').getAttribute('data-state'), 'queued');
  await page.evaluate(() => fixture.deferredCommands[1]({
    kind: 'error', message: 'unknown', failure: { stage: 'reply', delivery: 'unknown' },
  }));
  await page.locator('.phone-frame[data-dispatch-state="idle"]').waitFor();
  assert.equal(await page.locator('.phone-frame').getAttribute('data-input-state'), 'blocked');
  assert.equal(await page.locator('.input-mark').getAttribute('data-state'), 'unknown');
});

test('a failed preview after confirmed manual text reports the refresh error and keeps the draft empty', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.commandReply = { kind: 'text', text: 'sent', outcome: { delivery: 'sent' } };
    fixture.failPreview = true;
  });
  const draft = await submitManualText(page, 'already sent');
  await page.locator('.phone-frame[data-dispatch-state="idle"]').waitFor();
  assert.equal(await draft.inputValue(), '');
  await page.locator('.toast.error').filter({ hasText: /刷新屏幕失败|Screen refresh failed/ }).waitFor();
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.body?.tool === 'phone_type_text').length), 1);
});

test('a late manual text rejection cannot restore the previous session draft', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => { fixture.deferredCommands = []; });
  await submitManualText(page, 'old session draft');
  await disconnect(page);
  await connect(page);
  await page.evaluate(() => fixture.deferredCommands[0]({ kind: 'text', outcome: { delivery: 'not_sent' } }));
  await page.locator('.phone-frame[data-dispatch-state="idle"]').waitFor();
  assert.equal(await page.locator('#phone-text').inputValue(), '');
});

test('a read-only wait with no input delivery still shows its result without blocking', async t => {
  const page = await attachedPanelPage(t, 'owner');
  await openTab(page, '设备');
  await page.evaluate(() => {
    fixture.commandReply = { kind: 'text', text: 'Wait completed', outcome: { delivery: 'not_sent' } };
  });
  await page.locator('#local-element-name').fill('Save');
  await page.getByRole('button', { name: '等待 5 秒', exact: true }).click();
  await page.locator('.toast').filter({ hasText: 'Wait completed' }).waitFor();
  assert.equal(await page.locator('#phone-text').isEnabled(), true);
});

for (const platform of ['android','ios','harmony']) test(`${platform} WebUSB frame guard is opt-in and scoped to the submitted message`, async t => {
  const page = await pageFor(t, true);
  await page.evaluate(() => { fixture.localLive = true; fixture.livePixels = [100, 200]; });
  await connect(page, platform, false);
  if (platform==='harmony') {
    await page.locator('.task-options summary').click();
    await page.getByText('本次任务操作前复核（实验）',{exact:true}).waitFor();
    await page.locator('.task-options summary').click();
    await page.getByRole('button',{name:'实时画面',exact:true}).click();
  }
  await page.locator('canvas.phone-screen').waitFor();
  await page.locator('.task-options summary').click();
  await page.getByText('本次任务持续观察（实验）',{exact:true}).waitFor();
  const option = page.getByTestId('frame-guard');
  await option.waitFor();
  assert.equal(await option.isChecked(), false);
  assert.equal(await page.getByTestId('settings-row-hint').count(),0);
  await option.check();
  assert.match(await page.getByTestId('settings-row-hint').textContent(),platform==='ios'?/「通用」/:/「关于手机」/);
  await page.locator('.task-options summary').click();
  await page.locator('#task-instruction').fill('按时间排序');
  await page.getByRole('button', {name: /^发送$/}).click();
  await page.waitForFunction(() => fixture.calls.some(c => c.url?.endsWith('/messages')));
  const body = await page.evaluate(() => fixture.calls.find(c => c.url?.endsWith('/messages')).body);
  assert.equal(body.frameGuard, true);
  assert.equal(body.autoConfirm, false);
});

for (const platform of ['ios','android','harmony']) test(`${platform} snapshot guide is explicit and marks only the selected pixels`, async t => {
  const page=await pageFor(t);
  if(platform !== 'ios') await page.evaluate(()=>{fixture.localLive=true;fixture.livePixels=[100,200];});
  await connect(page,platform);
  if(platform === 'harmony') await page.getByRole('button',{name:'实时画面',exact:true}).click();
  await page.locator('.phone-frame[data-frame-state=fresh]').waitFor();
  const posted=()=>page.evaluate(()=>fixture.calls.filter(c=>c.method==='POST').map(c=>c.url));
  const before=await posted();
  await page.getByTestId('guide-open').click();
  const dialog=page.locator('.guide-dialog[open]');
  await dialog.waitFor({timeout:4000});
  const src=await dialog.locator('img').getAttribute('src');
  assert.ok(src.startsWith('data:image/jpeg;base64,'));
  assert.deepEqual(await posted(),before,'opening the dialog sends nothing');
  if(platform!=='ios') await page.evaluate(()=>fixture.drawLive(200,100));
  await dialog.getByRole('textbox').fill('在哪里？');
  await dialog.getByRole('button',{name:'获取指导'}).click();
  const ring=dialog.locator('svg.guide-mark circle').first();
  await ring.waitFor({timeout:4000});
  assert.equal(await ring.getAttribute('cx'),'25');
  assert.equal(await ring.getAttribute('cy'),'60');
  assert.equal(await dialog.locator('img').getAttribute('src'),src);
  assert.equal(await page.locator('.phone-frame .guide-mark').count(),0);
  assert.equal(await ring.evaluate(el=>getComputedStyle(el).pointerEvents),'none');
  const call=await page.evaluate(()=>fixture.calls.find(c=>c.url?.endsWith('/guide')));
  assert.deepEqual(call.body,{instruction:'在哪里？',model:'fixture/default',imageBase64:src.split(',')[1]});
  assert.deepEqual(await posted(),[...before,call.url]);
  await page.keyboard.press('Escape');
  await page.waitForFunction(()=>!document.querySelector('.guide-dialog img').hasAttribute('src'));
  assert.equal(await page.locator('.guide-mark').count(),0);
});

for (const scenario of ['show','late','mismatch','expires']) test(`confirmation target is bound to one human review: ${scenario}`, async t=>{
  const page=await pageFor(t);
  page.setDefaultTimeout(6000);
  await page.evaluate(()=>{fixture.enableReview=true;});
  await connect(page);
  await page.evaluate(scenario=>{
    fixture.holdReview=scenario==='late';
    fixture.reviewResult=scenario==='mismatch'?{actionId:'another'}:scenario==='expires'?{remainingMs:700}:{};
    fixture.state.task={id:'task',state:'awaiting_confirmation',instruction:'Review',steps:[],
      confirmation:{actionId:'first',tool:'phone_swipe',args:{from_x:25,from_y:140,to_x:30,to_y:40},reason:'Check first',canPreview:true}};
  },scenario);
  const toggle=page.getByTestId('review-toggle');await toggle.waitFor();
  assert.equal(await page.evaluate(()=>fixture.reviewSignal===undefined),true);
  await toggle.click();await page.waitForFunction(()=>!!fixture.reviewSignal);
  const mark=page.locator('.review-target .guide-mark');
  const unavailable=page.getByText('位置预览不可用或已过期');
  if(scenario==='late') {
    await page.evaluate(()=>{fixture.state.task.confirmation={...fixture.state.task.confirmation,actionId:'second',reason:'Check second'};});
    await page.getByText('Check second',{exact:true}).waitFor();
    await page.waitForFunction(()=>fixture.reviewSignal.aborted);
    await page.evaluate(()=>fixture.releaseReview());
    assert.equal(await page.locator('.review-target').count(),0);
  } else if(scenario==='mismatch') {
    await unavailable.waitFor();assert.equal(await mark.count(),0);
  } else {
    await mark.locator('path').waitFor();
    assert.equal(await mark.getAttribute('viewBox'),'0 0 100 200');
    assert.equal(await page.locator('.phone-frame .guide-mark').count(),0);
    if(scenario==='expires') {await unavailable.waitFor();assert.equal(await mark.count(),0);}
    else {await toggle.click();await page.locator('.review-target').waitFor({state:'detached'});}
  }
  const posts=await page.evaluate(()=>fixture.calls.filter(c=>c.method==='POST'&&/\/(confirmation-preview|command|confirm|guide|messages|tasks)$/.test(c.url)));
  assert.equal(posts.length,1);assert.ok(posts[0].url.endsWith('/confirmation-preview'));
  assert.deepEqual(posts[0].body,{taskId:'task',actionId:'first'});
  assert.equal(posts[0].headers.Authorization,'Bearer fixture-human-review');
  assert.equal(await page.getByRole('button',{name:'确认这一步',exact:true}).isEnabled(),true);
});

for(const platform of ['ios','android','harmony']) test(`${platform} guide text searches one frozen frame repeatedly without sending the keyword`,async t=>{
  const page=await pageFor(t);page.setDefaultTimeout(6000);
  if(platform!=='ios') await page.evaluate(()=>{fixture.localLive=true;fixture.livePixels=[100,200];});
  await connect(page,platform);
  if(platform==='harmony')await page.getByRole('button',{name:'实时画面',exact:true}).click();
  await page.locator('.phone-frame[data-frame-state=fresh]').waitFor();
  await page.getByTestId('guide-open').click();
  const dialog=page.locator('.guide-dialog[open]');
  await dialog.getByRole('button',{name:'查找文字'}).click();
  const field=dialog.getByRole('textbox');
  const requests=()=>page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/guide-text')));
  await field.fill('设置');assert.equal((await requests()).length,0);
  await dialog.getByRole('button',{name:'识别并查找'}).click();
  const matches=dialog.locator('.guide-hits polygon');
  await matches.first().waitFor();assert.equal(await matches.count(),2);
  const active=dialog.locator('.guide-hits .current');
  assert.equal(await active.getAttribute('points'),'10,10 80,10 80,22 10,22');
  await dialog.getByRole('button',{name:'下一处'}).click();
  assert.equal(await active.getAttribute('points'),'10,50 80,50 80,62 10,62');
  await field.fill('phone  123');await dialog.getByText('匹配行 1 / 1').waitFor();
  assert.equal(await matches.count(),1);
  await field.fill('DO_NOT_UPLOAD_THIS_QUERY');await dialog.getByText('未找到匹配的文字行').waitFor();
  assert.equal(await matches.count(),0);
  await field.press('Enter');
  const req=await requests();assert.equal(req.length,1);
  assert.deepEqual(Object.keys(req[0].body),['imageBase64']);
  assert.equal(await page.evaluate(()=>JSON.stringify(fixture.calls).includes('DO_NOT_UPLOAD_THIS_QUERY')),false);
  await dialog.getByRole('button',{name:'AI 指导'}).click();
  assert.equal(await field.inputValue(),'');
  assert.equal(await dialog.getByRole('button',{name:'获取指导'}).isEnabled(),false);
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>/\/(guide|command|messages|tasks)$/.test(c.url||'')).length),0);
});

test('guide text clears the old index on crop and requires explicit scanning again',async t=>{
  const page=await pageFor(t);page.setDefaultTimeout(6000);
  await page.setViewportSize({width:390,height:844});await connect(page);
  await page.getByTestId('guide-open').click();
  const dialog=page.locator('.guide-dialog[open]'),image=dialog.locator('.guide-picture img');
  await dialog.getByRole('button',{name:'查找文字'}).click();
  await dialog.getByRole('textbox').fill('设置');
  const scan=dialog.getByRole('button',{name:'识别并查找'});
  await scan.click();await dialog.getByText('匹配行 1 / 2').waitFor();
  const original=await image.getAttribute('src');
  await dialog.getByRole('button',{name:'框选局部'}).click();
  const rect=await image.boundingBox();
  await page.mouse.move(rect.x+rect.width*.1,rect.y+rect.height*.1);await page.mouse.down();
  await page.mouse.move(rect.x+rect.width*.8,rect.y+rect.height*.7);await page.mouse.up();
  await scan.waitFor();
  await page.waitForFunction(()=>document.querySelector('.guide-picture img').naturalWidth<95 && !document.querySelector('.guide-question button').disabled);
  assert.equal(await dialog.locator('.guide-hits polygon').count(),0);
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/guide-text')).length),1);
  await image.evaluate(i=>{fixture.textResult={width:i.naturalWidth,height:i.naturalHeight,lines:[]};});
  await scan.click();await dialog.getByText('未找到匹配的文字行').waitFor();
  const cropped=await image.getAttribute('src');assert.notEqual(cropped,original);
  const sent=await page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/guide-text')).map(c=>c.body.imageBase64));
  assert.deepEqual(sent,[original.split(',')[1],cropped.split(',')[1]]);
  assert.equal(await dialog.evaluate(d=>d.scrollWidth<=d.clientWidth+1),true);
});

test('guide text handles OCR without a planner and discards late or wrong-size results',async t=>{
  const page=await pageFor(t,true,{noPlanner:true});page.setDefaultTimeout(6000);
  await page.evaluate(()=>{fixture.holdText=true;});
  await connect(page);
  const trigger=page.getByTestId('guide-open');await trigger.click();
  assert.equal(await page.getByRole('button',{name:'AI 指导'}).count(),0);
  const dialog=page.locator('.guide-dialog[open]');
  const field=dialog.getByRole('textbox');
  await field.fill('设置');await dialog.getByRole('button',{name:'识别并查找'}).click();
  await page.waitForFunction(()=>fixture.releaseText);
  await page.keyboard.press('Escape');await page.waitForFunction(()=>fixture.textSignal.aborted);
  await trigger.click();
  await page.evaluate(()=>{fixture.releaseText();fixture.holdText=false;fixture.textResult={width:200,height:100};});
  assert.equal(await field.inputValue(),'');await field.fill('设置');
  await dialog.getByRole('button',{name:'识别并查找'}).click();
  await dialog.getByText(/文字识别不可用/).waitFor();assert.equal(await dialog.locator('.guide-hits').count(),0);
  assert.equal(await page.evaluate(()=>fixture.calls.filter(c=>c.url?.endsWith('/guide')).length),0);
});

test('snapshot guide crops locally and never sends the hidden pixels or the original frame', async t => {
  const page=await pageFor(t);
  await page.setViewportSize({width:390,height:844});
  await connect(page);
  await page.getByTestId('guide-open').click();
  const dialog=page.locator('.guide-dialog[open]');
  const img=dialog.locator('.guide-picture img');
  const original=await img.getAttribute('src');
  await dialog.getByRole('textbox').fill('Which row?');
  const submit=dialog.getByRole('button',{name:'获取指导'});
  await dialog.getByRole('button',{name:'框选局部'}).click();
  assert.equal(await submit.isEnabled(),false);
  const box=await img.boundingBox();
  const move=(x,y)=>page.mouse.move(box.x+x*box.width,box.y+y*box.height);
  await move(.8,.8);await page.mouse.down();await move(.2,.2);
  await dialog.locator('.guide-crop').waitFor({timeout:4000});await page.mouse.up();
  await page.waitForFunction(()=>document.querySelector('.guide-picture img').naturalWidth<90 && !document.querySelector('.guide-question button').disabled);
  const cropped=await img.getAttribute('src');
  const [w,h]=await img.evaluate(i=>[i.naturalWidth,i.naturalHeight]);
  assert.ok(w>=58 && w<=62 && h>=118 && h<=122,`${w}x${h}`);
  assert.notEqual(cropped,original);
  assert.equal(await page.evaluate(()=>fixture.calls.some(c=>c.url?.endsWith('/guide'))),false);
  await page.evaluate(([width,height])=>{fixture.guideResult={width,height,message:'Here',mark:{kind:'hold',at:{x:20,y:25}}};},[w,h]);
  await submit.click();await dialog.getByText('Here').waitFor();
  assert.equal(await dialog.locator('.guide-mark').getAttribute('viewBox'),`0 0 ${w} ${h}`);
  assert.ok(Number(await dialog.locator('.guide-mark circle').first().getAttribute('r'))>4);
  const body=await page.evaluate(()=>fixture.calls.find(c=>c.url?.endsWith('/guide')).body);
  assert.equal(body.imageBase64,cropped.split(',')[1]);
  assert.ok(!JSON.stringify(body).includes(original.split(',')[1]));
  assert.equal(await dialog.evaluate(d=>d.scrollWidth<=d.clientWidth+1),true);
});

test('snapshot guide cancels requests on close and rejects stale or mismatched replies', async t=>{
  const page=await pageFor(t);await connect(page);
  await page.evaluate(()=>{fixture.holdGuide=true;});
  const trigger=page.getByTestId('guide-open');
  const dialog=page.locator('.guide-dialog[open]');
  await trigger.click();await dialog.getByRole('textbox').fill('First');
  await dialog.getByRole('button',{name:'获取指导'}).click();
  await page.waitForFunction(()=>fixture.releaseGuide);
  await page.keyboard.press('Escape');await page.waitForFunction(()=>fixture.guideSignal.aborted);
  await trigger.click();
  await page.evaluate(()=>{fixture.releaseGuide();fixture.holdGuide=false;fixture.guideResult={width:200,height:100,message:'wrong frame',mark:{kind:'tap',at:{x:10,y:25}}};});
  await dialog.getByRole('textbox').fill('Second');await dialog.getByRole('button',{name:'获取指导'}).click();
  await dialog.getByText(/未能获取指导/).waitFor();
  assert.equal(await dialog.locator('.guide-mark').count(),0);
  assert.doesNotMatch(await dialog.textContent(),/选择第二行|wrong frame/);
  await page.evaluate(()=>{fixture.guideResult={width:100,height:200,message:'向上滑动',mark:{kind:'swipe',at:{x:50,y:160},to:{x:50,y:25}}};});
  await dialog.getByRole('button',{name:'获取指导'}).click();
  await dialog.locator('svg.guide-mark path').waitFor();
  assert.equal(await page.evaluate(()=>fixture.calls.some(c=>/\/(tasks|messages|command)$/.test(c.url||''))),false);
});

test('real canvas keeps minor changes local but interrupts once on a later scene transition', async t => {
  const page = await pageFor(t, true);
  const result = await page.evaluate(async () => {
    const {FrameMailbox} = await import('/web/android/video.mjs');
    const mailbox = new FrameMailbox(), canvas = new OffscreenCanvas(192,384);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = 'white'; ctx.fillRect(0,0,192,384);
    mailbox.configure(); mailbox.publish(canvas);
    let events = 0;
    const signal = Object.assign(new AbortController().signal,
      {frameGuard:'read',controlGeneration:2,onSceneChanged:()=>events++});
    const bitmap = await createImageBitmap(canvas);
    const armed = mailbox.armGuard(signal,'app',bitmap,mailbox.epoch);
    bitmap.close();
    const draw = async h => {
      await new Promise(resolve=>setTimeout(resolve,115));
      ctx.fillStyle = 'black'; ctx.fillRect(0,0,192,h); mailbox.publish(canvas);
      return events;
    };
    return [armed,await draw(16),await draw(240),await draw(384),mailbox.consumeGuard(signal,'app')];
  });
  assert.deepEqual(result,[true,0,1,1,false]);
});

test('Android video tolerates sparse decoder noise but checks actual tap, hold and swipe pixels', async t => {
  const page = await pageFor(t, true);
  const results = await page.evaluate(async () => {
    const {FrameMailbox} = await import('/web/android/video.mjs');
    const {AndroidCommands} = await import('/web/android/core.mjs');
    const mailbox = new FrameMailbox(), canvas = new OffscreenCanvas(960,960);
    const ctx=canvas.getContext('2d',{alpha:false});
    const paint=(value,x=0,y=0,w=960,h=960)=>{ctx.fillStyle=`rgb(${value},${value},${value})`;ctx.fillRect(x,y,w,h);};
    const inputs=[];
    let focus='com.example/.Main';
    const device=new AndroidCommands({deviceId:'android:fixture',video:{mailbox,snapshot:async()=>({
      bitmap:await createImageBitmap(canvas),epoch:mailbox.epoch,viewport:{width:1920,height:1920,orientation:0},sourceFormat:'h264-stream'})},shell:async cmd=>{
      if(cmd.startsWith('dumpsys window'))return `mCurrentFocus=Window{42 u0 ${focus}}`;
      if(cmd.startsWith('dumpsys input'))return 'Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 1920, 1920]';
      if(cmd.startsWith('input '))inputs.push(cmd);
      return '';
    }});
    const out={};
    for(const name of ['116/3','136/7','16/1','target jitter','arm noise','overlay','tap detail','hold detail','swipe detail','focus','sweep','restored','replay']) {
      const signal=()=>Object.assign(new AbortController().signal,{frameGuard:name,controlGeneration:2});
      focus='com.example/.Main';paint(100);mailbox.publish(canvas);
      const sample=signal();
      const noise=()=>{
        const [count,delta]=name.includes('/')?name.split('/').map(Number):[136,7];
        for(let i=0;i<count;i++)paint(100+1+i%delta,(i%23)*40,Math.floor(i/23)*40,10,10);
      };
      const bitmap=await createImageBitmap(canvas);
      if(name==='arm noise')noise();
      const armed=mailbox.armGuard(sample,'mCurrentFocus=Window{42 u0 com.example/.Main}',bitmap,mailbox.epoch);
      bitmap.close();
      if(!armed)throw Error('arm failed');
      noise();
      if(name==='target jitter')paint(103,480,480,1,1);
      if(name==='overlay')paint(255,300,300,200,100);
      // Native video detail missed by a 96x96 downsample (device coordinates are 2x larger).
      if(name.endsWith('detail'))paint(160,479,479,3,3);
      if(name==='focus')focus='com.example/.Modal';
      if(name==='sweep')paint(101);
      if(name==='restored'){
        await new Promise(r=>setTimeout(r,115));paint(240,300,300,120,110);mailbox.publish(canvas);paint(100);noise();
      }
      mailbox.publish(canvas);
      const action=name==='swipe detail'?{op:'swipe',from:[200,200],to:[1080,1080],seconds:0.3,hold:0}:
        name==='hold detail'?{op:'long_press',x:640,y:640,seconds:1}:{op:'tap',x:640,y:640};
      const start=inputs.length;
      const result=await device.execute(action,signal());
      out[name]=[result.kind,result.failure?.delivery??null,inputs.length-start];
      if(name==='replay')out.second=(await device.execute(action,signal())).failure?.delivery;
    }
    return out;
  });
  for(const name of ['116/3','136/7','16/1','target jitter','arm noise','replay']) assert.deepEqual(results[name],['text',null,1],name);
  for(const name of ['overlay','tap detail','hold detail','swipe detail','focus','sweep','restored']) assert.deepEqual(results[name],['error','not_sent',0],name);
  assert.equal(results.second,'not_sent');
});

test('guarded Android reset selects a settled frame and cleans up cancelled warmup',async t=>{
  const page=await pageFor(t,true);
  const output=await page.evaluate(async()=>{
    const wasm=(await import('/web/wasm.mjs')).default;
    const run=async mode=>{
      let renderer;
      const ac=new AbortController(),sample=Object.assign(ac.signal,{frameGuard:'r',controlGeneration:1});
      const canvas=new OffscreenCanvas(192,384),ctx=canvas.getContext('2d');
      const frame=value=>{ctx.fillStyle=`rgb(${value},${value},${value})`;ctx.fillRect(0,0,192,384);renderer.setSize(192,384);renderer.draw(canvas);};
      const capture=new wasm.AndroidVideoCapture({signal:new AbortController().signal,
        controller:{resetVideo:async()=>{
          capture.mailbox.configure();frame(10);frame(20);
          setTimeout(()=>{
            if(mode==='abort')ac.abort();
            else if(mode==='restart'){capture.mailbox.configure();frame(40);}
            else if(mode==='slow') {
              for(const [i,color] of [30,40,50,60,70,80,80].entries())setTimeout(()=>frame(color),i*105);
            } else {frame(80);setTimeout(()=>frame(80),10);}
          },15);
        }},
        readViewport:async()=>({width:192,height:384,orientation:0}),
        video:{metadata:{codec:0},stream:new ReadableStream()},
        decoderFactory(options){renderer=options.renderer;return {writable:new WritableStream(),dispose(){}};},
        streamFactory:sink=>new WritableStream(sink),
      });
      try {
        const shot=await capture.snapshot(sample);
        ctx.drawImage(shot.bitmap,0,0);shot.bitmap.close();
        return [ctx.getImageData(0,0,1,1).data[0],capture.mailbox.waiters.size];
      } catch { return ['rejected',capture.mailbox.waiters.size]; }
      finally {capture.close();}
    };
    return [await run('ready'),await run('abort'),await run('restart'),await run('slow')];
  });
  assert.deepEqual(output,[[80,0],['rejected',0],['rejected',0],[80,0]]);
});

test('Android warm preview waits for fresh frames and skips the previous tap ripple before freezing',async t=>{
  const page=await pageFor(t,true);
  const result=await page.evaluate(async()=>{
    const wasm=(await import('/web/wasm.mjs')).default;
    const source=new OffscreenCanvas(192,384),ctx=source.getContext('2d',{alpha:false});
    let renderer,resets=0;
    const capture=new wasm.AndroidVideoCapture({signal:new AbortController().signal,
      controller:{resetVideo:async()=>{resets++;throw Error('unexpected reset');}},
      readViewport:async()=>({width:192,height:384,orientation:0}),
      video:{metadata:{codec:0},stream:new ReadableStream()},
      decoderFactory(options){renderer=options.renderer;return {writable:new WritableStream(),dispose(){}};},
      streamFactory:sink=>new WritableStream(sink),
    });
    const frame=value=>{ctx.fillStyle=`rgb(${value},${value},${value})`;ctx.fillRect(0,0,192,384);renderer.draw(source);};
    const mailbox=capture.mailbox;
    const signal=id=>Object.assign(new AbortController().signal,{frameGuard:id,controlGeneration:1});
    const path={x:.5,y:.5,endX:.5,endY:.5};
    let timer;
    try {
      mailbox.configure(); renderer.setSize(192,384);frame(10);frame(10);
      const s=signal('first');let value=100;
      timer=setInterval(()=>frame(value),20);
      const one=await capture.snapshot(s);
      const first=mailbox.armGuard(s,'app',one.bitmap,one.epoch)&&mailbox.consumeGuard(s,'app',path);
      one.bitmap.close();
      value=40; // transient pressed state before the new screen is ready
      setTimeout(()=>{value=170},78);
      const s2=signal('second');const two=await capture.snapshot(s2);
      clearInterval(timer);
      ctx.drawImage(two.bitmap,0,0);const frozen=ctx.getImageData(0,0,1,1).data[0];
      mailbox.armGuard(s2,'app',two.bitmap,two.epoch);two.bitmap.close();
      frame(230); // actual change after the new observation must still block
      return {resets,first,frozen,second:mailbox.consumeGuard(s2,'app',path),pending:mailbox.waiters.size};
    } finally {clearInterval(timer);capture.close();}
  });
  assert.deepEqual(result,{resets:0,first:true,frozen:170,second:false,pending:0});
});

test('Android calculator waits for a stable first panel after a guarded launcher read',async t=>{
  const page=await pageFor(t,true,{clock:true});
  await page.clock.pauseAt(await page.evaluate(()=>Date.now()+60000));
  await page.evaluate(async()=>{
    const wasm=(await import('/web/wasm.mjs')).default;
    const source=new OffscreenCanvas(192,384),ctx=source.getContext('2d',{alpha:false});
    let renderer;
    const capture=new wasm.AndroidVideoCapture({signal:new AbortController().signal,
      controller:{resetVideo:async()=>{throw Error('unexpected reset')}},
      readViewport:async()=>({width:192,height:384,orientation:0}),
      video:{metadata:{codec:0},stream:new ReadableStream()},
      decoderFactory(options){renderer=options.renderer;return {writable:new WritableStream(),dispose(){}}},
      streamFactory:sink=>new WritableStream(sink),
    });
    const mailbox=capture.mailbox;
    const draw=value=>{ctx.fillStyle=`rgb(${value},${value},${value})`;ctx.fillRect(0,0,192,384);renderer.draw(source)};
    const signal=id=>Object.assign(new AbortController().signal,{frameGuard:id,controlGeneration:1,probeForeground:true,inputBlocked:true});
    mailbox.configure();renderer.setSize(192,384);draw(20);draw(20);
    window.home=capture.snapshot(signal('home'));
    for(const at of [10,20,30,40])setTimeout(()=>draw(20),at);
    window.openCalculator=async()=>{
      (await window.home).bitmap.close();
      const panel=Object.assign(signal('panel'),{calculatorPanel:true});
      window.shot=capture.snapshot(panel).then(shot=>{
        const read=new OffscreenCanvas(192,384).getContext('2d');
        read.drawImage(shot.bitmap,0,0);shot.bitmap.close();
        return read.getImageData(10,10,1,1).data[0];
      });
      for(const [i,value] of [80,135,200,200].entries())setTimeout(()=>draw(value),(i+1)*20);
    };
    window.finish=async()=>{try{return [await window.shot,mailbox.waiters.size]}finally{capture.close()}};
  });
  await page.clock.runFor(60);
  await page.evaluate(()=>window.openCalculator());
  await page.clock.runFor(120);
  assert.deepEqual(await page.evaluate(()=>window.finish()),[200,0]);
});

test('Android tap feedback waits out long highlights, releases settled keys early and never grants input', async t=>{
  const page=await pageFor(t,true,{clock:true});
  await page.clock.pauseAt(await page.evaluate(()=>Date.now()+60000));
  await page.evaluate(async()=>{
    const wasm=(await import('/web/wasm.mjs')).default;
    const source=new OffscreenCanvas(384,384),ctx=source.getContext('2d',{alpha:false});
    const read=new OffscreenCanvas(384,384).getContext('2d',{willReadFrequently:true});
    let renderer;
    const capture=new wasm.AndroidVideoCapture({signal:new AbortController().signal,
      controller:{resetVideo:async()=>{throw Error('unexpected reset')}},
      readViewport:async()=>({width:384,height:384,orientation:0}),
      video:{metadata:{codec:0},stream:new ReadableStream()},
      decoderFactory(options){renderer=options.renderer;return {writable:new WritableStream(),dispose(){}}},
      streamFactory:sink=>new WritableStream(sink),
    });
    const m=capture.mailbox;
    const signal=(id,generation=1)=>Object.assign(new AbortController().signal,{frameGuard:id,controlGeneration:generation});
    let path={x:.55,y:.55,endX:.55,endY:.55};
    const frame=(key,display)=>{
      ctx.fillStyle='white';ctx.fillRect(0,0,384,384);
      ctx.fillStyle=display?'black':'#ccc';ctx.fillRect(12,6,80,40);
      ctx.fillStyle='#eee';ctx.fillRect(180,180,72,72);
      if(key){
        ctx.fillStyle='#666';
        if(path.x===.5)ctx.fillRect(184,184,16,16);
        else ctx.fillRect(180,180,72,72);
      }
      renderer.draw(source);
    };
    m.configure();renderer.setSize(384,384);frame(false,false);frame(false,false);
    const observe=(s)=>{window.result=null;window.pending=capture.snapshot(s).then(shot=>{
      read.drawImage(shot.bitmap,0,0);window.result=read.getImageData(192,192,1,1).data[0];
      if(!m.armGuard(s,'app',shot.bitmap,shot.epoch))throw Error('missing reference');
      shot.bitmap.close();
    })};
    window.advance=(id,hold)=>{
      const s=signal(id);observe(s);
      for(let i=1;i<=16;i++)setTimeout(()=>frame(i*25<hold,id!=='corner'),i*25);
    };
    window.setPath=x=>{path={x,y:x,endX:x,endY:x}};
    window.touch=async id=>{
      await window.pending;
      if(!m.consumeGuard(signal(id),'app',path))throw Error('unchanged contact rejected');
      m.noteTapSent();
    };
    window.overlay=()=>{frame(true,true);return m.consumeGuard(signal('long'),'app',path)};
    window.capture=capture;
    observe(signal('start'));
    for(const at of [10,20,30,40])setTimeout(()=>frame(false,false),at);
  });
  await page.clock.runFor(60);
  await page.evaluate(async()=>{await touch('start'); advance('short',0)});
  await page.clock.runFor(90);
  assert.equal(await page.evaluate(()=>window.result),238,'stable display changes need no 135ms floor');
  await page.clock.runFor(320);
  // A small ripple split across four tiles barely changes any one tile.
  // The display has already changed, so a coarse sample can look ready.
  await page.evaluate(async()=>{setPath(.5);await touch('short');advance('corner',220)});
  await page.clock.runFor(180);
  assert.equal(await page.evaluate(()=>window.result),null,'do not freeze a ripple at a tile corner');
  await page.clock.runFor(230);
  assert.equal(await page.evaluate(async()=>{await window.pending;return window.result}),238);
  await page.evaluate(async()=>{setPath(.55);await touch('corner');advance('long',220)});
  await page.clock.runFor(180);
  assert.equal(await page.evaluate(()=>window.result),null,'do not freeze a held key');
  await page.clock.runFor(110);
  assert.equal(await page.evaluate(async()=>{await window.pending;return window.result}),238);
  assert.equal(await page.evaluate(()=>window.overlay()),false);
  await page.evaluate(()=>window.capture.close());
});

test('Android video drops frozen pixels on abort, timeout, replacement, rejection and consumption',async t=>{
  const page=await pageFor(t,true,{clock:true});
  await page.evaluate(async()=>{
    const {FrameMailbox}=await import('/web/android/video.mjs');
    const Real=OffscreenCanvas, canvas=new Real(192,384);
    const ctx=canvas.getContext('2d',{alpha:false});ctx.fillStyle='white';ctx.fillRect(0,0,192,384);
    const mailbox=new FrameMailbox();mailbox.configure();mailbox.publish(canvas);
    const frozen=[];
    window.OffscreenCanvas=class extends Real {constructor(w,h){super(w,h);if(w===192&&h===384)frozen.push(this);}};
    const arm=async()=>{
      const controller=new AbortController();
      const signal=Object.assign(controller.signal,{frameGuard:'ref',controlGeneration:1});
      const bitmap=await createImageBitmap(canvas);
      if(!mailbox.armGuard(signal,'app',bitmap,mailbox.epoch))throw Error('arming failed');
      bitmap.close();return controller;
    };
    const path={x:.5,y:.5,endX:.5,endY:.5};
    const consume=(p=path)=>mailbox.consumeGuard({frameGuard:'ref',controlGeneration:1},'app',p);
    (await arm()).abort();
    if(consume())throw Error('accepted after abort');
    await arm();await arm();
    if(consume(null))throw Error('accepted without final path');
    await arm();if(!consume())throw Error('unchanged target rejected');
    await arm();mailbox.configure();mailbox.publish(canvas);
    await arm();
    window.guardCheck={sizes:()=>frozen.map(c=>c.width),consume};
  });
  assert.deepEqual(await page.evaluate(()=>guardCheck.sizes()),[0,0,0,0,0,192]);
  await page.clock.runFor(30001);
  assert.deepEqual(await page.evaluate(()=>guardCheck.sizes()),[0,0,0,0,0,0]);
  assert.equal(await page.evaluate(()=>guardCheck.consume()),false);
});

test('real browser canvas rejects an overlay that arrives during a guarded Android tap', async t => {
  const page = await pageFor(t, true);
  const result = await page.evaluate(async () => {
    const {FrameMailbox} = await import('/web/android/video.mjs');
    const {AndroidCommands} = await import('/web/android/core.mjs');
    const mailbox = new FrameMailbox(), canvas = new OffscreenCanvas(100,200);
    const ctx = canvas.getContext('2d'); ctx.fillStyle = 'white'; ctx.fillRect(0,0,100,200);
    mailbox.configure(); mailbox.publish(canvas);
    const inputs = [];
    const video = {mailbox, snapshot: async () => ({bitmap: await createImageBitmap(canvas), epoch:mailbox.epoch,
      viewport:{width:100,height:200,orientation:0},sourceFormat:'h264-stream'})};
    const device = new AndroidCommands({video,deviceId:'android:fixture',shell: async cmd => {
      if (cmd.startsWith('dumpsys window')) return 'mCurrentFocus=Window{42 u0 com.example/.Main}';
      if (cmd.startsWith('dumpsys input')) {
        ctx.fillStyle = 'black'; ctx.fillRect(10,10,30,20); mailbox.publish(canvas);
        return 'Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 100, 200]';
      }
      if (cmd.startsWith('input ')) inputs.push(cmd);
      return '';
    }});
    const signal = () => Object.assign(new AbortController().signal, {frameGuard:'test',controlGeneration:1});
    const obs = await device.execute({op:'observe',limit:0,snapshot_timeout_ms:0},signal());
    const tap = await device.execute({op:'tap',x:20,y:15}, signal());
    return [obs.frameGuard,tap.error?.code,tap.failure?.delivery,inputs];
  });
  assert.deepEqual(result,['test','CONTEXT_CHANGED','not_sent',[]]);
});
