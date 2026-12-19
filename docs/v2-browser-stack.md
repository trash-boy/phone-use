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

### Connect this machine's phones to a gateway

Start the local daemon and select the phone it should control (`phone-use devices`, then
`phone-use select <UDID>`). iOS, Android and HarmonyOS NEXT are supported:

```sh
export CONTROL_ACCESS_TOKEN='<gateway controller token>'
phone-use node --gateway https://phones.example.com
# A named daemon instance or custom socket can be selected with root options:
phone-use --instance desk node --gateway https://phones.example.com --origin https://console.example.com
```

`--origin` defaults to the gateway's origin; it must be in the gateway's `ALLOWED_ORIGINS`.
HTTP is accepted only for loopback hosts (`localhost`, `127.0.0.0/8`, `::1`). The token is read from
`CONTROL_ACCESS_TOKEN`, never from a CLI argument. Keep this command running; Ctrl-C deletes its session.
The existing Android-direct `phone-use-node` also accepts `CONTROL_ACCESS_TOKEN` (`PHONE_USE_TOKEN`
remains a compatibility fallback).

The command refuses to start if the daemon cannot be reached: first run `phone-use service start`
(or `phone-use daemon`) and check `--socket` / `--instance`.
Each invocation holds one session for the daemon's **currently controlled** device. It polls the daemon
snapshot every second, deletes the old session before registering a changed device, and holds no session
when no device is controlled or the daemon is unavailable. Gateway/relay failures reconnect with exponential
backoff (1–30 seconds); a device change interrupts the backoff. To expose several phones simultaneously,
run a daemon instance and a node command for each phone.

HELLO carries the real platform and serial, and the device name plus model in `productName` for gateway
cards/MCP. Since daemon snapshots omit USB VID/PID, the bridge supplies stable interface identifiers.
Each relay request is forwarded to the daemon with `expect_udid` and `cancel_on_close: true`;
CANCEL closes the call's socket. Daemon refusals remain normal error results. Screenshots (including
`frame.jpg` requests) work through ordinary requests; live screen streaming is not provided by this bridge.

The gateway node accepts only these protocol operations by default: `status`, `screenshot`, `observe`,
`list_elements`, `tap`, `tap_sequence`, `tap_element`, `swipe`, `long_press`, `type_text`, `replace_text`,
`press_button`, `touch`, `list_apps`, `launch_app`, `terminate_app`, `open_url`, `wait_for`,
`wait_for_disappearance`, `scroll_collect`, `settle`, `alert_check`, and read-only `list_devices`.

Add `--allow-dev-tools` only when the gateway should also have access to `install_app`, `uninstall_app`,
`web_targets`, `web_eval`, `app_logs`, and `crash_reports`. This includes installing an app from a path
on the daemon's machine. The flag defaults to off. Local administration, signing/unlock setup,
selection/pinning, task management, daemon diagnostics, WDA forwarding, and streaming remain blocked
even with this flag. Malformed or disallowed requests return `NotSent` / `Preflight` errors before
opening a daemon connection. Gateway-supplied task tokens and extra metadata are discarded; only
validated diagnostic trace IDs can accompany the parsed request and the node's own device, cancellation, language,
read-only scope and deadline metadata.

Daemon bridges advertise `taskLease: true` in HELLO. Before a gateway model task starts, the gateway sends a
frame 14 envelope with `taskLease: true` instead of a device operation. The node opens a local task bound to
the selected device and keeps the daemon-issued token and connection local. A successful frame 15 reply is
required. After the final task job releases its grant, `taskLease: false` releases that connection. The gateway
holds admission until the release receipt, and closes the relay on ambiguous lease failures. Disconnect also
releases the lease. Update both gateway and node: older clients without this capability retain session-only
control. WebUSB and direct Android nodes do not lease a separate daemon.

### Snapshot guide (advice only)

`GET /api/config` advertises `snapshotGuide: true` when this protocol is supported. The single-device WebUSB
client displays a frozen preview, optionally cropped in the browser, and submits only on an explicit request.
It sends `POST /api/sessions/{id}/guide` using the session token, with `{"instruction":"…", "model":"…", "imageBase64":"…"}`.
`model` is optional. Use JPEG, no data URL prefix, at most 1280 pixels on the long edge; the entire JSON body
is bounded by the regular 1 MiB limit. The client sends the selected region as a new raster and does not attach
extra image data or metadata from the source. The gateway still receives the image in OCR mode; only the model
input is text-only in that mode.

