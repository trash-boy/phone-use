# Viewer and gateway console

`phone-use viewer` now serves the fleet console: `/` redirects to `/console/` on
`http://127.0.0.1:8200`. Both paths use the same listener (including LAN HTTPS) and login.
Old `/?token=…` bookmarks still set the viewer cookie and remove the token before opening
the console. `/login`, `/mcp`, media routes and viewer APIs keep their existing policies.
`/logout` retains its existing 404 response; F4 does not add a host logout handler.
The old plain-JS UI and offline marketing demo have been removed.

Release binaries (archives and Debian packages) embed the complete console, including WASM,
so no separate assets or `--console-dir` are needed. The native Docker image embeds the same
relative-base bundle. Standalone gateway images continue to ship their own dist unchanged.

For source/development builds, build the assets:

```sh
cd console
npm ci && npm run build
cd ..
phone-use viewer --console-dir console/dist
# Or embed them when compiling (use an absolute path):
PHONE_USE_CONSOLE_EMBED="$PWD/console/dist" cargo build --release -p phone-use
```

The WASM build needs the `wasm32-unknown-unknown` Rust target and matching `wasm-bindgen`
(see `console/scripts/build-wasm.sh`). `--console-dir PATH` overrides
`PHONE_USE_CONSOLE_DIR`; either explicitly overrides embedded assets for development.
Otherwise the viewer prefers embedded assets, then looks for `console/` next to the executable,
then `/usr/share/phone-use/console`. Copy the whole `dist/`, including `assets/` and `licenses/`.
A source build without `PHONE_USE_CONSOLE_EMBED` compiles without Node or WASM tools; if no
assets are found, `/console/` shows “Console assets needed” with build instructions.
Build without the `console` Cargo feature to retain the APIs/login with a console-feature notice.

New Vite builds default to a relative base (`./`), so JavaScript, CSS, lazy imports and wasm resolve
under `/console/`. Served HTML includes a mount-aware `<base>` so standalone SPA paths such as
`/console/` also resolve relative assets correctly. Rebuild old assets that used an absolute `/` or `/iphone/` base. The existing CI
`WEB_BASE=/iphone/` / Vite `--base=/iphone/` builds remain valid for their standalone deployment;
use the default relative base or `WEB_BASE=/console/` for viewer assets. The viewer injects an
embedded-console marker into its HTML. `phone-use-console::mount` and the shared JS `web/mount.mjs` resolve
all fleet, workbench, session, media, MCP and relay URLs through the same mount policy. Embedded
requests use `/console/api/*`, `/console/mcp` and `/console/device/ws` (or `/console/ios/device/ws`);
no empty Bearer header overrides the viewer cookie. Static `WEB_BASE=/iphone/` is deliberately
independent: it changes page/assets paths, while APIs and relays keep their origin-root paths.
WebUSB adapters preserve explicit remote API bases as well as the viewer mount. Standalone `/console` still uses origin-root `/api/*` and its
existing token login. The embedded gateway API, MCP and relay routes all live under `/console/`;
generated relay and attachment URLs include that prefix and the actual viewer HTTP/HTTPS transport.
Proxy headers cannot override the transport. `/api/*` and `/mcp` remain the host viewer APIs.

The gateway receives the very same `Arc<phone_use_auth::Auth>` as the viewer, including cookie scope,
token-file hot reload and rate limiting. Roles map directly: owner → owner, operate → operate,
view → view. The viewer's historical token named `owner` has role **operate**, as before; naming a
token does not elevate its role. Existing gateway session capabilities and role ceilings still apply:
operate can call `/console/mcp`, and view can read fleet/cached frames. A session created by trusted
in-process `attach` also publishes `localAttached: true` in fleet, collection and session JSON. For
those sessions only, the viewer cookie grants the following access:

| Role | Attached local session grants |
| --- | --- |
| view | Session state, fresh/cached screenshots, preview and read-only diagnostics (current health/device state) |
| operate | All view reads; command, task/message creation, stop/steering, attachment upload/delete, pinned MCP and diagnostic uploads |
| owner | All operate grants; task confirmation, takeover resume/reconcile and task `autoConfirm` |

