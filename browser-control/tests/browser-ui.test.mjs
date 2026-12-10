import test, { before, after } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";
import { createServer, preview } from "vite";
import { toPhonePoint, pointerCommand } from "../web/interaction.mjs";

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
            if (req.url !== "/__test__/console.html") return next();
            res.setHeader("Content-Type", "text/html");
            res.end(fixturePage);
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
async function pageFor(t, fixture = true, { login = true, clock = false, reducedMotion = false } = {}) {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 1100 },
  });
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
  // Freeze wall time independently of test runner speed. This jump intentionally expires
  // the initial screenshot; capture/decoding and one input tick establish a fresh baseline.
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
    "iphone_tap",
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
      steps: [{ id: "step", tool: "iphone_tap", reason: "Inspect fixture target", state: "uncertain" }],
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
      plan: [{ tool: "iphone_type_text", reason: "输入" }, { tool: "iphone_wait_for", reason: "等待" }],
      steps: [
        { id: "step", tool: "iphone_tap", reason: "点搜索框", state: "succeeded", planned: false },
        { id: "step-2", tool: "iphone_press_button", reason: "回到主屏幕", state: "executing", planned: true },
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
    fixture.calls.some((c) => c.body?.tool === "iphone_type_text"),
  );
  assert.equal(await page.locator("#phone-text").inputValue(), "");
  assert.equal(
    await page.evaluate(
      () =>
        fixture.calls.filter((c) => c.body?.tool === "iphone_type_text").length,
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
    fixture.calls.some((c) => c.body?.tool === "iphone_long_press"),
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
  await page.waitForFunction(() => fixture.calls.some(c => c.body?.tool === 'iphone_tap'));
  const tap = await page.evaluate(() => fixture.calls.find(c => c.body?.tool === 'iphone_tap').body);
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

test('each task step shows its observation, model and action time', async t => {
  const page = await pageFor(t);
  await connect(page);
  await page.evaluate(() => {
    fixture.state.task = {
      id: 'task', instruction: 'Inspect', state: 'thinking', confirmation: null, observationId: 'o2',
      timings: { observationMs: 700, modelMs: 4490 },
      steps: [
        { id: 's1', tool: 'iphone_tap', reason: 'Open search', state: 'succeeded', timings: { observationMs: 904, modelMs: 3719, actionMs: 852 } },
        { id: 's2', tool: 'iphone_type_text', reason: 'Search', state: 'executing', timings: null },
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
        { id: "a", number: 249, tool: "iphone_tap", reason: "Older kept step", state: "completed" },
        { id: "b", number: 250, tool: "iphone_tap", reason: "Newest step", state: "running" },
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
  await page.locator('.phone-frame[data-frame-state="stale"][data-input-state="stale"]').waitFor();
  await page.locator('.frame-stale').filter({ hasText: '过期' }).waitFor();
  assert.equal(await image.evaluate(node => node === window.retainedScreen), true);
  assert.equal(await image.getAttribute('src'), source);
  await assertNoHorizontalOverflow(page);
  const point = await screenPoint(page);
  await page.mouse.click(point.x, point.y);
  assert.equal(await page.evaluate(() => fixture.calls.filter(c => c.url?.endsWith('/command')).length), 0);
});