The response is `{"width":390,"height":844,"message":"…","mark":{"kind":"tap","at":{"x":30,"y":75}}}`.
`mark` can be null, `tap`, `hold` or `swipe` (also has a `to` point). Coordinates are pixels in the submitted
preview, never a device control grant. Reject mismatched dimensions. The gateway uses the first suggestion
only; it does not dispatch any phone tool, claim a lease or append to the conversation. A guide shares the
session's model-run concurrency limit and stop-all fence. Closing the dialog aborts the fetch and clears local
state; it cannot retract previously sent pixels. Never retry unsupported guidance through `/tasks` or `/messages`.

### Find text in a snapshot

`GET /api/config` advertises `snapshotText` independently of `aiReady`. It is false in image-only mode;
true means the OCR route is enabled, not that the worker has loaded successfully. A planner, provider
key or live model thread is not required. With the current WebUSB session token, send
`POST /api/sessions/{id}/guide-text` with **only** `{"imageBase64":"…"}` after the user reviews the image.
The same snapshot dimensions, payload limit, cancellation and per-session concurrency rules apply as for
`/guide`. Search terms, model choices, actions and instructions are not accepted. An unavailable worker
returns an error, never a fallback to `/guide`, `/messages` or `/tasks`.

The `no-store` result contains `width`, `height`, `truncated` and `lines`. Each line has `text`, `confidence`
and four `imagePolygon` points in the submitted image. This is neither device geometry nor input permission.
The client matches literal text in memory and highlights the full line. Changing the query or cycling through
matches does not send another request. A new crop, mode, session or closed dialog discards the index.

### Confirmation target preview

When a guarded coordinate gesture awaits human approval, a session snapshot can advertise
`task.confirmation.canPreview: true`. This is a display hint only. On user request, send
`POST /api/sessions/{id}/confirmation-preview` with exactly `{"taskId":"…","actionId":"…"}`
and the originating browser's `approvalToken`. The MCP execution token is not sufficient.
This route cannot approve an action, acquire control, request a fresh screenshot, or advance the task.

The `no-store` response contains `taskId`, `actionId`, `remainingMs`, `mime`, `imageBase64`, `width`,
`height` and a gesture `mark` in **original snapshot pixels**, using the same marker format as guide mode.
The server inverts the task's coordinate mapping, including any crop, before returning the marker.
Reject late replies, identity or dimension mismatches, and expired previews. Display the image only
in the corresponding confirmation card, never on the current video. A 409 means that this step's
image is no longer available; do not substitute a frame from `/preview`. Approval remains a separate
request, subject to the original device-side input checks.

### WebUSB task frame guard (experimental)

Set `frameGuard` to `true` when creating a single iOS, Android or HarmonyOS NEXT task through `/tasks` or `/messages`.
Android requires live scrcpy video. On iOS and HarmonyOS NEXT the browser rechecks the foreground and
captures a fresh screenshot locally before coordinate input. It compares the same region and image
geometry without forwarding the extra capture. When a local preview is open, a change in its sampled
frames can independently invalidate the observation. Starting or stopping that source invalidates the old reference.

An Android preview with an established decoder waits for new frames before the first protected capture. Recent taps get a short settling window before the next reference is frozen. The timestamp cannot authorize input. The browser checks both the filtered thumbnail and the unfiltered full-resolution contact path before dispatch. A compatible scrcpy control writer receives the down and up in order, using video coordinates. Missing touch support selects shell before dispatch. Uncertain delivery never triggers a second tap through shell.

The optional [Android window reader build](../platforms/android/ui/README.md) requires browser operator consent per connection on Android 14+. A local build pins the adapter hash. The task and relay cannot select device code. A short-lived process returns fresh multi-window XML on each read over shell v2. Cancellation retires that stream. The stock reader remains the default.

The gateway may set `control.warmWindowReader` on a local calculator launch. Only the Android executor with an already enabled reader accepts this hint for `com.miui.calculator`. It can start the private process while the launch is in flight. It sends no read command during launch. A slow spawn cannot delay the launch receipt. Cancellation or launch failure discards the speculative process. The first subsequent read still requires `W` and a fresh full panel.

