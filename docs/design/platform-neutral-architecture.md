# Platform-neutral architecture (moving off the iOS-first skeleton)

Status: accepted, phased. Owner of each phase: one PR, merged to `main` before the next starts.

## Why

The codebase grew from an iPhone-only daemon. Android and HarmonyOS were added later as "foreign" devices bolted
beside it. The result today:

| Symptom | Where |
|---|---|
| Android/HarmonyOS live in `foreign.rs`; iOS is the implicit default device | `apps/daemon/src/foreign.rs`, `core.rs` (`Inner.device` vs `Inner.foreign` + `foreign_selected`) |
| Selection is two fields; every iOS-only path checks `g.foreign_selected.is_some()` and returns `iphone_only()` | ~25 call sites in `core/dispatch.rs`, `setup.rs`, `core/unlock.rs`, `tools/launch.rs`, `forward.rs` |
| Platform capability is implicit (`foreign::supported(&req)`), not data | `foreign.rs::supported` |
| Every MCP tool is named `iphone_*`, even when driving Android | `interfaces/mcp/src/schema.rs`, `contract.rs`, docs, tests |
| The iOS WDA signing stack (`phone-use-ios-sign` → plume/omnisette/apple-codesign) is always compiled in | `phone-use-daemon`, `apps/cli`, `phone-use-gateway` |
| `Inner` mixes daemon-wide state with ~50 iOS-only fields (usbmuxd, WDA, tunnel, runner, `dev.ios_*`) | `core.rs::Inner`, `PerDevice` |

The shared execution semantics (`phone-use-execution`: fence, delivery, settle, scroll, collection) are already
platform-neutral. This plan makes the *host* (daemon, MCP surface, build) match it.

## Target shape

```
            MCP (phone_* tools; iphone_* accepted as aliases)
                              │
                      phone-use-daemon host
     admission · lease · tasks/fence · registry · selection · status
                              │
            ┌─────────────────┼──────────────────┐
       platform::ios     platform::android   platform::harmony
       (IosState, WDA,   (actor + phone-use-android)  (actor + phone-use-harmony)
        native, unlock)
                              │
                 phone-use-execution (shared semantics)
```

* One **device registry**: every discovered device is a `DeviceRecord { platform, id, name, model, state, … }`.
  iOS is not special in the registry.
* One **selection**: `Option<DeviceRef { platform, id }>`. No "iOS unless foreign is selected".
* **Capabilities as data**: `Platform::capabilities() -> CapabilitySet` (e.g. `Unlock`, `Setup`, `InstallApp`,
  `AppLogs`, `CrashReports`, `WebInspector`, `PortForward`, `HidFallback`). Unsupported requests fail with one
  uniform, localized, `NotSent/Preflight` error naming the platform and the capability, never "iPhone only".
* Canonical tool names `phone_*`. `iphone_*` keep working forever as input aliases.
* iOS signing is a Cargo feature (`ios-signing`, default on).

## Phases

Each phase: behaviour-preserving unless stated, full verification list (bottom) green, real-device smoke on
iOS + Android by Claude before merge.

### Phase A — peer platform registry (daemon) 

1. Rename module `foreign` → `platform` (`platform/mod.rs`, `platform/actor.rs` for `Actor`/`Executor`/`Call`,
   `platform/android.rs`, `platform/harmony.rs`). `Identity` → `DeviceRecord`; `platform` becomes an enum
   `Platform { Ios, Android, Harmony }` (serde keeps the existing strings `"iOS"`/`"Android"`/`"HarmonyOS NEXT"`
   wherever they are serialized — check `Persisted`, status data, viewer JSON, regression fixtures).
