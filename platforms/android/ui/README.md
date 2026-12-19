# Optional Android window reader

The native Rust daemon and an optional WebUSB build can read Android's primary-display windows from a short-lived `app_process` on Android 14 and newer. The daemon opt-in applies to all Android devices attached to that daemon. Use it only on devices where running the adapter is authorized. The standard WebUSB build and older devices keep using the platform CLI.

## Build and run

The build uses JDK 17 and an installed Android SDK with platform 35 and build-tools 35.0.0. From the repository root, with `ANDROID_HOME` set and `javac` on `PATH`, run the following commands for a foreground daemon. Use a trusted build in a directory only the operator can modify. The DEX is executable code sent to the device under the ADB shell identity.

```sh
sh platforms/android/ui/build.sh
PHONE_USE_ANDROID_UI_DEX="$PWD/target/android-ui/phone-use-windows.dex" phone-use daemon
```

The variable must point to an absolute local path. Omit it to disable the adapter. The host needs no JVM at runtime. The daemon reads the setting when creating an Android attachment. A browser connected to that daemon through a node uses the same configuration.

## Optional WebUSB build

Build the DEX above, then build the console from the repository root.

```sh
npm --prefix console run wasm:build
npm --prefix console run build:assets -- --mode android-reader
```

This build checks the local DEX against the pinned SHA-256 in `console/vite.config.mjs` and embeds it in the JavaScript bundle. No gateway or task parameter selects a path or URL. Pairing an Android 14+ device prompts the browser operator for permission on each connection. Declining keeps the system reader. Running `npm --prefix console run build:assets` without the extra mode builds the standard bundle without the DEX or prompt.

WebUSB uses shell v2, one request at a time, with the same framing and XML validation as the native reader. It reuses the process for at most 10 seconds of inactivity and discards a partially read stream on cancellation. The existing task budget covers the helper and fallback together. A reader timeout may leave only the screenshot, as with the stock reader. The adapter only supplies fresh observations. It cannot grant input permission or replace the final focus, geometry and pixel checks.

## Scope and lifecycle

- `list_elements` and `observe` with a positive element limit can use the adapter. Gesture targeting, wait conditions and text verification retain their existing evidence checks.
- The daemon starts a private ADB stream on demand. The platform loads a temporary read-only DEX under `/data/local/tmp` and the adapter removes it before accepting requests. No APK, persistent service, extra network listener or accessibility setting is required. A device crash during startup can interrupt cleanup.
- Each read opens a fresh `UiAutomation` connection without suppressing accessibility services, clears the platform cache and serializes the primary display's windows into a bounded byte array. Ordinary reads (`W`) request 150 ms of quiet. The adapter skips text, descriptions and hints for password fields and accessibility-sensitive nodes. It disconnects before replying over ADB. Window XML stays in memory and is never reused.
- For an explicitly requested local Xiaomi Calculator launch, WebUSB may start the opted-in helper during app launch. The process waits on stdin without connecting `UiAutomation`. Opening the stream cannot delay delivery of the launch receipt. Only the next observation sends the first `W`. If the launch fails, is cancelled or finishes before the stream opens, the provisional stream is discarded. Ordinary launches and the native daemon keep their existing behavior.
- A warm WebUSB reader may receive `P` for an intermediate guarded calculator preview. It requests 50 ms of quiet, then monitors accessibility events while collecting the full hierarchy and waiting for the browser's `F` marker. The browser sends `F` only after binding the new frame for that observation. An event or an undrained callback queue discards the candidate and triggers a regular 150 ms quiet check, cache clear and fresh traversal. A quiet interval cannot guarantee animation completion. The foreground, expected readout, native controls and live pixels still need independent verification.
- `P` has a 1.5 second device watchdog including its wait for `F`. A wrong marker or EOF terminates the stream without returning the candidate. The host deadline still applies. The daemon, cold connections, initial and final calculator captures, and all other operations use `W`.
- The Rust host reuses the process for up to 10 seconds between reads. The adapter exits on end of input or after a 15-second watchdog. Cancellation drops the in-flight stream. A failed transport backs off for 30 seconds. Missing APIs, invalid output and unavailable adapters fall back to the platform CLI within the remaining observation budget. A timed-out observation can still return its screenshot with an elements error.

## Emulator check

Use a disposable emulator on a static, unlocked screen with labels. Compare the same command with the DEX variable unset. The test prints timings and counts without screen content and fails on unexpected CLI fallback.

```sh
PHONE_USE_TEST_EMULATOR=emulator-5554 \
PHONE_USE_ANDROID_UI_DEX="$PWD/target/android-ui/phone-use-windows.dex" \
cargo test --locked -p phone-use-android --features native --test window_reader -- --ignored --nocapture
```
