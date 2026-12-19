# Auto-unlock

## Android patterns (development build, local macOS only)

Use this only for USB devices you manage. Use the primary Android user, authorize ADB, and update both the CLI and the local daemon. Pattern unlock is off by default. Only `android-unlock` and local tasks started with `--android-unlock` can trigger it. Ordinary screen reads, background refreshes and remote nodes cannot.

1. Check the selected device with `phone-use devices`. Switch with `phone-use select android:<serial>` if needed.
2. Run `phone-use android-pattern set` in a local interactive terminal. Number the dots from 1 to 9 in row order, starting at the top left. Enter your existing pattern twice with echo off. Android's midpoint rule inserts unvisited dots crossed exactly halfway between two nodes. Keep the pattern out of commands, chats and scripts.
3. Run `phone-use android-unlock` or `phone-use task run --android-unlock -- <command>`. Phone Use checks the unlocked state twice before continuing. The default wait for manual authentication is 30 seconds.
4. Run `phone-use android-pattern status` to check enrollment or `phone-use android-pattern clear` to remove the selected device's pattern and suspension record.

::: warning Only enroll on a trusted Mac
The macOS login keychain stores the pattern by device serial number. Anyone able to run the local client as you may be able to unlock the device. macOS may ask for keychain access. The executor reads lock-screen controls and sends a gesture over local ADB. The pattern stays out of task arguments, models and the gateway.
:::

The system must expose a recognizable pattern grid and accept continuous touch events. If the prompt cannot be verified, authenticate manually. The executor suspends automatic unlock before sending a stroke and lifts the suspension only after verified success. Wrong patterns, interruptions and uncertain delivery never trigger an automatic retry. Unlock manually and check the pattern before re-enrolling with `android-pattern set`. Android PINs, text passwords and HarmonyOS locks require manual verification.

## iPhone / iPad


Off by default. When enabled, MCP actions unlock the phone with your saved passcode if it is locked, and so do the read-only screenshot, element-list and `phone_wait_for` tools. Native control (iOS 27 and later) follows the same rules as WDA; a device on WDA isn't unlocked while WDA is unavailable.

::: danger Understand the risk first
The passcode is stored **in plain text** in the data directory. Anyone who can log in to the host, read backups of the data directory, or call this MCP server can unlock your phone. Only enable it on a host you fully control, preferably with a phone dedicated to automation.
:::

## Enable

The first-run guide of `phone-use` offers it as an optional step; later, run `phone-use setup --reconfigure` and pick Auto-unlock passcode. Or use the command directly:

```bash
phone-use passcode set
```

The passcode is saved for the device the daemon is controlling; for another one add `--device <UDID or name>`. Numeric passcodes of 4 or more digits only. To disable:

```bash
phone-use passcode clear           # the controlled device; --device for another
phone-use passcode clear --all     # all devices
```

## Several devices

Passcodes are **kept per device** (`secrets/passcodes/<UDID>` in the data directory), so one device's passcode is never typed into another; a device without one needs a person to unlock it. The `devices` command (or the `phone_list_devices` tool) shows which devices have one.

Older versions kept a single passcode (`secrets/passcode`) without knowing which device it belonged to. After upgrading, it is assigned to the device if exactly one is connected over USB; while several are connected it isn't used — run `passcode set` again with the right device connected.

## Safeguards

![Auto-unlock safety guardrail flow: check this device's disabled record and BFU first, load per-UDID passcode, write the device's record before digit 2, verify every digit, and disable this device on failure or crash](/diagrams/auto-unlock-en-light.svg){.light-only}
![Auto-unlock safety guardrail flow: check this device's disabled record and BFU first, load per-UDID passcode, write the device's record before digit 2, verify every digit, and disable this device on failure or crash](/diagrams/auto-unlock-en-dark.svg){.dark-only}

- After every digit it checks how many digits the passcode field shows and stops at once if they don't match (an incomplete entry is not a wrong attempt); only a first digit that didn't register is retried, up to 3 rounds.
- If the phone is still locked after the full passcode, auto-unlock is **disabled immediately** and you are notified. It never tries a second time, so it can't pile up wrong attempts and trigger data erasure.
- From the second digit on, a stop record for this device is written first (`secrets/unlock-disabled/<UDID>` in the data directory) and removed only once the phone is confirmed unlocked or the entry is confirmed incomplete. So an error during entry, the process being killed or the host losing power also leaves auto-unlock disabled.
- The stop records are **per device**: a failure on one device disables auto-unlock on that one only; the others keep unlocking.
- The first unlock after a reboot (BFU) always needs a person.
- A phone charging on its side goes into **StandBy**, which doesn't bring up the passcode keypad, so auto-unlock fails. Turn it off under *Settings → StandBy* when you use auto-unlock.

## Re-enable after it was disabled

Unlock the phone by hand first. If the passcode was wrong (for example, you changed it), save the new one and reset:

```bash
phone-use passcode set
phone-use unlock-reset
```

If it stopped because of an error during entry or a killed process, the passcode may be fine; once you've checked, `unlock-reset` alone is enough. `unlock-reset` doesn't check the passcode, and `passcode set` and `passcode clear` don't lift the stop. Don't delete files in the data directory to get going again: that removes this safeguard.

`unlock-reset` re-enables the device the daemon controls; for another one add `--device <UDID>` (it must be connected; a UDID only, not a name, since names change: see `phone-use devices`). It is refused while the daemon is busy with the device (it may be entering the passcode): run it again in a moment. AI tasks can't run it. A daemon of 0.3.2 or earlier refuses the new `unlock-reset`: upgrade the daemon first.

When you upgrade from 0.3.2 or earlier and the old version had disabled auto-unlock, it didn't record which device failed, so after the upgrade **every device stays disabled**: check each one's passcode and run `unlock-reset` for each (`doctor` says so). Once every device with a saved passcode is re-enabled, the old version's flag is removed, and devices connected later aren't affected.

::: tip Don't need auto-unlock?
Set *Settings → Display & Brightness → Auto-Lock* to *Never* on the phone, and it won't lock by itself.
:::
