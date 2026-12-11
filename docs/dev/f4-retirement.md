# F4 viewer retirement report

The authenticated `GET /` now returns `303 Location: /console/`. The existing token-link
handler still runs first: `/?token=…` creates the same HttpOnly session cookie, redirects to
a clean `/`, and then reaches the console. `/console/` remains the mount. No commit was made.

## Removal audit

Removed all 14 tracked files in `apps/phone-use/web/`:

- `index.html`, `viewer.css`.
- `js/alert.js`, `js/demo.js`, `js/device.js`, `js/i18n.js`, `js/info.js`, `js/layout.js`,
  `js/scope.js`, `js/screen.js`, `js/state.js`, `js/tasks.js`, `js/ui.js`, `js/video.js`.

Replaced build.rs's `@include` assembly with optional console embedding. Removed `PAGE`,
page/language/CSP/gzip state from `Ctx`, `page_in`, the page gzip helper and page-only
Accept-Encoding parsing. The CSP/hash helper remains because the unchanged login page uses it.

Removed routes: **none**. Replaced only the inline HTML handler for `GET /` with the redirect.
Kept `/video`, `/stream` (console MJPEG fallback), `/api/video/ack`, `/api/info`, all panel,
agent, selection/signing/retry/update APIs, state/task SSE and `/mcp`. Grep checks found no
remaining runtime/test/build consumers of the retired page, `@include`, `viewerPage`,
`page_in`, page gzip/CSP fields or the old `IctlViewerVideo` global. Historical inventory and
design records explicitly identify their old file references as historical.

`browser-control/web/viewer-video.mjs` remains. It now exports ESM directly; the old inline-page
IIFE/global, response/byte telemetry hooks and old retry-policy result metadata were removed.
Framing, WebCodecs, rotation/crop, byte ACKs and the console fallback sequence are retained.

## Asset delivery and workflows

`PHONE_USE_CONSOLE_EMBED=/absolute/path/to/dist` at build time generates a sorted asset table
using `include_bytes!`, with no new dependencies. build.rs snapshots input files into OUT_DIR,
tracks files/directories/environment changes, and rejects symlinks. No env var means an empty
table and a source build that needs no Node/WASM tools.

Explicit `--console-dir` / `PHONE_USE_CONSOLE_DIR` overrides embedded assets for development.
Otherwise the viewer uses embedded assets, then the existing executable-adjacent `console/`
and `/usr/share/phone-use/console` search, then the build-instructions page. Embedded serving
supports mounted SPA paths, MIME types including WASM, HEAD, and traversal/reserved API-path
rejection. The existing viewer authentication gate runs before embedded static serving.

- `.github/actions/build-console/action.yml`: Node 22, matching wasm-bindgen 0.2.130,
  wasm32 target, `npm ci`, and production `npm run build` with the relative Vite base.
- `github-release.yml`: Linux and both macOS archive jobs build assets and set the embed env
  for the native build; archives and Debian packages carry the assets inside the binary.
- `ci.yml`: package build embeds the console and checks the embedded release asset table.
- `browser.yml`: retains standalone `/iphone/` validation, then builds a relative bundle and
  embedded native viewer for the real Chromium login/token/module smoke.
- `docker/Dockerfile`: builds WASM and Vite using the gateway image's existing pattern, then
  embeds dist into phone-use. `.dockerignore` excludes host frontend build/runtime directories.
- `release.yml`, `publish-image.yml` and the Docker portion of `github-release.yml` already
  use `browser-control/Dockerfile`, which builds WASM/Vite and copies dist into the gateway
  image. They and that Dockerfile are unchanged; no gateway behavior changes.

## Test and documentation migration

Removed old-page-only `tests/viewer/{actions,alert,events,lowbandwidth,scope,summary,syntax,tasks,
video-retry,zoom}.test.mjs`, the `page.mjs` assembler and old `smoke.mjs`.
`lan.test.mjs` now exercises the console feed-ID generator without secure-context UUID APIs;
`video.test.mjs` runs the actual console framing/ACK/geometry/fallback suite. Added explicit
low-bandwidth storage/default/denied-storage checks to that suite.

New `auth.test.mjs`, enabled by `RUST_VIEWER_BIN` in browser CI, checks real form/wrong-token
login, Strict/HttpOnly cookies, old token bookmarks, mounted module loads, fleet/host APIs and
clean URLs. `/logout` had no host handler before F4 (404); its response/cookie behavior is
preserved and asserted. Socket-free Rust tests cover the real embedded bundle and static-file
rules. Existing Rust auth/LAN/TLS/media tests remain; the slow-reader test now serves a console
asset. Retired assembly/gzip/default-page-language tests were removed; login CSP tests remain.
Console interaction coverage stays in `browser-control/tests/browser-ui.test.mjs` and local
agent event tests. The regression inventory points to those current tests.