A warm reader can start a guarded calculator preview with `P` while the browser obtains a new frame. Only the local browser sends `F` after binding that frame. The adapter monitors accessibility events during the early read and the wait. Changes invalidate the candidate and require another full read. Both bytes belong to the private ADB stream. Neither is a relay command or an input grant. Ordinary requests continue to use `W`.

The gateway sends `control.frameGuard` (an opaque
reference) and `control.frameGeneration` in frame 14 for an observation or screenshot. A successful
frame 15 result must echo the reference in `result.frameGuard`. The gateway removes it before
publishing the observation. Guarded captures cannot join preview or manual requests.

For an allowlisted local app navigation, a guarded `observe` may include `control.probeForeground: true`.
Only an executor that verified the foreground across this capture may add `result.observedApp` (an exact
package or bundle identifier) alongside `result.frameGuard`. The expected app is not provided in the probe.
The gateway compares the identifier only after checking the echoed guard and strips the field before
returning the read. Neither OCR text nor `foregroundApp` inside the observation JSON constitutes this proof.
A verified app-only readback in hybrid mode may skip OCR. Missing proof, Settings-row verification and OCR-only mode retain their original recognition requirements. A contradictory result can trigger one new read but not another launch.
Older clients may omit the field and still use normal readback verification.

For guarded iOS and HarmonyOS checks, executors can overlap independent reads within a single observation.
WDA uses a second connection only for the foreground and lock GETs paired with session-specific reads.
Native iOS reads lock state alongside the foreground PID, and HarmonyOS checks lock state alongside
the foreground app. If one reply is over 100 ms old when both finish, the executor refreshes it once.
Changed values, missing evidence or excessive skew after refresh invalidate the pair. Session replacement
discards the old results. These optimizations leave the pre-input screenshot and input order unchanged.

For an exact allowlisted Settings-row instruction in a guarded hybrid task, the same read also carries
`control.navigationLabel`. This read is input-blocked and requests the full element budget. The browser
looks up the label only in the scoped, freshly acquired native tree. The final result may contain
`result.observedTarget` (one `ElementData` in phone points) alongside the verified foreground. Neither
field belongs in the image part, planner input or task cache. The gateway checks the app, label, unique
OCR polygon and previewability before asking for human confirmation, even when `autoConfirm` is set.
Missing evidence does not grant permission to fall back to another tap. The approved gesture still uses
its original one-use guard. `timings.localDecision: "target"` denotes the locally proposed step.

For an explicit calculator launch and multiplication goal in a guarded hybrid task, the gateway
may first probe the foreground with `inputBlocked`, `probeForeground` and a zero element limit.
Only an exact platform launcher match allows a local launch. Missing or different foreground
evidence requires a new full observation for ordinary planning. A successful launch must be
followed by a separate guarded observation with the full native panel before the first key.

For a guarded hybrid calculator task the gateway may request `control.calculatorPanel: true`
with `probeForeground`, `inputBlocked` and a positive element limit. This excludes `navigationLabel`.
The browser may return `result.observedCalculator` with `keys` and `display` in `ElementData` format
and a 16-digit hexadecimal `context` fingerprint. The fingerprint can veto a sequence across a window,
session, orientation or control change. Only the one-use frame guard can authorize the next tap.
The gateway strips the evidence from the receipt before exposing the observation. It requires a fresh
panel for every step, an explicit `outcome.delivery` of `sent` for each key and matching display OCR
after equals. A legacy success message or an envelope-only `delivery` cannot establish a successful
key press. The gateway checks this before normalizing the wire receipt. `timings.localDecision: "calculator"`
identifies local decisions. Intermediate captures still reach the gateway and can overlap thumbnail
preparation with tree acquisition without invoking the OCR worker or planner.

On Android, `control.calculatorPreview: true` may accompany `calculatorPanel` between the initial
full capture and the full result capture. The initial raster must have a unit mapping, a long edge
of 960–1280 pixels and a short edge of at least 384. The browser may encode the entire current
frame at `ceil(width / 4)` by `ceil(height / 4)`. Each axis maps back to the original view by its
own full-to-preview size ratio. The gateway checks both dimensions and both ratios against the
initial view. A peer can always return an unchanged full-size mapping. The browser keeps the
original local video reference, contact pixels and device coordinates for the gesture guard.

