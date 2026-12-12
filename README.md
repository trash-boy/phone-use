<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.svg" alt="Phone Use: AI tools for real devices" width="100%">
  </a>
  <p><strong>Plug in an iPhone/iPad, Android, or HarmonyOS NEXT device and let Claude Code, Codex, Cursor, or any MCP client operate the real phone.</strong><br>
  Connect from Chrome/Edge over WebUSB or a local Rust daemon running quietly on macOS or Linux—no Xcode, jailbreak, or root required.</p>
  <p>Phone Use is independently maintained in this repository.</p>
  <p align="center">
    <img src="https://img.shields.io/badge/devices-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="Devices: iPhone, Android, HarmonyOS">
    <img src="https://img.shields.io/badge/browser-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="Browser: Chrome / Edge (WebUSB)">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>
  <p><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
  <p><a href="#why-phone-use">Why Phone Use</a> · <a href="#quick-start">Quick Start</a> · <a href="#supported-devices--requirements">Devices</a> · <a href="#mcp-tools--cli">Tools</a> · <a href="#architecture--reliability">Architecture</a></p>
  <img src="docs/images/demo-stopwatch.webp" alt="An AI client starts the stopwatch on a real iPhone." width="900">
  <p><sub>An AI client starts the stopwatch on a real iPhone.</sub></p>
</div>

## What can you ask your AI to do?

Give your agent a task you can watch unfold on the phone:

- **Walk through mobile QA:** “Open the shopping app, find a product, and walk through checkout. Capture each screen and stop before payment.”
- **Collect information across apps:** “Read the event listings in these two apps. Use `phone_scroll_collect` to gather the visible text rows, then summarize dates and locations.”
- **Debug an iOS app:** “Start capturing app logs, reproduce this error, then inspect the WebView for clues.” Use the local route with `PHONE_USE_DEV_TOOLS=1`; WebViews must be inspectable.
- **Let a remote agent use the phone on your desk:** “Check this flow while I watch the live preview. Ask me to take over for passwords, Face ID, or CAPTCHAs, then continue when I hand it back.” The browser gateway provides `phone_request_human_takeover`.

## Why Phone Use?

- **One toolset for iPhone, Android, and HarmonyOS NEXT.** iOS 27+ uses native control without WDA or an Apple ID; iOS 17–26 uses WDA. Android 8+ uses ADB (plus scrcpy in the browser); HarmonyOS NEXT uses built-in USB HDC, with no DevEco Studio.
- **A browser tab or an always-on daemon.** Chrome/Edge runs the USB stack through Rust/WASM without a Phone Use daemon on the phone's host. For persistent local access, run the macOS/Linux daemon as a launchd/systemd user service.
- **Read the UI tree; use vision where the tree ends.** Select by text, kind, or ID, and scroll to find a target. For games, maps, and canvases, use screenshot coordinates and zoomed crops.
- **Fewer calls between seeing and doing.** `then=elements` or `then=screenshot` requests settling and returns the resulting screen in the action call. `phone_batch` validates up to 20 steps before running them in order, stopping on failure.
- **Checks at the input boundary.** A shared Rust core, `ictl-execution-core`, tracks `NotSent` / `Sent` / `Unknown` and never blindly replays `Unknown`. Tree/pixel settle checks tolerate small changes such as blinking carets and clocks; `ControlFence` guards control handoffs.
- **Keep a hand on the controls.** Pause tasks, take over, and hand them back from the browser console or local Viewer; local tasks can also ask for approval before sensitive steps. Claude Code, Codex, Cursor, and any MCP client use the same device tools and execution contract.

## Quick Start

Choose your route in 60 seconds; first-time builds and device preparation take longer.

| | Browser route | Local route |
| --- | --- | --- |
| Best for | A phone on your desk, an agent anywhere | Persistent device access and local agents |
| Host beside the phone | Chrome/Edge with WebUSB; no Phone Use daemon | macOS 11+ or Linux; `phone-use` installed |
| Device owner / lifetime | Browser tab; keep it open and USB attached | Daemon; foreground or launchd/systemd user service |
| USB transport | Rust/WASM stacks, with Android SDK bridges | System usbmuxd, local ADB server, native USB HDC |
| MCP transport | Gateway Streamable HTTP | Local stdio through a Unix socket; optional Viewer HTTP or gateway node |
| Default port / endpoint | **8787**: `/mcp` or `/api/sessions/{id}/mcp` | No daemon TCP port; Viewer **8200**: `/mcp` |

