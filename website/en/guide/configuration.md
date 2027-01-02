# Configuration

Everything is configured with environment variables, and all of them are optional.

## Settings file {#settings-file}

Settings go in `~/.config/phone-use/env`, one `KEY=value` per line, mode 0600 (it holds notification secrets: don't commit or share it). The first-run guide of `phone-use` and `phone-use setup --reconfigure` write it for you; you can also edit it by hand, following the template. The template is `packaging/env.example` in the repository, and a copy is installed:

- One-command install: `~/.config/phone-use/env.example`
- Homebrew: `$(brew --prefix)/opt/phone-use/share/phone-use/env.example`
- .deb: `/usr/share/doc/phone-use/env.example`

The daemon reads the file when it starts, and so does every other command (`login`, `notify-test`, `mcp-config`, and the `mcp` server the AI client starts), so there is no need to load it into your shell first. A variable that is already in the environment wins, so a value you set on the command line overrides the file.

After editing it by hand, restart the daemon:

```bash
phone-use service restart
```

## Common

### Basics and MCP

| Variable | Default | Meaning |
|---|---|---|
| `HTTP_PROXY` / `HTTPS_PROXY` | direct | Proxy for Apple, anisette, Developer Disk Image and notification traffic |
| `PHONE_USE_LANG` | `zh` | Language: `zh` or `en`. Applies to tool descriptions and results, CLI output, logs and notifications. The MCP server and the CLI each send their own setting and the daemon answers in it; logs and notifications follow the daemon's own setting. See the note below the table |
| `PHONE_USE_DEV_TOOLS` | off | `1` adds the iPhone/iPad-only [developer tools](./tools#developer-tools-opt-in) to the MCP server: logs, crash reports, installing and removing apps, and Web Inspector (JavaScript in web pages and WebViews). See [Security](./security) for the risks. See the note below the table |
| `PHONE_USE_LEGACY_TOOL_NAMES` | off | `1` makes local and gateway MCP endpoints list legacy tool names where available instead of canonical `phone_*` names. Both spellings are always accepted as input; see [migration](./mcp-clients#tool-name-migration) |
| `PHONE_USE_INSTANCE` | empty | Like `--instance`: the named instance (one daemon per device, registered by `instance add`) the CLI and the MCP server use; without it the default instance. `daemon` and `viewer` don't take it, only `--instance` on their command line (the default instance's services read the shared settings too) |

### Control page and remote access

| Variable | Default | Meaning |
|---|---|---|
| `PHONE_USE_VIEWER_PORT` | `8200` | The viewer's port, like `viewer --port` (the viewer service reads it too) |
| `PHONE_USE_CONSOLE_DIR` | Auto | Viewer console asset override, like `--console-dir`; releases embed assets. Without an override or embedded assets, searches `console/` beside the executable, then `/usr/share/phone-use/console` |
| `PHONE_USE_VIEWER_LAN` | off | Set to `1` to open the viewer to the local network too, like `viewer --lan`, over HTTPS there. As on this machine, it needs the login token (`phone-use viewer token`) |
| `PHONE_USE_VIEWER_LAN_HOSTS` | empty | With `--lan`, more host names the page answers to, comma-separated, like `--lan-host` |
| `PHONE_USE_VIEWER_TLS` | `auto` | The viewer's HTTPS, like `--tls`: `auto` turns it on when open to the network or given a certificate; `on`, `off`. `http://127.0.0.1` on this machine always works |
| `PHONE_USE_VIEWER_TLS_CERT`, `PHONE_USE_VIEWER_TLS_KEY` | empty | The viewer's own certificate and key (PEM), like `--tls-cert`, `--tls-key`; without them a self-signed one made on this machine |
| `PHONE_USE_VIEWER_MCP` | `on` | MCP over HTTP on the viewer's port (`/mcp`), like `--mcp`; `off` turns it off |
| `PHONE_USE_VIEWER_CODEC` | `auto` | The control page's picture: `auto` uses the phone's own video (HEVC) on iOS 27 and later, else H.264 (on macOS with VideoToolbox directly, on Linux when ffmpeg is installed), GPU encoding first; `device` only the phone's own video, MJPEG where it can't be used; `mjpeg` only MJPEG; or name one of `nvenc`, `vaapi`, `qsv`, `v4l2m2m`, `videotoolbox`, `x264`. `phone-use viewer` says which one it uses when it starts, see [CLI](./cli#viewer-picture) |
| `PHONE_USE_VIEWER_QP` | `20` | H.264 quality, 1 to 51: lower is sharper and larger. `20` looks like the source in normal use; `24` saves about a third of the traffic, small text blurs a little while scrolling fast |
| `PHONE_USE_VIEWER_TOKEN` | empty | Only on another machine: the token `mcp --url` and `task … --url` (`run`, `list`, `pause` and every other subcommand) log in to that machine's viewer with (shown there by `phone-use viewer token`). It isn't passed to the command `task run` starts |
| `PHONE_USE_URL` | empty | Like `--url`: another machine's viewer (`mcp`, `task`). `task run --url` sets it for its command; to another machine only `https://` is taken |
| `PHONE_USE_CA` | empty | Like `--ca`: trust this certificate (the other machine's self-signed `viewer-tls/cert.pem`) |

### Device and maintenance

| Variable | Default | Meaning |
|---|---|---|
| `IPHONE_UDID` | automatic | Pin the device to control: an iOS UDID, `android:<serial>` or `harmony:<serial>` (also used by named instances). Unset: the controlled device is kept until it disconnects, and you can switch with the `select` command or the `phone_select_device` tool. When set, switching is refused |
| `RESIGN_MIN_DAYS` | `2` | Re-sign when fewer days than this remain (WDA devices only) |
| `RESIGN_CHECK_HOURS` | `6` | How often to check; it is also checked within a minute after the phone reconnects or you switch devices (WDA devices only) |
| `OFFLINE_ALERT_MIN` | `10` | Notify after the phone has been offline this many minutes; `0` disables |

The AI client starts the MCP server, and variables set in its registration win over the settings file. The guide and `phone-use mcp-config` put `PHONE_USE_LANG=en`, `PHONE_USE_DEV_TOOLS=1` and `PHONE_USE_LEGACY_TOOL_NAMES=1` into the registration command when they are set, so after changing these settings, register again: run `phone-use setup --reconfigure`, pick MCP registration, and open a new session.

For clients configured with JSON, see [Connect an AI Client](./mcp-clients#claude-desktop-cursor-and-others).

Notification variables: see [Notifications](./notifications).

## Advanced

| Variable | Meaning |
|---|---|
| `PHONE_USE_ANISETTE_URL` | Your own anisette server (the default is a public third-party one; see [Security](./security)) |
| `PHONE_USE_DDI_URL` | Developer Disk Image download URL; the default is a community-maintained mirror. The classic personalized image for iOS 17–18 is downloaded from the sibling `Xcode_iOS_DDI_Personalized` directory |
| `PHONE_USE_DDI_DIR` | A Developer Disk Image directory you extracted from Xcode. The daemon doesn't download anything or delete its files, and the error names any missing file. iOS 17–18 take the classic personalized image (`BuildManifest.plist`, `Image.dmg`, `Image.dmg.trustcache`). When unset, the `ddi/` cache in the data directory is used (`ddi/personalized/` for iOS 17–18), and it is deleted and downloaded again after 3 failed mounts in a row |
| `PHONE_USE_IOS_BACKEND` | How phones on iOS 27 and later are driven. `auto` (the default) and `native`: natively, without WDA: HID for touches, the accessibility service to read the screen, the pasteboard to type. `wda`: still through WDA. iOS 26 and earlier always use WDA |
| `PHONE_USE_WDA_UNSIGNED` | Path of the unsigned WDA. Default: `wda/WDA-unsigned.ipa` in the data directory, downloaded before the first signing. A path you set yourself is not downloaded |
| `PHONE_USE_APPLE_ACCOUNT_DIR` | Browser gateway only: an account directory that is already signed in (such as v1's `<data dir>/account`) signs WDA for every access account, instead of signing in to an Apple ID on the web page |
| `SCREEN_W` / `SCREEN_H` | Screen size in points for the HID fallback, used only while WDA is down and there is no record of this device's size: WDA has never connected, or you switched to a device without one. It applies to every device, so take care with several |
| `PHONE_USE_LOG` | Log filter, e.g. `info,phone_use_ios_wda::http=debug` logs every WDA request with its duration |
| `PHONE_USE_FFMPEG` | Path to ffmpeg (the control page's H.264 picture; on macOS only the fallback for VideoToolbox). By default it is looked up on `PATH`, and on macOS in Homebrew's places too |

## Directories and control socket

You normally leave these alone. If you do change them, put them in the [settings file](#settings-file) and don't leave them empty: the daemon, the CLI and the MCP server need the same values. The MCP registration carries `--socket`, so after changing `PHONE_USE_SOCKET`, register again (`setup --reconfigure`, MCP registration).

| Variable | Default | Meaning |
|---|---|---|
| `PHONE_USE_DATA_DIR` | root: `/var/lib/phone-use`<br>regular user: `$XDG_DATA_HOME/phone-use`, or `~/.local/share/phone-use` if unset | Data directory; same as the CLI's `--data-dir` |
| `PHONE_USE_SOCKET` | root: `/run/phone-use/ctl.sock`<br>regular user: `$XDG_RUNTIME_DIR/phone-use/ctl.sock`, or in the data directory without that variable (macOS) | The daemon's control socket; same as the CLI's `--socket` |
| `XDG_DATA_HOME` / `XDG_RUNTIME_DIR` | set by the system | Not this project's variables; they only change the two defaults above for a regular user |

### Native Docker settings

Set `PHONE_USE_WIFI_ONLY=1` for a LAN-only daemon. It skips USB discovery and usbmuxd, including legacy Network entries. This overrides `PHONE_USE_MANAGE_USBMUXD`. On Linux/NAS use the [wireless Compose configuration](https://github.com/trash-boy/phone-use/blob/main/deploy/compose.wifi.yaml) to remove the USB mount too.

The native Docker image sets `PHONE_USE_MANAGE_USBMUXD=1` so the daemon supervises the container's usbmuxd. `PHONE_USE_USBMUXD_BIN` selects its executable (default `usbmuxd`). Host installations use the system usbmuxd service. The browser gateway's settings are documented in the [gateway README](https://github.com/trash-boy/phone-use/blob/main/console/README.md).

Existing settings with the old `ICTL_` prefix remain readable. The command line takes precedence over the process environment, then the named instance file, then the shared settings file. Within each source the new name wins, even if empty. The legacy gateway executable override is no longer used.

Android: run `adb start-server`. The local ADB server is at `127.0.0.1:5037`; override its port with `ANDROID_ADB_SERVER_PORT`.

## Local platform settings

`phone-use devices` / `phone_list_devices` list all platforms. Set `IPHONE_UDID=android:<serial>` or `IPHONE_UDID=harmony:<serial>` in this settings file and restart the service to pin a device. Android needs Android platform-tools, `adb start-server`, USB debugging and acceptance of the RSA prompt; the local ADB server is shared with other adb tools.

HarmonyOS NEXT needs no `hdc` or DevEco installation. Enable USB debugging and tap 「允许 USB 调试」 on the first connection. The local key lives in `hdc/` under the data directory, separately from the browser key. Linux needs `70-phone-use-hdc.rules` (installed by Debian packages; the signed installer prints a manual install command; for source installs see [Getting Started](./getting-started)). While the daemon holds the HDC interface, the browser route, hdc and DevEco cannot use that phone.

Signing/WDA, auto-unlock, Web Inspector, app logs, crash reports, and app install/uninstall are iPhone/iPad only.

## Gateway capacity and timeouts

The standalone gateway and embedded console read these positive integers at startup.

| Variable | Default | Maximum | Purpose |
|---|---:|---:|---|
| `PHONE_USE_MAX_SESSIONS` | 32 | 1024 | Concurrent gateway sessions |
| `PHONE_USE_QUEUE_DEPTH` | 256 | 4096 | Queued jobs per session |
| `PHONE_USE_REPLY_CACHE` | 256 | 4096 | Cached command replies per session |
| `PHONE_USE_COMMAND_ID_LIMIT` | 1000000 | 10000000 | Command ID history per session; reconnect at capacity |
| `PHONE_USE_DEVICE_TIMEOUT_SECS` | 45 | 600 | Device reply timeout in seconds; does not extend the dispatch deadline |
| `PHONE_USE_TASK_TIMEOUT_SECS` | 1800 | 86400 | Time limit per gateway model task, in seconds |