The `localAttached` source is immutable and set before registration in the in-process API, never by
POSTed device fields or by a connected WebSocket. Browser WebUSB and remote-node sessions still require
their existing scoped execution/approval capabilities, retaining F1's existing global override whitelist.
The ordinary execution capability cannot approve a task/takeover; the approval capability still can.
Viewing/closing a local-session workbench does not delete the daemon attachment. The UI omits Bearer
headers for that session and uses the existing cookie; it never obtains the attachment's capability.
Live screens are available for attached platforms through the viewer media routes, including for view users;
screenshot polling remains the final fallback. Session JSON
also carries `canOperate` and `canApprove` so read-only and approval controls can be disabled.

No `CONTROL_ACCESS_TOKEN` is needed. A private random
secret isolates gateway service files; it is neither exposed nor accepted as a login credential.

The daemon's currently selected device attaches over bounded in-memory channels. The gateway creates
an ordinary session and consumes the same encoded HELLO / EVENT / RESULT frames as the WebSocket path;
`phone-use-node::serve_in_process` runs the same REQUEST / CANCEL backend loop as network nodes.
The follower polls the daemon once a second and explicitly detaches on device changes or disconnection.
Each daemon request still carries `expect_udid` and `cancel_on_close`; switching devices cannot redirect
an already admitted action. The E2 allowlist is unchanged and developer tools remain disabled for the
embedded local device. Viewer shutdown closes sessions and cancels the follower. No relay listener,
HTTP registration, WebSocket or network token is used for this local attachment.

For other hosts, `phone_use_gateway::Embedded::start(EmbeddedConfig)` takes explicit gateway/model settings,
shared auth and an external base path. `router()` returns an axum router relative to `/`; the host strips
its mount prefix. `attach(identity)` returns byte channels and a session ID; run a relay backend against
them, retaining the attachment handle until it ends. `detach().await` releases the device namespace and
waits for cleanup; dropping the handle cancels it. `close().await` closes all sessions. The standalone
binary still builds its configuration from environment variables and uses the same gateway internals.
The library does not depend on `phone-use`. The embedded viewer reads model settings from the host environment. Starting the embedded router does not start OCR. The default `image` mode needs no worker. For `hybrid` or `ocr`, [prepare the Rust worker and its models](../console/README.md) and set `OCR_WORKER` and `OCR_MODEL_DIR` in the viewer environment. A configuration query can start a local probe with synthetic pixels. New tasks in `ocr` mode require this probe to succeed before admission. `hybrid` can continue with images if the probe is pending or unavailable.

The default-on `console` Cargo feature includes this gateway. Build with
`--no-default-features --features ios-signing` to omit the console while retaining signing, or
`--no-default-features` to omit both. The `ios-signing` feature also enables gateway signing when
`console` is enabled, for browser-owned iOS 17–26 devices; the daemon still owns setup of its local
attachment. Gateway signing reads `PHONE_USE_APPLE_ACCOUNT_DIR`, `PHONE_USE_ANISETTE_URL`, `PHONE_USE_WDA_UNSIGNED` and
`PHONE_USE_DDI_URL` when configured; otherwise the console Apple account is kept in `console-apple/` under
the viewer data directory. USB access still requires a secure-context WebUSB browser, device trust/
debugging permission and the platform's normal prerequisites.

The console entry points and flows are:

| Flow | Embedded URL | Access / behavior |
| --- | --- | --- |
| Fleet | `/console/` | view and above; lists the daemon attachment and provides its “open device” link |
| Local session / live screen | `/console/session/:id` | view and above; viewer video → MJPEG → screenshot polling, without WebUSB or a capability token |
| Command / tap / type | Same session workbench | operate and above; uses `/console/api/sessions/:id/command` and the daemon allowlist |
| Local agent task start/history | Embedded local session task tab | view reads; operate creates and controls using the unchanged `/api/agent/*` model and installed host backends |
| Gateway model task start | Fleet or non-local session workbench | existing gateway model and grants; `autoConfirm` requires owner |
| Browser WebUSB connect | `/console/connect` | owner registers a browser-owned session; iOS/Android/HarmonyOS relays use the mounted API base and retain their own capability |
| Task/chat, MCP activity and device tabs | Same workbench | Reads follow session grants; mutations follow operate/owner grants |
| Apple account/setup | Device tab in `/console/connect` | owner; normal signing configuration and feature requirements apply |

