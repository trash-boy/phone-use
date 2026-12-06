# Getting Started

The local route supports iPhone/iPad, Android and HarmonyOS NEXT. For iPhone/iPad, install the program, plug in the phone, run `phone-use` and follow the guide (about 15 minutes). For Android and HarmonyOS, start the daemon directly as below. The steps are the same on Linux and a Mac; Mac details are in [macOS](../deploy/macos).

## You need

- A host: a Mac with Apple silicon or Intel, or Linux (x86_64, aarch64)
- A data cable and an iPhone/iPad, Android or HarmonyOS NEXT phone. For iPhone/iPad: **iOS 27 or later is recommended**: native control, nothing installed on the phone, no Apple ID. iOS 17–26 work too, through WebDriverAgent
- On iOS 26 and earlier, a free Apple ID (a dedicated one is recommended) to sign WebDriverAgent
- For iPhone/iPad preparation and signing, internet access to Apple and GitHub from the host (the guide asks for a proxy if you need one)

::: warning One phone, one owner
Don't run two copies of phone-use against the same phone. Avoid competing usbmuxd tools for iPhone/iPad; HarmonyOS HDC has one exclusive controller. Android shares the local ADB server and coexists with adb tools.
:::

## 1. Install {#install}

Build this repository as your regular user with Rust 1.89+ and a C compiler (see [Build from Source](../deploy/source); Mac details: [macOS](../deploy/macos)):

```bash
cargo install --path apps/phone-use --locked
```

This repository currently publishes no releases. A publisher can generate signed installers, Homebrew formulae and Debian packages from `packaging/`; use those only for releases that provide `phone-use`.

For iPhone/iPad on Linux, install the system usbmuxd (`sudo apt install usbmuxd`, or your distribution's package manager). Optionally install ffmpeg for H.264 control-page video; macOS supports H.264 without it. See [the control page's picture](./cli#viewer-picture).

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

## 2. Start and connect {#first-run}

### Android / HarmonyOS NEXT

The device setup wizard currently handles iPhone/iPad only. Prepare and connect Android or HarmonyOS as above, then run:

```bash
phone-use service install   # installs and starts it; or run phone-use daemon in another terminal
phone-use devices
phone-use select android:<serial>   # harmony:<serial> for HarmonyOS; replace with the actual ID
phone-use mcp-config        # use the output to register MCP with your AI client
```

Use `phone-use status` and `phone-use doctor` to check authorization. MCP tool names remain `iphone_*`. You can use `phone-use setup --reconfigure` to configure language, proxy, notifications or MCP registration individually; skip the iPhone/iPad device setup and auto-unlock sections.

### iPhone / iPad: setup wizard

![First-time setup paths: install the binary, pair and enable Developer Mode, branch automatically to iOS 27+ native control or iOS 17–26 WebDriverAgent, then register MCP with your AI client](/diagrams/setup-flow-en-light.svg){.light-only}
![First-time setup paths: install the binary, pair and enable Developer Mode, branch automatically to iOS 27+ native control or iOS 17–26 WebDriverAgent, then register MCP with your AI client](/diagrams/setup-flow-en-dark.svg){.dark-only}

Plug in the phone with a cable, unlock it, then run in a terminal:

```bash
phone-use
```

The first time, it walks you through setup step by step. Steps that are already done are skipped; if you stop halfway, running `phone-use` again picks up where you left. It needs an interactive terminal.

A phone on iOS 27 or later is controlled natively, so the guide skips the Apple ID and WDA steps: the rows marked *iOS 26 and earlier* below don't apply.

| Step | What you do |
|---|---|
| Language | Pick 中文 or English |
| Proxy | Enter a proxy URL if you need one, e.g. `http://127.0.0.1:7890` |
| Background service | If no service is set up yet, press Enter to set it up and start it |
| Waiting for the phone | Unlock it |
| Pairing | On the phone, tap *Trust* when asked "Trust This Computer?", enter the passcode |
| Developer Mode | On the phone: *Settings → Privacy & Security → Developer Mode → On*, restart, then tap *Turn On* after unlocking |
| Apple ID (iOS 26 and earlier) | In the terminal, enter the Apple ID, password and two-factor code |
| Sign and install WDA (iOS 26 and earlier) | Keep the phone unlocked |
| Waiting for the phone to get ready (iOS 27 and later) | Keep it unlocked; usually a few seconds to half a minute |
| Waiting for WDA (iOS 26 and earlier) | On the phone: *Settings → General → VPN & Device Management* → trust your Apple ID (needs internet); if asked to *enter the iPhone passcode for "XCTest"*, enter it |
| Auto-unlock (optional) | Enter the passcode if you want it; see [Auto-unlock](./auto-unlock) |
| Notifications (optional) | Pick Bark or Telegram and enter the key or token; a test message is sent. See [Notifications](./notifications) |
| MCP registration | If Claude Code or Codex is found, press Enter to register with it |

You're finished when it says *All set*. Settings are saved in `~/.config/phone-use/env`; see [Configuration](./configuration#settings-file).

::: tip Your password stays in the terminal
The Apple ID password and code are only typed here and never written to disk; only the resulting session is stored.
:::

From then on, `phone-use` just shows the status, and starts the daemon first if it isn't running. To change a setting, run `phone-use setup --reconfigure` and pick the part to set up again; see [CLI](./cli#setup).

## 3. Try it

Open a new Claude Code or Codex session and say:

> Open Settings on the iPhone and tell me which iOS version it runs.

The agent will use `iphone_launch_app`, `iphone_tap_element`, `iphone_screenshot` and friends. Other clients: [Connect an AI Client](./mcp-clients).

You can also watch and control the phone in a browser, or hand tasks to a local Claude Code or Codex there:

```bash
phone-use viewer          # the control page, on http://127.0.0.1:8200
phone-use viewer token    # in another terminal: open the link it prints to log in
```

The page needs a login, on this machine too; a browser stays logged in for 30 days. The local network, read-only tokens and use from other machines: [Viewer and Remote Use](./remote).

## Checking on it

```bash
phone-use status   # state, control method, recent log
phone-use doctor   # layer-by-layer checks with a fix for each failure
```

Something wrong? See the [FAQ](../troubleshoot/faq).

## Uninstall

For a source install, run `phone-use service uninstall`, then `cargo uninstall phone-use`. Published packages can be removed as follows:

| Installed with | Uninstall |
|---|---|
| Signed installer | Run `sh phone-use-install.sh --uninstall` using the publisher's release script and your original prefix |
| Homebrew | `brew services stop phone-use`, then `brew uninstall phone-use` |
| .deb | `systemctl --user disable --now phone-use`, then `sudo apt remove phone-use` |

The data directory `~/.local/share/phone-use` (Apple ID session, signing, local HDC key, auto-unlock passcodes) stays; delete it if you no longer need it, and if WDA was used, remove WebDriverAgent on the phone.
