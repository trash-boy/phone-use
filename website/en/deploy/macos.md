# macOS

phone-use also runs directly on a Mac, using the usbmuxd that ships with macOS. No Xcode and no paid developer account. It works much like on Linux; the differences are listed under [Known differences](#known-differences).

::: info Verified
Verified on a MacBook Pro (Apple M3 Pro) / macOS 26.6.2 with an iPhone 15 Pro Max / iOS 27.0.1: the setup wizard, every MCP tool at that time, continuous use with Finder open, one tunnel kept busy for 30 minutes, and recovery after unplugging and phone reboots. This predates 0.1.3: the multi-device tools (`iphone_list_devices`, `iphone_select_device`) haven't been verified on macOS. Intel Mac packages come with 0.2.14 and later; they are cross-compiled on Apple Silicon and were only tested under Rosetta, not yet on a real Intel Mac. Steps and results: [macOS verification](https://github.com/Derrors/iphone-control/blob/main/docs/dev/macos-verification.md) (in Chinese).
:::

## You need

- A Mac on macOS 11 or later, Apple Silicon or Intel (Intel packages from 0.2.14; earlier versions build from source with Xcode Command Line Tools and Rust 1.89+). The script installer requires Python 3 and OpenSSL 3 on PATH. Full Xcode is **not** needed
- An iPhone or iPad, connected with a cable that carries **data**. iOS 27 or later is recommended (native control); iOS 17 and later work
- On iOS 26 and earlier, a free Apple ID (a dedicated one is recommended)

## Install

This repository currently publishes no releases; build the local `phone-use` command from source.

### Build from source

You need the Xcode Command Line Tools and Rust 1.89+; about 2½ minutes on an M3 Pro:

```bash
xcode-select --install                                         # says so if already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh  # then open a new terminal
git clone https://github.com/trash-boy/phone-use && cd phone-use
cargo install --path apps/phone-use --locked              # installs ~/.cargo/bin/phone-use
phone-use --version
```

The setup guide below sets up the background service.

## Run

**Run everything as your regular user, never with sudo.** macOS's own usbmuxd is always running and the daemon uses it. As root, the daemon would switch to Linux system paths (`/var/lib`, `/run`) for its data and control socket, and the install script refuses to run as root.

Connect the phone with a cable, then:

```bash
phone-use
```

The first run walks you through setup step by step: language, proxy, background service, pairing, Developer Mode (and on iOS 26 and earlier, Apple ID and signing and installing WDA), auto-unlock and notifications (optional), and registering with Claude Code and Codex. What to do on the phone is in [Getting Started](../guide/getting-started#first-run). If the phone already trusts this Mac (from Finder), the pairing step just says it is paired. Once set up, running `phone-use` again only shows the status.

### Doing it by hand

Each thing the guide does can be done on its own:

```bash
phone-use daemon        # the daemon in the foreground, in one terminal (without the service)
phone-use setup         # in a second terminal: the guide again, done steps skipped
phone-use mcp-config    # prints the MCP registration command; run it
```

`mcp-config` prints something like `claude mcp add iphone -s user -- /Users/you/.local/bin/phone-use --socket /Users/you/.local/share/phone-use/ctl.sock mcp`. With Homebrew the program path is `/opt/homebrew/opt/phone-use/bin/phone-use`, which stays the same across upgrades. Other clients: [Connect an AI Client](../guide/mcp-clients).

### Configuration

Settings are in `~/.config/phone-use/env`; the guide and `phone-use setup --reconfigure` write it. After editing it by hand, run `phone-use service restart`. The variables are listed in [Configuration](../guide/configuration#settings-file).

### Keep it running

The background service set up by the one command, Homebrew or the guide starts the daemon when you log in; nothing else to do:

```bash
phone-use service status     # whether the service and the daemon run
phone-use service restart    # restart, e.g. after changing settings
```

The daemon pauses while the Mac sleeps. For long unattended runs, run `caffeinate -i` in a terminal and leave it open to keep the Mac awake.

## Keep the USB connection stable

- **Set the phone's charging limit to 100%** under *Settings → Battery → Charging*. With the 80% limit on, the phone keeps starting and stopping charging near 80%, and each switch renegotiates USB-C power, which drops USB for 3–5 seconds about once a minute. The daemon reconnects by itself, but actions in progress fail.
- For long runs, keep the Mac on power.
- Finder can stay open on the phone's page; it doesn't take the connection away.

## Everyday commands

```bash
phone-use status    # state, signing time left, recent log
phone-use doctor    # layer-by-layer checks
```

To read macOS system logs, use the full path `/usr/bin/log`: zsh has a built-in `log` command, so a bare `log stream` fails with `too many arguments`.

If usbmuxd itself misbehaves (`doctor` can't reach it), restart it:

```bash
sudo launchctl kickstart -k system/com.apple.usbmuxd
```

## Upgrade

Read the upgrade notes in the [changelog](https://github.com/Derrors/iphone-control/blob/main/CHANGELOG.md) first.

For a managed script installation, let AI tasks finish, then run `phone-use update`. A Viewer running as a background service is stopped for the upgrade and started again afterwards, and idle MCP clients can stay open (they hold the device only during a tool call); a `viewer`, `wda-bridge` or `task run` you started by hand in a terminal has to be closed first. On Homebrew the same command upgrades the executable on disk through the tap. A running `brew services` service is restarted afterwards. Reconnect your MCP client once (in Claude Code, run `/mcp`) to get the new version's tools.

For a source build, run the following commands.

```bash
cd phone-use && git pull
cargo install --path apps/phone-use --locked
phone-use service restart
```

## Uninstall

For a signed script installation, run `sh phone-use-install.sh --uninstall` with your original prefix. Homebrew: `brew services stop phone-use && brew uninstall phone-use`. From source: `phone-use service uninstall && cargo uninstall phone-use`.

All of them keep your data and settings. To remove them too:

```bash
rm -rf ~/.local/share/phone-use ~/.config/phone-use   # deletes the Apple ID session and signed WDA
```

If WDA was used, delete the WebDriverAgent app on the phone; its profile under *VPN & Device Management* goes with it.

## Known differences

| | Linux | macOS |
|---|---|---|
| Install | One command, Homebrew, .deb or build from source | One command, Homebrew or build from source (packages for Apple Silicon and Intel) |
| Keep running | systemd user service | launchd user service |
| usbmuxd | System package, started by udev on plug-in | Built into macOS, always running |
| Data directory | `~/.local/share/phone-use` | Same (not the usual `~/Library/Application Support`) |
| Control socket | `$XDG_RUNTIME_DIR/phone-use/ctl.sock` | `~/.local/share/phone-use/ctl.sock` |
| Pairing records | `/var/lib/lockdown` | `/var/db/lockdown` (shared with Finder) |
| Control page H.264 video | Requires `ffmpeg` (GPU encoding preferred) | Calls VideoToolbox directly, **no ffmpeg needed** (ffmpeg only needed for HEVC-to-H.264 transcoding) |
| Local HTTP anti-self-control | Identifies caller process via `/proc` | Identifies caller process via `libproc` |

Not yet verified on a Mac: whether Xcode's *Devices and Simulators* window competes for the connection, pairing a phone with the Mac for the first time, iPads, several devices, and a real Intel Mac (the Intel package was only tested under Rosetta). [Reports](https://github.com/Derrors/iphone-control/issues) are welcome.
