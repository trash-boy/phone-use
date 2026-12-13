# Release branches and VPS deployment

Push a branch named `release-*` containing these workflow files to run Rust checks, browser regressions, deployment tests, a production Docker build and automatic VPS deployment. Main, other branches, PRs and version tags do not trigger app CI or deployment. Documentation publishing is independent.

```bash
# Start from the application version you intend to ship, including the CI changes.
git switch -c release-20261112
git push -u origin release-20261112
```

The CI workflow calls the browser and release reusable workflows. Only after every check succeeds does it build `console/Dockerfile` for Linux amd64 with `WEB_BASE=/iphone/`. It smoke-tests the resulting container before pushing `ghcr.io/trash-boy/phone-use:sha-<commit>` and deploys the immutable `@sha256:...` reference. Never use the unrelated root `docker/Dockerfile` as the web deployment image.

Runs are serialized under `release-vps-production` without cancelling a running deployment. GitHub concurrency retains at most one pending run; a newer push may replace an older pending run. Active runs finish. A server-side file lock also prevents two CI deploy programs from changing the stack simultaneously.

## Provisioned deployment access

Repository Secrets:

| Secret | Purpose |
| --- | --- |
| `VPS_HOST` | VPS SSH hostname/address |
| `VPS_PORT` | SSH port |
| `VPS_USER` | Existing deployment account |
| `VPS_SSH_KEY` | Dedicated ed25519 private key restricted to this deployment entry point |
| `VPS_KNOWN_HOSTS` | Pinned SSH host public key, obtained over the existing trusted connection |

The `vps-production` GitHub environment allows only branch deployments matching `release-*`. Image publishing uses `GITHUB_TOKEN` with `packages: write`; deployment uses a separate job token with `packages: read`. No personal GHCR token is required. The package is linked to this repository through its OCI source label. Keep the package accessible to this repository's Actions token.

The VPS runs a root-owned copy of `deploy-vps.py` at `/usr/local/libexec/phone-use-deploy-vps.py`. The dedicated public key is appended to the deployment user's `authorized_keys` with `restrict` and a forced command:

```text
restrict,command="sudo -n /usr/bin/python3 -I /usr/local/libexec/phone-use-deploy-vps.py" ssh-ed25519 <public-key> phone-use-github-actions-deploy
```

The deployment account must already be permitted to invoke that command through noninteractive sudo. The key does not permit an interactive shell, forwarding, a PTY, SCP or arbitrary remote commands. The entry point reads JSON on stdin and accepts only a `release-*` branch, a commit SHA, an Actions run identity and this repository's image digest. Its GHCR token is used through a temporary Docker config that is removed after pull. Never place real keys, tokens or server environment files in Git.

When updating `deploy-vps.py`, also update the root-owned server copy over the administrator connection after reviewing and testing it. The release job deliberately cannot replace its own privileged entry point.

## Upgrading the gateway from 0.6.0

The source directory is now `console/`. From the repository root build with `docker build -f console/Dockerfile .`.
After pulling into an existing checkout, move your local `.env` and any host-managed `.runtime` from the old
`browser-control/` directory **only if** the new paths are empty. Do not commit either directory's local state.
If using the bundled Compose file, check `docker compose ls` first: keep the existing Compose project name
(`docker compose -p <existing-project> -f console/compose.yaml …`) to retain the `signing-state` volume and
avoid starting a second stack. If using an independent stack definition, retain its existing mounts.

- Update service commands, `GATEWAY_BIN`, `RUST_GATEWAY_BIN` and any Compose `command` override from `iphone-control-gateway` to `phone-use-gateway`. The new image already uses this command. Its unsigned WDA lives at `/usr/share/phone-use/WDA-unsigned.ipa`. Remove an old `ICTL_WDA_UNSIGNED` override if you use the bundled copy, or set `PHONE_USE_WDA_UNSIGNED` to your custom mount.
- New installations use `/opt/stacks/phone-use`. If only `/opt/stacks/iphone-control/compose.yaml` exists, the deploy script continues to use that stack. Use its directory in the rollback commands below. Keeping the same Compose project and volume names preserves the runtime data and signing state.
- The two optional bridge templates assume the host runtime directory is `/srv/containers/phone-use`. For an existing bind mount, retain the host path from your Compose file in both `--socket` and `--work-dir` when installing the templates. The container still uses `/app/.runtime`.
- The separate local daemon Compose file defaults to `phone-use:local` and container `phone-use`. Existing `IMAGE` and `CONTAINER_NAME` settings remain effective. Keep the service key `iphone` and the existing `DATA_DIR` when upgrading.

