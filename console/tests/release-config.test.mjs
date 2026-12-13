import test from "node:test";
import assert from "node:assert/strict";
import { readFile, mkdtemp, writeFile, chmod, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
const root = new URL("../../", import.meta.url);

test("public product pages and gateway launchers use the Phone Use identity", async () => {
  // License notices, historical changelogs and migration code retain their provenance.
  for (const file of [
    "README.md", "README.zh-CN.md", "website/.vitepress/config.mts",
    ...["website/", "website/en/"].flatMap(prefix =>
      ["index.md", "guide/what-is-phone-use.md", "guide/instances.md"].map(page => prefix + page)),
    "console/index.html", "console/README.md", "console/Dockerfile",
    "console/scripts/start-gateway.sh", "apps/gateway/Cargo.toml", "compose.yaml",
  ]) {
    const text = await readFile(new URL(file, root), "utf8");
    assert.doesNotMatch(text, /iphone[-_ ]control|\bderrors\b/i, file);
    assert.match(text, /phone[- ]use/i, file);
  }
});

test("release image builds and smoke checks receive the source revision", async () => {
  for (const name of ["release", "publish-image", "github-release"]) {
    const workflow = await readFile(new URL(`.github/workflows/${name}.yml`, root), "utf8");
    const args = workflow.match(/build-args: \|\n((?: {12}[^\n]*\n)+)/)?.[1] ?? "";
    assert.match(args, /^ {12}PHONE_USE_BUILD_REVISION=\$\{\{ github.sha \}\}/m);
    assert.match(workflow, /EXPECTED_BUILD_REVISION: \$\{\{ github.sha \}\}/);
  }
});

test("image smoke checks an optional expected revision, rejecting dev and stale builds", async t => {
  const dir = await mkdtemp(join(tmpdir(), "phone-use-release-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const scripts = {
    docker: `#!/bin/sh
case "$1" in
  run) printf fixture-container ;;
  exec)
    if [ "$4" = phone-use-ocr ]; then
      read -r input
      printf '{"id":"smoke","width":384,"height":160,"lines":[{"text":"设置中心"},{"text":"Phone 123"}]}'
    fi ;;
esac
`,
    unzip: '#!/bin/sh\nif [ "$1" = -p ]; then printf fixture; fi\n',
    curl: `#!/bin/sh
case "$*" in
  *api/config*)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = --output ]; then shift; printf '{"build":"%s"}' "$FIXTURE_BUILD" > "$1"; exit; fi
      shift
    done ;;
  *Authorization*api/sessions*)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = -o ]; then shift; printf '{"sessions":[]}' > "$1"; printf 200; exit; fi
      shift
    done ;;
  *api/sessions*) printf 401 ;;
  */mcp*) printf 401 ;;
esac
`,
  };
  for (const [name, script] of Object.entries(scripts)) {
    await writeFile(join(dir, name), script);
    await chmod(join(dir, name), 0o755);
  }
  for (const [build, expected, pass] of [["abc", "abc", true], ["dev", "abc", false], ["old", "abc", false], ["dev", "", true]]) {
    const result = spawnSync("bash", [new URL("deploy/smoke-image.sh", root).pathname, "fixture"], {
      encoding: "utf8",
      env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, FIXTURE_BUILD: build, EXPECTED_BUILD_REVISION: expected },
    });
    assert.equal(result.status === 0, pass, `${build}/${expected}: ${result.stderr}`);
  }
});

test("browser build instructions and the MSRV toolchain comment match Cargo and CI", async () => {
  const cargo = await readFile(new URL("Cargo.toml", root), "utf8");
  const msrv = cargo.match(/rust-version = "([^"]+)"/)[1];
  const readme = await readFile(new URL("console/README.md", root), "utf8");
  const toolchain = await readFile(new URL("rust-toolchain.toml", root), "utf8");
  const ci = await readFile(new URL(".github/workflows/ci.yml", root), "utf8");
  assert.ok(readme.includes(`Rust ${msrv}+`));
  assert.ok(toolchain.includes(`cargo +${msrv}.0`));
  assert.ok(ci.includes(`${msrv}.0`));
});

test("runtime images and host agent units launch Rust workers directly", async () => {
  const source = file => readFile(new URL(file, root), "utf8");
  const image = await source("console/Dockerfile");
  assert.match(image, /RUN --network=none phone-use-ocr --prepare/);
  assert.match(image, /COPY --from=ocr-assets \/models\//);
  assert.match(image, /OCR_LICENSES\.html/);
  const compose = await source("console/compose.yaml");
  assert.match(compose, /OCR_WORKER: \/usr\/local\/bin\/phone-use-ocr/);
  for (const file of [image, compose, await source("console/.env.example")]) {
    assert.doesNotMatch(file, /python|worker\.py|pip install/i);
  }
  for (const [provider, option] of [["cc", "--claude-bin"], ["codex", "--codex-bin"]]) {
    const unit = await source(`deploy/phone-use-${provider}-bridge.service`);
    assert.match(unit, /^ExecStart=\S+\/phone-use-agent-bridge --socket /m);
    assert.ok(unit.includes(option));
  }
});
