<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.svg" alt="Phone Use: let AI agents operate real phones" width="100%">
  </a>

  <p align="center">
    Let an AI agent operate a real iPhone, Android or HarmonyOS phone. Plug the phone into any computer with Chrome and control it from the browser, or run the local <code>phone-use</code> on Linux or a Mac. One gateway, one protocol, MCP tools for Claude, Codex and any other AI.
  </p>

  <p align="center">
    <img src="https://img.shields.io/badge/devices-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="Devices: iPhone, Android, HarmonyOS">
    <img src="https://img.shields.io/badge/browser-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="Browser: Chrome / Edge (WebUSB)">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>

  <p align="center">
    <a href="#browser-route"><strong>🌐 Browser route</strong></a>
    &nbsp;·&nbsp;
    <a href="#local-route-phone-use"><strong>💻 Local route</strong></a>
    &nbsp;·&nbsp;
    <a href="docs/v2-browser-stack.md">📐 Architecture</a>
    &nbsp;·&nbsp;
    <a href="https://github.com/trash-boy/phone-use/issues">🐛 Issues</a>
    &nbsp;·&nbsp;
    <a href="README.zh-CN.md">🌐 简体中文</a>
  </p>

  <br>
  <img src="docs/images/demo-stopwatch.webp" alt="Claude Code on the left calls iphone_launch_app and iphone_tap_element; on the right, the iPhone shows the Clock stopwatch running" width="900">
  <p><sub>Asking Claude Code to “open Clock, switch to the stopwatch and start it”. Left: Claude Code’s tool calls (first part only). Right: the phone afterwards.</sub></p>
</div>

## Overview

AI agents can drive browsers and desktops, but real phones are harder: every platform has its own debugging protocol, drivers and signing, and the tools come as separate pieces that each need their own setup and babysitting.