Windows is browser-only; check the host's USB driver compatibility. The gateway host needs Docker with Compose and can be separate from the browser host.

### Option 1: Browser route (WebUSB, port 8787)

1. **Build and start the gateway.** From your checkout, run:

   ```bash
   cd browser-control
   cp .env.example .env
   # Edit .env: replace CONTROL_ACCESS_TOKEN with your own long random token.
   docker compose up --build -d
   ```

2. **Connect your phone.** Open `http://127.0.0.1:8787`, enter the token, and choose the platform. Connect USB, approve access in the browser and on the device, and follow any iOS pairing, Developer Mode, or signing prompts.
3. **Connect your AI client.** Keep the page open. In Claude Code, Codex, Cursor, or any HTTP-capable MCP client, choose **Streamable HTTP**, the full endpoint URL, and its Bearer header:

| Endpoint | Authentication | Scope |
| --- | --- | --- |
| `/mcp` | `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` | Connected-session pool; `phone_select_device` can switch sessions |
| `/api/sessions/{id}/mcp` | `Authorization: Bearer <session token>` | One session; cannot switch devices; revoked when the session ends |

To share just one phone, copy the session endpoint and token offered by the page. All clients use the same protocol and permissions; client-specific copy buttons are configuration helpers.

<details>
<summary>Browser development, HTTPS & remote setup</summary>

Compose builds the gateway, browser assets, and signing assets. The phone stays connected to the browser host.

**HTTPS and remote access.** Compose binds to loopback by default. Beyond localhost, serve the page, API, and WebSocket through the same HTTPS origin; set `PUBLIC_BASE_URL` and `ALLOWED_ORIGINS` for that address. WebUSB needs HTTPS or localhost.

Manual control and external MCP do not require a model backend. The page's own AI task runner supports `LLM_BACKEND=cc`, `codex`, or `openai`; configure its bridge/provider separately. See [browser setup](browser-control/README.md) and [deployment](deploy/README.md).

**Frontend development.** Use the pinned [Rust toolchain](rust-toolchain.toml), Node 22.13+, and wasm-bindgen CLI 0.2.130. From the repository root:

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cd browser-control
npm ci
npm run build
npm start
```

Create `.env` as above before starting. `npm start` runs the Rust `iphone-control-gateway` binary through Cargo. `npm run web:dev` serves the development frontend on port 5173.

</details>

### Option 2: Local route (macOS / Linux daemon)

From the repository root, install with Rust and a C compiler. The workspace minimum is Rust 1.89; the checkout's development toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml). See the [source guide](website/en/deploy/source.md) for native build dependencies.

```bash
cargo install --path apps/phone-use --locked
```

**iPhone / iPad:** attach and unlock the device, then run the guide. It installs the service, handles pairing and Developer Mode, and guides Apple login/signing when WDA is needed.

```bash
phone-use setup
```

**Android / HarmonyOS NEXT:** authorize USB debugging. For Android, install platform-tools and run `adb start-server` first. Then:

```bash
phone-use service install
phone-use devices
phone-use select android:SERIAL
# For HarmonyOS, use harmony:SERIAL from devices instead.
```

The device setup wizard is iOS-only. The service uses launchd on macOS and systemd on Linux; `phone-use daemon` is the foreground alternative. Check readiness and print your MCP registration paths:

```bash
phone-use status
phone-use doctor
phone-use mcp-config
```

Replace the executable and socket placeholders below with those actual paths.

**Claude Code:**

```bash
claude mcp add phone -s user -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

**Codex:**

