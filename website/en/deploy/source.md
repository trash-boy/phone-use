# Build from Source

Build the local `phone-use` command from this repository. This repository currently publishes no releases. On a Mac, see [macOS](./macos).

## Requirements

- Rust 1.89+ ([rustup](https://rustup.rs)) and a C compiler
- For iPhone/iPad on Linux, the system usbmuxd (udev starts it when the phone is plugged in). The daemon doesn't start usbmuxd itself

## Build and install

```bash
sudo apt install build-essential git usbmuxd     # or your distribution's package manager
git clone https://github.com/trash-boy/phone-use && cd phone-use
cargo install --path apps/phone-use --locked   # installs ~/.cargo/bin/phone-use
```

## Platform preparation

Android needs Android platform-tools (`adb`): run `adb start-server`, enable USB debugging and accept the phone's RSA prompt. HarmonyOS NEXT uses native USB HDC, without hdc or DevEco; enable USB debugging and tap 「允许 USB 调试」. The local and browser keys are separate. For a Linux source install, install the udev rule, reload and replug the phone:

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

Debian packages install this rule; the signed installer stages it and prints the privileged install steps above. macOS needs no rule. HarmonyOS has one exclusive HDC controller: close browser-route, hdc and DevEco connections first. Android shares the ADB server and coexists with adb tools.

## Run

Run it as your regular user, not with sudo. For iPhone/iPad, connect it with a cable, then:

```bash
phone-use
```

The first run is the setup guide, the same as for a packaged install; see [Getting Started](../guide/getting-started#first-run). Its "Background service" step sets up a systemd user service (`~/.config/systemd/user/phone-use.service`, reading `~/.config/phone-use/env`), so the daemon starts when you log in. You can also set it up on its own:

```bash
phone-use service install
sudo loginctl enable-linger "$USER"   # start at boot without logging in
```

For development you can skip the service and run the daemon in the foreground in a terminal, with its log printed there:

```bash
phone-use daemon
```

For Android/HarmonyOS, skip the iPhone/iPad device wizard: run `phone-use service install` or a foreground `phone-use daemon`, then `phone-use devices`, `phone-use select android:<serial>` (`harmony:<serial>` for HarmonyOS), and `phone-use mcp-config` for the MCP registration command. See [Getting Started](../guide/getting-started).

Every command reads `~/.config/phone-use/env` when it starts; a variable already in the environment wins. See [Configuration](../guide/configuration#settings-file).

::: warning
- Run the daemon, the CLI and the MCP server as the same user.
- One copy per phone: don't run two copies of phone-use (for example the service plus one in the foreground), or other usbmuxd-based tools (go-ios, pymobiledevice3, …).
:::

## Upgrade

Read the upgrade notes in the [changelog](https://github.com/Derrors/iphone-control/blob/main/CHANGELOG.md) first.

```bash
git pull && cargo install --path apps/phone-use --locked
phone-use service restart
```

## Uninstall

```bash
phone-use service uninstall    # stop and remove the background service
cargo uninstall phone-use
```

The data directory `~/.local/share/phone-use` and the settings in `~/.config/phone-use` are kept; see [Data and Backups](./backup).