Phone Use puts iPhone, Android and HarmonyOS behind **one gateway and one protocol** (`ictl_protocol::Request`/`Response`), with the same MCP tools for all three. It grew out of [Derrors/iphone-control](https://github.com/Derrors/iphone-control) (MIT) and is built on [idevice](https://github.com/jkcoxson/idevice), [Impactor](https://github.com/claration/impactor), [WebDriverAgent](https://github.com/appium/WebDriverAgent), [Tango ADB](https://github.com/yume-chan/ya-webadb) and [scrcpy](https://github.com/Genymobile/scrcpy).

There are two routes to a phone:

| Route | Where the device code runs | Phones | Good for |
| --- | --- | --- | --- |
| **Browser route** | In a Chrome tab, compiled from Rust to WebAssembly; the phone is on the tab's USB (WebUSB) | iPhone / iPad, Android, HarmonyOS NEXT | A phone on any computer, nothing installed on it; remote AI agents through the gateway's MCP |
| **Local route** (`phone-use`) | A daemon on the Linux or Mac machine the phones are plugged into | iPhone / iPad, Android, HarmonyOS NEXT | One machine, unattended, local AI clients over stdio |

## Browser route

```
 phone ─USB─ Chrome tab (Rust → WebAssembly)
               │  iPhone: usbmux → lockdown → WebDriverAgent (iOS 17–26) or native HID / accessibility (iOS 27+)
               │  Android: ADB + scrcpy        HarmonyOS: HDC
               │  one authenticated WebSocket per session: high-level requests and compressed results only
               ▼
 gateway (ictl-gateway): sessions, MCP (/mcp, /api/sessions/{id}/mcp), AI tasks, OCR, model calls, WDA signing
```

- **Nothing to install next to the phone**: open the page in Chrome or Edge, pick the phone and allow USB. The device stacks run in the page, so only commands and compressed results cross the network.
- **Every platform alike**: screenshots, element lists, tap, swipe, long-press, text input (Chinese too), buttons, apps and URLs, the same tools and coordinates on iPhone, Android and HarmonyOS.
- **Live screen in the page**: an iPhone's WebDriverAgent MJPEG or iOS 27 video, Android's scrcpy H.264, drawn locally without a trip through the gateway; tap and swipe on it. HarmonyOS shows screenshots for now.
- **AI from anywhere**: Streamable-HTTP MCP on `/mcp` (every session, switch with `iphone_select_device`) and `/api/sessions/{id}/mcp` (one session), plus AI tasks in the page with Claude, Codex or any other model. Every AI backend is treated alike.
- **A person stays in charge**: the gateway admits one controller at a time, the page can take over any task, and an agent can ask for help with `phone_request_human_takeover` (SMS codes, Face ID, payments).

### Supported phones

| | iPhone / iPad | Android | HarmonyOS NEXT (pure HarmonyOS) |
| --- | --- | --- | --- |
| Versions | iOS 17+ (iOS 27+ recommended) | Android 8+ | HarmonyOS 5+ / OpenHarmony; for HarmonyOS 2/3/4 pick **Android** |
| On the phone | Trust the computer, Developer Mode; on iOS 17–26 a free Apple ID signs WebDriverAgent (the gateway's signing service) | USB debugging on, allow the browser's RSA key | Developer options → USB debugging on, allow the debugging prompt |
| Protocol in the page | usbmux, lockdown; WebDriverAgent (iOS 17–26) or native HID / accessibility (iOS 27+) | ADB (Tango) + scrcpy 3.3.3 server, pushed temporarily, nothing installed | HDC, a pure-Rust implementation (RSA-3072 handshake, channels) |
| Screen and elements | MJPEG frame or screenshot; WDA / accessibility element tree | scrcpy H.264 frame or `screencap`; `uiautomator` | `snapshot_display` JPEG; `uitest dumpLayout` |
| Input | WDA gestures or HID | `input` and scrcpy control (text by paste) | `uitest uiInput` (gestures, Chinese text, keys) |
| Buttons | Home, volume, lock | Home, back, volume, lock | Home, back, volume, power |
| Live screen | ✅ | ✅ | screenshots for now |
| Release state | tested on the acceptance instance | tested on the acceptance instance (live screen included) | experimental |

For HarmonyOS NEXT nothing is installed on the computer: no DevEco Studio and no `hdc`. Quit any local `hdc` or DevEco Studio first so the page can claim the phone's USB interface. Screens protected by the system (payments, passwords) can't be captured; the gateway then tells the agent to call `phone_request_human_takeover`.

Requirements: Chrome or Edge (Safari and Firefox have no WebUSB) and a data cable. Developed and tested on macOS; on Windows an Android phone should work with its vendor's USB debugging driver, and iPhones need a WinUSB driver in place of Apple's, which hasn't been verified yet. Running and deploying the gateway: [browser-control/README.md](browser-control/README.md); design and wire protocol: [docs/v2-browser-stack.md](docs/v2-browser-stack.md).

## Local route: phone-use

Settings live under `~/.config/phone-use` and data under `~/.local/share/phone-use`. Existing `iphone-control` installs are not migrated automatically: follow the [manual upgrade notes](CHANGELOG.md#unreleased) to disable old services and move settings/data first.

The local route has three layers, and device control is the core:

| Layer | What it does | Needs the control page? |
| --- | --- | --- |
| **Device control** (core) | A long-running daemon owns the phone and serves the MCP tools; recovers from unplugging and reboots; pausing, taking over and confirming AI tasks | No |
| **Access** | AI clients on this machine connect over stdio; other machines over HTTP MCP (`/mcp`) or `mcp --url` | Locally no; remotely the viewer service must run |
| **Control page** (optional) | Watch the live screen in a browser, act on it, hand out AI tasks | It is the control page |

iPhone/iPad control has two routes, picked by iOS version:

- **iOS 27 and later: native control (default).** The screen is read through the system's accessibility service, taps, swipes and buttons go through HID, and apps launch through CoreDevice. Nothing is installed on the phone: no Apple ID, no signing, ready in seconds.
- **iOS 17–26: WebDriverAgent.** Signed with a free Apple ID, installed on the phone and re-signed before the 7-day profile expires. This route stays maintained.

> [!TIP]
> **Use a device on iOS 27 or later if you can**, or update the phone to iOS 27: no Apple ID sign-in, no signing, no "Enable UI Automation" passcode after a reboot, and none of the expiring profiles, revoked certificates or stuck WebDriverAgent that come with it.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/public/architecture-dark.svg">
    <img src="website/public/architecture-light.svg" alt="Architecture: AI clients use phone-use mcp over stdio, and the optional control page serves browsers and remote agents over HTTPS; both talk to the daemon over a Unix socket. The daemon is the core: it drives the iPhone or iPad over USB, natively on iOS 27 and later and through WebDriverAgent on iOS 17–26, and keeps running with the control page closed" width="900">
  </picture>
</p>

### Features

<p align="center">
  <img src="docs/images/features.svg" alt="Device control (core): native on iOS 27+, 18 MCP tools, fewer round trips, runs unattended, a person in charge, doctor and alerts. Access: on this machine, remotely. Control page (optional)" width="900">
</p>

**Device control (core)**

- **See and touch the screen**: screenshots with region zoom, tap, swipe, long-press, text input (including Chinese), hardware buttons
- **Work with UI elements**: read the element tree, tap by text (on a part not covered by floating bars or the keyboard), launch and close apps, open URLs, wait for text to appear
- **Fewer round trips**: any action can return the resulting screen once it has settled, say whether it changed, and flag pages still loading and blocking alerts; `iphone_batch` runs up to 20 steps in one call
- **Runs unattended**: recovers from replugging, phone reboots and lost connections, and keeps serving with the control page closed; a stuck WebDriverAgent is restarted and re-signed before it expires
- **A person stays in charge**: AI tasks can be paused, taken over or stopped at any time; paying, deleting or sending waits for your OK, and an agent can't approve its own task
- **Several devices**: connect iPhones/iPads, Android and HarmonyOS NEXT phones and switch which one is controlled
- **Optional auto-unlock (iPhone/iPad only)**: every passcode digit is verified, and a wrong passcode disables auto-unlock after one attempt
- **Alerts**: Telegram or Bark notifications when the phone goes offline, a passcode is needed after a reboot, re-signing fails, or the daemon restarts unexpectedly
- **Diagnostics**: `doctor` checks every layer from USB up and tells you how to fix each failure

**Access**

- **On this machine**: Claude Code, Codex or any MCP client over stdio; `task run` runs any agent platform in a task whose every step you can follow
- **Remotely**: the viewer service serves HTTP MCP (`/mcp`) on its port, over HTTPS with a login token (read-only ones too) when opened to the network; `mcp --url` and `task --url` use a phone on another machine

**Control page (optional)**

- **iPhone/iPad live screen**: on iOS 27 and later the phone's own video (about 60 fps), otherwise H.264; a low-bandwidth mode
- **Act on it**: the mouse taps and drags like a finger; system alerts missing from the video are drawn on it and can be tapped
- **Hand out tasks**: give a task to a local Claude Code or Codex, watch it work and take over at any time

### Platform requirements

Use a data cable and a Linux machine or Mac (macOS 11+, Apple Silicon or Intel).

- **iPhone / iPad:** iOS 17+; iOS 27+ is recommended for native control without an Apple ID or signing. Trust the computer and enable Developer Mode. iOS 17–26 needs a free Apple ID to sign WebDriverAgent. On Linux, install the system `usbmuxd`.
- **Android:** install Android platform-tools (`adb`), run `adb start-server`, enable USB debugging and accept the RSA prompt on the phone. The daemon uses the local ADB server, so it coexists with other adb tools.
- **HarmonyOS NEXT:** nothing to install on the computer: native USB HDC, no `hdc` or DevEco Studio. Enable USB debugging and tap 「允许 USB 调试」 the first time. The local route has its own key, separate from the browser route, stored under `~/.local/share/phone-use/hdc`. On Linux, the Debian package installs `70-phone-use-hdc.rules`; the signed installer stages it and prints the privileged install command. From a source checkout, install it once, reload the rules and replug the phone:

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

**One controller per phone:** while the local daemon holds a HarmonyOS phone's HDC interface, the browser route, `hdc` and DevEco on that computer cannot use it. Stop the daemon (`phone-use service stop`, or Ctrl-C for a foreground daemon) before handing the phone to them; close those connections before starting the daemon again. Android shares the ADB server instead.

### Selecting a device

`phone-use devices` and the MCP tool `iphone_list_devices` list all three platforms. iPhone/iPad IDs remain their UDIDs; Android uses `android:<serial>` and HarmonyOS NEXT uses `harmony:<serial>`. Select with `phone-use select android:<serial>` or `phone-use select harmony:<serial>` (or `iphone_select_device`). Pin one in `~/.config/phone-use/env`, for example `IPHONE_UDID=android:<serial>` or `IPHONE_UDID=harmony:<serial>`, then restart the service. The variable keeps its name for all platforms; pinning disables switching.

Signing/WDA, automatic unlock, Web Inspector, app logs, crash reports, and app install/uninstall are **iPhone/iPad only**. Android and HarmonyOS use the same `iphone_*` MCP tool names for the shared screen, input and app operations.

### Quick Start


**Build the local command from this repository** (Rust 1.89+ and a C compiler; for iPhone/iPad on Linux also install the system usbmuxd):

```bash
cargo install --path apps/phone-use --locked
```

This repository currently publishes no releases. See [build from source](website/en/deploy/source.md).

**iPhone/iPad: first-run guide**

Connect the phone with the cable and run:

```bash
phone-use
```

The first time, it walks you through setup in the terminal, one step at a time: language, proxy, the background service, pairing, Developer Mode (and on iOS 26 and earlier, Apple ID and signing and installing WebDriverAgent), the optional auto-unlock and notifications, and registering with Claude Code and Codex. Do what it asks on the phone. Steps already done are skipped; afterwards, `phone-use` just shows the status.

Then open a new Claude Code or Codex session and ask, for example, *“Open Clock, switch to the stopwatch and start it.”* That is device control, complete; the control page is optional. To watch the phone in a browser, run `phone-use viewer` for the control page in the browser (http://127.0.0.1:8200; log in with the link `phone-use viewer token` prints), where you can act on the live screen and hand tasks to a local Claude Code or Codex; it works from the local network and other machines too, see [Viewer and Remote Use](website/en/guide/remote.md).

More: [step-by-step guide](website/en/guide/getting-started.md) · [build from source](website/en/deploy/source.md) · [macOS guide](website/en/deploy/macos.md) · [other MCP clients](website/en/guide/mcp-clients.md).

**Android / HarmonyOS NEXT: start the daemon directly**

The device setup wizard currently handles iPhone/iPad only. For Android and HarmonyOS, prepare and connect the phone as above, then run:

```bash
phone-use service install   # installs and starts the service; or run phone-use daemon in another terminal
phone-use devices
phone-use select android:<serial>   # harmony:<serial> for HarmonyOS; replace with the actual ID
phone-use mcp-config        # prints the MCP registration command; use it to register your AI client
```

Check the device with `phone-use status` and `phone-use doctor`.

### MCP Tools

| Tool | Description |
| --- | --- |
| `iphone_status` | Connection, lock state, foreground app, screen size |
| `iphone_screenshot` | Screenshot scaled to points; pass `x/y/width/height` to zoom into a region |
| `iphone_list_elements` | Elements with text and their center coordinates; filter by text or type |
| `iphone_tap` / `iphone_tap_element` | Tap by coordinates or by element text |
| `iphone_swipe` / `iphone_long_press` | Swipe (returns once the list stops), long-press |
| `iphone_type_text` | Type into the focused field; reads it back and fixes dropped characters |
| `iphone_press_button` | `home`, `volume_up`, `volume_down`, `lock` |
| `iphone_list_apps` / `iphone_launch_app` / `iphone_terminate_app` | Manage apps: iPhone/iPad by name or bundle ID; Android/HarmonyOS by package name |
| `iphone_open_url` | Open a URL or URL scheme |
| `iphone_wait_for` | Wait until some text appears (or, with `state: "disappeared"`, goes) instead of polling with screenshots |
| `iphone_scroll_collect` | Scroll through a list and collect its rows in one call, or stop where some text shows up |
| `iphone_batch` | Run up to 20 steps in one call, stopping at the first error |
| `iphone_list_devices` | Every iPhone/iPad, Android and HarmonyOS NEXT phone on USB; marks the one being controlled |
| `iphone_select_device` | Switch to another device, or back to automatic choice |

`PHONE_USE_DEV_TOOLS=1` adds six iPhone/iPad-only opt-in [developer tools](docs/tools.md#developer-tools-opt-in): logs, crash reports, installing and removing apps, and two for Web Inspector (list web pages, run JavaScript in them). They are off by default; read the [security notes](SECURITY.md#developer-tools) before turning them on.

Action tools accept `then: "elements" | "screenshot"` to return the screen after the action. Screenshot pixels are tap coordinates, so the agent can tap what it sees. Games, maps and video players draw their own UI and have no element tree — use screenshots and coordinates there. Full parameters: [docs/tools.md](docs/tools.md).

Tool texts, results, CLI output and logs are in Simplified Chinese by default; set `PHONE_USE_LANG=en` for English ([configuration](website/en/guide/configuration.md)).

### Everyday Commands

| Command | What it does |
| --- | --- |
| *(none)* | The first time, the setup guide; after that, the status (and starts the service if it isn't running) |
| `setup [--reconfigure]` | Run the setup guide again; `--reconfigure` redoes one part (language, proxy, service, Apple ID, phone, auto-unlock, notifications, MCP registration) |
| `service install\|uninstall\|start\|stop\|restart\|status` | The background service (launchd on macOS, systemd user unit on Linux) |
| `daemon` | The long-running daemon; the service runs it, or start it by hand |
| `mcp [--url <viewer>]` | The MCP server; your AI client starts it. With `--url` it bridges to another machine's viewer |
| `status` | Daemon state, time left on the signing profile, recent log |
| `doctor` | Layer-by-layer health check with a fix for each failure |
| `login` | Sign in to the Apple ID again when the session expires (WebDriverAgent devices only) |
| `sign` | Sign and install WebDriverAgent now (likewise) |
| `resign [--force]` | Re-sign WebDriverAgent if it expires soon (or now) (likewise) |
| `passcode set\|clear` | Turn auto-unlock on or off for an iPhone/iPad (passcodes are kept per device) |
| `unlock-reset` | Turn auto-unlock back on after it was disabled (iPhone/iPad only) |
| `devices` / `select <UDID\|name\|auto>` | List connected devices / switch which one is controlled |
| `notify-test [event]` | Send test notifications |
| `mcp-config` | Print the command that registers the MCP server |
| `wda-bridge [--port]` | Expose WebDriverAgent on 127.0.0.1 for other tools; stop it when done (WebDriverAgent devices only) |
| `viewer [--port] [--lan]` | Control page on 127.0.0.1:8200, behind a login (`viewer token` shows the token and a link; read-only tokens too): live screen you can tap, swipe and type on, device panel, and AI tasks run by a local Claude Code or Codex. `--lan` opens it to the local network (HTTPS), and MCP over HTTP is on the same port (`/mcp`) |
| `task run [--url <viewer>] -- <command>` | AI tasks for other agent platforms; with `--url` the phone is on another machine. `task list`, `pause`, `approve`… follow and control tasks |
| `viewer token [add <name> [--read-only]\|list\|show <name>\|remove <name>]` | The viewer's login tokens: show the owner's, or add named and read-only ones |
| `service viewer install\|uninstall\|start\|stop\|restart` | Run the viewer as a background service of its own |
| `update [check\|apply\|policy\|unpin\|recover]` | Check for and install an update (no subcommand), or each step on its own; `unpin` releases a version pin set by the installer (without turning on automatic updates), `recover` finishes or rolls back a replacement that was interrupted |
| `completions <shell>` | Bash, Zsh or Fish completion script |

All commands and options: [CLI reference](website/en/guide/cli.md).

Run `phone-use update` to check for a stable release. When an upgrade is available, it uses the signed update for a managed service, Homebrew for a tap installation, or apt for a Debian package. It reports when you're up to date. Source installations follow the [source upgrade instructions](website/en/deploy/source.md#upgrade).

To check versions, open **About & updates** in Viewer or run `phone-use update check --json`. Managed services can opt in to signed patches while idle with `phone-use update policy auto-patch`. Use `phone-use update policy notify` to return to checks only. Read the [upgrade notes](CHANGELOG.md) before upgrading.

For a source install, uninstall with `phone-use service uninstall` followed by `cargo uninstall phone-use`; your data stays. Settings live in `~/.config/phone-use/env`: the guide writes it, and after editing it by hand run `phone-use service restart` — see [configuration](website/en/guide/configuration.md). All state lives in `~/.local/share/phone-use`: the Apple ID session and signing key, the local HDC key, and the passcode if auto-unlock is on. **Back it up; never commit or share it.**

## Documentation

| | |
| --- | --- |
| Guide | [What is Phone Use](website/en/guide/what-is-phone-use.md) · [Limitations](website/en/guide/what-is-phone-use.md#limitations) · [Getting started](website/en/guide/getting-started.md) · [AI clients](website/en/guide/mcp-clients.md) · [Tools](website/en/guide/tools.md) |
| Usage | [Configuration](website/en/guide/configuration.md) · [CLI](website/en/guide/cli.md) · [Several devices](website/en/guide/multi-device.md) · [Notifications](website/en/guide/notifications.md) · [Auto-unlock](website/en/guide/auto-unlock.md) · [Viewer and remote use](website/en/guide/remote.md) |
| Deployment | [Install](website/en/guide/getting-started.md#install) · [Build from source](website/en/deploy/source.md) · [macOS](website/en/deploy/macos.md) · [Data and backups](website/en/deploy/backup.md) |
| Problems | [FAQ](website/en/troubleshoot/faq.md) · [Troubleshooting](docs/troubleshooting.md) · [Issues](https://github.com/trash-boy/phone-use/issues) |
| Security | [Security and privacy](website/en/guide/security.md) · [SECURITY.md](SECURITY.md): what is stored, who can reach it, reporting vulnerabilities |
| Development | [Contributing](CONTRIBUTING.md) · [Architecture](docs/architecture.md) · [Decisions](docs/decisions.md) · [Changelog](CHANGELOG.md) |
| Licensing | [THIRD_PARTY.md](THIRD_PARTY.md): vendored components, versions and licenses |

The architecture and design documents are in Chinese for now.

> [!WARNING]
> Phone Use can fully control your phone. An agent may tap payment, delete or send buttons — keep tool-call confirmation on in your MCP client. Not affiliated with Apple; use it only with devices and accounts you own. Read [SECURITY.md](SECURITY.md) before enabling auto-unlock.

## Contributing

Issues and pull requests are welcome — see the [contributing guide](CONTRIBUTING.md).

## License

[MIT](LICENSE). Phone Use is based on [Derrors/iphone-control](https://github.com/Derrors/iphone-control) (MIT); third-party components: [THIRD_PARTY.md](THIRD_PARTY.md).
