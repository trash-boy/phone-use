# Platform-neutral architecture (moving off the iOS-first skeleton)

Status: accepted, phased. Owner of each phase: one PR, merged to `main` before the next starts.

## Why

The codebase grew from an iPhone-only daemon. Android and HarmonyOS were added later as "foreign" devices bolted
beside it. The result today:

| Symptom | Where |
|---|---|
| Android/HarmonyOS live in `foreign.rs`; iOS is the implicit default device | `crates/ictl-daemon/src/foreign.rs`, `core.rs` (`Inner.device` vs `Inner.foreign` + `foreign_selected`) |
| Selection is two fields; every iOS-only path checks `g.foreign_selected.is_some()` and returns `iphone_only()` | ~25 call sites in `core/dispatch.rs`, `setup.rs`, `core/unlock.rs`, `tools/launch.rs`, `forward.rs` |
| Platform capability is implicit (`foreign::supported(&req)`), not data | `foreign.rs::supported` |
| Every MCP tool is named `iphone_*`, even when driving Android | `crates/ictl-mcp/src/schema.rs`, `contract.rs`, docs, tests |
| The iOS WDA signing stack (`ictl-sign` → plume/omnisette/apple-codesign) is always compiled in | `ictl-daemon`, `apps/phone-use`, `ictl-gateway` |
| `Inner` mixes daemon-wide state with ~50 iOS-only fields (usbmuxd, WDA, tunnel, runner, `dev.ios_*`) | `core.rs::Inner`, `PerDevice` |

The shared execution semantics (`ictl-execution-core`: fence, delivery, settle, scroll, collection) are already
platform-neutral. This plan makes the *host* (daemon, MCP surface, build) match it.

## Target shape

```
            MCP (phone_* tools; iphone_* accepted as aliases)
                              │
                      ictl-daemon host
     admission · lease · tasks/fence · registry · selection · status
                              │
            ┌─────────────────┼──────────────────┐
       platform::ios     platform::android   platform::harmony
       (IosState, WDA,   (actor + ictl-adb)  (actor + ictl-hdc)
        native, unlock)
                              │
                 ictl-execution-core (shared semantics)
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

Acceptance: `rg -n "foreign" crates/ictl-daemon/src` only hits comments explaining history (ideally none);
`rg -n "iphone_only" crates` empty; all existing tests pass (update tests that assert the old message text);
new unit tests for `capability_of` covering every `Request` variant (exhaustive match, no `_ =>` arm, so adding a
request forces a decision).

### Phase B — canonical `phone_*` tool names

1. In `ictl-mcp`, tool definitions use `phone_*` names (`phone_tap`, `phone_screenshot`, …; `phone_request_human_takeover`
   already conforms). A single alias table maps `iphone_X` → `phone_X`; `tools/call` resolves aliases before
   validation, including inside `phone_batch` steps (`"tool": "iphone_tap"` must still work).
2. `tools/list` advertises only `phone_*` by default. `PHONE_USE_LEGACY_TOOL_NAMES=1` advertises the `iphone_*`
   names instead (for users with prompts / permission allowlists such as `mcp__phone__iphone_tap`).
3. Gateway (`ictl-gateway/src/mcp.rs`, model prompts `model-prompt-*.txt`, remote policy checks that compare
   `tool.name == "iphone_press_button"` etc.) compares canonical names after alias resolution.
4. Server instructions, README(s), docs, CHANGELOG (Unreleased: breaking-ish note + migration), `phone-use mcp-config`
   output, regression cases and node/browser tests use `phone_*`.

Acceptance: an MCP client calling only `iphone_*` names (existing smoke script) still works end-to-end; `tools/list`
returns `phone_*`; tests cover alias resolution for direct calls, batch steps, and remote-trust policy checks.

### Phase C — optional iOS signing (`ios-signing` feature)

1. `ictl-daemon`, `apps/phone-use`, `ictl-gateway` get feature `ios-signing` (default on) gating the `ictl-sign`
   dependency and `supervise/resign.rs`, `account.rs`, gateway `apple.rs` signing paths, config/persist fields use.
2. Without the feature: iOS still works with an already-installed / pre-signed WDA; any signing request returns a
   clear "this build has no iOS signing support" error (NotSent/Preflight).
3. CI: add `cargo check -p phone-use --no-default-features` (+ `-p ictl-gateway`) and clippy for it.

Acceptance: `cargo tree -p phone-use --no-default-features -e normal | rg "plume|omnisette|apple-codesign"` empty;
default build unchanged.

#### Building without iOS signing

`ios-signing` is enabled by default in `phone-use`, `ictl-daemon`, and `ictl-gateway`. To omit `ictl-sign` and its
plume/omnisette/apple-codesign dependencies, build the desired package on its own:

```sh
cargo build --locked -p phone-use --no-default-features
cargo build --locked -p ictl-gateway --no-default-features
```

Android and HarmonyOS control and iOS 27 native control remain available. iOS WDA control works with the bundle
already recorded in `state.json`, a shared installed-WDA record, or one unambiguous installed app whose executable
is `WebDriverAgentRunner-Runner`. Install a pre-signed WDA separately before setup; the guide can reuse an installed
bundle with a valid profile. Signing-free builds never log in to Apple, sign WDA, heal certificates, or run signing
upkeep. Explicit signing/login requests return a localized missing-feature error (`NotSent` / `Preflight` for daemon
responses), and `doctor` reports signing support as informational. Persisted signing fields and account files are
retained so switching back to a default build preserves the existing configuration.

Build individual packages with the commands above: workspace builds also select the standalone `ictl-sign` package.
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
* The two planes share `ictl-protocol` (Request/Response + relay frames), the `ictl-mcp` contract/schemas and the
  executors, but duplicate: MCP server + batch (`ictl_mcp::McpServer` vs `GatewayMcp`), UI action → Request mapping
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

**E3 — one MCP core.** `ictl-mcp` gains a `ToolBackend` trait (call Request → Response, list/select devices,
takeover hook); local `McpServer` and gateway `GatewayMcp` both use one batch/dispatch/result implementation.
Policy differences stay in `TrustPolicy`.

**E4 — one UI action mapping.** Viewer `/api/{tap,swipe,…}` and gateway `/command` both go through
`ictl_mcp::contract` (UI trust profile); delete the hand-written viewer mapping.

Not in scope without a further decision: merging the task/confirm models (agent-driven vs gateway model loop),
auth systems, or the two web UIs.

## Verification list (every phase)

```
cargo fmt --check (workspace members, excluding vendor/)
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --locked -p ictl-web --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --no-fail-fast
python3 tests/check_regression_cases.py
cargo build --locked -p ictl-gateway --bin iphone-control-gateway
(cd browser-control && RUST_GATEWAY_BIN=<target>/debug/iphone-control-gateway node --test tests/*.test.mjs)
node --test tests/viewer/*.test.mjs
python3 -m unittest discover -s deploy/tests -p 'test_*.py'
git diff --check
```

Plus Claude-run real-device smoke (iOS WDA + Android): status, list_devices, select_device switch iOS↔Android,
screenshot, list_elements, tap_element, type_text, swipe, scroll_collect, wait_for, batch, and an unsupported
capability on Android (e.g. unlock) returning the new uniform error.