2. Replace `Inner.foreign_selected: Option<String>` with `Inner.selected: Option<DeviceRef>`; iOS selection sets
   `DeviceRef { platform: Ios, id: udid }`. Add helpers `g.selected_platform()`, `g.is_ios_selected()`
   (true also when nothing is selected but an iOS device is the current device — preserve today's behaviour exactly).
3. Add `Capability` enum + `Platform::supports(Capability)` and `capability_of(&Request) -> Option<Capability>`.
   Replace `foreign::supported`, `iphone_only()`, `iphone_only_error()` and every ad-hoc
   `foreign_selected.is_some()` gate with `self.require(g, Capability::X)?`-style checks returning
   `unsupported_on(platform, capability)`; message e.g. "Android 设备不支持：解锁 / Unlock is not supported on Android".
4. Routing in `core/dispatch.rs` becomes an explicit `match` on the selected platform
   (`Ios => iOS core / legacy iOS dispatch`, `Android | Harmony => actor`), instead of `foreign_selected.is_none()`.
5. Keep `foreign_wda` (it means "WDA signed by someone else", unrelated) but rename it `wda_signed_elsewhere`.
6. No change to wire protocol or MCP names in this phase.

Acceptance: `rg -n "foreign" apps/daemon/src` only hits comments explaining history (ideally none);
`rg -n "iphone_only" crates` empty; all existing tests pass (update tests that assert the old message text);
new unit tests for `capability_of` covering every `Request` variant (exhaustive match, no `_ =>` arm, so adding a
request forces a decision).

### Phase B — canonical `phone_*` tool names

1. In `phone-use-mcp`, tool definitions use `phone_*` names (`phone_tap`, `phone_screenshot`, …; `phone_request_human_takeover`
   already conforms). A single alias table maps `iphone_X` → `phone_X`; `tools/call` resolves aliases before
   validation, including inside `phone_batch` steps (`"tool": "iphone_tap"` must still work).
2. `tools/list` advertises only `phone_*` by default. `PHONE_USE_LEGACY_TOOL_NAMES=1` advertises the `iphone_*`
   names instead (for users with prompts / permission allowlists such as `mcp__phone__iphone_tap`).
3. Gateway (`phone-use-gateway/src/mcp.rs`, model prompts `model-prompt-*.txt`, remote policy checks that compare
   `tool.name == "iphone_press_button"` etc.) compares canonical names after alias resolution.
4. Server instructions, README(s), docs, CHANGELOG (Unreleased: breaking-ish note + migration), `phone-use mcp-config`
   output, regression cases and node/browser tests use `phone_*`.

Acceptance: an MCP client calling only `iphone_*` names (existing smoke script) still works end-to-end; `tools/list`
returns `phone_*`; tests cover alias resolution for direct calls, batch steps, and remote-trust policy checks.

### Phase C — optional iOS signing (`ios-signing` feature)

1. `phone-use-daemon`, `apps/cli`, `phone-use-gateway` get feature `ios-signing` (default on) gating the `phone-use-ios-sign`
   dependency and `supervise/resign.rs`, `account.rs`, gateway `apple.rs` signing paths, config/persist fields use.
2. Without the feature: iOS still works with an already-installed / pre-signed WDA; any signing request returns a
   clear "this build has no iOS signing support" error (NotSent/Preflight).
3. CI: add `cargo check -p phone-use --no-default-features` (+ `-p phone-use-gateway`) and clippy for it.

Acceptance: `cargo tree -p phone-use --no-default-features -e normal | rg "plume|omnisette|apple-codesign"` empty;
default build unchanged.

#### Building without iOS signing

`ios-signing` is enabled by default in `phone-use`, `phone-use-daemon`, and `phone-use-gateway`. To omit `phone-use-ios-sign` and its
plume/omnisette/apple-codesign dependencies, build the desired package on its own:

```sh
cargo build --locked -p phone-use --no-default-features
cargo build --locked -p phone-use-gateway --no-default-features
```

Android and HarmonyOS control and iOS 27 native control remain available. iOS WDA control works with the bundle
already recorded in `state.json`, a shared installed-WDA record, or one unambiguous installed app whose executable
is `WebDriverAgentRunner-Runner`. Install a pre-signed WDA separately before setup; the guide can reuse an installed
bundle with a valid profile. Signing-free builds never log in to Apple, sign WDA, heal certificates, or run signing
upkeep. Explicit signing/login requests return a localized missing-feature error (`NotSent` / `Preflight` for daemon
responses), and `doctor` reports signing support as informational. Persisted signing fields and account files are
retained so switching back to a default build preserves the existing configuration.

Build individual packages with the commands above: workspace builds also select the standalone `phone-use-ios-sign` package.
To opt back in explicitly, add `--features ios-signing`.

### Phase D — extract `IosState` from `Inner`

Move iOS-only fields of `Inner` / `PerDevice` (usbmuxd, mux, health_*, wda*, runner, tunnel, `dev.ios_*`, …) into
`platform::ios::IosState`, held as `Inner.ios`. Pure move/rename; no logic change. Enables Phase E.

### Phase E — one driver boundary; converge the two control planes

Facts that shape this phase (mapped 2026-12-11 on `736f3b5`):

* Android/HarmonyOS run as `platform::Actor`s (own OS thread, current-thread runtime + `LocalSet`, mpsc in, oneshot
  out). iOS runs on the daemon's `LocalSet` and is **not** Send-clean (`LocalFuture` without `Send`,
  `spawn_local` handles in `IosState`); `docs/architecture.md` records that moving the daemon to multi-thread was
  rejected for this reason. So iOS is **not** moved to its own thread.
