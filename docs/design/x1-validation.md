# X1：跨 A/B 交互安全增量

2026-12-09；`feat/x1-interaction-safety`，基于 U1；不 commit。先完成以下覆盖审计，再补缺口。统计单位是六项要求 × 六条路线，共 36 格；“已”只表示现有有限能力的自动契约已有证据，不代表真机 Pass。native/WDA/HDC/Android 内核开关仍默认关闭，U2 实时流未开放。

## 变更前覆盖审计（保留，不用新增实现倒填）

| X1 要求 / §12 | iOS native | iOS WDA | daemon iOS | Android native/WASM | HDC | 浏览器 A 面 |
|---|---|---|---|---|---|---|
| ContactGuard/CleanupPermit，显式 await，不靠 Drop；I05/I06 | 部分 N1：search 有，guard 无身份状态 | 已 W1：有限 actions 含 Up，无 live touch | 部分 D1：复用 guard，native 原语同 N1 | 已 A1：独立 UP，发送前隔离 | 已 H1：有限回执，未知拒绝；无独立 Up 能力 | 部分 B1：离散取消不制造 Up，完整生命周期交叉表缺失 |
| release 优先级、500ms→Unknown、fence 禁写、不重放；Q05/Q06/Q08 | 部分 N1/F1：串行收尾有；Unknown 观察清屏障需补 | 已 W1：原子在途先结束，未知隔离 | 部分 D1/F1：同前项 | 已 A1：在途回执→独立 UP；开关回切不解禁 | 已 H1：未知不合成补偿动作，回切不解禁 | 已 B1：清队列/Unknown 阻止迟到 reply 恢复 |
| 吸附/回弹序列，不按请求位移，250ms窗+两次小探测；I09/I10/C01/C02 | 已 S1/N2 | 已 S1/W2 | 已 S1/D2 | 已 S1/A2 | 已 S1/H2 | 已 B1：只展示远端像素，不合成手机回弹 |
| 跨快照 TrackId 歧义拒绝、去重、epoch/几何失效；V06/V07 | 部分 N2：唯一候选/邻居，仍可误归并重复行 | 部分 N2/W2：同策略，无短期 TrackId | 部分 D2：同投影，无短期 TrackId | 部分 A2：最长文本 overlap，缺歧义标记 | 部分 H2：重复行拒绝，短期关联缺失 | 已 B2：稳定 scoped key/歧义排除，恢复不恢复输入 |
| 同一 fixture 驱动所有后端的原语取消/乱序表；Q05/Q06 | 缺失（各自 N1 测试） | 缺失（各自 W1 测试） | 缺失（各自 D1 测试） | 缺失（仅 Android 内共享 A1/A2） | 缺失（各自 H1 测试） | 缺失（各自 B1 测试） |
| 浏览器生命周期→停止普通输入→收尾/Unknown→交权矩阵；I05/I06/V07/Q08 | 部分 N1：无页面矩阵 | 部分 W1：无页面矩阵 | 部分 D1：宿主取消，未矩阵化 | 部分 A1：Abort/UP，未矩阵化 | 部分 H1：Abort/有限回执，未矩阵化 | 部分 B1：监听器齐，缺全部触发×派发阶段测试 |

合计：**14 已覆盖、16 部分、6 缺失**。本轮只处理后两类。Android native/WASM 使用同一个 Rust executor，另跑真实 Node/WASM 适配，不把 native 编译当 WASM 执行证据。

### 审计证据（行号为审计时位置，测试名可搜索）