For a guarded `observe` requesting the element tree, the gateway may also set
`control.earlyImage: true`. Only then may a browser send **one frame 20** before the final frame 15,
using the same request ID and `{"deviceId", "frameGuard", "text": JSON{...}}`. The inner object
contains `deviceId`, `imageBase64`, `caption`, `coordinateMapping` and optional `geometry`. This is the
same task screenshot, not a video frame or the local preflight capture. A successful split result echoes
the metadata, sets the inner `imageBase64` to `null`, and still echoes `result.frameGuard`. Without a
part, send the original complete result, including the image. Older clients can ignore the offer.

The gateway can prepare a thumbnail and hybrid OCR in parallel with the hierarchy. It checks the
request, device, reference, image dimensions and completion metadata, preserving the original payload
budget. Partial data cannot publish a preview, reach the planner or authorize an action on its own.
The normal device timeout, final error and cancellation rules still apply. Late parts for retired
requests are ignored. A missing part cannot be replaced with another request's pixels.

On iOS, image encoding can run alongside the element read once the frame and mapping have been frozen. WDA still refreshes exact rotation before a guarded read and before input. Reading a stable launch early does not release the input barrier. HarmonyOS can request a screenshot and layout on separate read-only HDC channels. It maps the returned layout only after resolving the screenshot geometry and rejects conflicting dimensions. Both platforms still recapture independently before coordinate input.

When a guarded observation is already stale at binding, its local preview changes substantially, or the video context is lost, the browser can send
one frame 17 `{"deviceId":"…","event":{"type":"scene_changed","readId":123}}` per read. The ID is the
original frame 14 read ID on this connection, not an input ID or an observation UUID. The gateway
latches the event starting at read dispatch, even before frame 15 arrives. It abandons stale OCR
or planning, spends one of the two consecutive re-plans and obtains a fresh observation. Duplicate
and superseded events have no effect. This notification is optional: it cannot authorize a gesture,
replace local validation or cancel an already dispatched input. No image or tile data is included.

A coordinate tap, swipe or long press carries the reference from the planning observation and the
current generation. The browser checks the available evidence before dispatch and consumes the reference once.
A frame 17 event with `deviceId` and `pauseFrameGuard` (the read request ID) pauses sampling during
human review. Frame 16 with that same read ID retires sampling without cancelling a later input.
A missing acknowledgement stops the guarded task. Existing clients can continue to use ordinary tasks.

### Device and frame continuity

When a still image finishes decoding between 20 ms input ticks, the workbench publishes readiness
immediately for the matching `currentSrc`, using the original capture stamp and the session cutoff.
Loading, expired or replaced images cannot admit a click. Decoding is not a fresh capture and does
not clear an unknown input outcome or dispatch any queued gesture.

Automatic selection on `/mcp` binds the sole session to that MCP conversation. A replacement session is not
a continuation, even for the same serial number: call `phone_list_devices`, explicitly choose the session or
`auto`, and observe the device before acting. A request header selecting one session remains request-scoped.
The daemon bridge compares the device identifier rather than display metadata when deciding to reconnect.

`GET /api/sessions/{id}/preview?image=0` supplies `frameRevision` and `frameETag`. Use that tag as `If-Match`
for `screen.jpg` on the same session and verify the response `ETag`. A changed or evicted frame returns 412;
the console discards the pair and fetches one full JSON preview. It uses the same fallback with an older
server that cannot bind pixels to metadata. Bare `screen.jpg` remains available for standalone image reads.
The console also checks `frameRevision` within the current session before replacing a displayed image.
A response from an older capture cannot restore its pixels or coordinate mapping.

### Binding a chat submission

The session snapshot includes `messageContext` with `sessionId`, `taskEpoch`, `taskId`, `revision` and
`intent` (`start`, `steer` or `reply`). Send that object unchanged with `POST /api/sessions/{id}/messages`.
The console captures it when the user clicks Send, before any queue wait. Revision counts accepted user
messages, not model steps. A start retains the previous task ID, or null if the session has never run a task.
HTTP 409 means the user should review the current state before submitting again. Do not retry automatically.
An older client without this field is bound at request admission before reading its body; only clients
sending the context can also detect changes that happened before the request reached the gateway.
The legacy `POST /api/sessions/{id}/tasks/{task}/instruction` route also binds the task revision before
reading the request body. When a model finishes, an accepted update wins over the old answer. Updates
after completion has been committed receive HTTP 409. After 20 follow-up messages, a task can accept one
final answer to a model question. Further questions end the task with a limit error before asking the user.