* iOS requests are split between `dispatch_ios_core` (gestures, text, wait, settle, scroll_collect, tap_element) and
  the legacy `Daemon::dispatch` match (status, screenshot, list_elements, observe, press_button, touch, apps, open_url,
  alert, app_logs) plus iOS-only pre/post steps in `handle_admitted` (dead-runner recovery, `restart_stalled_wda`,
  `wda_blocks_input`, input-generation guard, session-generation check → `wda_lost`).
* The two planes share `phone-use-protocol` (Request/Response + relay frames), the `phone-use-mcp` contract/schemas and the
  executors, but duplicate: MCP server + batch (`phone_use_mcp::McpServer` vs `GatewayMcp`), UI action → Request mapping
  (viewer `actions.rs` by hand vs `command_request` vs `to_request`), tasks/confirm/takeover, agent runners, auth,
  device selection, activity logs, HTTP servers and web UIs. The local daemon never connects to a gateway; only
  `phone-use-node` (Android via adb) does, speaking the same relay protocol as a browser tab.

Sub-phases (one PR each):

**E1 — one driver boundary in the daemon.** A `platform::Driver` dispatch point: after common admission (tasks,
fence, gate, lease, scope) `dispatch.rs` calls exactly one of `ios::IosDriver` (in-process, borrows `&Daemon` +
`&mut Inner`) or the peer `Actor`. All iOS request handling (the `dispatch_ios_core` routing *and* the iOS arms of
`Daemon::dispatch` *and* the iOS-only pre/post steps of `handle_admitted`) moves behind `IosDriver` with explicit
`before`/`handle`/`after` hooks; `core/dispatch.rs` keeps only platform-neutral admission, lanes and host requests
(Daemon, Status assembly, ListDevices, Select, Tasks, Doctor shell). Behaviour-preserving.

**E2 — the daemon can join a gateway as a node.** `phone-use node --gateway URL` (token from env) registers the
currently controlled device (iOS included) as one gateway session, follows device switches, and serves relay
REQUEST/CANCEL by forwarding to the daemon socket. `phone-use-node`'s relay loop becomes a library (`RelayBackend`
trait: `identity`, `handle`, `cancel`) shared by the Android-direct node and the daemon-backed node. Result: the
remote console/MCP can drive a locally attached iPhone without WebUSB.

**E3 — one MCP core.** `phone-use-mcp` gains a `ToolBackend` trait (call Request → Response, list/select devices,
takeover hook); local `McpServer` and gateway `GatewayMcp` both use one batch/dispatch/result implementation.
Policy differences stay in `TrustPolicy`.

**E4 — one UI action mapping.** Viewer `/api/{tap,swipe,…}` and gateway `/command` both go through
`phone_use_mcp::contract` (the viewer uses local MCP trust); delete the hand-written viewer mapping.

E4 implementation: the viewer calls `contract::convert_tool_call` followed by
`ParsedInvocation::into_plain_request`, the same entry point as gateway `command_request` and MCP.
The viewer selects `ArgPolicy::Strict` (JSON native types) plus `TrustPolicy::Local`, sharing local MCP's value
validation and URL policy without a UI bypass in the contract. The ten canonical tool names are allowlisted only
in viewer `actions.rs`; route/body input cannot choose another tool. MCP's `Local` and the gateway's `Remote`
policies are unchanged. Viewer login, same-origin and view/operate authorization run before conversion (including
for LAN viewers). Intentional behavior change: viewer actions now validate with the same contract as MCP;
invalid values are rejected before reaching the device.

