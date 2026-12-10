<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.svg" alt="Phone Use: AI tools for real devices" width="100%">
  </a>
  <p align="center">
    <img src="https://img.shields.io/badge/devices-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="Devices: iPhone, Android, HarmonyOS">
    <img src="https://img.shields.io/badge/browser-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="Browser: Chrome / Edge (WebUSB)">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>
  <p><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
  <p><a href="#browser-route">Browser route</a> · <a href="#local-route">Local route</a> · <a href="#architecture">Architecture</a></p>
  <img src="docs/images/demo-stopwatch.webp" alt="Demo: an AI client calls tools to start the stopwatch on a real iPhone." width="900">
  <p><sub>Demo: an AI client calls tools to start the stopwatch on a real iPhone.</sub></p>
</div>

## What it is

Phone Use lets MCP clients operate USB-connected iPhone/iPad, Android and HarmonyOS NEXT devices.
It is for people building agents, testing mobile workflows or operating their own devices:
read a screenshot or UI tree, select a target, act, and inspect the result.
Claude Code, Codex, Cursor and other MCP clients use the same device tools and execution contract.

## Two ways to connect

| | Browser route | Local route |
| --- | --- | --- |
| Device owner | A Chrome/Edge tab using WebUSB | The `phone-use` daemon |
| Host beside the phone | A WebUSB-capable browser; no Phone Use daemon | Linux or macOS with `phone-use` installed |
| AI connection | Gateway Streamable HTTP MCP | MCP stdio through a local Unix socket |
| Device transports | Browser USB stacks compiled to WASM, with Android SDK bridges | System usbmuxd, local ADB server, native USB HDC |
| Session lifetime | Keep the tab open and phone attached | Daemon runs in foreground or as a user service |
| Choose it for | Connecting a phone to a remote agent through a gateway | Persistent operation and local agent clients |

The browser gateway and the local Viewer are separate servers.
The gateway defaults to port **8787**; `phone-use viewer` defaults to **8200**.
Viewer can also expose the local daemon through HTTP MCP; see [remote use](website/en/guide/remote.md).

## Architecture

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

The gateway owns authentication, browser sessions and remote task routing; the daemon owns local
connections and device lifecycle. Browser sessions execute device requests next to the USB device.
All three platforms use `ictl-execution-core` through backend adapters; hosts supply transport,
image codecs and runtime services. Tool arguments share the contract in `ictl-mcp`.

The shared kernel provides these execution rules:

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

### Workspace members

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
| [`phone-use`](apps/phone-use/Cargo.toml) | Local CLI, daemon entry point, stdio MCP and Viewer. |
| [`ictl-gateway`](crates/ictl-gateway/Cargo.toml) | Browser sessions, authenticated HTTP MCP and task routing. |
| [`ictl-web`](crates/ictl-web/Cargo.toml) | Rust/WASM browser UI and device transports. |
| [`ictl-hdc`](crates/ictl-hdc/Cargo.toml) | Native/browser HarmonyOS USB HDC protocol and executor. |
| [`ictl-adb`](crates/ictl-adb/Cargo.toml) | Shared Android executor and local ADB server client. |
| [`phone-use-node`](apps/phone-use-node/Cargo.toml) | Expose local ADB devices as gateway executor sessions. |

## Devices and platform requirements

| Device | Browser route | Local route |
| --- | --- | --- |
| iPhone / iPad, iOS 17–26 | Trust/pair, Developer Mode, Apple ID and signed WDA | Same; Linux needs system `usbmuxd` |
| iPhone / iPad, iOS 27+ | Native HID/accessibility; no WDA signing or Apple ID for native control | Same; Linux needs system `usbmuxd` |
| Android | Android 8+ with shell v2, USB debugging, browser RSA authorization | Install platform-tools, start the local ADB server, authorize USB debugging |
| HarmonyOS NEXT / OpenHarmony | USB debugging and HDC authorization | Same; built-in USB HDC, no host `hdc` or DevEco Studio required |

For iOS, unlock the device, trust the computer and enable Developer Mode; developer services also
require the appropriate Developer Disk Image (DDI). Signing/preparation needs access to Apple services.
The local host platforms are Linux x86_64/aarch64 and macOS 11+ on Intel/Apple Silicon.
Windows is not a local-daemon target; browser USB driver compatibility must be checked on the host.

