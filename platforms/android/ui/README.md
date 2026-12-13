# Optional Android window reader

The native Rust daemon can use Android's own multi-window XML serializer from a short-lived `app_process` on Android 14 and newer. This opt-in applies to all Android devices attached to that daemon. Use it only on devices where running the adapter is authorized. Browser WebUSB and older devices keep using the platform CLI.

## Build and run

The build uses JDK 17 and an installed Android SDK with platform 35 and build-tools 35.0.0. From the repository root, with `ANDROID_HOME` set and `javac` on `PATH`, run the following commands for a foreground daemon. Use a trusted build in a directory only the operator can modify. The DEX is executable code sent to the device under the ADB shell identity.

```sh
sh platforms/android/ui/build.sh
PHONE_USE_ANDROID_UI_DEX="$PWD/target/android-ui/phone-use-windows.dex" phone-use daemon
```

The variable must point to an absolute local path. Omit it to disable the adapter. The host needs no JVM at runtime. The daemon reads the setting when creating an Android attachment. A browser connected to that daemon through a node uses the same configuration.

## Scope and lifecycle

- `list_elements` and `observe` with a positive element limit can use the adapter. Gesture targeting, wait conditions and text verification retain their existing evidence checks.
- The daemon starts a private ADB stream on demand. The platform loads a temporary read-only DEX under `/data/local/tmp` and the adapter removes it before accepting requests. No APK, persistent service, extra network listener or accessibility setting is required. A device crash during startup can interrupt cleanup.
- The adapter accepts only a single-byte window read request. Each request opens a fresh `UiAutomation` connection without suppressing accessibility services, requests a 150 ms quiet interval, clears the platform cache, serializes windows through a memory file, and disconnects before replying. A quiet interval does not guarantee animation completion. No XML is kept for the next read.
- The Rust host reuses the process for up to 10 seconds between reads. The adapter exits on end of input or after a 15-second watchdog. Cancellation drops the in-flight stream. A failed transport backs off for 30 seconds. Missing APIs, invalid output and unavailable adapters fall back to the platform CLI within the remaining observation budget. A timed-out observation can still return its screenshot with an elements error.

## Emulator check

Use a disposable emulator on a static, unlocked screen with labels. Compare the same command with the DEX variable unset. The test prints timings and counts without screen content and fails on unexpected CLI fallback.

```sh
PHONE_USE_TEST_EMULATOR=emulator-5554 \
PHONE_USE_ANDROID_UI_DEX="$PWD/target/android-ui/phone-use-windows.dex" \
cargo test --locked -p phone-use-android --features native --test window_reader -- --ignored --nocapture
```
