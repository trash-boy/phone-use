# Data and Backups

## What's in the data directory

| Path | Contents | If lost |
|---|---|---|
| `account/` | Apple ID session, signing key and certificate (WDA only) | Log in again; a new certificate is created |
| `wda/` | Signed WebDriverAgent (WDA only) | Re-signed automatically |
| `ddi/` | Developer Disk Image cache | Downloaded again |
| `secrets/passcodes/` | Per-device passcodes (only with auto-unlock) | Run `passcode set` again |
| `viewer-tokens.json` | The viewer's login tokens (keep them like passwords, out of backups that sync elsewhere) | The viewer makes a new `owner` on its next start; browsers and MCP clients that logged in need the new one |
| `viewer-tls/` | The self-signed certificate and key for the viewer's HTTPS on the local network (secret too) | Made again with a new fingerprint: browsers warn once more, and `--ca` needs the new certificate |
| `tasks/` | The last 50 AI tasks | The page no longer shows earlier tasks; nothing else |
| `hid-open/` | Which phones have the screen media stream open (empty files) | Nothing to back up |
| `run-state.json` | Daemon live-run marker, watchdog exit record, and abnormal-restart alert cooldown state | Nothing to back up |
| `state.json` | Signed WDA details (Team ID, bundle id, profile expiry), selected device, each device's screen size, last signing result | The daemon starts as if WDA isn't signed: run `sign` or `setup` again, and `select` again if you had selected a device |
| `logs/` | Logs, auto-unlock's stop marker `UNLOCK-DISABLED` | The logs don't matter. Losing the marker removes a safeguard: after a wrong passcode, the same one could be entered again |

Location: `~/.local/share/phone-use` (mode 0700), on Linux and macOS alike, whether installed with the one command, Homebrew, the .deb or from source. Pairing records aren't in it; the system usbmuxd keeps them, in `/var/lib/lockdown` on Linux and `/var/db/lockdown` on macOS (shared with Finder). Settings are in `~/.config/phone-use/env`, which holds notification secrets: don't share it either.

::: danger These are secrets
The data directory can log in to your Apple ID developer account, connect to the phone without confirmation, and — with auto-unlock — contains the passcode in plain text. Never commit or share it, and keep backups encrypted.
:::

## Back up

```bash
phone-use service stop
tar czf phone-use-data.tar.gz -C ~/.local/share phone-use
cp ~/.config/phone-use/env phone-use-env      # settings
sudo tar czf lockdown.tar.gz /var/lib/lockdown          # pairing records, Linux only
phone-use service start
```

If the daemon runs in the foreground, stop it with Ctrl-C in its terminal first. On macOS, pairing records belong to the system and don't need a backup; on a new Mac, tap *Trust* on the phone once more.

## Move to a new host

Install on the new host first (see [Getting Started](../guide/getting-started#install)), but don't run `phone-use` yet. Restore the data directory and the settings file (and `/var/lib/lockdown` on Linux) to the same locations, then run `phone-use`. No new login is needed, and no new pairing if you restored the pairing records.

## Moving from the Docker deployment

To move from the native Docker deployment to a host installation, copy the daemon's data from `./data` next to the Compose file (or the directory set by `DATA_DIR`). The files belong to root. After installing on the host and before running `phone-use` for the first time:

```bash
docker compose down                                  # in the directory of your old compose.yaml
mkdir -p ~/.local/share
sudo cp -a ./data ~/.local/share/phone-use
sudo chown -R "$(id -un)": ~/.local/share/phone-use
```

If `~/.local/share/phone-use` already exists (for example because you already ran `phone-use`), run `phone-use service stop`, rename it to keep it, then copy.

- Move the settings from `.env` to `~/.config/phone-use/env` (same `KEY=value` format) with mode 0600; see [Configuration](../guide/configuration#settings-file). Or just run `phone-use` and let the guide ask again.
- The container's pairing records are in `./data/lockdown/`, which the system usbmuxd doesn't read. On the first run the phone asks "Trust This Computer?" once more, and the guide walks you through it.
- Omit `PHONE_USE_MANAGE_USBMUXD` and `PHONE_USE_USBMUXD_BIN` from the host settings. On Linux, install the system usbmuxd (`sudo apt install usbmuxd`; the .deb pulls it in). If you ran `sudo systemctl mask usbmuxd` for Docker, run `sudo systemctl unmask usbmuxd` first.
