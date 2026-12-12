import test from "node:test";
import assert from "node:assert/strict";
import { apiBase, apiUrl } from "../web/mount.mjs";

for (const [name, pathname, embedded, prefix] of [
  ["standalone root", "/", false, ""],
  ["static /iphone proxy", "/iphone/", false, ""],
  ["viewer fleet", "/console/", true, "/console"],
  ["viewer session", "/console/session/s", true, "/console"],
  ["viewer WebUSB", "/console/connect", true, "/console"],
]) {
  test(`API and relay URLs: ${name}`, () => {
    const page = { location: { origin: "https://gateway", pathname }, __PHONE_USE_CONSOLE__: embedded };
    assert.equal(apiBase("", page), prefix);
    for (const route of ["/api/config", "/api/sessions", "/api/sessions/s/command", "/api/sessions/s/screen.jpg", "/mcp", "/device/ws", "/ios/device/ws"]) {
      assert.equal(apiUrl(route, "", page).href, `https://gateway${prefix}${route}`);
      assert.equal(apiUrl(route, `https://gateway${prefix}/`, page).href, `https://gateway${prefix}${route}`);
      assert.equal(apiUrl(route, "https://remote", page).href, `https://remote${route}`);
    }
  });
}

test("mounted media and signed runner URLs preserve the mount exactly once", () => {
  const page = { location: { origin: "https://viewer" }, __PHONE_USE_CONSOLE__: true };
  for (const path of ["/api/sessions/s/wda.ipa", "/console/api/sessions/s/wda.ipa"]) {
    assert.equal(apiUrl(path, "https://viewer/console", page).href, "https://viewer/console/api/sessions/s/wda.ipa");
  }
  assert.equal(apiUrl("https://other/file", "", page).href, "https://other/file");
});
