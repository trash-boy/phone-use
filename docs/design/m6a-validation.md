# M6a 控制 fence 验收（2026-12-09）

分支 `feat/m6a-fence`，基于 M5，未 commit。本轮交付用户范围 **1：控制 fence**；范围 **2：WDA supervisor 未实施**。因此不将 execution-core.md §13.4 的整个 M6a 行标为完成。Session 保留断线关闭，TaskPhase 未重写，iOS/Android/HDC 执行内核实验开关保持默认关闭；fence 安全检查不受这些策略开关影响。

## 权限源与发送边界

`ictl-execution-core::control::ControlFence` 保存控制 phase、单调 generation、Actor/Human 持有者、在途执行和旧 contact 状态。`ControlLease` 仅能由宿主创建，不能从客户端 JSON 反序列化；`InputPermit::fenced/recheck` 连接 §5.1 接缝。MCP、命令和任务队列保存原始授权，禁止出队时用新代次重新领取权限。

网关 `Control` 的任务 owner/排队计数只负责任务准入，接管、代次、关闭和重观察以其中唯一的 fence 为准。`McpActivity` 保留事件和按 takeover ID 订阅的 waiter；原 `closed/needs_reobserve/control_generation` 改为 fence 投影。daemon 的任务 `recheck` 布尔字段删除，改读同一 fence；原 Task 状态仍负责暂停、确认和结束。

| 入口 | 授权和队列 | 原始输入前的检查 |
|---|---|---|
| MCP，包括 batch/then | `CALL_CONTROL` 固定一次工具调用的 lease；`execute_mcp_request` / `Session::work` | `execute_bound`、relay 发送前复查；执行宿主的 `InputScope` |
| `/command`、浏览器人工命令 | `run_command_admitted` 捕获 lease；HumanOwned 才可取得人工授权；HTTP 人工命令使用该 session 的 approvalToken，execution token 不得借用人控身份，管理控制 token 仍不能直接操作手机 | 相同 `execute_bound` 和 raw 边界 |
| task、fleet 每设备子任务 | `claim_task/task_job`，不绕开 Session 队列 | 相同 fence；旧任务 lease 撤销后不能派发 |
| 浏览器 iOS native/WDA | relay 控制信封派生一次可撤销输入 scope；scope 不独立授予/交还控制权 | HID 各 Down/Move/键 Down；WDA POST（连接 await 后再次检查）；CoreDevice app、剪贴板 staging |
| 浏览器 Android / HDC | 同一 relay 派生 scope，未获输入授权的观察为只读 | ADB shell spawn、scrcpy paste/key；HDC 取得发送锁后、首个命令分片前 |
| daemon，包括本机 MCP/viewer/任务 | `Tasks.fence`；scope 随 foreign actor mailbox 传递 | 相同 native/WDA/ADB/HDC 边界；Web Inspector evaluate 命令写前检查；锁后再验原 scope，后台巡检只有只读 scope |
| native node | relay grant 的可撤销 scope；关闭/取消保留输入 future 至收尾 | 相同 ADB 边界，核心关闭时也不能让旧有限输入与下一请求交叉 |
| daemon 原始 WDA bridge | 独占 fence，检查原始字节写入 | 每次 upstream 写前检查；发送过不透明字节没有逐命令/contact 回执，结束后保守 Unknown，必须人工核对 |

远程路线的执行 scope 是网关授权的撤销投影，不是第二套可自行交权的状态机。网关保留整个已派发执行的 in-flight reservation，直至真实响应或判为 Unknown；撤销通过 CANCEL 到达宿主，raw 边界阻止后续普通输入。撤销之前已进入 transport 的有限命令可以完成，不承诺撤权瞬间没有后续物理效果。连接准备 await 后重新检查；没有标准 MutexGuard 跨 I/O。

## 接管、清理与核对