For `/iphone/` static deployments the workbench/fleet navigation stays under the build's static base,
while all APIs/relays remain at the origin root as required by the existing deploy/CI proxy layout.
HttpOnly cookie credentials cannot be exported to an external MCP client: obtain a viewer token through
`phone-use viewer token` and point that client at `/console/mcp` instead. Browser-owned session capability
copying remains available for its creator.

F3a adds daemon live video for embedded `localAttached` sessions. The shared client in
`console/web/viewer-video.mjs` is bundled by Vite; its framing parser, WebCodecs decoder (H.264 description / Annex-B HEVC), cumulative
100 ms byte ACKs (at most two in flight), padding crop and rotation have one implementation.
The browser-owned iOS HEVC decoder has no viewer framing/ACK protocol, so adapting that path
would duplicate more code. No new server routes are needed.

The console tries native `/video?src=device` when advertised, then host `/video`, then `/stream`
MJPEG, then its existing screenshot polling. Unsupported codecs, refused/ended streams and
9 s first-frame timeouts advance to the next choice. Video stalls and closed MJPEG feeds are
checked through `/api/info?feed=...`. Metadata reads also have a 9 s timeout. After final fallback,
use **实时画面** to retry.
All media requests carry the session device ID in `udid` and, for fetch requests,
`X-Ictl-Device`, using same-origin cookies. Session changes/unmount abort fetches, stop ACKs,
close decoders and remove image sources. The adapter also stops if the viewer's selected device
changes. Pointer input uses the existing session command queue and its device ID/daemon
`expect_udid` fence. It maps only when measured display points match the drawn frame's aspect
ratio and native-video rotation, using the old viewer's geometry rule; display changes cancel
gestures. Standalone and browser-owned/remote sessions keep their existing behavior.