## Deployment and rollback

The server preserves `/opt/stacks/phone-use/compose.yaml`, `.env`, environment overrides, the runtime bind mount, Nginx, resource limits and log settings. It replaces only the single control image reference, verifies the OCI revision and running image ID, and checks local/public HTML, config JSON and rejection of unauthenticated session creation. It never creates a phone session or executes phone actions during health checks.

Before restart, it saves the previous Compose and deployment record under `/opt/stacks/phone-use/ci-deployments/<run-id>-<attempt>/`. Restart or health failure restores the previous Compose and restarts the previous service. Rollback failure is reported as a failure requiring administrator attention. An application restart disconnects active browser/phone sessions; signing state and runtime data remain mounted.

Successful deployment records the source branch, commit, exact image, previous image, timestamp and rollback path in `/opt/stacks/phone-use/deployment.json`. Actions also prints this record without credentials. Images are not pruned automatically, so the prior image remains available for rollback.

For manual rollback, use the administrator connection and restore the `compose.before.yaml` named by the deployment record, then run:

```bash
sudo docker compose -f /opt/stacks/phone-use/compose.yaml config --quiet
sudo docker compose -f /opt/stacks/phone-use/compose.yaml up -d --no-build --pull never control
```

Avoid deploying concurrently through another administrator tool. CI detects Compose changes during its image pull and aborts rather than overwriting them. Manual deployment tooling should honor the same `.ci-deploy.lock` file.

## Gateway authentication

| Environment | Purpose |
| --- | --- |
| `CONTROL_ACCESS_TOKEN` | Required bootstrap owner; existing Bearer clients keep working. Never copied into the named-token file. |
| `GATEWAY_TOKENS_FILE` | Optional full path to a persistent named-token JSON file (same format as viewer tokens); mount its directory read/write so atomic replacement and the adjacent lock work. Missing files start with no named tokens. |
| `GATEWAY_COOKIE_SECURE` | `true`/`1` or `false`/`0`. Set `true` behind a TLS proxy. Defaults to true for non-loopback `HOST` or HTTPS `PUBLIC_BASE_URL`, false for loopback HTTP. Forwarded headers are not trusted for this decision. |
| `ALLOWED_ORIGINS` | Exact comma-separated HTTP(S) origins. Also supplies accepted login/cookie Host authorities. Keep this aligned with the public console URL. |
| `PUBLIC_BASE_URL` | External URL for relay links; its authority also permits login Host. Its origin must be in `ALLOWED_ORIGINS` for browser writes. |
| `HOST`, `PORT` | Listen address and port; default `127.0.0.1:8787`. Port scopes the session cookie. |

Run token commands with the same `GATEWAY_TOKENS_FILE` as the service (or in the same `.env` directory):

```bash
phone-use-gateway token add admin
phone-use-gateway token add operator --operate
phone-use-gateway token add wall --read-only
phone-use-gateway token list
phone-use-gateway token show wall
phone-use-gateway token show wall --new
phone-use-gateway token remove wall
```

`list` prints names/roles/creation times, never secrets. Only explicit `add`/`show` output reveals a token, before
server event logging starts. Keep that output private. Files use 0600 permissions, locked updates and atomic writes;
changes and removals take effect on subsequent authentication without restart. Removing the last named owner is
allowed because the required bootstrap owner remains available.

