# v2: device stacks run in the browser

Status: in progress (branch `refactor/browser-stack`, started 2026-12-03).

## Why

v1 relays raw USB (usbmux / HDC frames) from the user's browser over the WAN to the server, where the device
stacks run. On iOS 27 that puts a userspace TCP (jktcp) inside a CoreDevice tunnel inside usbmux inside a
WebSocket crossing a public relay (Mac → VPS → frp → NAS). Every inner ACK, usbmux control frame and XPC
request costs a WAN round trip (~400 ms). Measured: ~60 KB/s, 8–11 MB PNG screenshots taking 30 s+, remoteAXService
walks timing out, the live HEVC stream (2–6 Mbit/s, kept open 30 s after each tap) competing in the same pipe.

Device farms (STF, Sonic), webmuxd, phone-agent-mcp all put the protocol stack next to the device and only ship
high-level calls and compressed results. Android here already works that way (Tango/ADB in the page,
`AndroidController` sends commands). v2 does the same for iOS and HarmonyOS and removes the raw relay.

## Shape

```
 phone ─USB─ browser tab (Leptos UI + device worker, Rust→WASM)
               │  WebUSB → usbmux (Rust) → idevice (lockdown, CoreDeviceProxy tunnel, jktcp, RSD)
               │        → services: screenshot, remoteAXService, HID, display stream (HEVC), apps, DDI
               │  WebUSB → ADB (Tango)                         [Android, unchanged]
               │  WebUSB → HDC (Rust, moved from the gateway)   [HarmonyOS]
               │
               │  one authenticated WebSocket per session: executor frames only
               ▼
 gateway (NAS): auth, sessions, MCP (/mcp), AI tasks, OCR, model calls, signing service (Apple account, WDA)
```

### Executor protocol (all platforms)

Same frames Android used in v1 (`crates/ictl-gateway/src/relay.rs` `Frame`):

| kind | direction | payload |
|---|---|---|
| 14 | gateway → browser | `{"deviceId", "request": <ictl_protocol::Request JSON>}` (request_id = call id) |
| 15 | browser → gateway | `{"deviceId", "result": <ictl_protocol::Response JSON>}` |
| 16 | gateway → browser | cancel request_id |
| 17 | browser → gateway | device event `{"deviceId", "event": {...}}` (state, setup progress, takeover, frames for viewers) |
| 18 | gateway → browser | service call result for a browser-initiated call (signing, TSS/DDI fetch proxy, OCR) |
| 19 | browser → gateway | service call `{"service": "...", ...}` |

The gateway keeps one `BrowserController` per session for every platform (replaces `NativeController`,
`HarmonyController`, the iOS raw relay, `mux.rs` and the per-device native daemon process).

### What runs where

- Browser: everything that talks to the phone, image downscaling/JPEG encoding (OffscreenCanvas), HEVC decode
  for the live view and for screenshots (WebCodecs), element tree formatting, gesture timing, pairing records
  (IndexedDB; mirrored to the gateway so another browser can reuse them).
- Gateway: things needing secrets or Apple/network access the page can't do (CORS, credentials): WDA signing with
  the Apple account, TSS / developer disk image download proxy, OCR, LLM calls, MCP endpoint, AI task loop.

### Speed design

1. Screenshot from the live HEVC stream: request a keyframe (PLI), decode the newest frame with WebCodecs,
   downscale to points, JPEG q≈0.7 via OffscreenCanvas → tens of KB over the WAN instead of an 11 MB PNG.
   Fallback: `screencaptureservice` PNG decoded and re-encoded in the browser (local USB speed).
   After an action, wait for a frame whose timestamp is newer than the action.
2. AX walks run at USB latency (5–60 ms per request) so the 2 s/4 s budgets apply again.
3. The live stream never shares a WAN pipe with control traffic: it's decoded locally; remote watchers get
   downscaled JPEG frames only on demand.
4. Results returned with the action (`then=`), batches executed in the browser in one call.

## Phases (all land before the deploy)

1. `ictl-rt`: runtime shim (time, spawn, Instant) so `ictl-ax`, `ictl-ui`, `ictl-device` build on wasm32.
2. Browser iOS stack: WebUSB usbmux transport in Rust, lockdown pairing, tunnel, services; iOS executor that
   answers `ictl_protocol::Request`.
3. HarmonyOS executor in the browser (HDC moved from the gateway).
4. Gateway: generic `BrowserController`; delete native daemon spawning, raw relay and mux.
5. Leptos UI rewrite.
6. NAS deploy as a parallel acceptance instance; switch after the user accepts with a real phone.