F3b adds the app and element sections to the **设备** tab for embedded `localAttached`
sessions, a system-alert notice beside the workbench, and a host-update banner. Operators read
apps/elements and launch, terminate, open URLs, tap elements or wait for text through the existing
`/console/api/sessions/:id/command` path. Each command carries `deviceId`; the gateway checks it
against the immutable attachment and the daemon checks `expect_udid`. System-app results are
merged with user apps (the daemon's two list modes are separate), deduplicated by bundle ID.
Filtering duplicate element labels preserves their occurrence in the original list for
`phone_tap_element {text,index}`. Both row taps and direct name taps are session commands.

View visitors read the existing `/api/apps` and `/api/elements` endpoints instead: the command
endpoint remains operate-only, and the viewer's `keep_locked` read semantics are preserved.
These reads, and `/api/alert` polls, carry `X-Ictl-Device`, now propagated to every daemon request
in the read, including the alert's element lookup. Alerts expose the phone's actual button labels
(including accept/dismiss choices); clicking one sends a pinned `phone_tap` session command.
No button-label heuristic automatically accepts a prompt. Mutations follow the existing role,
task/control and unknown-delivery fences. View users see disabled mutation controls. Late panel
results are discarded after the session/device changes or the panel unmounts.

The update banner is created only when `crate::mount::embedded()` and `localAttached` are true.
It reads the host's `/api/updates`, displays available/running/installed/daemon versions, guidance,
an upgrade command and release link, and checks via `/api/updates/check`. Existing server policy
is unchanged: authenticated GET, operate/owner POST; view cannot initiate checks. This is not an
owner-only endpoint. The check carries the session's device header, although it updates host
release metadata rather than operating on a phone. No host update/alert/panel requests are added
to standalone or non-local workbenches. Gateway Apple signing and browser-local WDA retry controls
are hidden for daemon attachments: they do not administer the daemon's local setup.

F3c completes the parity inventory below before F4 removes the old UI. The local agent
model and routes remain unchanged; gateway model tasks do not replace them.

F3c-1 makes the embedded local session's **任务** tab a **本机 Agent 任务** panel.
It uses installed host backends (including Claude Code, Codex and any future advertised backend)
and the viewer's existing `/api/agent/*` routes. It does not require a configured gateway model.
The gateway task model and its UI remain in fleet and standalone/non-local workbenches.
Local task confirmation, takeover and handback use the viewer's operate grant, rather than
the gateway model's owner approval grant; the server continues to enforce caller/process admission.

The local task list is polled every two seconds; task events use fetch SSE so cookies, device
headers, same-origin credentials, redirect refusal and cancellation share the embedded client.
Closing the workbench cancels subscriptions without stopping a task. Reloading reattaches from
the daemon list, including tasks started by `phone-use task run`. History is bounded to 50 browser
records per device, with deletion tombstones so daemon history does not immediately reappear.
Clear/delete affect only this browser's records. Reconciliation is an explicit human action that
reads a fresh daemon generation before POSTing `/api/reconcile`; it never runs on a timer.

F3c-2 adds **本机设备设置** to the embedded local device tab. Reads use the host's
`/api/daemon`, `/api/status` and `/api/info`; the status request now carries the device
header through to daemon admission. Only selected-device facts are rendered, and late
results are discarded after identity changes/unmount. The daemon JSON exposes explicit
profile/native/ADB/HDC facts; no persisted account or unlock credentials are sent.

Selection POSTs `/api/select` with the full device ID and `exact:true`, or `device:"auto"`.
The additive daemon `SelectDevice.exact` field defaults to false, preserving CLI/MCP name
matching; exact mode resolves only the full ID under the daemon's selection latch and never
falls back to a different phone's name. All selection failures are `not_sent/preflight`;
selection has no input delivery/readback hints. Existing selection task, control, lease and
fixed-device checks still apply. The open workbench polls the mounted fleet to follow a new
trusted local attachment (including CLI/MCP/automatic switches), updates its URL, and uses
F3a's session-change cleanup/start for media. Browser-owned and remote sessions do not follow.

Signing uses the existing `/api/sign` request timeout and reports pending/result text; retry
reads a fresh `/api/daemon` generation before `/api/wda-retry`. Both carry the original
attachment's device header, same-origin cookies and redirect refusal. The existing viewer
operate/owner grants, daemon caller admission and task fences remain authoritative. Signing
requires a configured host account; the console offers the host setup command when needed.

F3c-3 completes interaction and presentation parity. Viewer-only controls use
`crate::mount::embedded()` plus `localAttached` (the `viewer_attached()` helper).
Typing still uses the pinned session command queue; no new viewer mutation route is added.
Zoom sizes the frame in device points and leaves the canvas untransformed, so pointer coordinates
are always mapped through its actual client rectangle. Overflow scrolls instead of clipping large
screens. Browser tests exercise every zoom step, actual size and fit with exact device-point taps.

Appearance and interface-language preferences apply to the whole console, including standalone:
they only update CSS and reactive interface labels, without reloading, reconnecting or changing
standalone device commands. They reuse `ictl.appearance.v1` and `ictl.lang`; device labels, task
content and host responses retain their supplied language. Low-bandwidth controls are local-only;
the shared F3a adapter reads `ictl.lowBandwidth` on each new feed. Native HEVC quality is shared
by all viewers of that device, as in the old viewer. System theme changes and appearance changes
from other tabs update presentation. Offline demo, LAN/TLS setup and token management have the
explicit non-gating dispositions recorded below. External MCP task discovery/event projection
was already ported in F3c-1; no remaining inventory row is deferred to F3c.

## Viewer feature inventory (through F3c-3)

Historical F3c-3 audit, retained as the F4 parity record. The old UI files below were removed in F4.
Audited all `apps/cli/web/js/*.js`, `index.html` and the handlers in
`apps/cli/src/viewer/{routes,api,actions,stream,events,server,console,head,lan,tls,mcp}.rs`.
UI paths below are relative to `apps/cli/web/`; viewer routes are origin-root.
“Exists” identifies current console behavior, not an assertion of identical presentation.

| Feature | Old UI file / viewer route (handler) | Console status |
| --- | --- | --- |
| Cookie login, logout, read-only role | `index.html`, `info.js`, `screen.js`; `/login`, `/logout`, GET `/api/info` (`server.rs`, `routes.rs`, `head.rs`) | **Exists** — shared F1 auth, F2 local role grants and logout; mutations remain server-checked. |
| Local device identity, connection/readiness, dimensions and diagnostics | `device.js`, `info.js`; GET `/api/daemon`, `/api/status`, `/api/info`, `/api/devices`, SSE `/api/events` (`api.rs`, `events.rs`, `stream.rs`) | **Exists** — fleet, device tab, session health and live-screen metadata. **Ported in F3c-2** — the embedded local device tab adds foreground app, lock state, auto-unlock configured (boolean only), native/WDA setup checklist, profile status/expiry and host ADB/HDC availability. |
| Select physical daemon device / automatic selection | `device.js`, `index.html`; POST `/api/select` (`actions.rs`) | **Ported in F3c-2** — the embedded local device tab selects an exact attached ID or automatic mode; the daemon follower updates fleet and open local workbenches follow the replacement attachment, restarting media. Environment-fixed selection is disabled. |
| Local WDA signing/install and recovery retry | `device.js`, `info.js`; POST `/api/sign`, `/api/wda-retry` (`actions.rs`) | **Ported in F3c-2** — local device tab uses pinned viewer sign/install and fresh-generation recovery retry, progress/results and existing operate/owner caller admission; browser-owned Apple/setup UI is unchanged. |
| Native/host H.264/HEVC video, MJPEG, reconnect and screenshot fallback | `video.js`, `screen.js`, `info.js`; `/video`, `/stream`, POST `/api/video/ack`, GET `/api/info?feed=…` (`stream.rs`, `api.rs`, `actions.rs`) | **Exists** — F3a shared player, rotation/crop, ACKs, bounded failover, retry button and pinned media. |
| Tap, long press, swipe/drag, hardware buttons | `screen.js`; POST `/api/tap`, `/api/long_press`, `/api/swipe`, `/api/touch`, `/api/button` (`actions.rs`) | **Exists** — screen interactions and hardware toolbar through pinned session commands. |
| Type text and submit | `screen.js`, `index.html`; POST `/api/type` (`actions.rs`) | **Ported in F3c-3** — pinned `phone_type_text {text,submit}`: Input/Enter in the text field types without submitting; a separate Enter button sends empty text with `submit:true` without consuming the draft. Input-and-Enter or Ctrl/⌘+Enter types and submits. IME composition is ignored; existing role/control/queue fences apply. |
| Zoom, actual-size/fit and element hover/focus boxes | `screen.js`, `layout.js`, `index.html`; client-side geometry | **Ported in F3c-3** — embedded local fit, actual point size and 50–200% zoom; layout sizing and scroll preserve measured canvas → device-point mapping. Hovering or keyboard-focusing an element row draws a non-interactive box in device points; filtering, rereading, identity/geometry changes and row actions clear it. View visitors can inspect boxes. |
| Installed apps, system-app inclusion, search, launch/terminate | `device.js`, `index.html`; GET `/api/apps?system=…`, POST `/api/launch_app`, `/api/terminate_app` (`api.rs`, `actions.rs`) | **Ported in F3b** — device sections, merged lists/search; session tools `phone_list_apps`, `phone_launch_app`, `phone_terminate_app`; view reads use existing pinned GET. |
| Open URL / URL scheme | `device.js`, `index.html`; POST `/api/open_url` (`actions.rs`) | **Ported in F3b** — `phone_open_url` session command, existing remote tool URL policy. |
| List/filter elements, tap by name/duplicate occurrence | `device.js`, `index.html`; GET `/api/elements?filter=…`, POST `/api/tap_element` (`api.rs`, `actions.rs`) | **Ported in F3b** — structured `phone_list_elements`, original occurrence indices, `phone_tap_element`; direct-name input and pinned view reads. |
| Wait for text | `device.js`, `index.html`; POST `/api/wait_for` (`actions.rs`) | **Ported in F3b** — five-second `phone_wait_for` session command; command failures use existing console toasts. |
| System alert text and accept/dismiss/button actions | `alert.js`, `index.html`; GET `/api/alert`, POST `/api/tap` (`api.rs`, `actions.rs`) | **Ported in F3b** — foreground polling with background daemon admission, text/buttons, pinned session tap; view can read but buttons stay disabled. |
| Host update availability/check, versions, guidance, upgrade command and release link | `info.js`, `index.html`; GET `/api/updates`, POST `/api/updates/check` (`actions.rs`) | **Ported in F3b** — embedded local banner/details and checking poll; existing operate policy, no standalone host requests. **Ported in F3c-3** — bounded plain-text release-note excerpt, publisher/install channel/pin, policy, stable release/publication, successful-check/retry dates, last update outcome/detail, version mismatch/restart guidance, policy CLI hint, and copy command with manual-copy fallback. Failed checks suppress stale upgrade commands. |
| Local Claude/Codex task creation and backend selection | `tasks.js`, `layout.js`, `index.html`; GET `/api/agent/backends`, GET/POST `/api/agent/tasks` (`routes.rs`, `actions.rs`) | **Ported in F3c-1** — embedded `localAttached` task tab selects any advertised host backend and creates through the unchanged local agent API; standalone/non-local task UI stays on the gateway model. |
| Local task events/history, summaries, rerun, clear/delete local records | `tasks.js`, `state.js`, `ui.js`; GET `/api/agent/tasks/:id/events`, GET `/api/agent/tasks`, `/api/info?tasks=1`, SSE `/api/events`; browser storage | **Ported in F3c-1** — daemon list polling discovers tasks started elsewhere; device-pinned fetch SSE replays steps/confirmations/summaries. Device-scoped browser history supports rerun and confirmed clear/delete of browser records only; external owners remain visible without rerun. |
| Local task pause/resume/stop/confirm/takeover/handback and control reconciliation | `tasks.js`, `screen.js`; POST `/api/agent/tasks/:id/{pause,resume,stop,confirm,takeover,handback}`, `/api/reconcile`; agent `/api/agent/tasks/{open,finish}` (`actions.rs`, `routes.rs`, `stream.rs`) | **Ported in F3c-1** — unchanged viewer controls and caller/process checks, confirmation step IDs, device headers and fresh generation reconciliation; view is read-only and operate controls local approvals. Controls follow server events without optimistic success. |
| Local task allowed-app scope picker | `scope.js`, `tasks.js`; GET `/api/apps?system=1`, POST `/api/agent/tasks` with `apps` (`actions.rs`) | **Ported in F3c-1** — searchable installed/system App picker sends bundle IDs in `apps`; the daemon continues to enforce scope. Rerun restores the original scope and backend. |
| External MCP client access/activity | `tasks.js`, `screen.js`; `/mcp` (`mcp.rs`) | **Exists** — console MCP connection dialog/activity, mounted `/console/mcp`; local task event projection is **ported in F3c-1** in the local task tab; the MCP activity model stays separate. |
| LAN/HTTPS setup and trust | No setup panel in `index.html` / JS; host CLI and viewer transport (`lan.rs`, `tls.rs`, `server.rs`) | **CLI only — not an F4 gate** — no old setup UI to port. Use `phone-use viewer --lan --tls auto`, optionally `--lan-host NAME` or `--tls-cert CERT.pem --tls-key KEY.pem`; verify the printed certificate fingerprint and trust the certificate in the client browser/OS. The console shares the viewer listener and HTTPS transport. See [LAN/TLS trust](task-control.md#73-https-与同端口分流). |
| Token management | No token-admin panel or route in old UI; local viewer token CLI and shared auth (`auth.rs`, `head.rs`) | **CLI only — not an F4 gate** — no old token-admin UI/route. Use `phone-use viewer token`, `phone-use viewer token add NAME [--read-only]`, `phone-use viewer token list`, `phone-use viewer token show NAME [--new]`, and `phone-use viewer token remove NAME`. Local token-file access remains required; shared login/logout already exist. |
| Theme/language/text size, weak-network mode, responsive drawers, offline demo | `ui.js`, `i18n.js`, `layout.js`, `state.js`, `demo.js`, `index.html`; client-side preferences/demo; low-bandwidth GET `/api/events` | **Exists** — responsive layout and polling. **Ported in F3c-3** — persistent light/dark/system theme, standard/large/extra-large text, Chinese/English interface labels, and explicit embedded-local low-bandwidth switch (`ictl.lowBandwidth`), reconnecting the current live feed. **Offline demo: not an F4 gate** — dropped: it is a marketing simulation with canned screens/tasks, not device functionality; porting it would duplicate a simulated app and task engine. Browser fixtures cover console interaction without hardware. |