The per-route adapter constructs only the fields the viewer previously read. Unrecognized body fields remain
ignored, including MCP `then`, `then_filter`, `then_region`, `then_settle`; the frontend sends none of these.
Readback composition is never added to viewer responses. `view` stays outside tool arguments as the existing
transport fence. All required numbers must still be finite JSON numbers, never numeric strings.

| Viewer route | Canonical tool | Translations/defaults retained |
| --- | --- | --- |
| `tap` | `phone_tap` | Pass `x,y` unchanged; ignore `count` so the shared default is one tap. |
| `long_press` | `phone_long_press` | Require `x,y,seconds`; clamp seconds to 0.3–5 (MCP otherwise permits omission). |
| `swipe` | `phone_swipe` | Rename `x1,y1,x2,y2` to `from_x,from_y,to_x,to_y`; require seconds and clamp to 0.05–3; ignore `hold` so it defaults to zero. |
| `type` | `phone_type_text` | Keep `text` verbatim; only a JSON boolean `submit` is used, otherwise false; ignore `replace`. |
| `button` | `phone_press_button` | Keep `button` verbatim, without aliases or trimming; the shared enum is validated before platform support checks. |
| `launch_app` | `phone_launch_app` | Require string `app`, trim whitespace. |
| `terminate_app` | `phone_terminate_app` | Require string `app`, trim whitespace. |
| `open_url` | `phone_open_url` | Require string `url`, trim whitespace; retain custom local schemes. |
| `tap_element` | `phone_tap_element` | Normalize selectors as below; `index` is a native unsigned integer cast to `usize`, otherwise zero, then subject to the shared 10,000 limit; ignore scroll/max-age fields (no scrolling, age zero). |
| `wait_for` | `phone_wait_for` | Normalize selectors as below; absent/non-numeric timeout defaults to 5 seconds, clamp to 0.5–30; shared conversion produces milliseconds; ignore `state` (always appearance). |
| `touch` | No MCP tool | Sole direct `Request` exception: `prepare/down/move/up` only; absent/non-numeric `x,y` default to zero. Continuous pointer samples retain their separate admission and retry behavior. |

For both element routes: trim string `kind`, keep string `id` verbatim, treat absent/non-string values as empty;
empty constraints become `None` through the shared selector conversion. `match` is `exact` or `contains`, otherwise
`auto`. Keep string `text` verbatim (including empty); absent/non-string text becomes empty only when a nonempty
kind/id exists, otherwise HTTP 400. The shared contract rejects explicitly empty text without structure before dispatch.

Frontend audit: `screen.js` sends gesture/touch positions from `toPoints`, which maps browser CSS pixels into the
current `/api/info` display's rotated width/height domain (logical points in the local daemon's current iOS display
geometry, rather than raw video pixels). `alert.js` uses daemon alert coordinates in that same domain. The adapter
performs no coordinate scaling/rotation; `call_in_view` and the daemon retain view validation and coordinate
handling. Buttons are `home/lock/volume_down/volume_up` from
`index.html`, sent verbatim by `screen.js`. Text sends `{text,submit}`. `device.js` sends `{app}`, `{url}`,
`{text,index}` and `{text,timeout:5}`; it does not currently send structural selectors. `screen.js` sends all four
touch phases with `x,y,view` and the originating device header.

Newly rejected inputs (previously forwarded by the old mapper):

* `tap`, `long_press` and `swipe`: coordinates below zero or above 100,000. Continuous `touch` retains its old path.
* Any adapted string containing NUL, or exceeding its schema limit: text/button/kind/id 10,000 characters,
  app 512, URL 4,096. Trimming/defaults happen before shared validation.
* `launch_app` / `terminate_app`: empty app after trimming.
* `open_url`: empty or malformed URL/scheme, control characters, or HTTP(S) without a host. Well-formed custom
  schemes (e.g. `prefs:root=General`) still use the same permission as local MCP; remote-only scheme restrictions
  are not applied.
* `button`: names outside local MCP's enum (`home`, `back`, `volume_up`, `volume_down`, `lock`, `power`, `enter`,
  `app_switch`), including empty strings and names with extra whitespace. Platform support is checked downstream.
