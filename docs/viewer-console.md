# Viewer and gateway console

`phone-use viewer` serves the existing viewer at `/` and the gateway fleet console at
`http://127.0.0.1:8200/console/`. Both use the same listener, including LAN HTTPS, and the same
login. Open the link from `phone-use viewer token`, then visit `/console/`. Opening the console
without a login shows the viewer login form; its API returns 401 without credentials.

Build the console assets from this checkout:

```sh
cd browser-control
npm ci && npm run build
cd ..
phone-use viewer --console-dir browser-control/dist
```

`--console-dir PATH` overrides `PHONE_USE_CONSOLE_DIR`. Without either, the viewer looks for a
`console/` directory next to its executable, then `/usr/share/phone-use/console`. Copy the whole
`dist/`, including its `assets/` directory. If assets are missing, `/console/` explains these steps;
the old viewer remains available. Assets are separate from the native binary.

New Vite builds default to a relative base (`./`), so JavaScript, CSS, lazy imports and wasm resolve
under `/console/`. Served HTML includes a mount-aware `<base>` so standalone SPA paths such as
`/console/` also resolve relative assets correctly. Rebuild old assets that used an absolute `/` or `/iphone/` base. The existing CI
`WEB_BASE=/iphone/` / Vite `--base=/iphone/` builds remain valid for their standalone deployment;
use the default relative base or `WEB_BASE=/console/` for viewer assets. The viewer injects an
embedded-console marker into its HTML. `ictl-web::mount` and the shared JS `web/mount.mjs` resolve
all fleet, workbench, session, media, MCP and relay URLs through the same mount policy. Embedded
requests use `/console/api/*`, `/console/mcp` and `/console/device/ws` (or `/console/ios/device/ws`);
no empty Bearer header overrides the viewer cookie. Static `WEB_BASE=/iphone/` is deliberately
independent: it changes page/assets paths, while APIs and relays keep their origin-root paths.
WebUSB adapters preserve explicit remote API bases as well as the viewer mount. Standalone `/console` still uses origin-root `/api/*` and its
existing token login. The embedded gateway API, MCP and relay routes all live under `/console/`;
generated relay and attachment URLs include that prefix and the actual viewer HTTP/HTTPS transport.
Proxy headers cannot override the transport. `/api/*` and `/mcp` still belong to the old viewer.

The gateway receives the very same `Arc<ictl_auth::Auth>` as the viewer, including cookie scope,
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

For other hosts, `ictl_gateway::Embedded::start(EmbeddedConfig)` takes explicit gateway/model settings,
shared auth and an external base path. `router()` returns an axum router relative to `/`; the host strips
its mount prefix. `attach(identity)` returns byte channels and a session ID; run a relay backend against
them, retaining the attachment handle until it ends. `detach().await` releases the device namespace and
waits for cleanup; dropping the handle cancels it. `close().await` closes all sessions. The standalone
binary still builds its configuration from environment variables and uses the same gateway internals.
The library does not depend on `phone-use`. Embedding does not warm OCR or require Python at startup;
model/OCR settings are supplied by the host (the viewer reads existing model environment settings), and
OCR is only needed if an OCR task is requested.

The default-on `console` Cargo feature includes this gateway. Build with
`--no-default-features --features ios-signing` to omit the console while retaining signing, or
`--no-default-features` to omit both. The `ios-signing` feature also enables gateway signing when
`console` is enabled, for browser-owned iOS 17–26 devices; the daemon still owns setup of its local
attachment. Gateway signing reads `ICTL_APPLE_ACCOUNT_DIR`, `ICTL_ANISETTE_URL`, `ICTL_WDA_UNSIGNED` and
`ICTL_DDI_URL` when configured; otherwise the console Apple account is kept in `console-apple/` under
the viewer data directory. USB access still requires a secure-context WebUSB browser, device trust/
debugging permission and the platform's normal prerequisites.

The console entry points and flows are:

| Flow | Embedded URL | Access / behavior |
| --- | --- | --- |
| Fleet | `/console/` | view and above; lists the daemon attachment and provides its “open device” link |
| Local session / live screen | `/console/session/:id` | view and above; viewer video → MJPEG → screenshot polling, without WebUSB or a capability token |
| Command / tap / type | Same session workbench | operate and above; uses `/console/api/sessions/:id/command` and the daemon allowlist |
| Gateway model task start | Fleet or session workbench | operate and above; needs a configured, available model backend; `autoConfirm` requires owner |
| Browser WebUSB connect | `/console/connect` | owner registers a browser-owned session; iOS/Android/HarmonyOS relays use the mounted API base and retain their own capability |
| Task/chat, MCP activity and device tabs | Same workbench | Reads follow session grants; mutations follow operate/owner grants |
| Apple account/setup | Device tab in `/console/connect` | owner; normal signing configuration and feature requirements apply |

For `/iphone/` static deployments the workbench/fleet navigation stays under the build's static base,
while all APIs/relays remain at the origin root as required by the existing deploy/CI proxy layout.
HttpOnly cookie credentials cannot be exported to an external MCP client: obtain a viewer token through
`phone-use viewer token` and point that client at `/console/mcp` instead. Browser-owned session capability
copying remains available for its creator.

F3a adds daemon live video for embedded `localAttached` sessions. The shared client in
`browser-control/web/viewer-video.mjs` is bundled by Vite and inlined into the old viewer by
`build.rs`; its framing parser, WebCodecs decoder (H.264 description / Annex-B HEVC), cumulative
100 ms byte ACKs (at most two in flight), padding crop and rotation have one implementation.
The browser-owned iOS HEVC decoder has no viewer framing/ACK protocol, so adapting that path
would duplicate more code. No new server routes are needed.

The console tries native `/video?src=device` when advertised, then host `/video`, then `/stream`
MJPEG, then its existing screenshot polling. Unsupported codecs, refused/ended streams and
9 s first-frame timeouts advance to the next choice. Video stalls and closed MJPEG feeds are
checked through `/api/info?feed=...`. Metadata reads also have a 9 s timeout. After final fallback,
use **实时画面** to retry; the old viewer retains its existing bounded retry policy.
All media requests carry the session device ID in `udid` and, for fetch requests,
`X-Ictl-Device`, using same-origin cookies. Session changes/unmount abort fetches, stop ACKs,
close decoders and remove image sources. The adapter also stops if the viewer's selected device
changes. Pointer input uses the existing session command queue and its device ID/daemon
`expect_udid` fence. It maps only when measured display points match the drawn frame's aspect
ratio and native-video rotation, using the old viewer's geometry rule; display changes cancel
gestures. Standalone and browser-owned/remote sessions keep their existing behavior.

The rest of F3 remains separate: the viewer's element/app/alert panels, local agent tasks,
update checks and LAN/TLS setup UI have not moved to the wasm console. F4 will retire the old UI only
after that work; this change keeps its routes and task model intact.