Use Chrome or Edge with WebUSB on HTTPS or localhost. Allow access in the USB chooser and on the phone.
Release competing USB owners before browser use: local ADB/Android Studio/scrcpy for Android,
and `hdc`/DevEco Studio or the local daemon for HarmonyOS. Local Android shares the ADB server.
HarmonyOS 2/3/4 devices using Android debugging belong on the Android route.

On Linux, HarmonyOS USB access may need the repository's udev rule, followed by replugging:

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

Tool availability depends on backend capabilities. Signing, auto-unlock, app installation/removal,
logs, crash reports and Web Inspector are iOS-only. HarmonyOS preview uses screenshots.
Android browser text uses scrcpy clipboard paste; local non-ASCII input requires the ADBKeyBoard
input method to be active. Secure fields, protected screens and inaccessible UI can limit observation.
Use screenshot geometry from the latest observation; rotation can invalidate coordinates.

## Quick start

### Browser route

From a checkout, the included Compose file builds the gateway, browser assets and signing assets.
Docker with Compose is required on the gateway host; the phone stays on the browser host.

```bash
cd browser-control
cp .env.example .env
# Edit .env: replace CONTROL_ACCESS_TOKEN with your own long random token.
docker compose up --build -d
```

1. Open `http://127.0.0.1:8787`, enter that token and choose the phone platform.
2. Connect USB, approve browser/device access, and complete any iOS pairing/developer/signing prompts.
3. Keep the page open. Configure an MCP client with the endpoint and authentication below.

| Endpoint | Authentication | Scope |
| --- | --- | --- |
| `/mcp` | `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` | Connected-session pool; `iphone_select_device` can switch sessions |
| `/api/sessions/{id}/mcp` | `Authorization: Bearer <session token>` | One session; cannot switch devices; revoked when the session ends |

Use the session endpoint/token offered by the page when limiting access to one phone.
In Claude Code, Codex or another HTTP-capable client, configure **Streamable HTTP**, the full URL
and the corresponding Bearer header. The protocol and permissions are the same for every client.
A client-specific copy button is just a configuration helper.

For access beyond localhost, serve the page, API and WebSocket through the same HTTPS origin;
set `PUBLIC_BASE_URL` and `ALLOWED_ORIGINS` for that address. Compose binds to loopback by default.
Manual control and external MCP do not require a model backend. The page's own AI task runner
supports `LLM_BACKEND=cc`, `codex` or `openai`; configure its bridge/provider separately.
See [browser setup](browser-control/README.md) and [deployment](deploy/README.md).

For frontend development, use the pinned [Rust toolchain](rust-toolchain.toml), Node 22.13+ and
wasm-bindgen CLI 0.2.130. From the repository root:

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cd browser-control
npm ci
npm run build
npm start
```

Create `.env` as above before starting. `npm start` runs the Rust `iphone-control-gateway` binary
through Cargo. `npm run web:dev` serves the development frontend on port 5173.

### Local route

From the repository root, install with Rust and a C compiler. The workspace minimum is Rust 1.89;
`rust-toolchain.toml` pins the development toolchain used by this checkout.

```bash
cargo install --path apps/phone-use --locked
```

The root `install.sh` prints installation guidance; it is not a download installer.
Publisher distributions can be built using [packaging](packaging/release.py); use a distribution
that actually supplies `phone-use`. Native build dependencies are in the [source guide](website/en/deploy/source.md).

For **iPhone/iPad**, attach and unlock the device, then run the interactive guide:

```bash
phone-use setup
```

It handles service installation, pairing, Developer Mode and, when using WDA, Apple login/signing.
For **Android**, install platform-tools and run `adb start-server` first.
For **Android or HarmonyOS**, authorize debugging, then:

```bash
phone-use service install
phone-use devices
phone-use select android:SERIAL
# For HarmonyOS, replace android:SERIAL with harmony:SERIAL from devices.
```

The device setup wizard is iOS-only. `phone-use daemon` is the foreground alternative to the service.
On macOS the user service uses launchd; on Linux it uses systemd. Check readiness before acting:

```bash
phone-use status
phone-use doctor
phone-use mcp-config
```

Register local stdio MCP with either client (replace paths with the executable/socket printed above):

```bash
claude mcp add iphone -s user -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
codex mcp add iphone -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