`GET /login` and `POST /login` provide shared cookie login. Cookies are HMAC values scoped to the gateway/port,
HttpOnly, `SameSite=Strict`, and last 30 days in the browser. Token rotation/removal revokes them. Cookie writes
require an allowed Origin; wrong form and global Bearer logins share a limit of 20 per rolling minute, and valid credentials still work
after the limit. The existing console token-in-browser-memory/opt-in-localStorage login remains unchanged in F1;
its UI still uses its existing token gate. Cookie authentication is available to same-origin HTTP clients.
Owners retain the pre-F1 global credential grants: session list/registration, Apple services, global MCP/fleet
tasks and existing frame/task/approval overrides. Operate tokens use global MCP, fleet task creation and task stop;
view tokens read only the fleet and cached frames. All roles, including owners, still need scoped capabilities on
session-only routes (commands, state/screens/previews, WDA packages, pinned MCP, task/message creation/instruction,
uploads and session deletion). Operate tokens cannot confirm actions or enable fleet `autoConfirm:true`. The
existing takeover `resume` resolves human approval and requires an owner or the session approval capability.
Role grants and scoped session capability rules are listed in the
[architecture auth table](../docs/design/platform-neutral-architecture.md#phase-f--one-console-one-auth-decided-2026-12-11).
The proxy must preserve the public Host and must not log Authorization, cookies, login bodies or relay query strings.

## Host planning bridge

Build the binary on the host with Cargo. Both service templates use the same executable with different socket paths and provider flags. For an existing installation, stop the old bridge before starting its replacement on that socket. Update the unit and its executable together. Keep the existing work directory, service account, and socket mount. `phone-use-agent-bridge --check --socket /absolute/path/to/bridge.sock` probes the service without calling a model.

Give each bridge its own absolute `--work-dir`, initially empty. It remains the CLI working directory. Use a trusted parent and a local filesystem supporting exclusive directory locks; the work directory must be owned by the service account, not a symlink or writable by other users (recommended `0700`). The bridge holds the lock through shutdown. After a crash it removes only verified inputs from its private `0700` request directories, checking the ownership record, file identities and permissions. Do not share the account or directory with untrusted writers.

**Upgrading an existing work directory:** Stop the old bridge and its children first; older versions do not take this lock. The previous Rust bridge left no ownership records. A restart tolerates its `.system-XXXXXX.txt` and `.request-XXXXXX/` layout (six alphanumeric characters, same owner, single-link `0600` files, only expected image names in non-writable-by-others request directories) but never reuses or deletes those inputs. They may contain private data. Empty remnants from interrupted setup can also remain. Unexpected entries, links or damaged records can prevent startup. Inspect leftovers while stopped and move them to a protected location for manual review, or configure a new empty directory; do not delete files by prefix.

### Claude Code

The gateway uses the host Claude Code CLI by default. Magpie/OpenAI-compatible endpoints require explicit `LLM_BACKEND=openai`. CC plans one action from the current screenshot and bounded task history. The Rust task loop still owns the phone lease, command validation, confirmation, cancellation, and execution. CC has no built-in tools or native phone socket access. Model errors never fall back to another provider.

The Rust `phone-use-agent-bridge` executable runs as the host account already authenticated with CC. It exposes only a mode-0600 Unix socket, under the runtime directory already shared with the container. It does not expose a TCP port or copy the host's credentials into the image. A disconnected planning request terminates its CC child process group. Requests, responses, duration, and concurrency are bounded.

For the default bridge template, the host socket is `/srv/containers/phone-use/cc/bridge.sock`; the container sees `/app/.runtime/cc/bridge.sock`. With `LLM_BACKEND` unset, the gateway always selects CC, even if the socket is missing. Set `LLM_BACKEND=cc` to document this choice, or `LLM_BACKEND=openai` to explicitly enable the old endpoint. An unavailable bridge reports “Claude Code 暂不可用” and never falls back. `CC_MODEL` defaults to `sonnet`, and `CC_MODELS` defaults to `opus,sonnet,haiku`. A custom `CC_SOCKET` must be absolute. Restart the gateway after changing backend settings. The bridge can start after the gateway. `/api/config` reports the chosen backend and checks bridge health; authentication and model availability require a real planning request to verify.

Start the bridge with an explicit CLI path and a dedicated working directory, for example:

```bash
cargo build --locked --release -p phone-use-agent-bridge
target/release/phone-use-agent-bridge \
  --socket /srv/containers/phone-use/cc/bridge.sock \
  --work-dir /srv/containers/phone-use/cc/work \
  --claude-bin /absolute/path/to/claude
```

The CLI must support print mode, stream-json input/output and the tool/settings isolation flags used by the bridge. It uses the host account's existing CC authentication/provider environment. Authentication injected only into an interactive runner is not automatically available to systemd: verify login in the service account's environment or provide the existing provider settings through the protected service environment file. Never copy runner-internal credentials into that file. No API key belongs in Git or in this command. A successful health response establishes bridge availability; it does not prove model billing/authentication works.

`deploy/phone-use-cc-bridge.service` is an optional systemd template with this VPS's paths. Review its user, executable and environment file before explicitly installing it. Hardening: `NoNewPrivileges=true` and `MemoryMax=` (3G for CC, 4G for Codex). CI does not install services, modify server-owned Compose/environment files, or grant host access. Operator follow-up (not performed by this code change): install and start `deploy/phone-use-cc-bridge.service`, set `LLM_BACKEND=cc` in the server environment, remove `LLM_BASE_URL`, `LLM_MODEL`, `LLM_API_KEY`, and restart the gateway. Service installation requires administrator access. Removing the socket cannot enable OpenAI. Claude processes retain memory per connection, expire after 5 idle minutes, and restart after 40 steps or a model/rules change; up to 64 sessions are retained with LRU eviction. Cancellation kills the process group and drops the session; the next turn starts with full gateway history.

System prompts larger than 32 KiB are passed to the CLI through a temporary mode-0600 file in the work directory (`--system-prompt-file`), removed with its process, instead of argv.

### Codex agent planner

`LLM_BACKEND=codex` plans with the host Codex agent instead of a model endpoint. The same `phone-use-agent-bridge` binary runs with `--codex-bin`. By default (`--codex-mode app-server`) it keeps one long-lived `codex app-server` over stdio JSON-RPC (about 1.9 s per step); `--codex-mode exec` instead runs a `codex exec` turn per step. Either way Codex runs in a read-only sandbox (`approval_policy="never"`) with its tool-providing features disabled, `--codex-model`/`--reasoning-effort` (default low) select the planning model, and the bridge keeps one Codex thread per gateway session, resuming it for later steps and tasks of the same phone connection. The agent's own conversation memory therefore spans the connection; a lost thread falls back to a new one with the full rules. Screenshots are written to a per-request directory under the work directory and removed afterwards. Codex uses its own `~/.codex/config.toml` model and provider; `CODEX_MODELS` (default `default`, meaning the CLI's configured model) and `CODEX_MODEL` select `-m`. The host socket is `/srv/containers/phone-use/codex/bridge.sock` (container: `/app/.runtime/codex/bridge.sock`, override with `CODEX_SOCKET`). `deploy/phone-use-codex-bridge.service` is the matching systemd template. Unlike CC, the Codex backend is never selected automatically: set `LLM_BACKEND=codex` and restart the gateway.