An attachment expires after 30 minutes. The gateway sweeps idle sessions every minute and reclaims expired
slots before each upload. Each task queues image bytes once per reference URL, releases pending bytes on
exit and leaves the original media URL expiry unchanged.

### Task history and long-lived sessions

The gateway needs its own writable `RUNTIME_DIR`. It locks `task-history-v1.lock` for its lifetime. The owner-only
`GET /api/tasks/history` returns `{"tasks":[...]}` with active receipts and the latest 128 finished receipts from
`task-history-v1.json` (2 MiB maximum). It excludes prompts, screen contents, conversation, arguments and credentials.
On restart, unfinished tasks become `stopped`; an in-progress input becomes `uncertain`. Check the device before
starting another task. Neither reconnect nor restart replays actions, resumes approvals or restores sessions.

An explicit unknown delivery is `uncertain` regardless of platform. A failed terminal write does not undo a
stop: the task snapshot and owner history expose `persisted: false` and `recoveryPending: true` while the
receipt is held in memory. The gateway retries the latest projection with bounded backoff. A later successful
checkpoint also flushes pending receipts. If the process exits before persistence succeeds, only the last
successful disk checkpoint is recoverable. Never retry the phone action to repair a storage error.

`GET /api/fleet` bounds each card read independently. A slow card returns `stale: true`, `ready: false` and
`busy: true` with no live approval controls. Any cached information is scoped to its original session.

Each card includes `frameFresh` and `taskRegistered`. A frame can become stale immediately after input,
even at the same revision and age. A registered start occupies its device before the task appears on the
card. Approval and stop controls remain available for active tasks.

Fleet snapshots also include `registeredTasks` and `taskEpoch`. Submit the epoch with `POST /api/fleet/tasks`
so even a delayed submission from before a stop is rejected. Omission remains supported for older clients.
`POST /api/fleet/stop-all` with `{}` requires an operator or owner and advances the epoch. The gateway signals
all registered model runs, including queued starts and runs not visible on a card. HTTP 202 returns
`stopRequested` and the new `taskEpoch`: this acknowledges cancellation requests, not physical completion or
rollback. It does not stop external MCP clients or unrelated local daemon tasks. Individual task stops remain
scoped to their own task. When a legacy snapshot omits `taskEpoch`, the console sends individual stops
only for known active task IDs. Check in-progress submissions separately. A malformed response from a
current gateway leaves a warning visible and never triggers a fallback submission.

The reply cache and the command-ID ledger have separate bounds. Evicted replies stay non-replayable until
session close. A long-lived session spills hashed IDs into its private temporary directory; a storage error
rejects new actions rather than forgetting duplicates. At the configured ID quota reconnect with a new session;
do not repeat unknown actions. See `console/.env.example` for the queue, session, history and timeout settings.

### Execution and approval credentials

`POST /api/sessions` requires owner access and returns two session-scoped secrets to the browser.
The browser uses `token` for the relay, MCP and ordinary session requests. It uses `approvalToken` for
manual commands and human approvals, including takeover resume and task confirmation. Keep both private.
The MCP connection command contains only `token`. Session snapshots, activity logs and fleet cards omit
the approval secret. An external agent holding only the session MCP token cannot approve a step or act
as the human during a takeover. Use the per-session MCP endpoint to delegate control of one device.

An external takeover cannot interrupt a gateway task holding, waiting for or releasing a device lease.
Manual HTTP input binds to the current control grant and task sequence before reading the body.
An MCP call captures the same information after selecting the device and checks it before each input.
A handback or a newly acquired model task lease invalidates the earlier input, even if the device has
already returned to idle. Stale manual input receives HTTP 409 with `not_sent` before dispatch.
A refused command does not evict an earlier reply. An expired reply still cannot be replayed.