- N1 `crates/ictl-execution-core/src/gesture.rs:44`、`crates/ictl-ios/src/native_backend.rs:141`；`cancel_at_each_search_contact_boundary_finishes_only_with_up`、`cleanup_has_its_own_500ms_budget_after_cancel`（`m3_tests.rs:238/259`）。HID 在 `crates/ictl-device/src/hid.rs:256` 显式 release；Drop 不承诺异步收尾。
- W1 `crates/ictl-ios/src/execution.rs:48`；`m3_cancelled_atomic_wda_scroll_awaits_up_and_never_sends_next_input`、`m3_unknown_wda_scroll_is_not_retried_and_blocks_further_input`（`wda/tests.rs:808/830`）。
- D1 `crates/ictl-daemon/src/core/ios.rs:531/555`；`m4_cancel_waits_for_atomic_up_and_sends_no_target_or_restore_swipe`、`m4_unknown_release_blocks_legacy_text_and_touch_too`（`core/ios/tests.rs:341/368`）。native USB/HID 完整假握手未覆盖，不能按 WDA 证据冒充。
- A1 `crates/ictl-adb/src/gesture_execution.rs:285/327`、`crates/ictl-web/src/android/commands.rs:146/150`；`long_press_cancel_awaits_up_and_unknown_never_replays`、`an_embedding_host_that_drops_inflight_input_cannot_start_another_gesture`（`gesture_tests.rs:46/277`）；Node `android.test.mjs` 的 cancelled gesture / UP timeout 用例。
- H1 `crates/ictl-hdc/src/execution.rs:859`；`m5_cancel_awaits_atomic_click_and_unknown_blocks_flag_rollback`、`m5_host_cancel_handle_is_consumed_per_operation`（`tests.rs:1165/1221`）。没有可验证独立 Up，故 Unknown 保持禁写，不能要求 fake 伪造成功释放。
- F1 `crates/ictl-execution-core/src/control.rs:289`；`fresh_observation_reconciles_returned_unknown_without_reviving_queued_grants`、`observation_does_not_prove_contact_release_or_complete_a_pending_handoff`（`control_tests.rs:5/25`）。首个测试把 ReleaseUnknown 当普通结果未知，存在释放语义缺口。
- S1 `crates/ictl-execution-core/src/scroll.rs:35/52`；`snap_and_rebound_transients_are_neither_new_rows_nor_end`、`rebound_to_origin_requires_repeated_probes_and_new_content_resets_end`、`end_requires_landed_content_and_two_small_probes_within_scroll_limit`（`m3_tests.rs:363/376/351`）。
- N2 `crates/ictl-ios/src/execution.rs:237/256`；`reused_label_is_ambiguous_and_front_or_geometry_change_invalidates_fingerprint`；旧 `scroll.rs:80` overlap 会按重复文本猜归并。
- W2 `crates/ictl-ios/src/wda/tests.rs:655` `m3_scripted_scroll_search_and_collect_preserve_legacy_results`，页面共享 N2。
- D2 `crates/ictl-daemon/src/core/ios/tests.rs:456` `m4_native_shared_backend_uses_m3_ax_and_scroll_expectations`，共享 N2/S1。
- A2 `crates/ictl-adb/src/gesture_execution.rs:89/108`；`shared_native_wasm_scroll_snap_rebound_identity_and_legacy`（`gesture_tests.rs:135`；`tests/fixtures/m2b-gesture.json`）。
- H2 `crates/ictl-hdc/src/execution.rs:304/320`；`m5_scroll_waits_out_rebound_and_preserves_duplicate_rows`、`m5_scroll_preserves_ambiguous_rows_and_refuses_changed_window_context`（`tests.rs:1301/1415`）。
- B1 `crates/ictl-web/src/interaction/safety.rs:215`、`ui/screen.rs:116/290`；`browser-control/tests/u1-interaction.test.mjs` 的 `cancel paths clear local Down, queue and cannot revive on pointerup or late reply`；`frozen_geometry_clamps_only_after_a_valid_press`。此时并非真实 DOM 生命周期矩阵 Pass。
- B2 `docs/design/u1-validation.md` PR 2 key 修订；`browser-control/tests/u1-continuity.test.mjs:6` `reading anchors use identity then nearest surviving predecessor, never a foreign task scrollTop`，Rust scoped key 测试；Chrome DOM 仍未验证。

## 补缺工作与验证

### 先失败，再实现

- `x1_release_unknown_requires_explicit_reconciliation_even_on_first_input` 在旧 fence 上实际失败：新观察错误地返回 true。`x1_release_timeout_is_unknown_and_preserves_possible_delivery` 实际失败：释放挂起后仍是 Sent。修正后 release 失败/超时累计为 Unknown，`result` 不再成功，fence 记录可能仍持有旧 contact，普通观察不能解禁。
- iOS `x1_collection_refuses_ambiguous_cross_snapshot_rows` 实际失败：重复匿名行被正常归并。新增共享 identity 后拒绝；后来又先复现两个设备的候选 TrackId 相等，再将 context 纳入 TrackId，禁止跨设备/窗口/几何/控制代次别名。
- 新增 `AmbiguousIdentity` 内部结果；Android/HDC 继续使用兼容的 `CONTEXT_CHANGED` 错误码，iOS 说明元素身份有歧义。不会用序号、label 或同一槽位猜归并/点击。
- 首次整体回归发现泛化所有旧 `Unknown` 会破坏 U1/M6a 的有限动作恢复。现区分 legacy `Unreported` 与机制明确报告的 release Unknown：前者保持原来的新观察恢复（已有 Held 仍不能清），后者在原有 error.reason 中携带 `contact_release_unknown`，必须可信宿主核对，再新观察；没有增加协议栈或新工具。原任务恢复和关闭开关的 supervisor 测试保持原断言通过。目标 NotSent 与已滚动的 side-effect Sent/Unknown 独立保留，fence 累计两者。

