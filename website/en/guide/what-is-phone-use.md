# What is Phone Use?

Phone Use lets AI agents operate real iPhone, Android and HarmonyOS phones, all three behind one gateway and one protocol with the same MCP tools. There are two routes to a phone:

| Route | Where it runs | Phones | Best for |
| --- | --- | --- | --- |
| **Browser route** | A Chrome or Edge tab next to the phone, connected to the gateway | iPhone / iPad, Android, HarmonyOS NEXT | Remote AI and interactive use |
| **Local route** (`phone-use`) | A daemon on the Linux or Mac machine the phones are plugged into | iPhone / iPad, Android, HarmonyOS NEXT | One machine, unattended, local AI clients over stdio |

The rest of this page describes the local route. The browser route is documented in [browser-control/README.md](https://github.com/trash-boy/phone-use/blob/main/browser-control/README.md).

Phone Use is independently maintained in the [Phone Use repository](https://github.com/trash-boy/phone-use). It grew out of [Derrors/iphone-control](https://github.com/Derrors/iphone-control) (MIT).

## The local route: phone-use

phone-use lets an AI agent such as Claude use a real iPhone/iPad, Android or HarmonyOS NEXT phone that is plugged into a Linux machine or a Mac: look at the screen, tap buttons, type, open apps — like a person holding the phone.

It works as a set of [MCP](https://modelcontextprotocol.io) (Model Context Protocol) tools, so any MCP client — Claude Code, Claude Desktop, Cursor and others — can use it directly.

The core is device control: a long-running daemon owns the phone and keeps serving with the browser's control page closed. The control page and remote access are optional; see [Viewer and Remote Use](./remote).

## What you can do with it

- Let an agent get things done on the phone: look things up, fill in forms, change settings, play games.
- Test your own app or website on a real device; a Linux box will do, no Mac needed.
- Turn a spare iPhone into a device you can script remotely.
- Watch and act on the phone from a control page in the browser, or hand tasks to a local Claude Code or Codex and pause, take over or confirm each step; from the local network and other machines too, see [Viewer and Remote Use](./remote).

## How it works

![Architecture: AI clients use phone-use mcp over stdio, and the optional control page serves browsers and remote agents over HTTPS; both talk to the daemon over a Unix socket. The daemon is the core: it drives the iPhone or iPad over USB, natively on iOS 27 and later and through WebDriverAgent on iOS 17–26, and keeps running with the control page closed](/architecture-light.svg){.light-only}
![Architecture: AI clients use phone-use mcp over stdio, and the optional control page serves browsers and remote agents over HTTPS; both talk to the daemon over a Unix socket. The daemon is the core: it drives the iPhone or iPad over USB, natively on iOS 27 and later and through WebDriverAgent on iOS 17–26, and keeps running with the control page closed](/architecture-dark.svg){.dark-only}

- A **daemon** runs all the time: iPhone/iPad use the system `usbmuxd`, pairing, a Developer Disk Image and a tunnel, with control picked by iOS version; Android uses the local ADB server; HarmonyOS NEXT uses native USB HDC.
- The **MCP server** is started by the AI client on demand as a thin client that forwards tool calls to the daemon.

### Comparing the two iPhone/iPad control routes

| | iOS 27 and later: Native control (default, recommended) | iOS 17–26: WebDriverAgent |
|---|---|---|
| Installed on phone | **Nothing** — uses system accessibility, HID and CoreDevice directly | Signed [WebDriverAgent](https://github.com/appium/WebDriverAgent) installed on the phone |
| Apple ID & signing | **None** | Free Apple ID; auto re-signed before the 7-day profile expires |
| After a phone reboot | Unlock once by hand (BFU) | BFU unlock + one passcode prompt for UI Automation |
| Time to ready | A few seconds to ~30 s | 10–60 s on cold start; seconds when re-attaching background WDA |
| Control page video | Phone's hardware HEVC (~60 fps, zero host encoding) | WDA MJPEG → host H.264 (no ffmpeg needed on macOS) |
| Switching routes | Set `ICTL_IOS_BACKEND=wda` to fall back to WDA (with HID fallback while WDA restarts) | Always uses WDA, actively maintained |

## Compatibility

| | |
|---|---|
| Host | Linux, x86_64 or arm64: one-command install, Homebrew or a .deb (Debian 12+, Ubuntu 22.04+), with the system usbmuxd for iPhone/iPad; or build from source with Rust 1.89+<br>macOS 11+, Apple Silicon or Intel (Intel packages from 0.2.14): one-command install or Homebrew, or build from source, see [macOS](../deploy/macos)<br>No Windows |
| Phone | iPhone or iPad, iOS 17+ (iOS 27+ native control recommended; iOS 17–26 through WDA); Android; HarmonyOS NEXT |
| Verified on | iPhone 15 Pro Max, iOS 27.2.1, native control (Linux)<br>iPhone 15 Pro Max, iOS 27.0.1, WDA (Linux, macOS)<br>iPhone 12 mini, iOS 26.4.1 (Linux)<br>iPad mini 5, iOS 26.6.1 / 26.7.3 (Linux) |
| Account | None on iOS 27 and later (native control); on iOS 26 and earlier a free Apple ID, a dedicated one recommended |

Other models and iOS versions should work but are untested — [reports](https://github.com/trash-boy/phone-use/issues) are welcome.

::: tip Output language
The CLI, `doctor` output and MCP tool results are in Simplified Chinese by default; set `PHONE_USE_LANG=en` for English, see [Configuration](./configuration).
:::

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

`phone-use devices` and the MCP tool `phone_list_devices` list all three platforms. iPhone/iPad IDs remain their UDIDs; Android uses `android:<serial>` and HarmonyOS NEXT uses `harmony:<serial>`. Select with `phone-use select android:<serial>` or `phone-use select harmony:<serial>` (or `phone_select_device`). Pin one in `~/.config/phone-use/env`, for example `IPHONE_UDID=android:<serial>` or `IPHONE_UDID=harmony:<serial>`, then restart the service. The variable keeps its name for all platforms; pinning disables switching.

Signing/WDA, automatic unlock, Web Inspector, app logs, crash reports, and app install/uninstall are **iPhone/iPad only**. Android and HarmonyOS use the same `phone_*` MCP tool names for the shared screen, input and app operations.

For startup steps see [Getting Started](./getting-started); the device setup wizard currently handles iPhone/iPad only.

## Limitations

**Things you do on the phone**

- It does not bypass any iOS security: trusting the computer and enabling Developer Mode each need you on the phone once; with WDA, so do trusting the developer certificate and enabling UI automation.
- After the phone reboots, the first unlock (BFU) always needs a person; iOS requires this. With WDA, the passcode is also entered once more to allow UI automation.

**Usage**

- A host can have devices from all three platforms connected, but each daemon controls one at a time; see [Several devices](./multi-device). Don't run two copies of phone-use, or other usbmuxd-based tools, against the same device.
- Games, maps and video have no element tree; agents work from screenshots and coordinates there.
- Native control (iOS 27 and later): rows off the screen aren't listed, so a long list has to be scrolled to them first; text is always pasted, and the daemon taps *Allow Paste* itself and puts the pasteboard back afterwards.
- On iOS 26 and earlier everything goes through WebDriverAgent, with no HID fallback, and actions fail while it restarts.
- With WDA: free Apple ID profiles last 7 days. Re-signing is automatic, but an expired Apple ID session needs `login`.
- With WDA, Apple ID logins use a public third-party anisette server by default; set `ICTL_ANISETTE_URL` to use your own, see [Configuration](./configuration).

**macOS**

- Intel Mac packages come with 0.2.14 and later; they are cross-compiled on Apple Silicon and were only tested under Rosetta, not yet on a real Intel Mac.
- The prebuilt binary isn't notarized; a copy downloaded with a browser needs its quarantine flag removed first.
- Set the phone's charging limit to 100%: with the 80% limit, USB drops about once a minute.

Other differences from Linux: [macOS known differences](../deploy/macos#known-differences).

Next: [Getting Started](./getting-started).