* `tap_element` / `wait_for`: explicitly empty text without a nonempty kind/id; `tap_element` index above 10,000,
  including the formerly forwarded full-width u64 case. Malformed optional indices still default to zero.

Error response: contract rejections are HTTP 400 with the same JSON fields as a daemon action error:
`{"ok":false,"message":"Invalid x","failure":{"delivery":"not_sent","stage":"preflight"},`
`"error":{...},"retry_as_gesture":false}`. `error` is the contract's `ToolContractError::envelope` (including its
stable code, message, recovery, delivery and stage), using the current trace when present. The frontend's
`screen.js::api` reads `message` on non-2xx responses and `act` displays it; the wait-for UI also catches and shows
the API error. The explicit NotSent/Preflight facts preserve the frontend's pre-dispatch failure classification.
No daemon call occurs for a contract error. Wrong body shapes/unknown routes keep HTTP 400
`{"ok":false,"message":"bad action"}`. For valid inputs, missing positional device/view fences keep HTTP 409;
`tap_element` still requires an explicit device but no view, and other nonpositional actions keep the viewer
device fallback. `EXPECT_UDID`, watched calls, daemon-response shaping and touch retry flags are unchanged.

Required gesture durations, clamps, permissive optional-field defaults, selector normalization and ignored
unknown/MCP-only fields still differ from direct MCP parsing; the thin adapter preserves those translations.
The shared integer reader retains native unsigned precision before compatible parsing; there is no UI-specific
integer path or validation exemption in the contract.

Golden Request cases were checked against the old mapper before replacement. The 21 still-valid golden bodies
cover all eleven routes and keep the same Requests; 12 formerly forwarded bodies now assert the shared rejection,
alongside 13 further rejection cases. The rejection tests assert HTTP 400, the contract diagnostic and equality
with the daemon error envelope without a daemon present. Viewer tests also cover malformed-body status/JSON,
device/view fences and view-role denial. The existing MCP tests exercise Local/Remote validation unchanged.
No task/auth/UI consolidation is included.

Not in scope without a further decision: merging the task/confirm models (agent-driven vs gateway model loop),
auth systems, or the two web UIs.

### Phase F — one console, one auth (decided 2026-12-11)