While takeover is pending, session MCP device actions are rejected as NotSent both before queuing and before
browser dispatch. Screenshots and element reads remain available, and manual browser commands stay usable.
Returning control requires a fresh screenshot or element read in each MCP conversation before it can send
another action. Screenshots must decode as a supported image. An empty element response without any
structured elements cannot restore control. Console previews, manual reads, status checks and another
MCP client's reads do not count.
The gateway tracks each conversation separately for each device session. An observation from an earlier
handoff cannot satisfy this requirement. If the human declines or the requester leaves, a fresh manual
screen read can restore manual control and model task admission. Each MCP conversation still needs its own read. Calls already dispatched to the browser cannot be undone.

### Executor protocol (all platforms)

Same frames Android used in v1 (`core/protocol/src/relay.rs` `Frame`):

| kind | direction | payload |
|---|---|---|
| 14 | gateway → browser | `{"deviceId", "request": <phone_use_protocol::Request JSON>}` (request_id = call id) |
| 15 | browser → gateway | `{"deviceId", "result": <phone_use_protocol::Response JSON>}` |
| 16 | gateway → executor | cancel request_id; a node returns a final frame 15 if the request set `cancelReceipt: true` |
| 17 | browser → gateway | device event `{"deviceId", "event": {...}}` (state, setup progress, takeover, frames for viewers) |
| 18 | gateway → browser | service call result for a browser-initiated call (signing, TSS/DDI fetch proxy, OCR) |
| 19 | browser → gateway | service call `{"service": "...", ...}` |

The gateway keeps one `BrowserController` per session for every platform (replaces `NativeController`,
`HarmonyController`, the iOS raw relay, `mux.rs` and the per-device native daemon process).

#### As implemented in the gateway (phase 4)

Every frame has the 16-byte header (`1, kind, 0, 0, requestId u32 BE, streamId u32 BE = 0, length u32 BE`) and a JSON
payload of at most 1 MiB (`core/protocol/src/relay.rs`). Code: `browser.rs` (executor + events),
`services.rs` (service calls), `gateway.rs` (session wiring).

- **1** browser → gateway, first frame: DeviceHello `{"platform"?, "serialNumber", "vendorId", "productId", "productName"?}`.
  It must match the device the session was created for. The gateway answers **17** `{"ready": true, "deviceId"}`
  (request ID 0) meaning "hello accepted" — not "device ready".
- **8/9** ping/pong as before. The native node uses a bounded outgoing queue; its 20 s write budget
  includes flushing. The relay continues to process cancellations while waiting for a receipt to flush.
  Pending cancellations are handled before dispatching the next queued request. A write failure ends the
  relay rather than replaying the frame. In-flight input cleanup is awaited independently of this budget.
- **14** gateway → executor: `{"deviceId", "request": <Request>, "timeoutMs": <reply timeout, default 45 s>, "lang": "en"}`.
  For control operations `remainingMs` is the remaining dispatch budget, `expiresAtMs` the additional UTC
  ceiling (Unix milliseconds). Executors use the earlier bound; keep host clocks synchronized. The node
  maps the budget to its local monotonic clock before connecting to the daemon. Neither is a completion timer.
  Request IDs increase. Answer with **15** `{"deviceId", "result": <Response>}` using the same request ID;
  the result must parse as `phone_use_protocol::Response` (`kind` text/image/error) or the session is closed.
  **16** (payload `null`) cancels a request. With `cancelReceipt: true`, return a final result: `not_sent`
  if removed from the queue, the actual executor result after cleanup, or `unknown` if the local connection
  was dropped without a receipt. Unknown input during takeover requires explicit reconciliation. Late results
  for retired IDs are dropped; never answer with a different call's result.
  `observe` must answer `{"kind":"text","text": JSON{"deviceId","imageBase64","caption","elementsText",...}}`
  as the iOS daemon did. `daemon` (status polling) is never sent: the gateway answers it from events.