- RequestTakeover 立即递增 generation，封新 AI 输入并进入 Quiescing；所有在途结束且旧 contact Released 后才进入 HumanOwned。普通 waiter 结束不是 ExecutorStopped；丢失 future/回执转 NeedsReconciliation。
- 人工交还会再次递增 generation，进入 Reobserving；旧观察不能清除它。只接受本代成功的新截图/观察/零缓存元素读取。状态查询、缓存预览和开关切回不能清除 Unknown；已返回动作的结果 Unknown 可由其后开始的有效新观察核对，执行器或 contact 未静止仍须明确核对。
- HID 离散 tap/drag/长按显式保存可能的 contact，逐段普通输入检查 fence；异常/撤销后等待独立 release。键 Down 失败也尝试 Up。旧 contact 的释放使用最后记录点；cleanup 不借用普通取消权限、不制造新 Down。daemon touch watchdog 在接管时也走真实 release 收据路径。
- 浏览器 relay 不再用 Promise.race 将取消误当收尾；下条请求等真实执行器结束。排队前已取消的请求返回 NotSent；已派发但停止/释放不明确的请求保持 Unknown。node/foreign actor 同样保留有限输入 future 和资源 pass；无输入的独立只读请求仍可结束 waiter。
- WDA/ADB/HDC 有限原子命令只认完成回执；错误文字不作为 ContactReleased 证据。WDA 即时中断、断 USB 时的物理 release **未验证**；没有因此开启 streaming_touch 或重放输入。

网关人工核对 API：`POST /api/sessions/{session}/takeover/{takeoverId|current}/reconcile`，仅 approvalToken 或管理控制方凭据可用；body 必须含当前 `generation`、`executorStopped: true` 和 `contactReleased: true`。该确认表示人已核对未知操作、停止旧执行器并确认抬手，不能用来“重试一下”。仍有在途或代次不符返回 409；成功后只进入 Reobserving，仍需新观察。MCP execution token 返回 403。

daemon 复用人工 TaskControl 通道：`id=current, action=reconcile, step=<当前 control generation>, approve=true`；任务 token/已知 agent 不可核对。`daemon/status` 的 `control` 投影给出 phase、generation、inFlight、contactHeld。核对后依然要求新观察。核对本身不发送任何业务输入。

## 测试与检查

测试先行：先加入迟到 lease、静止确认/ContactReleased、Unknown 与重新观察测试并运行，实际编译因尚无状态机接口失败；随后实现。新增真实网关入口表格测试、daemon 人工/agent 核对测试、原始写入前撤权测试、fenced InputPermit 复查和 opaque bridge 独占测试。原 P0 测试保留旧观察不可授权的断言；将“在途未结束即交权”和“Unknown 后继续写”改为更严格的拒绝/显式核对断言。

| 检查 | 本轮结果 |
|---|---|
| workspace clippy，`--all-targets -- -D warnings` | 通过；vendor 自身已有依赖警告不作为 workspace lint；未修改 vendor |
| workspace 成员 `cargo fmt` | 通过；按成员逐包选择，避免格式化 vendor |
| `cargo check --locked -p ictl-web --target wasm32-unknown-unknown` | 通过 |
| WASM build + Node 平台回归 | 见下方最终结果；使用本轮重新生成的 pkg-node，不提交生成物 |
| execution-core / iOS / HDC / WDA / node 库测试 | 通过；真机行为不由 fake 测试替代 |
| gateway / daemon / ADB 非环境阻塞测试 | 通过；下方明确列出过滤边界，不计为全量通过 |
| 完整 `cargo test --workspace --no-fail-fast` | 已运行，13 个目标未通过；socket/进程权限被沙箱拒绝及相关启动超时。旧 P0 交权预期随后修正并单独通过；没有隐藏或删除环境阻塞测试 |
| 沙箱外完整复验 | 请求被工具拒绝：`approval request failed`；没有全量全绿证据 |
| `git diff --check`、vendor 无差异、无 commit | 交付前核对 |

最终复验计数：execution-core 43、iOS 53、HDC 60、WDA 82、node 1、Web Inspector 9 项通过；gateway 134 通过、1 项原有 ignored、15 项已证实 socket 阻塞测试过滤；daemon 267 通过、8 项已证实环境阻塞测试过滤；ADB 独立 crate 默认特性测试 52 通过（workspace 的 3 项 native server socket 测试仍阻塞）。浏览器重新生成 WASM 后，Android/Harmony/iOS health/runtime 共 117 项通过；BrowserClient/runtime 34 项通过，两个组的 runtime 用例有重叠，不相加冒充独立样本。