A session's thread is rotated (a fresh thread with the full rules and content) after 30 turns, so accumulated screenshots do not grow its context without bound. With the app-server, a timed-out or disconnected turn is interrupted and the bridge waits up to 3 s for it to end before the thread is used again; if it does not end, the session starts a fresh thread. Only events carrying the current turn's id are taken as its reply. Threads that no session uses any more (closed, evicted beyond 64 sessions, rotated, abandoned, or sessionless) are unsubscribed and archived on the app-server, best effort. The app-server is stopped after 30 minutes without requests and restarted after it has started 200 threads, only while no request uses it; the next request starts a new one, and sessions then begin fresh threads.

#### Bridge HTTP contract

All requests are HTTP/1.1 over the Unix socket, one request per connection, JSON bodies.

Upgrade the host bridge before enabling large gateway image requests or using `[1m]` model aliases. Both sides validate the complete bridge model name at up to 200 ASCII characters. Names start with a letter or digit and support letters, digits, `._:/-` and an optional trailing `[1m]`. This check cannot verify provider support.

The `/plan` body limit is 48 MiB of serialized JSON, including Base64 padding, up to six references totaling 20 MiB before encoding and up to two copies of the 6 MiB phone image for full and follow-up content. The gateway checks the serialized size before sending. The bridge reserves capacity before buffering a plan. Health and session close use separate small request limits.

On a cancelled or timed-out `turn/start`, the Codex bridge keeps the response route open for the interrupt grace period (3 seconds by default). A late turn ID allows a targeted interrupt. Only the matching completion or a rejected start confirms that work ended. Otherwise the bridge retires the process, lets already active leases finish, and starts a fresh process for subsequent plans.

- `GET /health` → `200 {"ok":true}`.
- `POST /plan` with `{"model","system","content":[blocks],"session":<id or null>}` → `200 {"reply":{...}}`. Optional fields, ignored when absent:
  - `deadlineMs` (non-negative integer): the caller's remaining budget for this call. The bridge answers within `min(90 s, deadlineMs/1000 − 2 s)`, or `504` at once when less than 1 s would remain. A failed follow-up turn (`502`) falls back to a fresh thread only when at least 20 s of that budget remain; otherwise the `502` is returned. Without `deadlineMs`, each attempt gets the full 90 s, as before.
  - `followUp` (nonempty list of blocks, same shape as `content`): a compact delta (current observation and last step result). Both planners send it instead of `content` when continuing an existing conversation; a first turn, a rotated conversation, newly attached reference images and the fresh-thread fallback use the full `content`.
  - Invalid optional fields are rejected with `400`.
- `POST /session/close` with `{"session":"<id>"}` → `200 {"ok":true}`, also for unknown sessions; `400` for a missing or invalid id. Codex forgets the session's thread, lock and turn count, and unloads the thread from the app-server (best effort). Claude kills the session process and releases its cached state.

## NAS naming migration

For an existing NAS installation, see [the migration and rollback guide](nas-migration.md).
The preview is read-only. Migrate acceptance first and approve production separately.
Do not mix a name-only migration with a version upgrade or a change to volume paths.
