# Phone Use

**Control real iPhone, iPad, Android, and HarmonyOS NEXT devices from AI tools over MCP or by hand in one browser console.** Inspect a screen, test an app flow, and take over when a step needs you.

**English** · [简体中文](README.zh-CN.md)

**[Quick Start](#quick-start)** · **[Downloads](https://github.com/trash-boy/phone-use/releases)** · **[Docs](#documentation)** · [Devices](#supported-devices--requirements) · [MCP tools](#mcp-tools--cli) · [Architecture](#architecture--reliability)

> **First test.** “List my connected phones. On the one I select, open Settings and tell me the OS version shown on screen.”

<p align="center">
  <img src="docs/images/demo-stopwatch.webp" alt="Live footage from an iPhone 13 shows the stopwatch starting, running, and stopping from the Phone Use console." width="780"><br>
  <sub>Recorded on a real iPhone 13 (iOS 26.3.1) over USB. The Phone Use console starts and stops the stopwatch.</sub>
</p>

## Why Phone Use?

- **Use the same console and tool contract across devices.** iOS, Android and HarmonyOS NEXT share the browser UI and core `phone_*` tool names. Device and route determine which capabilities are available.
- **Work from the UI tree or the screen.** Select a button by text or ID when the app exposes it. Use screenshots, zoomed crops and coordinates for canvases, maps and other views with sparse accessibility data.
- **Read the result of an action.** Request `then=elements` or `then=screenshot` for a follow-up observation in the same call. If delivery is `unknown`, inspect the phone before deciding how to continue. Phone Use keeps the delivery state explicit and avoids replaying ambiguous input.
- **Choose your own AI client and stay in control.** Claude Code, Codex, Cursor and other MCP clients use the same tool contract. You can pause or take over a managed local task. A gateway MCP client can request a handoff with `phone_request_human_takeover`. Manual control and external MCP don't need an in-product model.

## Quick Start

| Route | Start here |
| --- | --- |
| **Local daemon** | Install `phone-use` on the Mac or Linux machine beside the phone. Use local MCP, or open Viewer for hands-on browser control. |
| **Local daemon + standalone gateway** | Keep the native connection and attach it with `phone-use node` for remote console and HTTP MCP access. |
| **WebUSB + standalone gateway** | Plug the phone into a computer running Chrome or Edge. The browser handles USB without a Phone Use daemon on that computer. |

### 1. Run locally on macOS or Linux

Download the matching native archive from the [stable releases](https://github.com/trash-boy/phone-use/releases). Extract it and put `phone-use` on your PATH. On Debian 12+ or Ubuntu 22.04+, you can install the matching `.deb` with `sudo apt install ./phone-use_VERSION_ARCH.deb` (substitute the filename). Archives target macOS 11+ (Apple Silicon or Intel) and Linux glibc 2.35+ (x86_64 or aarch64). Releases include SHA-256 checksums. Native packages from v0.6.0 onward bundle the Viewer console.

1. **Connect with a data cable.** For iPhone/iPad, unlock it and run `phone-use setup`. Follow the pairing and Developer Mode prompts, and the WDA signing steps on iOS 17–26. On Linux, USB uses system `usbmuxd`. For cable-free setup see [Wi-Fi control](#wi-fi-control-without-a-usb-cable).
2. **For Android or HarmonyOS NEXT**, enable USB debugging and approve the prompt on your phone. On Android, install platform-tools and run `adb start-server`. Run `phone-use service install`, then `phone-use devices` and `phone-use select <device-id>`.
3. **Open the console or connect MCP.** Run `phone-use viewer`, then `phone-use viewer token` in another terminal for the login link. For a local AI client, run `phone-use mcp-config` and use the stdio command or paths it prints. Try the Settings prompt above. Check `phone-use status` or `phone-use doctor` if the phone is missing.

<details>
<summary>Local stdio, Viewer HTTP and source builds</summary>

- **Local stdio.** Register the command printed by `phone-use mcp-config`, in the form `/absolute/path/phone-use --socket /actual/ctl.sock mcp --local`. The output is for Claude Code. Codex, Cursor and other stdio clients use the same executable and arguments. Setup can register Claude Code and Codex when present. See [MCP client examples](website/en/guide/mcp-clients.md).
- **Viewer HTTP.** At `http://127.0.0.1:8200`, `/` redirects to `/console/`. The Viewer host's Streamable HTTP `/mcp` uses a Viewer Bearer token from `phone-use viewer token`. The embedded gateway under `/console/` has its own mounted routes, including `/console/mcp` and `/console/api/*`, with the Viewer login and gateway session rules. `viewer --lan` enables LAN HTTPS. A stdio client on another machine can bridge to Viewer using `PHONE_USE_VIEWER_TOKEN` and `phone-use mcp --url https://HOST:8200 --ca cert.pem` for a self-signed certificate. See [Viewer console](docs/viewer-console.md).
- **Local service and configuration.** Use `phone-use daemon` for a foreground session or the launchd/systemd user service for persistent access. Settings live in `~/.config/phone-use/env`. Run `phone-use service restart` after editing. See [configuration](website/en/guide/configuration.md) and [named instances](website/en/guide/instances.md).
- **Build from source.** From the repository root, run `cargo install --path apps/cli --locked` with a C compiler and the [pinned Rust toolchain](rust-toolchain.toml) (workspace minimum Rust 1.89). For the console, build its assets with `npm ci && npm run build` in `console`, then run `phone-use viewer --console-dir console/dist` from the root. See [native build dependencies](website/en/deploy/source.md) and [WASM build requirements](docs/viewer-console.md).

</details>

### 2. Attach the daemon to a standalone gateway

Use a running standalone gateway or the GHCR release image (setup below). With the daemon running and a phone selected, set `CONTROL_ACCESS_TOKEN` to the gateway's controller token and run this beside the phone:

```bash
phone-use node --gateway https://phones.example.com
```

Keep the node running. It follows the daemon's selected device and relays tool requests and results, including screenshots for the preview. Open the gateway console or connect its HTTP MCP endpoint. See [node setup](docs/v2-browser-stack.md#connect-this-machines-phones-to-a-gateway).

### 3. Connect straight from Chrome or Edge with WebUSB

Open the standalone gateway console on the computer beside the phone. Sign in, choose the platform, plug in a data cable and approve USB access in the browser and on the device. Keep the tab open and follow the [platform setup requirements](#supported-devices--requirements).

<details>
<summary>Run a standalone gateway, secure WebUSB and connect HTTP MCP</summary>

- **Release image.** The tag workflow publishes a standalone gateway image for Linux amd64. Set `CONTROL_ACCESS_TOKEN`, `PUBLIC_BASE_URL` and `ALLOWED_ORIGINS` in `gateway.env` and substitute the tag from the release notes.

  ```bash
  docker run --rm -p 127.0.0.1:8787:8787 --env-file gateway.env \
    -v phone-use-gateway:/app/.runtime ghcr.io/trash-boy/phone-use:RELEASE_TAG
  ```

  In your HTTPS proxy, strip the `/iphone/` prefix for the page and assets. Forward the API, MCP and WebSocket routes at the origin root. Open the console at `/iphone/`. See [browser deployment](console/README.md#linux-部署).

- **Build for localhost.** From `console`, copy `.env.example` to `.env` and set a long random `CONTROL_ACCESS_TOKEN`. For this loopback HTTP setup, add `GATEWAY_COOKIE_SECURE=0` to `.env`. Run `docker compose up --build -d` and open `http://127.0.0.1:8787`.
- **WebUSB and remote access.** Chrome/Edge needs HTTPS or localhost. For remote access, use one HTTPS origin for the console, API and WebSockets, and set `PUBLIC_BASE_URL` and `ALLOWED_ORIGINS` to match. The phone stays attached to the browser computer. See [gateway authentication and deployment](deploy/README.md#gateway-authentication).
- **Gateway MCP.** Configure your client for Streamable HTTP. Send `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` to the standalone gateway's root `/mcp` for pool access. To share one phone, copy the console's `/api/sessions/{id}/mcp` URL and its session Bearer token. This access ends with the session.
- **Optional gateway AI.** Manual control and external MCP work without a configured gateway model. For tasks started in the standalone console, configure the [Rust host bridge](deploy/README.md#host-planning-bridge) for Claude Code or Codex or an OpenAI-compatible endpoint. Local agent tasks in Viewer use installed and authenticated agents on the host. See [model configuration](console/README.md#环境变量).

</details>

## What can you ask your AI to do?

- **Test an app flow.** “In the test build, find a product, add it to the cart and capture the checkout screen. Stop before payment.”
- **Repeat a smoke test.** “Launch the test build, wait for the home screen, open Settings and check that the build number is visible. Report the failed step with a screenshot.” Reuse the same checks across builds. Use `phone_batch` for up to 20 validated steps that stop on failure.
- **Handle a step yourself.** “Check this flow and ask me to take over if login requires a code. Inspect the screen again after I hand it back.”

## Supported Devices & Requirements

| Device | Browser route | Local route |
| --- | --- | --- |
| iPhone / iPad, iOS 27+ | Native HID/accessibility; no WDA signing or Apple ID for native control | RemotePairing over Wi-Fi or system `usbmuxd` for USB on Linux |
| iPhone / iPad, iOS 17–26 | Trust/pair, Developer Mode, Apple ID, and signed WDA | Developer Mode and signed WDA over RemotePairing or USB (Linux USB needs `usbmuxd`) |
| Android 8+ | Shell v2, USB debugging, browser RSA authorization | Platform-tools, running local ADB server, USB or wireless debugging authorization |
| HarmonyOS NEXT / OpenHarmony | USB debugging and HDC authorization | Built-in USB or TCP HDC with device authorization, no host `hdc` or DevEco Studio required |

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

**Local Android unlock.** Select an ADB-authorized device, then run `phone-use android-unlock` or start a local task with `phone-use task run --android-unlock -- <command>`. Phone Use wakes the device and asks Android to dismiss the keyguard. On macOS you can optionally enroll a pattern per device in the local keychain with `phone-use android-pattern set`. The default wait for manual authentication is 30 seconds. See [Auto-unlock and safeguards](website/en/guide/auto-unlock.md).

**Platform capabilities.** Signing, saved-passcode unlock, app installation/removal, logs, crash reports, and Web Inspector are iOS-only. HarmonyOS preview uses screenshots. Android browser text uses scrcpy clipboard paste. Local non-ASCII input requires the ADBKeyBoard input method to be active.

Secure fields, protected screens, and inaccessible UI can limit observation. Use screenshot geometry from the latest observation; rotation can invalidate coordinates.

</details>

## Wi-Fi control without a USB cable

Run `phone-use daemon` in a separate terminal or keep the local service running. Put the phone and host on the same trusted subnet. Use the addresses and ports shown on your phone in place of the examples. Keep debugging ports off public networks. The browser's direct WebUSB route still needs a cable.

### Android

Install Android platform-tools and start the local ADB server with `adb start-server`. On Android 11+, turn on **Developer options → Wireless debugging**. Run `phone-use wifi pair --qr` and choose **Pair device with QR code** on the phone. Scan the terminal code within 120 seconds to pair, connect and save the target. Use `--timeout 180` for a longer window.

The daemon follows `_adb-tls-connect._tcp` announcements when the connection port changes. It matches the saved serial and verifies the device before saving the new endpoint. If the serial is unknown or conflicting, check `phone-use doctor` and reconnect with the current connection port.

For manual pairing, choose **Pair device with pairing code**. Use the pairing port and six-digit code while the dialog is open. Then use the **connection port** on the main Wireless debugging screen. The two ports usually differ.

```bash
phone-use wifi pair 192.168.1.20:37123 123456
phone-use wifi connect 192.168.1.20:40217
```

Alternatively, enable USB debugging, connect once and accept the RSA prompt. Run `phone-use devices`, select the authorized phone with `phone-use select android:SERIAL`, then run `phone-use wifi enable --port 5555`. This restarts ADB in TCP mode and connects automatically. Unplug after it succeeds. You may need to enable TCP again after a reboot.

### iPhone and iPad

**iOS 17–27 RemotePairing** works without USB or `usbmuxd` on devices advertising wireless pairing. Unlock the device, enable Developer Mode and keep it awake on the same LAN. Run the following commands on the daemon host.

```bash
phone-use wifi pair --platform ios
phone-use wifi list --platform ios
phone-use devices
```

Approve the trust prompt and enter the six-digit PIN shown on the phone when prompted. If several devices advertise, append the service name or `host:port` to the pairing command. The daemon saves the pairing and rediscovers `_remotepairing._tcp` automatically. Check for `transport=wifi` and `via=RemotePairing` under the device UDID. To remove the pairing, run `phone-use wifi disconnect UDID --platform ios`.

The user-space CDTunnel/RSD connection supports developer disk image (DDI) mounting. iOS 27 uses native HID, accessibility and screen capture without an Apple ID or WDA. iOS 17–26 requires a trusted, signed WebDriverAgent (WDA) on the device. The daemon can attach to it or launch it wirelessly. Pairing alone does not sign WDA.

**USB bootstrap** remains available. Unlock and trust the computer over USB, run `phone-use setup`, select the phone with `phone-use select UDID`, then run `phone-use wifi enable` before unplugging. Legacy `via=usbmuxd` requires Network entries from the host service. Neither iOS route needs `wifi connect`.

### HarmonyOS NEXT

Enable USB debugging and authorize this host for HDC. Select the USB phone with `phone-use select harmony:SERIAL` using its ID from `phone-use devices`. Run `phone-use wifi enable --platform harmony --port 8710`, approve any phone prompt and unplug after connection succeeds. If HDC is already listening on TCP, connect directly with `phone-use wifi connect 192.168.1.30:8710 --platform harmony`. Use the actual HDC port. Both routes use built-in HDC.

### Always-on Linux or home NAS node

Use Linux Docker Compose 2.24.4+ with the [wireless override](deploy/compose.wifi.yaml). In the repository root, copy `.env.example` to `.env` for a new installation, restrict it to the owner (`chmod 600 .env`) and enable the three settings `COMPOSE_FILE=compose.yaml:deploy/compose.wifi.yaml`, `NODE_GATEWAY=https://phones.example.com` and `CONTROL_ACCESS_TOKEN`. Supply your actual HTTPS gateway and [access token](deploy/README.md#gateway-authentication). Keep `DATA_DIR` on private persistent storage. For Android, keep the host ADB server running on loopback and preserve its pairing keys across restarts.

```bash
docker compose config --quiet
docker compose up -d --build iphone
docker compose exec iphone phone-use wifi pair --platform ios  # or wifi pair --qr
docker compose exec iphone phone-use devices
docker compose exec iphone phone-use select '<device-id>'
docker compose up -d node
docker compose logs --tail 30 node
```

Replace `<device-id>` with the listed ID before running `select`. The override removes the USB mount and permissions, sets `PHONE_USE_WIFI_ONLY=1`, and shares the daemon socket with the node. Both services restart automatically. Host networking allows LAN multicast (UDP 5353) and direct TCP connections to the phone's changing ports. Allow these on the trusted LAN only. The node connects outbound to the gateway and follows the selected device.

For native services run `PHONE_USE_WIFI_ONLY=1 phone-use daemon` and `phone-use node --gateway https://phones.example.com` under the same account. With `phone-use` in `~/.cargo/bin`, copy [phone-use.service](deploy/phone-use.service) and [phone-use-node.service](deploy/phone-use-node.service) to `~/.config/systemd/user/`. Put `PHONE_USE_WIFI_ONLY=1` in `~/.config/phone-use/env` and the two gateway settings in `~/.config/phone-use/node.env` (mode `0600`). Run `systemctl --user daemon-reload` and `systemctl --user enable --now phone-use.service phone-use-node.service`. Enable lingering with `loginctl enable-linger "$USER"` for startup without login.

### Verify and troubleshoot

Local MCP `phone_list_devices` and `phone_status` show `transport`, the available wireless `endpoint` and `via` (RemotePairing, usbmuxd, ADB or HDC). `phone-use wifi list` includes saved devices on all three platforms. To stop retries, run `phone-use wifi disconnect 192.168.1.20:40217` or `phone-use wifi disconnect 192.168.1.30:8710 --platform harmony` with the current address. Turn off debugging when finished.

Run `phone-use doctor` on the daemon host (in Compose, `docker compose exec iphone phone-use doctor`). Compare saved iOS records with current advertisements and check Android serial matches. If multicast is missing, check AP/guest isolation and router multicast filtering. If a phone disappears after sleep, wake it and check WLAN power saving and the wireless debugging switch.

## MCP Tools & CLI

The `phone_*` tool names work across all three platforms. Available tools depend on the backend and connection route.

MCP tools use canonical `phone_*` names. Previously published `iphone_*` names remain permanent input aliases, including in `phone_batch` steps. By default `tools/list` advertises only canonical names. `PHONE_USE_LEGACY_TOOL_NAMES=1` lists historical aliases where available. `phone_request_human_takeover` has no old alias. Batch schemas always use canonical step names.

For Claude Code, update permissions such as `mcp__phone__iphone_tap` → `mcp__phone__phone_tap`, or keep both during migration. Replace the middle `phone` with your registered server name (for example `iphone` for an existing registration). The legacy listing switch lets existing permission examples and allowlists keep working. phone-use does not rewrite your saved permission allowlists.

- **Inspect & wait:** readiness, screenshots and zoomed crops, UI elements, text waits, and scroll collection.
- **Tap & gesture:** coordinates or selectors, automatic scroll search, long press, swipe, and drag.
- **Type & keys:** focused-field insertion/replacement, optional submission, and supported device buttons.
- **Apps & URLs:** list, launch, terminate, and open links. **Multi-device & batch:** discover/select devices and run up to 20 validated steps.
- **iOS dev tools & human takeover:** local logs, crash reports, IPA install/removal, and Web Inspector; local-task approval or gateway human handoff.

<details>
<summary>Full MCP tool catalog (26 tools)</summary>

This catalog follows the names in `interfaces/mcp/src/schema.rs`, the task tool and the takeover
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
| `android-unlock [--wait <seconds>]` | Wake a local Android device, request system unlock and verify it |
| `wda-bridge [--port 8100]` | Explicitly expose WDA on loopback |
| `notify-test [event]` | Test configured notifications |
| `update` / `update check [--json]` | Check/install an update supported by the installation |
| `update apply\|unpin\|recover` / `update policy <policy>` | Manage verified updates, pins and policy |
| `completions <bash\|zsh\|fish>` | Print shell completions |

</details>

## Architecture & Reliability

![Four request paths for Phone Use, followed by the shared source code. The table below lists each path.](docs/images/phone-use-topology.svg)

| Entry point | Request path | Where device protocols run |
| --- | --- | --- |
| Local CLI or stdio MCP | `phone-use` → Unix socket → daemon | Daemon beside the phone |
| Local Viewer console | Browser → embedded gateway at `/console/` → in-process relay → Unix socket → daemon | Same local daemon |
| Standalone gateway + node | Console or HTTP MCP → gateway → WebSocket → `phone-use node` → Unix socket → daemon | Daemon on the node's host |
| Standalone gateway + WebUSB | Console or HTTP MCP → gateway → WebSocket → browser device stack → WebUSB → phone | Browser connected to the phone |

The gateways coordinate sessions, authentication, APIs, the MCP catalog and optional model tasks. WebSocket relays carry high-level device requests and results. The daemon or browser beside the device runs iOS native HID/accessibility or WDA, Android ADB, or HarmonyOS NEXT HDC.

The two consoles reuse the `phone-use-console` UI. The hosts reuse the `phone-use-mcp` tool contract and `phone-use-protocol` request/response types, while Viewer and gateway reuse `phone-use-auth` for authentication. Device adapters use shared policies from `phone-use-execution`. See the [process and workspace map](docs/architecture.md) and [Viewer mount and relay details](docs/viewer-console.md).

**Two task runners.** The gateway model loop plans and issues session requests with a configured backend. Viewer’s local Agent panel and `phone-use task run` use host agent processes with daemon-managed task leases and control.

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
| Build and deploy | [Source build](website/en/deploy/source.md) · [Browser development](console/README.md) · [Deployment](deploy/README.md) |
| Problems and security | [Troubleshooting](docs/troubleshooting.md) · [Security](SECURITY.md) |
| Changes and licenses | [Changelog](CHANGELOG.md) · [Third-party notices](THIRD_PARTY.md) · [Licensing details](docs/licensing.md) |

Design/migration records include historical baselines; the current source and tool schemas define behavior.
Some internals documents are in Chinese.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development and verification guidance.
Report reproducible device/platform details in [issues](https://github.com/trash-boy/phone-use/issues).

## License and acknowledgements

Phone Use is independently maintained and distributed under the [MIT license](LICENSE).
It builds on [idevice](https://github.com/jkcoxson/idevice),
[Impactor](https://github.com/claration/impactor),
[WebDriverAgent](https://github.com/appium/WebDriverAgent),
[Tango ADB](https://github.com/yume-chan/ya-webadb) and
[scrcpy](https://github.com/Genymobile/scrcpy).
See [THIRD_PARTY.md](THIRD_PARTY.md) for project provenance, component licenses and notices.