### 补缺后的实现/测试证据

| 范围 | 新证据及限制 |
|---|---|
| guard / permit / I05/I06 | `crates/ictl-execution-core/src/gesture.rs:10/14`：guard 在可能发送前登记 gesture、递增 sequence、最后点及原 scope；一次性 permit 保留旧 generation。整个动作持有后端独占借用，经明确 await 清理结束，无异步 Drop。`x1_shared_native_contact_cancellation_and_late_receipts` 验证在途写先停止、独立 Up、旧 generation 和交权不能先于 release。native browser/daemon 均调用此 shared HID policy seam；不把该 seam 当作完整 USB/RSD/HID 假握手或物理释放证据。 |
| 释放优先级 / Q05/Q06/Q08 | `control.rs:298/325/357`：ReleaseUnknown 不能被观察、迟到业务成功或关闭开关清除；已撤销旧授权永不复活。`x1_wire_release_fact_survives_side_effects_and_preserves_legacy_recovery` 覆盖真实 wire 元数据与 side effects。释放不越过在途写，取消后没有普通样本/恢复滚动/目标 tap；独立 500ms 预算不继承业务取消。 |
| TrackId / V06/V07/C01 | `identity.rs:20/61/103`：同 context、最多跨 3 份连续观察/5 秒的候选；唯一 ID 或有序唯一邻居才可关联，一对多/复用 ID/匿名重复/单文本重叠/超龄/旧 revision/几何或 epoch 变化拒绝。ID 含 context，不作输入授权，不跨操作保留无限历史。不虚构已校准的 0.9 置信概率；只有高证据关联可用，余者 Ambiguous。 |
| 平台 identity 接缝 | iOS `execution.rs:281/293`（native/WDA/daemon 共用）、Android `gesture_execution.rs:153/164`（native/WASM 共用）、HDC `execution.rs:367/378` 接入独立目标刷新与 collection 校验；iOS `scroll::new_rows_core` 独立于 legacy。`x1_shared_ios_identity_fixture`、`x1_shared_android_collection_identity_fixture`、`x1_shared_hdc_collection_identity_fixture` 和 Node `X1 Android/WASM identity` 都消费同一身份表；相同 label 的不同 ID 保留，无法确认身份时显式拒绝，不能静默吞行。 |
| I09/I10/C02 | 已有 shared landed/Endpoint 及 snap/回弹/晚加载/两次小探测用例不改、不放宽；本轮 identity 增量叠在落定后验证。collection 不恢复位置，取消/Unknown 不追加回滚；目标点击必须先刷新和唯一关联。没有根据请求位移估算内容。 |

### 同源取消、乱序与生命周期矩阵

唯一数据源：[x1.json](../../crates/ictl-execution-core/tests/fixtures/x1.json)，包含 6 个取消/迟到回执场景、7 个跨快照身份场景、10 类生命周期触发。共同 B 面期望为：未发取消零写入；在途取消先等待原写停止，再 release/确认原子 Up；不能确认则 Unknown + fence 禁写；重复取消、迟到旧结果、开关回切均不重放。WDA/HDC 没有独立 Up 时，release deadline 场景注入的是原子 Up 完成回执超时，不能伪造独立释放 API。