复现命令：

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo check --locked -p ictl-web --target wasm32-unknown-unknown
cargo test -p ictl-execution-core -p ictl-ios -p ictl-hdc -p ictl-wda -p phone-use-node --lib --no-fail-fast
cargo test -p ictl-webinspector --lib
cargo test -p ictl-adb --lib -- --skip server::tests
sh browser-control/scripts/build-wasm.sh
node --test browser-control/tests/android.test.mjs browser-control/tests/harmony.test.mjs browser-control/tests/ios-health.test.mjs browser-control/tests/wasm-runtime.test.mjs
node --test browser-control/tests/browser-client.test.mjs browser-control/tests/wasm-runtime.test.mjs
cargo test --workspace --no-fail-fast
```

`cargo fmt` / `--check` 使用 `cargo metadata --no-deps` 列出的每个 workspace member，通过重复 `--package` 参数执行，未使用覆盖 vendor 的全目录格式化。

gateway 的 15 个精确 `--skip` 名称来自完整运行的失败记录，仅过滤 `model::cc_tests` 的 8 个 Unix bridge 监听用例与 `model::ocr_tests` 的 7 个临时服务监听用例；两模块其余测试照跑。daemon 精确过滤：`foreign::tests::{discovery_selection_and_dispatch_use_the_local_server, stalled_discovery_is_bounded_and_missing_server_is_quiet}`、`supervise::upkeep_tests::resign_error_follows_caller_language_without_polluting_daemon_log`、`tests::{a_resign_for_another_device_is_refused_before_signing, an_opened_task_holds_the_phone_until_its_lease_goes, no_task_opens_while_an_update_is_prepared, pin_current_keeps_its_device_over_the_socket}`、`watch::tests::unix_mock`。完整运行仍保留这些用例并如实失败；以上过滤结果不替代沙箱外全量回归。

最终 daemon 回归曾触发 `fake_shell_routes_actions_and_preserves_tasks_leases_and_selection` 栈溢出；将入口和新增 scope discovery 的大 future 装箱后，该用例单独复验及 267 项 daemon 回归均在默认测试栈通过，没有提高 `RUST_MIN_STACK` 掩盖问题。

在完整运行中还观察到工具链 `rust-objcopy` 缺少 `libLLVM.dylib` 的已有告警；未修改工具链或 vendor，也未把告警写成通过的真机证据。

## §12 条目与边界

| 条目 | 自动证据 | 真机/A 面结论 |
|---|---|---|
| I05/I06、§12.5 | Held 排斥其他原语；未收 release 前不得授人工；release 失败继续封写；raw 撤权/relay 队列测试 | 自动契约通过；USB 断开、浏览器被杀、真实 WDA release 和 pointer 生命周期矩阵未验证；U1/U2/O6c 未实施 |
| C04/C06 | Unknown 不重放；核对与新观察分两步；旧代次和旧观察拒绝；保留 Session 断线关闭 | 不提供进程重启恢复/持久未知账本（L0/O7/O8 未实施）；跨 daemon/browser 同物理设备互斥仍未验证，不宣传同时控制 |
| Q03/Q04 | 共享小型状态机；权限、追踪、投递事实分开；单次工具 lease；跨 actor 授权投影 | 不新增 Apple/Session/TaskPhase 全状态重写 |
| Q05/Q06/Q08 | 迟到不发、Unknown 封写、ContactReleased 前置、approval scope/generation、取消保留收尾测试 | 安全 fake 证据通过；物理 release 不能据源码宣称通过 |
| Q07 | 保留 M1 delivery/stage/trace/error 信封；增加 control 状态投影 | WDA supervisor 对接健康快照尚未实施；不能宣布整个 M6a/Q03–Q08 均已完成 |

本轮无设备性能分布或延迟测量，不报告虚构 p50/p95。WDA supervisor 的宿主有限退避重启、重启次数/间隔上限、runner/session 变化后能力健康 revision、退出→重启→不重放测试均留在范围 2。现有 WDA 清理仍归 worker；本轮没有加入业务输入重放。


## 任务恢复租约回归修复（2026-12-09，后续轮次）

用户提供沙箱外复验结果：上一轮 clippy、fmt、`cargo test --workspace` 全过，viewer 48/48；browser-control Node 存在 12 项真实回归。本节记录本轮增量，前面沙箱阻塞结果保留为历史，不代表用户提供的沙箱外测试仍失败。本轮继续不 commit、不做范围 2。

根因有两层：`TaskLease::valid` 用普通输入的 `ControlLease::check` 判断任务持有者，导致同代次 NeedsReconciliation 下连只读核对都报 stale；此外，观察失败经 `execute_inner` 转换为 ApiError 后，未完成的输入 reservation 被 Drop 错记为 Unknown，两个既有语言版本的“没有键盘、什么都未输入”旧响应也被当作未知投递。并不是 WDA 恢复需要推进控制 generation。

修复：

- `ControlLease::current` 只检查原 generation 和关闭状态；TaskLease 另外保留原 control 源、任务 holder ID 和 cancel 校验。普通输入继续使用 `check/start`，不能因为 holder 仍有效而越过 Unknown。
- 增加 `Admission::TaskRead`：它持有原任务 lease、在队列前后校验身份，但不携带输入授权；任务观察的 relay 信封为 `inputBlocked=true`，因此失败的纯读取不会产生普通输入 reservation，不能执行隐式解锁输入；已返回 Unknown 可由有效新观察核对。恢复/重新观察本身不推进 generation。
- 仅将已存在任务契约中两个精确的中/英文无键盘 preflight 响应补为 NotSent；有明确 failure/error 的响应不按文字猜测降级。任务焦点恢复和准入分类复用同一判断，原错误文字保留。
- 原 generation 变化、人工接管、session close、任务 cancel 仍拒绝旧任务。stop 取消并释放任务 holder；如果此前存在真正 Unknown，释放所有权不等于清除未知屏障。

### 无 socket 的 Node 对应测试

`crates/ictl-gateway/src/task_recovery_tests.rs` 使用真实 `SessionDevice → Session job queue → BrowserController → TaskLoop`，仅用 mpsc 代替 WebSocket、内存 planner 代替模型 HTTP，没有监听 TCP/Unix socket。control 层另有两项身份/写权限测试。Node 编号取用户报告，测试标题作为稳定对应依据。

| Node 场景 | Rust 测试（`tasks::tests::recovery_lease::`） | 核对内容 |
|---|---|---|
| #240、#242–#247：WDA recovery 等待 readiness / fresh observation | `same_holder_waits_for_ready_then_observes_without_advancing_generation` | 恢复等待时其它入口 409；ready 后读取；generation 不变 |
| 同组：uncertain tap、恢复观察暂时失败 | `uncertain_action_reconciles_with_fresh_observation_without_replaying` | 先失败一次恢复读取，再拿新观察；只发送一次 tap；Unknown 在有效新观察后解除，旧步骤仍 uncertain |
| 同组：初次观察不可用、成功导航后的观察不可用 | `unavailable_initial_and_post_navigation_observations_keep_the_task_lease` | 两条完整任务循环完成；recovery.attempt=1，无 stale；所有观察只读 |
| 同组：断线、异设备观察、已确认/文本未知结果 | `recovery_disconnect_foreign_identity_and_uncertain_text_preserve_their_causes` | 断线终止；identity 错误不被 stale 覆盖；确认和文本 Unknown 不重发 |
| 同组：120 秒 deadline / 两次恢复上限 | `recovery_deadline_and_episode_limit_are_not_reported_as_stale_leases` | 虚拟时钟验证真实 timeout 分支及第三次拒绝；不冒充 Node 的实际墙钟耗时测量 |
| 同组：无关错误 | `unrelated_action_error_is_not_hidden_by_lease_or_recovery_errors` | 保留原错误原因和 failed 步骤，不重发 |
| #250–#253：typing focus 四个标题 | `typing_focus_replans_only_after_fresh_observation_and_tap_in_both_languages` | EN/ZH；type→fresh observe→focus tap→observe→type；步骤 failed/succeeded/succeeded |
| 同组：blind typing / 未解决输入时 done | `blind_typing_and_unresolved_completion_keep_existing_replan_limits` | 只有一次实际 typing；4 次 planner 上限；聚焦前后 done 都不能掩盖未解决输入 |
| 同组：第二次焦点恢复失败 | `a_second_failed_focus_attempt_stops_and_explicit_unknown_is_never_downgraded` | typing/tap/typing 后保留原错误；显式 Unknown 不转 NotSent、不补 tap |
| #263：恢复期间保留 owner、stop 释放 | `recovery_retains_task_ownership_and_stop_releases_it_without_erasing_unknown` | recovering 时人工准入 409；stop 后准入释放；Unknown 仍禁写，新观察核对后新 tap 成功 |

另有 `control::recovery_lease_tests::{task_identity_survives_unknown_but_input_remains_quarantined, self_observation_preserves_generation_but_takeover_and_close_revoke_task_identity}`，分别验证身份/写权限分离以及自发观察与外部撤权的差别。

### 历史分歧已由 reviewer 裁定

前轮曾将连续 Unknown 和 #263 stop 后输入视为契约冲突。2026-12-09 用户给出裁定：恢复流程的有效 fresh observation 与重新规划即结果核对；#243 的三次 uncertain/三次模型请求预期保留。#263 改为 stop 后未观察输入 409，再截图后新输入成功。以下增量实现和验证取代前轮的保留屏障解释。

本轮验证：`cargo test -p ictl-gateway --lib recovery_lease` 12 项通过；gateway 其它无环境阻塞库测试一并运行，146 通过、1 项原有 ignored、15 项已知 socket 测试过滤。execution-core 43 项通过；workspace clippy `--all-targets -- -D warnings`、修改包 fmt 和 WASM check 通过。Node socket 集成留给用户沙箱外复验，未在本轮运行。


## 最后三项 Node 回归裁定与增量验收（2026-12-09）

本节对应用户最新报告的 Node 322 项余下 #243/#263/#196；不改 #243 预期、不 commit、不实施 WDA supervisor。此前“截图不能核对任何 Unknown”的解释已撤销。

实现把任务 holder 身份和单次输入授权进一步分开：完成回执为 Unknown 时永久取消所有旧输入授权，同一 holder/generation 不变；新任务 job 在入队时捕获当时的输入授权，不在出队时刷新。`ControlObservation` 在新观察开始前捕获 generation 与撤销 token，观察完成后在 fence 锁内核验，两者任一过期都不能解锁。已返回动作、零在途、无 held contact、无待交权且新证据核验成功时才清除 Unknown；Drop 丢失执行器收尾、旧 contact、旧代次、旧观察、身份错误、缓存预览均保持禁写。旧步骤仍 uncertain，后续模型生成的新动作与旧动作分别记账。

只读 status/daemon 在 Session 和 relay 发送边界均不携带输入授权，relay 信封强制 `inputBlocked=true`。输入被 fence 拒绝时 `/command` 返回 409，并保留 NotSent/preflight 信封和“先观察”提示。#263 的 Node 测试已改为：recovering 时 status 正常、其它写入 409；stop 后未观察 tap 409，成功 screenshot 后新 tap 200。

### 无 socket 的等价测试对应

| Node | Rust 测试 | 实际断言 |
|---|---|---|
| #243 | `tasks::tests::recovery_lease::two_recovery_episodes_replan_three_distinct_uncertain_steps` | 三次模型调用、三个坐标不同的新 tap、三个 uncertain 步骤；第三次失败保留恢复上限错误及写屏障，不重放旧动作 |
| #243 核对边界 | `uncertain_action_reconciles_with_fresh_observation_without_replaying`；core `fresh_observation_reconciles_returned_unknown_without_reviving_queued_grants`、`observation_does_not_prove_contact_release_or_complete_a_pending_handoff` | 恢复观察可先失败后成功；同代次解锁；旧输入/旧观察仍失效，contact/交权未知不解锁 |
| #263 a | `browser::tests::readonly_status_ignores_a_revoked_input_grant`；`gateway::boundary_tests::m6a_tests::m6a_http_status_bypasses_unknown_write_barrier_during_task_recovery` | 真实 relay 和 HTTP dispatch 均返回 text，输入授权为空、禁隐式输入；status/缓存预览不清除屏障，任务仍拥有控制 |
| #263 b | `tasks::tests::recovery_lease::recovery_retains_task_ownership_and_stop_releases_it_without_erasing_unknown` | 真实 SessionDevice/TaskLoop 恢复时保留 owner，stop 释放；未观察新输入 409，成功 screenshot 后只多发送一个新 tap |
| #196 请求契约 | `model::ocr_tests::provider_catalog_is_a_bodyless_get_and_selection_keeps_the_configured_model` | 使用生产目录请求 builder，无 socket 核验 GET `/v1/models`、无 body；缓存 config 与默认模型选择无需网络 |
| #196 Android 确认 | `tasks::tests::recovery_lease::android_unicode_submit_waits_for_confirmation_then_sends_once` | Android SessionDevice/TaskLoop，Unicode submit 在确认前零输入，批准后一次 type_text、两次模型调用/观察 |

### #196 请求来源：外部端口扫描（沙箱外复验已确认）

用户提供的最新沙箱外复验确认：#243/#263 已通过；#196 的无 body 请求实际为另一个本机程序的 `GET /`，User-Agent 为 `persona-ports`，Accept 为 `text/html`，Host 为 `localhost:<port>`。它扫描本机监听端口，并非网关发起的请求或 M6a 新增的模型探测；M5 没碰到只是时机差异。上一轮根据既有目录 GET 推断来源不足，现以这次外部诊断纠正。`GET /v1/models` 是合法 API，但不是此次失败的请求。

Android provider 现在只处理 `GET /v1/models`、`POST /v1/chat/completions`，其它请求在解析、断言或记录前直接 404，不进入 providerRequests。保留显式 `/api/config` 读取与严格 API 序列断言：一个目录 GET、两个 completion POST。

检查 tests 下所有自建 HTTP 服务后，给 task/model/fleet provider、模型目录认证断言及重定向计数接收端统一加入 `fixtureApiHandler` 路由过滤；共享 modelReplyHandler 原已有过滤，补充外部探测注释和测试。未发现独立 WDA HTTP 监听 fixture；browser UI 使用 Vite 的 HTTP 服务，fixture 中间件已有路径分流，非匹配路径不执行测试断言或计数。

无 socket 验证：`node --test browser-control/tests/gateway-fixture.test.mjs` 3/3 通过，覆盖 persona-ports 风格 GET /、HEAD /、未知 POST、错误 API method 返回 404且不进入解析/认证断言/计数，合法 API 按原序列处理；修改的 JS 文件全部通过语法检查。未运行 socket 集成、不 commit；本次仅修改测试 fixture 与此根因记录。

本轮验证：gateway 151 通过、1 原有 ignored、15 个既知 socket 用例精确过滤；execution-core 45/45；daemon 267 通过（8 个既知 socket 用例过滤）；ADB 独立默认特性 52/52；HDC 53/53、iOS 60/60、WDA 82/82、webinspector 9/9、node Rust 1/1。workspace clippy `--all-targets -- -D warnings`、workspace members 的 fmt check（排除 vendor）、WASM locked check、两个修改的 Node 文件语法检查通过。完整 workspace 与 Node 322 项 socket 集成本轮未运行，保留用户沙箱外复验；没有把过滤后的结果称为全量通过。

## #197 初次 Android observe 的真实回归（原 #196，外部探测过滤后）

根因定位到 `ictl-web/src/android/commands.rs` 的 `BrowserHost::render_jpeg`。gateway 对任务观察使用 TaskRead，发送 `inputBlocked=true`；AndroidRelay 正确将该值传给 AbortSignal，AndroidCommands 正确建立不可写 InputScope。Android executor 已成功取得视频帧，但 JPEG 编码调用的通用 `check()` 又执行 `input_boundary()`，因此纯读取返回 `Execution context changed`。gateway 将非 text 观察响应转为 `Observation unavailable`，发生在第一次模型请求和任何输入之前。任务 lease、控制代次与 shell 读取准入不是这次拒绝点。

修复将检查明确拆为 `check_cancelled` 和 `check_input`：JPEG 编码、像素稳定性证据、视频失败后的只读回退仅核验取消；gesture、clipboard、key Down 等输入继续同时核验取消与 fence。没有解除只读写屏障、迁移控制代次、重放动作或修改 #197 的原期望。

无 socket 证据：新增 `android.test.mjs` 的 `M6a task observation crosses the relay with a read-only grant on both Android policy paths` 使用真实 AndroidRelay、AndroidCommands 和重新生成的 WASM，只把 WebSocket 换成内存 Socket。修复前稳定返回 `kind=error, message=Execution context changed, timing=video=1x0`，修复后在 executionCore=false/true、limit=0/80 下均返回同设备新图片，随后只读 tap 仍拒绝且零 input shell。另有 `M6a read-only screenshot rendering still respects cancellation after capture` 验证取帧后取消不进入 JPEG 编码。

Rust 等价测试 `ictl-adb::tests::task_read_only_observation_does_not_require_or_grant_input_on_either_policy_path` 在 InputScope::read_only 下验证两个策略的观察/元素返回，随后原始输入仍被拒绝。它同时确认共享 Android executor 的读取路径本身不要求输入授权；真实 WASM BrowserHost 的误拦截由上述 Node 测试直接覆盖。

本轮检查：重新构建 WASM；`node --test tests/android.test.mjs` 107/107，ADB 默认特性 Rust 库测试 53/53；workspace clippy `--all-targets -- -D warnings`、workspace fmt check（不包含 vendor）、locked WASM check 通过。#197 的 socket 集成仍留给沙箱外复验；未 commit，未实施 WDA supervisor。