Decisions: the task models stay as they are (local agent-driven tasks and the gateway's model loop both remain);
authentication is unified; the two web UIs merge, **keeping the gateway console (Leptos/wasm, `console/wasm`)**.
The local viewer's plain-JS UI is retired once its features exist in the console.

**F1 — one auth library.** New crate `phone-use-auth`: named tokens with roles (`owner` / `operate` / `view`) in a token
store file, constant-time verification, HMAC-signed HttpOnly session cookies, login page + rate limiting, Origin /
Host checks. The viewer's `viewer/auth.rs` moves into it unchanged in behaviour. The gateway adopts it:
`CONTROL_ACCESS_TOKEN` keeps working as the bootstrap `owner` token, named tokens can be added (CLI), and routes
map existing global grants to roles: registration/Apple/approval admin = owner, global MCP/fleet task start and
stop = operate, fleet/cached-frame reads = view. Roles are bounded by the pre-F1 global credential grants;
session-only routes remain session-only. Relay `token` and `approval_token` stay scoped capabilities issued by
the same crate.

F1 implementation (native only): `phone-use-auth` owns `TokenStore` (explicit file path), `Entry` / `Role`,
`Auth` / `Scope` / `Who` / `Verdict`, 256-bit `new_token`, constant-time `same`, HMAC cookies,
`form_token`, login page/HTTP-response helpers, and Host/Origin/Fetch-Site helpers. It depends on `http`,
not hyper or axum. The viewer's small `auth.rs` re-exports the crate; its CLI and transport adapters stay in
`phone-use`. The viewer JSON format, `viewer-token` migration, first `owner` entry with role `operate`,
0600 atomic writes/locking, hot reload, instance/port cookie scope and legacy v1 cookies are preserved.
One intentional security change: newly issued cookies use `SameSite=Strict` instead of `Lax` in both servers.
F2–F4 are not part of F1; `phone-use-console` and the existing browser token flow stay unchanged.

Gateway global role grants (Bearer or cookie; `CONTROL_ACCESS_TOKEN` is always owner). A role never
substitutes for a session-only capability; the owner ceiling is the pre-F1 global credential's route access.

| Route class | owner | operate | view |
| --- | --- | --- | --- |
| `GET /api/fleet`; `GET /api/sessions/:id/frame.jpg` (cached frame only) | yes | yes | yes |
| Global `/mcp` device tools and pool selection | yes | yes | no |
| `POST /api/fleet/tasks` | yes | yes | no |
| `POST /api/sessions/:id/tasks/:task/stop` (existing global override) | yes | yes | no |
| `GET` / `POST /api/sessions` (collection: list/register) | yes | no | no |
| `/api/apple` and children | yes | no | no |
| Task `confirm`; takeover `resume` / `reconcile` (existing global approval overrides) | yes | no | no |
| Fleet task creation with `autoConfirm:true` (pre-approval of sensitive actions) | yes | no | no |
| Session `GET` / `DELETE /api/sessions/:id` | capability only | capability only | capability only |
| Session `screen`, `screen.jpg`, `preview`, `wda.ipa`; session `/mcp` | capability only | capability only | capability only |
| Session `command`, task/message create, task `instruction`, attachments, diagnostic/client-log uploads | capability only | capability only | capability only |
| Relay attachment | capability only | capability only | capability only |

The session override whitelist is exactly the pre-F1 global whitelist: cached `frame.jpg`, task `stop` / `confirm`,
and takeover `resume` / `reconcile`. Operators may use global MCP (including pool selection), start tasks through
`/api/fleet/tasks`, and stop them through the existing stop override. View tokens read the fleet and cached frames;
they do not invoke MCP or request fresh session screens. Owners list/register sessions, administer Apple services,
and use the existing approval overrides; they cannot bypass session capabilities for commands, WDA packages,
session MCP, state/screen/preview reads, task/message creation, steering, uploads or session deletion. Supplying a
valid global role on these session-only routes returns 401 before body validation or device dispatch. This rule
applies equally to named roles, bootstrap credentials and cookies.

Scoped capabilities retain their pre-F1 permissions independently of roles. The session execution `token` grants
ordinary session routes, including pinned MCP and deletion, but cannot confirm tasks or resolve/reconcile a human
takeover. `approval_token` grants command and approval routes only; it does not grant arbitrary session access.
The existing takeover `resume` takes `approved:true/false` and is itself a human approval, so only its scoped
approval capability or the owner override can resolve it. Existing control fences and scoped task `autoConfirm`
semantics are unchanged. Only named owners can enable `autoConfirm:true` through the global fleet task route.

Token management remains a local CLI operation requiring access to the token file; no remote token-admin route is
introduced. Relay Bearer/subprotocol/query precedence is unchanged. Capability generation (256 random bits instead
of two UUIDs) and constant-time comparison live in the shared crate. Public config, static assets and existing
attachment media URL capabilities retain their policies. Session diagnostic reads remain session-scoped; the
`diagnostics` endpoint is POST-only telemetry upload, so no new diagnostics read route is introduced.

`GATEWAY_TOKENS_FILE` optionally supplies named tokens, hot-reloaded without a restart; its absence leaves only the
required `CONTROL_ACCESS_TOKEN` bootstrap owner. Named token add/list/show/remove (show `--new` rotates) are managed
with `phone-use-gateway token`; add defaults to owner, `--operate` and `--read-only` select lower roles.
The bootstrap credential is never written into the named-token file and remains valid when it is removed or empty.
`GET /login` serves the shared page and `POST /login` accepts a bounded form, validates Host/Origin/Fetch-Site and
issues an HttpOnly, Strict cookie. Cookie API writes require an allowed Origin; a supplied Bearer credential takes
precedence over ambient cookies. Each server counts at most 20 wrong login tokens per rolling minute, then returns
429 for wrong tokens; valid logins and cookies remain usable. `GATEWAY_COOKIE_SECURE` explicitly configures proxy TLS;
its default is Secure unless the listening HOST is loopback, and an HTTPS `PUBLIC_BASE_URL` also defaults to Secure.
Forwarded headers cannot disable Secure. See [gateway deployment settings](../../deploy/README.md#gateway-authentication).

**F2 — the gateway is embeddable; `phone-use viewer` hosts it.** `phone_use_gateway` exposes a library entry
(`serve(config, listener)`); `phone-use viewer` runs it in-process on its port with `phone-use-auth`, serves the console
assets, and attaches the local daemon's device through the E2 `DaemonBackend` over an in-process relay (no network
hop, no extra token). Old viewer routes keep working during the transition.

F2 implementation: `Embedded::start(EmbeddedConfig)` returns a handle with `router`, `attach` and `close`;
all library settings are explicit and OCR is not warmed. The viewer mounts `/console/` on its existing
listener, shares its `Arc<phone_use_auth::Auth>`, and follows the selected daemon device through E2's allowlisted
backend and encoded in-memory relay frames. Default asset builds use relative URLs; the embedded fleet
uses `/console/api/*` with the viewer cookie, while standalone token/API paths remain compatible.
Attached local sessions publish `localAttached: true` and admit viewer roles: view for state/screens/
preview/diagnostics, operate for session commands/tasks/messages/attachments/pinned MCP, owner for approvals.
Other sessions retain scoped capabilities and the F1 override whitelist. The full workbench is available at
`/console/session/:id` and browser-owned WebUSB connection at `/console/connect`; shared Rust/JS mount helpers
cover API, media and relay paths while `/iphone/` static deployments keep origin-root APIs.
See [viewer/console deployment and API notes](../viewer-console.md). F3a and the completed F3c-3 parity audit are described below; F4 retirement is implemented below.

**F3 — port the viewer's unique features into the console**, one PR each as needed: live H.264/HEVC screen from the
daemon (F3a: existing viewer routes + shared console player), app list / element panel / alert, local agent tasks (the viewer's
`/api/agent/*` task API, unchanged model), update check and interaction/presentation parity. LAN/TLS and token administration stay CLI-only:
they had no old viewer setup UI and do not gate F4 (commands in the viewer inventory).

F3a implementation: embedded `localAttached` sessions automatically show the viewer's device-pinned
`/video` stream (native HEVC when supported, then host H.264), with `/stream` MJPEG and screenshot
polling fallbacks. The console uses the shared JS framing, WebCodecs, ACK pacing and geometry.
Pointer gestures retain the console's session command path and daemon device fence. Standalone
and non-local sessions are unchanged; see [live-screen notes](../viewer-console.md).

F3c-3 completes typing/submit, zoom and element outlines, update details and browser presentation
preferences. The offline marketing demo is dropped rather than duplicating a simulation inside
the console. The [viewer feature inventory](../viewer-console.md#viewer-feature-inventory-through-f3c-3)
records all parity rows and explicit non-gates; no row remains deferred to F3c.

**F4 — retire the old viewer UI** (`apps/cli/web/**`, viewer HTML routes) once F3 is complete; `/` serves the
console. Implemented: the authenticated `/` redirects to `/console/`; token-link login, login/logout,
MCP, `/video`, `/stream` MJPEG fallback and viewer APIs remain. The inline page, assembly and page-only
Rust state are removed. Release binaries embed the relative-base Vite dist (including WASM) through
`PHONE_USE_CONSOLE_EMBED`; runtime directory overrides, filesystem search and source-build guidance
remain. Standalone gateway behavior is unchanged. See CHANGELOG and [migration/build notes](../viewer-console.md).

## Verification list (every phase)

```
cargo fmt --check (workspace members, excluding vendor/)
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --locked -p phone-use-console --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --no-fail-fast
python3 tests/check_regression_cases.py
cargo build --locked -p phone-use-gateway --bin phone-use-gateway
(cd console && RUST_GATEWAY_BIN=<target>/debug/phone-use-gateway node --test tests/*.test.mjs)
node --test tests/viewer/*.test.mjs
python3 -m unittest discover -s deploy/tests -p 'test_*.py'
git diff --check
```

Plus Claude-run real-device smoke (iOS WDA + Android): status, list_devices, select_device switch iOS↔Android,
screenshot, list_elements, tap_element, type_text, swipe, scroll_collect, wait_for, batch, and an unsupported
capability on Android (e.g. unlock) returning the new uniform error.