| 路线 | fixture runner / 自动边界 |
|---|---|
| iOS native、daemon native | core `x1_shared_native_contact_cancellation_and_late_receipts`（`x1_tests.rs:37`）：FakeClock 6×10；共享 search_drag/HID 原语接缝、InputScope、真实 ControlFence；source 标签均统一取消入口，owner revoke 另实际触发 fence 接管并断言收尾前无人工 lease。没有伪装成 native USB 端到端。 |
| iOS WDA | `wda/tests.rs:854` `x1_shared_wda_cancellation_fixture`：真实 WdaExecutor + ScriptedWda，单 actions、丢回执/挂起、回切禁写；超时后提供旧 success 也不能触发新 actions。 |
| daemon iOS WDA | `core/ios/tests.rs:406` `x1_shared_daemon_wda_cancellation_fixture`：真实 Services + 内存 HTTP/DeviceTransport、取消轮询、同一预期；拒绝目标和恢复手势。 |
| Android native | `gesture_tests.rs:81` `x1_shared_android_cancellation_fixture`：真实 AndroidExecutor + fake shell、虚拟时钟、UP/500ms 超时、开关回切拒绝。 |
| Android WASM | `android.test.mjs` `X1 Android/WASM cancellation`：真实 WASM executor，独立 shell signal、在途先停止、UP 超时 abort、迟到 Promise resolve 不清屏障；JS 外层 Abort 仍按兼容契约 reject，未改为伪造 Response，投递事实由原始写/收据与 Rust 同源测试共同验证。 |
| HDC native/WASM | `tests.rs:1599` `x1_shared_hdc_cancellation_fixture`，以及 `harmony.test.mjs` `X1 HDC/WASM cancellation`：真实 HDC 协议假设备、原子回执、超时/退役 channel 的实际迟到 reply、后续写为零。无独立 Up 时 Unknown 持续禁写。 |
| 浏览器 A | `interaction/safety.rs:422` `x1_lifecycle_matrix_clears_only_unsent_work_and_rejects_late_receipts` 与 Node `X1 lifecycle matrix`：10×3 阶段（Pressed/Queued/InFlight）、重复取消、乱序/重复 receipt；再由 `X1 A-side terminal receipt` 消费同一取消表的 B 面事实。未发普通输入清空，在途 UI 保留 Unknown 核对标记，即使 B 确认 Sent 也不伪称动作撤销或自动续发。 |

软件层补齐原 22 格的实现/自动契约证据，**36 格都有可定位的软件证据**；审计表仍保留变更前状态。生命周期真实 DOM/USB 交叉矩阵和物理 release 仍为“未验证”，不将软件证据登记成 36 格真机 Pass。

## 最终检查、兼容与剩余边界

- 新代码只用于原有默认关闭的 iOS/Android/HDC 实验路径；未新增或默认开启 streaming_touch。legacy 收集算法保留，旧有限动作的普通结果 Unknown 保留原观察恢复行为；明确 release Unknown 的保护不能通过回切解除。
- 三个开关同时 `0` / 同时 `1`，对 core/iOS/ADB/HDC/web/daemon/gateway 七个 crate 的库回归：每侧 699 项通过、1 项原有 ignored，精确过滤 28 个本轮已实际复现的 socket 权限失败（ADB 4、daemon 9、gateway 15）。最终细化 TrackId scope/歧义结果与 legacy error 后，两侧再次完整复跑，均为每侧 699 通过；原 3 个任务恢复测试和关闭开关的 supervisor 回归均未放宽断言。
- 完整 `cargo test --locked --workspace --no-fail-fast` 已尝试；首次发现的 3 个任务恢复回归已修复并原断言复验。剩余环境失败包括本地 Unix/TCP bind、受限子进程/viewer 和安装事务 deadline；未改 ignore/断言，没有标成全量通过。沙箱外重跑请求返回 `Rejected("approval request failed")`；需要有权限环境复跑完整 workspace。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`、workspace member Rust 格式检查（不处理 vendor）、`cargo check --locked --target wasm32-unknown-unknown -p ictl-web`、实际 WASM build/wasm-bindgen 与前端 assets 构建通过；既有 vendor/manifest 警告不做修改。
- Node Android/HDC/U1 与本机 viewer 全量回归 207/207；随后对最终 WASM/新增 A 面取消表再跑 X1 子集：35/35，通过且无跳过。未提交生成物。`git diff --check`、vendor diff 为空；未 commit。
- 已请求运行 Chrome DOM 回归，启动沙箱外 Chrome/本地测试服务的请求同样返回 `approval request failed`，没有实际执行，不能记作 Pass。已有 `browser-ui.test.mjs` 的 capture、关页、几何和连续性用例保留。

所有真实设备的取消→物理释放 p50/p95、残留 contact=0、USB 拔除/杀页面/杀 WDA、OEM motionevent UP 支持及复杂虚拟列表校准仍未验证。WDA/HDC 仅有限原子动作，缺少独立释放接口的失败必须 Unknown；不能用 fake 成功冒充已具备实时释放能力。全局 durable/跨宿主重建、U2 实时流均未扩展；实验开关继续默认关闭。

最终七 crate 计数（每个开关模式相同）：ADB 55、daemon 271、core 54、gateway 157（原有 ignored=1）、HDC 63、iOS 69、web 30。最后的 core 6 个 X1 契约、平台 X1 子集、workspace clippy、WASM check/build、fmt/check 均通过。Chrome/全 workspace 的环境边界不因此升级为 Pass。