- **20** browser → gateway: optional image part for a [negotiated guarded observation](#webusb-task-frame-guard-experimental).
  Only in this case may the final successful `observe` reply omit the bytes with `imageBase64: null`.
- **17** browser → gateway device event `{"deviceId", "event": {...}}`, one of
  - `{"type":"ready","detail"?: {...}}` — the executor accepts requests;
  - `{"type":"state","state": "<[a-z_]{1,32}>","message"?: str,"detail"?: {...}}` — e.g. `connecting`, `pairing`,
    `setup`, `wda_starting`, `failed`; `"ready"` is the same as the ready event;
  - `{"type":"setup","state":"idle|running|complete|failed","transcript"?: str,"progress"?: 0..1,"step"?: str}`;
  - `{"type":"busy","busy": bool,"reason"?: str}`.
  Unknown types are ignored; malformed known events close the session. iOS and HarmonyOS start as
  `connecting` and get no requests until the first `ready` (30 s wait per request). After that, other states are
  informational (requests still flow; `wda_starting` makes the task loop wait) until `failed`.
  Android starts ready at hello (its executor predates events). `/api/sessions` shows `state` (the device state
  once attached), `ready` and `busy` (task owns control or the browser reported busy); the session snapshot
  also carries `device` and `setup`.
- **19** browser → gateway service call (non-zero request ID chosen by the browser) `{"service": ..., ...}`,
  answered by **18** with the same request ID: `{"ok": true, "result": ...}` or `{"ok": false, "error": str}`.
  At most 4 calls per session in flight (more get an immediate error).
  - `fetch` `{"url","method"?: "GET|HEAD|POST","headers"?: {content-type|accept|range|if-none-match|if-modified-since},
    "bodyBase64"?}` → `{"status","headers": {content-type,content-length,content-range,accept-ranges,etag,last-modified},
    "bodyBase64"}`. Allowed: `http(s)://gs.apple.com/*` (TSS), `https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/*`
    and the parent directory of `PHONE_USE_DDI_URL`. Request body ≤ 512 KiB, response ≤ 640 KiB (fetch large images in parts
    with `Range`), 30 s timeout, redirects only within the allowlist.
  - `pairRecord.get` → `{"record": {...}|null}`; `pairRecord.put` `{"record": {...}}` (≤ 64 KiB, `udid` if present must be
    this device) → `{"stored": true}`; `pairRecord.delete` → `{"deleted": bool}`. iOS only; stored per access account
    under `RUNTIME_DIR/pair-records/`, keyed by device, so another browser can reuse them.
  - `wdaSign` `{"force"?: bool}` (iOS only; one per session at a time, outside the 4-call limit) →
    `{"bundleId": <runner bundle ID to launch>, "expiresAt": RFC 3339, "size", "sha256", "url": "/api/sessions/<id>/wda.ipa"}`.
    Registers the phone's UDID with the Apple ID's team and signs the unsigned WDA (`PHONE_USE_WDA_UNSIGNED`, default
    `/usr/share/phone-use/WDA-unsigned.ipa`) with `phone_use_ios_sign`, as v1's re-signing did (certificate created or
    replaced when needed, bundle ID `<original>.<team>`, profile verified). The package is cached per access account and
    device and signed again when its profile expires within 24 h, when this machine's certificate is no longer in the
    team (checked at most every 6 h), or with `force` (the browser's answer to WDA refusing to launch). Signing can take
    a minute or two (5 min cap). Errors: `apple_signin_required: …` (nobody signed in, or the session expired: the page
    shows the Apple ID panel), `Apple's services are unavailable …` (transient), `Apple signing failed: …`,
    `WDA signing did not finish within 5 minutes …`. `GET /api/sessions/<id>/wda.ipa` with the session token (as the
    relay) streams the package (`application/octet-stream`, `Content-Length`); 404 before it is signed.

#### Apple ID (iOS 17–26 need WDA)

One Apple ID per access account, kept as v1's account directory (`accounts.json`, `keys/<team>/key.pem`, anisette
state) under `RUNTIME_DIR/apple/<account hash>/account/` (0700); signed packages under `…/wda/`. `PHONE_USE_APPLE_ACCOUNT_DIR`
uses an existing directory (e.g. the NAS's logged-in v1 `<data dir>/account`) instead, for every access account
(sign-out is refused then). `PHONE_USE_ANISETTE_URL` applies. With the access token (`Authorization: Bearer`):

- `GET /api/apple` → `{"signedIn", "email"?, "team"?, "pending"?: "code"}` (no network).
- `POST /api/apple/login` `{"email","password"}` → `{"state":"signed_in"}` or `{"state":"needs_code"}` (2FA: the
  login waits up to 10 min for the code). 5 attempts per 15 min (429), one sign-in request at a time (409), 504 when
  Apple doesn't answer within 90 s, 400 when Apple rejects it. The password is never stored, logged or echoed.
- `POST /api/apple/code` `{"code": 6 digits}` → `{"state":"signed_in"}`; 409 when no sign-in waits for a code; a wrong
  code fails the sign-in (400), sign in again.
- `POST /api/apple/logout` → `{"signedIn": false}`; drops the credentials (the signing key stays) and the cached packages.

The page shows this in the 设备 tab (「Apple ID（iOS 26 及以下需要）」). `PHONE_USE_FIXTURE_WDA_SIGN=1` fakes all of it for
the contract tests (`tests/rust-gateway-apple.test.mjs`: any password asks for a code, `123456` signs in, dummy packages).

  The iOS page uses `fetch` to mount the developer disk image when the phone has none (iOS 27 offers its
  accessibility, screenshot and HID services only with it; it is gone after each restart): the cryptex DDI files from
  the GitHub tree in 640 KiB ranges, 3 at a time, kept in the page's Cache Storage (`phone-use-ddi-v1`) afterwards,
  and the TSS request to `gs.apple.com` (the gateway sends `User-Agent: InetURL/1.0`; Apple answers 401 without one).
  idevice builds the request (`cryptexd::install_ddi_with`, `Cryptex1Assets::load_with`); `console/web/ios/bridge.mjs`
  does this between the relay's hello and the `ready` event.

  iOS 17–26 (WebDriverAgent): `IosSession` opens on iOS 27+ only, so the device-level WDA steps live on
  `IosSetup` (`console/wasm/src/ios/wda_setup.rs`), from `await iosDevice.openSetup({})`. It holds the WebUSB
  provider and opens a CoreDevice tunnel only when a call needs one (`closeTunnel()` before anything else opens one):
  - `ensureDdi(fetchFile(path, dir), signTss(body), onMount)` → mounted version | `"personalized"` | `null`: iOS 17–18
    take the classic personalized image from `Xcode_iOS_DDI_Personalized` (`BuildManifest.plist`, `Image.dmg`,
    `Image.dmg.trustcache`) through lockdown's `mobile_image_mounter`; iOS 26 the cryptex one from `Xcode_iOS_DDI_Cryptex`
    through cryptexd. Both send the TSS request through `signTss` (idevice `mount_personalized_with_signer`,
    `install_ddi_with`). `bridge.mjs` `ensureDeveloperImage(setupOrSession, relay, log)` and `ddiFile(relay, path, log, dir)`
    serve either; `IosSession.ensureDdi` calls `fetchFile(path)` (cryptex).
  - `appInstalled(bundleId, {teamId?})` → `{installed, bundleId, name, version, build, path, signerIdentity,
    profile: {name, uuid, teamId, appId, expiresMs, devices} | null}` (installation_proxy + misagent).
  - `installIpa(bytes, onProgress(fraction))` → bundle ID (AFC upload to `PublicStaging`, then installation_proxy
    `Install`; the upload is the first half of the progress).
  - `launchInBackground(bundleId, env)` → pid (DVT processcontrol, `ActivateSuspended`, ends a running instance).
  - `processes(bundleId?)` → `[{pid, executable, started}]` (the processes running from that app's directory: adopting
    a WDA launched earlier means matching its recorded pid and `started`), `signal(pid, 9)`, `close()`.

Identical queued read-only requests (`screenshot`, `observe`, `list_elements`, and the gateway's own previews/observations)
share one in-flight device call; a cancelled waiter does not cancel the shared call.

### What runs where

- Browser: everything that talks to the phone, image downscaling/JPEG encoding (OffscreenCanvas), HEVC decode
  for the live view and for screenshots (WebCodecs), element tree formatting, gesture timing, pairing records
  (localStorage in this browser; not mirrored to the gateway or automatically shared with other browsers).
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

1. `phone-use-runtime`: runtime shim (time, spawn, Instant) so `phone-use-ios-ax`, `phone-use-ui`, `phone-use-ios-device` build on wasm32.
2. Browser iOS stack: WebUSB usbmux transport in Rust, lockdown pairing, tunnel, services; iOS executor that
   answers `phone_use_protocol::Request`.
3. HarmonyOS executor in the browser (HDC moved from the gateway).
4. Gateway: generic `BrowserController`; delete native daemon spawning, raw relay and mux.
5. Leptos UI rewrite.
6. NAS deploy as a parallel acceptance instance; switch after the user accepts with a real phone.
