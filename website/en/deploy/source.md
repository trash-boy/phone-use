# Build from Source

Build the local `phone-use` command from this repository. This repository currently publishes no releases. On a Mac, see [macOS](./macos).

## Requirements

- Rust 1.89+ ([rustup](https://rustup.rs)) and a C compiler
- On Linux, the system usbmuxd (udev starts it when the phone is plugged in). The daemon doesn't start usbmuxd itself

## Build and install

```bash
sudo apt install build-essential git usbmuxd     # or your distribution's package manager
git clone https://github.com/trash-boy/phone-use && cd phone-use
cargo install --path apps/phone-use --locked   # installs ~/.cargo/bin/phone-use
```

## Run

Run it as your regular user, not with sudo. Connect the phone with a cable, then:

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