Other clients use the same executable and arguments. For a JSON-style MCP configuration:

```json
{
  "mcpServers": {
    "iphone": {
      "command": "/absolute/path/phone-use",
      "args": ["--socket", "/actual/ctl.sock", "mcp", "--local"]
    }
  }
}
```

Setup can register both Claude Code and Codex when present; `mcp-config` currently prints a
Claude Code command. Reuse its executable/socket for any client and open a new client session.
Try asking it to list devices, inspect the screen, then open an app and verify the result.

### Settings and local Viewer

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

## MCP tools

This table is generated from the names in `crates/ictl-mcp/src/schema.rs`, the task tool and the takeover
entry; remote exclusions come from `contract.rs`. The `iphone_*` prefix is shared by all platforms.
The remote column describes **gateway** MCP. Local developer tools require `PHONE_USE_DEV_TOOLS=1`
and an iOS device; `iphone_confirm` is listed only for local task calls.

| Tool | Purpose | Local stdio | Gateway remote MCP |
| --- | --- | --- | --- |
| `iphone_status` | Read device readiness and control state. | Yes | Yes |
| `iphone_screenshot` | Capture the screen or a zoomed region. | Yes | Yes |
| `iphone_list_elements` | Read visible UI elements and their bounds. | Yes | Yes |
| `iphone_scroll_collect` | Scroll and collect text rows, optionally stopping at a match. | Yes | Yes |
| `iphone_tap` | Tap screenshot coordinates, optionally more than once. | Yes | Yes |
| `iphone_tap_element` | Find and tap an element by selector, optionally scrolling. | Yes | Yes |
| `iphone_long_press` | Press and hold at a screen coordinate. | Yes | Yes |
| `iphone_swipe` | Swipe or drag between two coordinates. | Yes | Yes |
| `iphone_type_text` | Insert or replace focused-field text; optionally submit. | Yes | Yes |
| `iphone_press_button` | Press Home, Back, volume or lock, where supported. | Yes | Yes |
| `iphone_list_apps` | List installed apps and their identifiers. | Yes | Yes |
| `iphone_launch_app` | Launch an app by identifier. | Yes | Yes |
| `iphone_terminate_app` | Terminate an app by identifier. | Yes | Yes |
| `iphone_open_url` | Open a URL using the device. | Yes | Yes |
| `iphone_wait_for` | Wait for matching text to appear or disappear. | Yes | Yes |
| `iphone_list_devices` | List connected devices or gateway sessions. | Yes | Yes |
| `iphone_select_device` | Select the device used by subsequent calls. | Yes | `/mcp` only |
| `iphone_batch` | Validate and run up to 20 ordered steps, stopping on failure. | Yes | Yes |
| `iphone_app_logs` | Read iOS app/device logs. | Developer tools | Disabled |
| `iphone_crash_reports` | List or read iOS crash reports. | Developer tools | Disabled |
| `iphone_install_app` | Install a local IPA on iOS. | Developer tools | Disabled |
| `iphone_uninstall_app` | Uninstall an iOS app. | Developer tools | Disabled |
| `iphone_web_targets` | List inspectable iOS browser/WebView targets. | Developer tools | Disabled |
| `iphone_web_eval` | Evaluate JavaScript in an inspectable iOS web target. | Developer tools | Disabled |
| `iphone_confirm` | Wait for approval of a sensitive action in a local task. | In tasks only | Disabled |
| `phone_request_human_takeover` | Ask a human to take over a gateway session, then resume. | Not listed | Yes |

Prefer selectors from `iphone_list_elements` when a target has accessible text.
`iphone_tap_element` supports `text`, `kind`, `id`, `match` and optional `scroll`/`max_scrolls`;
`iphone_wait_for` uses `state=appeared|disappeared`.
Action tools can request `then=screenshot|elements|none` and `then_settle` for follow-up observation.
`iphone_type_text` uses `replace=true` for replacement and `submit=true` for Return.
Use the current advertised schemas for full arguments and bounds; see [tools](docs/tools.md).

## Common commands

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

## Reading reliability results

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