```bash
codex mcp add phone -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

**Cursor and other MCP clients (JSON):**

```json
{
  "mcpServers": {
    "phone": {
      "command": "/absolute/path/phone-use",
      "args": ["--socket", "/actual/ctl.sock", "mcp", "--local"]
    }
  }
}
```

Open a new client session after registration.

### Try your first prompt

> List my connected phones, inspect the current screen, open Settings, and check what OS version it's running.

Want to watch and take control in your browser? Run `phone-use viewer`, then `phone-use viewer token` in another terminal for the login link. Viewer serves the local daemon at `http://127.0.0.1:8200`, with live screen control and token authentication. `/` now opens the fleet console at `/console/`, using the same login and device; the old UI has been removed. Release binaries include the console assets. Only development/source builds need `--console-dir browser-control/dist` (or `PHONE_USE_CONSOLE_DIR`) after `cd browser-control && npm ci && npm run build`, unless built with `PHONE_USE_CONSOLE_EMBED`. See [viewer console](docs/viewer-console.md).

<details>
<summary>Local configuration, registration notes & remote Viewer</summary>

The root `install.sh` only prints installation guidance; it is not a download installer. Publishers can build distributions with [packaging](packaging/release.py); use a distribution that actually supplies `phone-use`.

Setup can register Claude Code and Codex when present. `mcp-config` currently prints a Claude Code command; its executable/socket paths work for Cursor and any other MCP client too.

Settings are read from `~/.config/phone-use/env`. After editing, run `phone-use service restart`.
Ordinary-user data defaults to `~/.local/share/phone-use`; root defaults to `/var/lib/phone-use`.
Use `--data-dir`, `--socket` or `--instance` when isolating a device/service.
`PHONE_USE_LANG=en` or `zh` selects message language. The complete environment registry is
[`env.rs`](crates/ictl-protocol/src/env.rs); see [configuration](website/en/guide/configuration.md).

```bash
phone-use viewer
# In another terminal, print the login link/token:
phone-use viewer token
```

Viewer serves `http://127.0.0.1:8200` and `/mcp`, with token authentication even locally.
`viewer --lan` enables LAN access with HTTPS. For a stdio client on another machine,
`phone-use mcp --url https://HOST:8200` bridges to Viewer; set `PHONE_USE_VIEWER_TOKEN`
and use `--ca cert.pem` for its self-signed certificate. This bridge targets Viewer.