README (both languages), CONTRIBUTING, DESIGN, architecture/build/deployment notes, configuration
pages and both Unreleased changelogs describe migration: **phone-use viewer now serves the
console; --console-dir is only needed for development builds without embedded assets; old UI
removed**. Token administration, LAN/TLS and all advertised local AI backends keep their existing
behavior. See [viewer-console.md](../viewer-console.md).

## Review round 1

Claude's run outside the sandbox passed workspace/WASM Clippy, browser-control **477/477**,
viewer Node **13/13**, deployment tests and the gateway build. No browser-control code or tests
were changed in this review round. The earlier local socket/process failures and fixture timeouts
are sandbox-run observations, not evidence of a browser-control failure outside that environment.

The two remaining native viewer tests now expect the authenticated root redirect, check its
exact token-free Location and no-referrer policy, and retain the rate-limit-place assertion.
The referrer-policy test also serves a real directory-backed console fixture and verifies its
200 response and no-referrer header. Other root-request expectations were audited.

build.rs reads PHONE_USE_CONSOLE_EMBED at script execution with std::env::var_os, treating
unset/empty as no embed and invalid requested paths as errors. It emits
PHONE_USE_CONSOLE_EMBEDDED=0/1 for the crate's asset-table consistency test. A regression test
compiles the script once, reuses it across unset/empty/two valid paths/unset/invalid paths, and
checks root-directory tracking and added-file collection. The environment registry guard permits
registered build inputs in build.rs without weakening the runtime-source restriction.

Round-1 local verification: workspace-member fmt and all requested Clippy variants passed
(workspace/all targets/all features, WASM, and the three no-default-features packages).
The cached-script regression, embed-enabled asset-table consistency test, and four environment
registry/documentation tests passed. `cargo test --locked -p phone-use --no-fail-fast` was
attempted: main unit tests had 199 passes, 39 failures and 3 ignored; the completions,
piped-login and update-viewer integration targets also hit sandbox restrictions (one
update-viewer test passed). Both revised HTTP tests fail at socket creation here, before
reaching their assertions. The package's cached-script integration test passed within that
run. An unrestricted retry was rejected with `approval request failed`. No production auth,
gateway behavior, browser-control files or workflows were changed in this review round.

## Initial verification (sandbox)

| Check | Result |
| --- | --- |
| Workspace-member `cargo fmt --check` | Passed; members selected through Cargo metadata as in CI. `cargo fmt --all` also touches pre-existing unformatted vendor code, which was left unchanged. |
| Workspace/all-target/all-feature Clippy, `-D warnings` | Passed (upstream dependency warnings remain). |
| wasm32 ictl-web Clippy, `-D warnings` | Passed. |
| phone-use/ictl-daemon/ictl-gateway no-default-features all-target Clippy | Passed. |
| `npm run build` and final `npm run build:assets` | Passed; production WASM and mounted relative bundle built. |
| `node --test tests/viewer/*.test.mjs` | 13 passed; Chromium/native-binary test skipped without RUST_VIEWER_BIN. |
| Source-build console Rust tests | 4 passed. |
| Embed-enabled console Rust tests | 4 passed, including actual entry/WASM/all-asset byte checks. |
| Release-style build with PHONE_USE_CONSOLE_EMBED | Passed; resulting binary reports phone-use 0.5.0. Local rust-objcopy cannot find libLLVM.dylib, so stripping warns but the build succeeds. |
| Release-binary Chromium/auth smoke | Attempted explicitly with RUST_VIEWER_BIN; viewer listener startup is blocked by Operation not permitted before Chromium can run. |
| Environment registry/documentation tests | 4 passed after registering the new build-time variable. |
| Regression inventory checker | 313 cases, 483 names, zero missing. |
| actionlint (edited and related workflows), JS syntax, git diff --check | Passed. |
| Full workspace cargo test | Attempted; 13 targets failed, primarily forbidden mock Unix/TCP sockets/process operations and update-fixture timeouts. The new env-registry failure was fixed and its tests rerun successfully. Full suite is not green locally. |
| browser-control npm test | Attempted: 279 passed, 164 failed; Chromium launch and mock socket restrictions prevent the browser/gateway checks here. Shared media tests pass separately after final edits. |
| Deployment Python tests | Attempted: 70 tests, 44 errors from forbidden mock Unix sockets. |
| Docker image execution and real devices | Not run; Docker is unavailable here and no device actions were requested. |

Unrestricted workspace/browser test reruns were requested through the execution tool; both
permission requests were rejected with `approval request failed`, without a further reason.
CI now owns the real Chromium viewer smoke and release packaging verification.