To connect the daemon's current phone to a gateway, run `phone-use node --gateway https://GATEWAY`
with `CONTROL_ACCESS_TOKEN` set. It follows device switches on iOS, Android and HarmonyOS;
see [gateway node setup](docs/v2-browser-stack.md#connect-this-machines-phones-to-a-gateway).

</details>

## Supported Devices & Requirements

| Device | Browser route | Local route |
| --- | --- | --- |
| iPhone / iPad, iOS 27+ | Native HID/accessibility; no WDA signing or Apple ID for native control | Same; Linux needs system `usbmuxd` |
| iPhone / iPad, iOS 17–26 | Trust/pair, Developer Mode, Apple ID, and signed WDA | Same; Linux needs system `usbmuxd` |
| Android 8+ | Shell v2, USB debugging, browser RSA authorization | Platform-tools, running local ADB server, USB debugging authorization |
| HarmonyOS NEXT / OpenHarmony | USB debugging and HDC authorization | Same; built-in USB HDC, no host `hdc` or DevEco Studio required |

- **iOS preparation:** unlock, trust the computer, and enable Developer Mode. Developer services need the appropriate Developer Disk Image (DDI); signing/preparation needs access to Apple services.
- **Local hosts:** Linux x86_64/aarch64 or macOS 11+ on Intel/Apple Silicon. Windows is browser-only; USB driver compatibility must be checked on the host.
- **Browser connection:** Chrome or Edge with WebUSB on HTTPS or localhost. Approve the USB chooser and the phone's authorization prompts, and release competing USB owners before connecting.

<details>
<summary>Linux HarmonyOS udev rule, USB ownership & platform caveats</summary>

**Linux HarmonyOS USB access.** If needed, install the repository's udev rule, then replug the phone:

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

**USB ownership.** Before browser use, release local ADB/Android Studio/scrcpy for Android, and `hdc`/DevEco Studio or the local daemon for HarmonyOS. Local Android shares the ADB server. HarmonyOS 2/3/4 devices using Android debugging belong on the Android route.

**Platform capabilities.** Signing, auto-unlock, app installation/removal, logs, crash reports, and Web Inspector are iOS-only. HarmonyOS preview uses screenshots. Android browser text uses scrcpy clipboard paste; local non-ASCII input requires the ADBKeyBoard input method to be active.

Secure fields, protected screens, and inaccessible UI can limit observation. Use screenshot geometry from the latest observation; rotation can invalidate coordinates.

</details>

## MCP Tools & CLI

The `phone_*` tool names work across all three platforms. Available tools depend on the backend and connection route.

MCP tools use canonical `phone_*` names. All `iphone_*` names remain permanent input aliases, including in `phone_batch` steps. By default `tools/list` advertises only canonical names; set `PHONE_USE_LEGACY_TOOL_NAMES=1` in the MCP server environment (local or gateway) to advertise only legacy names. Batch schemas continue to show canonical step names.

For Claude Code, update permissions such as `mcp__phone__iphone_tap` → `mcp__phone__phone_tap`, or keep both during migration. Replace the middle `phone` with your registered server name (for example `iphone` for an existing registration). The legacy listing switch lets existing permission examples and allowlists keep working. phone-use does not rewrite your saved permission allowlists.

- **Inspect & wait:** readiness, screenshots and zoomed crops, UI elements, text waits, and scroll collection.
- **Tap & gesture:** coordinates or selectors, automatic scroll search, long press, swipe, and drag.
- **Type & keys:** focused-field insertion/replacement, optional submission, and supported device buttons.
- **Apps & URLs:** list, launch, terminate, and open links. **Multi-device & batch:** discover/select devices and run up to 20 validated steps.
- **iOS dev tools & human takeover:** local logs, crash reports, IPA install/removal, and Web Inspector; local-task approval or gateway human handoff.

<details>
<summary>Full MCP tool catalog (26 tools)</summary>

This catalog follows the names in `crates/ictl-mcp/src/schema.rs`, the task tool and the takeover
entry; remote exclusions come from `contract.rs`. The `phone_*` prefix is shared by all platforms.
The remote column describes **gateway** MCP. Local developer tools require `PHONE_USE_DEV_TOOLS=1`
and an iOS device; `phone_confirm` is listed only for local task calls.

| Tool | Purpose | Local stdio | Gateway remote MCP |
| --- | --- | --- | --- |
| `phone_status` | Read device readiness and control state. | Yes | Yes |
| `phone_screenshot` | Capture the screen or a zoomed region. | Yes | Yes |
| `phone_list_elements` | Read visible UI elements and their bounds. | Yes | Yes |
| `phone_scroll_collect` | Scroll and collect text rows, optionally stopping at a match. | Yes | Yes |
| `phone_tap` | Tap screenshot coordinates, optionally more than once. | Yes | Yes |
| `phone_tap_element` | Find and tap an element by selector, optionally scrolling. | Yes | Yes |
| `phone_long_press` | Press and hold at a screen coordinate. | Yes | Yes |
| `phone_swipe` | Swipe or drag between two coordinates. | Yes | Yes |
| `phone_type_text` | Insert or replace focused-field text; optionally submit. | Yes | Yes |
| `phone_press_button` | Press Home, Back, volume or lock, where supported. | Yes | Yes |
| `phone_list_apps` | List installed apps and their identifiers. | Yes | Yes |
| `phone_launch_app` | Launch an app by identifier. | Yes | Yes |
| `phone_terminate_app` | Terminate an app by identifier. | Yes | Yes |
| `phone_open_url` | Open a URL using the device. | Yes | Yes |
| `phone_wait_for` | Wait for matching text to appear or disappear. | Yes | Yes |
| `phone_list_devices` | List connected devices or gateway sessions. | Yes | Yes |
| `phone_select_device` | Select the device used by subsequent calls. | Yes | `/mcp` only |
| `phone_batch` | Validate and run up to 20 ordered steps, stopping on failure. | Yes | Yes |
| `phone_app_logs` | Read iOS app/device logs. | Developer tools | Disabled |
| `phone_crash_reports` | List or read iOS crash reports. | Developer tools | Disabled |
| `phone_install_app` | Install a local IPA on iOS. | Developer tools | Disabled |
| `phone_uninstall_app` | Uninstall an iOS app. | Developer tools | Disabled |
| `phone_web_targets` | List inspectable iOS browser/WebView targets. | Developer tools | Disabled |
| `phone_web_eval` | Evaluate JavaScript in an inspectable iOS web target. | Developer tools | Disabled |
| `phone_confirm` | Wait for approval of a sensitive action in a local task. | In tasks only | Disabled |
| `phone_request_human_takeover` | Ask a human to take over a gateway session, then resume. | Not listed | Yes |

Prefer selectors from `phone_list_elements` when a target has accessible text.
`phone_tap_element` supports `text`, `kind`, `id`, `match` and optional `scroll`/`max_scrolls`;
`phone_wait_for` uses `state=appeared|disappeared`.
Action tools can request `then=screenshot|elements|none` and `then_settle` for follow-up observation.
`phone_type_text` uses `replace=true` for replacement and `submit=true` for Return.
Use the current advertised schemas for full arguments and bounds; see [tools](docs/tools.md).

</details>

<details>
<summary>Full CLI command reference</summary>

Commands below are the public CLI operations; use `phone-use <command> --help` for options.

| Command | Purpose |
| --- | --- |
| `phone-use` / `setup [--reconfigure]` | First-run guide or status; repeat selected setup steps |
| `daemon` / `mcp [--local]` | Run the device daemon / local stdio MCP |
| `mcp-config` | Print executable/socket registration details |
| `status [--all]` / `doctor` | Inspect current/all instances or run diagnostics |
| `devices` / `select <device>` | Discover devices / select an ID, name or `auto` |
| `service install\|uninstall\|start\|stop\|restart\|status` | Manage the daemon user service |
| `instance add <name> --device <ID>` / `instance list` / `instance remove <name>` | Manage one daemon per named device |
| `viewer [--port 8200] [--lan]` / `viewer token` | Run the local console / show its login |
| `viewer token add\|list\|show\|remove` | Manage named login tokens; `add` accepts `--read-only` |
| `service viewer install\|uninstall\|start\|stop\|restart` | Manage the Viewer service |
| `task run -- <command>` / `task list` / `task events <id>` | Start an external agent task / inspect tasks |
| `task pause\|resume\|takeover\|handback\|stop <id>` | Control a task |
| `task approve\|reject <id>` / `task finish` | Resolve a confirmation / report task completion |
| `login [email]` / `sign` / `resign [--force]` | Apple account and WDA signing |
| `wda-retry --generation <n>` | Human retry for the current WDA generation |
| `reconcile --generation <n> --executor-stopped --contact-released` | Confirm executor/contact cleanup; requires fresh observation afterwards |
| `passcode set\|clear` / `unlock-reset [--device <UDID>]` | Configure or re-enable iOS auto-unlock |
| `wda-bridge [--port 8100]` | Explicitly expose WDA on loopback |
| `notify-test [event]` | Test configured notifications |
| `update` / `update check [--json]` | Check/install an update supported by the installation |
| `update apply\|unpin\|recover` / `update policy <policy>` | Manage verified updates, pins and policy |
| `completions <bash\|zsh\|fish>` | Print shell completions |

</details>

## Architecture & Reliability

```text
Remote MCP client -> gateway -> browser session (WebUSB/WASM) --+
Local MCP client -> phone-use mcp -> daemon (Unix socket) ------+
Local Viewer / CLI ----------------> daemon ------------------+
                                                              v
                           ictl_protocol::Request / Response
                                                              |
                           ictl-execution-core (shared policy)
                           ControlFence | selectors | wait
                           evidence settle | scroll | text | gestures
                                                              |
                     +--------------------+-------------------+
                     v                    v                   v
iOS: native HID / accessibility     Android: ADB         HarmonyOS NEXT:
     (iOS 27+) or WDA               + browser scrcpy     USB HDC
```

The gateway handles authentication, browser sessions, and remote task routing; the daemon owns local connections and device lifecycle. Browser requests execute beside the USB device. All three platforms use **one shared `ictl-execution-core`**, with host adapters supplying transport, image codecs, and runtime services; tool arguments share the `ictl-mcp` contract.

`ControlFence` checks control ownership when work is admitted and when input is actually sent. Handoffs wait for the executor to stop and contacts to release. Delivery stays explicit—`NotSent`, `Sent`, or `Unknown`—and **Unknown is never replayed**. Settle results say whether the evidence is a UI tree or pixels; a quiet picture alone cannot prove that the intended app, field, or business outcome is correct.

The WDA supervisor verifies readiness and allows three automatic crash restarts with bounded delays. DDI preparation failures have a separate backoff and do not consume that crash budget; human retry uses the current generation.

<details>
<summary>Cargo workspace crates (21 members)</summary>

The following list follows the root [Cargo workspace](Cargo.toml); vendored dependencies are separate.

| Workspace member | Responsibility |
| --- | --- |
| [`ictl-rt`](crates/ictl-rt/Cargo.toml) | Native/browser timers and task spawning. |
| [`ictl-execution-core`](crates/ictl-execution-core/Cargo.toml) | Shared execution policies, control fencing and WDA supervision. |
| [`ictl-ax`](crates/ictl-ax/Cargo.toml) | iOS 27+ native accessibility protocol and trees. |
| [`ictl-ui`](crates/ictl-ui/Cargo.toml) | Parse, filter and normalize accessibility elements. |
| [`ictl-look`](crates/ictl-look/Cargo.toml) | Screen geometry, image evidence and observation helpers. |
| [`ictl-device`](crates/ictl-device/Cargo.toml) | Apple device discovery, pairing, tunnels, DDI and HID. |
| [`ictl-ios`](crates/ictl-ios/Cargo.toml) | iOS request execution for native and WDA backends. |
| [`ictl-wda`](crates/ictl-wda/Cargo.toml) | WebDriverAgent runner and device HTTP transport. |
| [`ictl-protocol`](crates/ictl-protocol/Cargo.toml) | Requests, responses, execution metadata and environment registry. |
| [`ictl-l10n`](crates/ictl-l10n/Cargo.toml) | Chinese/English messages for tools, CLI and services. |
| [`ictl-webinspector`](crates/ictl-webinspector/Cargo.toml) | iOS Web Inspector discovery and JavaScript evaluation. |
| [`ictl-sign`](crates/ictl-sign/Cargo.toml) | Apple account sessions, provisioning and WDA signing. |
| [`ictl-unlock`](crates/ictl-unlock/Cargo.toml) | Opt-in iOS passcode unlock and failure lockout. |
| [`ictl-daemon`](crates/ictl-daemon/Cargo.toml) | Local device ownership, supervision, tasks and Unix socket. |
| [`ictl-mcp`](crates/ictl-mcp/Cargo.toml) | Tool catalog, shared argument contract and MCP results. |
| [`phone-use`](apps/phone-use/Cargo.toml) | Local CLI, daemon entry point, stdio MCP, Viewer and `node --gateway`. |
| [`ictl-gateway`](crates/ictl-gateway/Cargo.toml) | Browser sessions, authenticated HTTP MCP and task routing. |
| [`ictl-web`](crates/ictl-web/Cargo.toml) | Rust/WASM browser UI and device transports. |
| [`ictl-hdc`](crates/ictl-hdc/Cargo.toml) | Native/browser HarmonyOS USB HDC protocol and executor. |
| [`ictl-adb`](crates/ictl-adb/Cargo.toml) | Shared Android executor and local ADB server client. |
| [`phone-use-node`](apps/phone-use-node/Cargo.toml) | Shared relay backend API and Android-direct gateway node. |

</details>

<details>
<summary>Reading structured reliability results (structuredContent)</summary>

Inspect MCP `structuredContent`, including `operationId`/`trace`, rather than parsing translated text.
Fields are conditional: absent evidence does not imply success.

| Field | Meaning and caller action |
| --- | --- |
| `delivery=not_sent` | No primary input was delivered; reads also use this value. Check reported side effects and resolve the cause before retrying. |
| `delivery=sent` | Input was delivered; it does not prove the intended UI/business outcome. Inspect the result. |
| `delivery=unknown` | Delivery cannot be established. Never replay automatically; observe/reconcile first. |
| `readback.screen`, `readback.settle` | `ok`, `failed` or `not_requested` describe follow-up reads. A failed read does not undo input. |
| `readback.field` | `verified`, `unverified` or `failed` describes text-field verification when available. |
| `settle`, `readback.settle_evidence` | `status` is `stable`, `unverified` or `timed_out`; `scope` is `tree` or `pixels` when known. Check `reason` and `samples`. |
| `error.code`, `error.stage` | Machine-readable failure and where it happened; use with delivery to decide recovery. |

`readback.settle=ok` means the settle request returned; inspect its evidence status before assuming
stability. Pixel stability alone cannot confirm a selected field, app identity or successful submission.
After a timeout or readback failure, read the screen separately before deciding whether another input
is needed. Batch failure stops later steps but does not roll back the executed prefix.

**Execution rules behind these results**

- **ControlFence:** controller leases and generations guard admission and the actual input boundary.
  Handoff waits for executor stop and contact release; uncertain completion requires reconciliation
  and a fresh observation before further input.
- **Selectors and wait:** matching, appearance/disappearance checks and observation freshness are
  evaluated with cancellation, deadlines and device/control/geometry context.
- **Settle:** stability is reported for the available evidence scope, **tree** or **pixels**.
  Automatic settling uses available cheap evidence; a completed request or elapsed delay is not proof.
  Stable pixels do not establish foreground app, focus or target identity.
- **Scroll:** bounded search and collection compare overlapping viewports and report why traversal
  stopped. Finding a row and delivering a target tap are separate facts.
- **Text:** insertion/replacement checks the focused field and reads back when possible.
  Replacement and submission depend on verification; protected or unreadable fields limit guarantees.
- **Gestures:** cancellation/error cleanup attempts to release contacts; uncertain release blocks
  more input. Delivery is tracked as `NotSent`, `Sent` or `Unknown`; **Unknown is never replayed**.

WDA lifecycle uses the shared supervisor: verified readiness, a three-restart crash budget,
bounded restart delay and a separate prerequisite backoff for DDI preparation failures.
DDI retries do not spend the runner crash budget. Human retry uses the current generation.

</details>

## Documentation

| Topic | Files |
| --- | --- |
| Start and clients | [Getting started](website/en/guide/getting-started.md) · [MCP clients](website/en/guide/mcp-clients.md) |
| Everyday use | [CLI](website/en/guide/cli.md) · [Configuration](website/en/guide/configuration.md) · [Remote/Viewer](website/en/guide/remote.md) |
| Devices and tasks | [Multiple devices](website/en/guide/multi-device.md) · [Instances](website/en/guide/instances.md) · [Task control](docs/task-control.md) |
| Optional services | [Auto-unlock](website/en/guide/auto-unlock.md) · [Notifications](website/en/guide/notifications.md) |
| Internals | [Architecture](docs/architecture.md) · [Browser stack](docs/v2-browser-stack.md) · [Execution core design and migration record](docs/design/execution-core.md) |
| Build and deploy | [Source build](website/en/deploy/source.md) · [Browser development](browser-control/README.md) · [Deployment](deploy/README.md) |
| Problems and security | [Troubleshooting](docs/troubleshooting.md) · [Security](SECURITY.md) |
| Changes and licenses | [Changelog](CHANGELOG.md) · [Third-party notices](THIRD_PARTY.md) · [Licensing details](docs/licensing.md) |

Design/migration records include historical baselines; the current source and tool schemas define behavior.
Some internals documents are in Chinese.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development and verification guidance.
Report reproducible device/platform details in [issues](https://github.com/trash-boy/phone-use/issues).

## License and acknowledgements

Phone Use is [MIT licensed](LICENSE), derived from
[Derrors/iphone-control](https://github.com/Derrors/iphone-control) (MIT).
It builds on [idevice](https://github.com/jkcoxson/idevice),
[Impactor](https://github.com/claration/impactor),
[WebDriverAgent](https://github.com/appium/WebDriverAgent),
[Tango ADB](https://github.com/yume-chan/ya-webadb) and
[scrcpy](https://github.com/Genymobile/scrcpy).
See [THIRD_PARTY.md](THIRD_PARTY.md) for component licenses and notices.
