# P1-B 第二批审查修复（2026-12-10）

分支 `fix/p1b-platform-core-adapters`，不提交 commit、不修改 vendor，三端实验开关继续默认关闭。规范：execution-core §4.1、§5.2–5.4、§8.2、§10.3、§12.1、§13.2、§14。

## 回归先行记录

新增真实 XML/JSON、fake shell、内存 HTTP/scripted WDA 和 Node relay 测试后先执行，原实现失败日志保存在 `/tmp/p1b-*-red*.log`。其中 Android 重复查询为 2 次而非 1 次，发送前错误为 Unknown；普通 displays 消失超时，无 ID 字段在输入前拒绝。HDC 完整树消失超时、替换/多行与零边界拒绝，清空副作用丢失。WDA 自动探针发 2 次完整 PNG，keys 连接失败标 contact_release_unknown，缺键盘焦点无等待，ReplaceText 错误泄露原文；daemon 9 秒解锁耗尽 8 秒预算、reconcile 后仍禁写；legacy node Cancel 饿死心跳 30 秒。后续修复均对照这些失败断言复跑。

API 新增与原有 P1-A 已解决行为另补正向回归；没有把新增 API 的编译检查当作运行期 bug 复现。HDC 重复标签指纹已有 P1-A 修复，此次保留有序节点指纹并补真实布局路径覆盖。

## 修复位置与新增测试

| 修复 | 实现位置（仓库相对路径） | 新增回归测试 / fixture |
|---|---|---|
| 发送前失败、WDA keys 无触点未知 | `ictl-ios/src/{abort,execution,wda/text_core}.rs`；`ictl-adb/src/{server,gesture_execution,text_execution}.rs`；`ictl-hdc/src/{session,execution}.rs`（均在 crates 下） | `p1b_text_errors_have_no_contact_quarantine_and_connect_is_not_sent`、`p1b_wda_gesture_connect_failure_has_no_unknown_contact`、`p1b_before_send_gesture_does_not_quarantine`、`p1b_text_connect_failure_is_not_sent_and_does_not_quarantine`、`p1b_hdc_replace_and_multiline_readback_and_clean_rejection` |
| 显式人工复位 / 确认旧通道销毁后复位 | `ictl-ios/src/{execution,device}.rs`、`ictl-adb/src/executor.rs`、`ictl-hdc/src/execution.rs`；`ictl-daemon/src/{core,core/dispatch,platform/mod,platform/harmony}.rs` | `p1b_human_reconcile_clears_executor_contact_quarantine`、`p1b_explicit_reconciliation_restores_legacy_input_after_unknown`、`p1b_hdc_explicit_reconciliation_restores_input`、`p1b_wda_reconcile_resets_both_contact_and_local_fence`（iOS 执行器也公开同步复位方法） |
| node relay 重连隔离、trace、取消与停止 | `apps/phone-use-node/src/{lib,main}.rs` | `p1b_legacy_cancel_keeps_heartbeat_live_and_suppresses_result`、`p1b_relay_trace_and_contact_quarantine_survive_reconnect`、`p1b_outer_trace_does_not_panic_on_malformed_request`；保留 `core_device_stop_retains_task_until_release_finishes` |
| Android 多窗口覆盖 / 50ms fixture 预算 | `crates/ictl-adb/src/{core,text,gesture_execution}.rs` | `m2a_shared_native_wasm_fixtures_and_legacy_differential` / `single-application-displays-disappears`、`unresolved-window-cover`、`unresolved-application-window-cover`（m2a.json，native/WASM 共用） |
| Android 无 ID、hint 输入与替换 | `crates/ictl-adb/src/{text,text_execution}.rs` | m2b.json 的 `no ID readable submit`（无 hint、Search...、搜索…）及 `no ID replace verifies clear and final value`，由 `m2b_shared_native_wasm_text_contracts_and_legacy` 与 Node/WASM 运行 |
| Android tap 成本、HyperOS / 截图坐标回退 | `crates/ictl-adb/src/{core,gesture_execution}.rs` | `p1b_tap_uses_one_geometry_and_window_read_with_hyperos_and_cached_view`；保留 gateway 集成测试 |
| iOS 廉价自动 settle / 不销毁截图缓存 | `crates/ictl-ios/src/{execution,native_backend,wda/backend}.rs`、`crates/ictl-wda/src/{http,client/screen}.rs`、`crates/ictl-daemon/src/core/ios.rs` | `p1b_automatic_settle_uses_mjpeg_or_immediately_reports_no_cheap_evidence`（含 bounded capture）、`p1b_missing_mjpeg_source_stops_without_png_or_polling`、`p1b_daemon_automatic_settle_never_uses_full_png` |
| WDA 打字缓存尺寸、rotation 降级、键盘等待 | `crates/ictl-ios/src/wda/text_core.rs` | `p1b_append_caches_geometry_and_rotation_unsupported_is_optional`、`p1b_keyboard_focus_can_arrive_after_the_tap` |
| daemon 解锁 / pending paste 先于文字预算 | `crates/ictl-daemon/src/core/ios.rs` | `p1b_slow_unlock_finishes_before_the_eight_second_text_budget`（真实旧解锁状态机与 9 秒响应延迟） |
| Promised 剪贴板明确脱敏错误 | `crates/ictl-device/src/{lib,pasteboard}.rs`、`crates/ictl-ios/src/text_execution.rs` | `p1b_promised_clipboard_reports_restoration_failure_without_content`（真实 PasteboardSnapshot/Promised 数据） |
| Home/Lock Unknown 不再换机制 | `crates/ictl-ios/src/wda/actions.rs`、`crates/ictl-daemon/src/tools/keys.rs` | `p1b_unknown_home_and_lock_never_try_another_mechanism`（双开关）、`p1b_daemon_unknown_buttons_never_fall_back` |
| ReplaceText 共享清空核验、Unknown 不修补、脱敏 | `crates/ictl-ios/src/{text_execution,lib,wda/text_core,wda/mod}.rs`、`crates/ictl-device/src/hid.rs`、`crates/ictl-wda/src/client/typing.rs`、`crates/ictl-daemon/src/core/ios.rs` | `p1b_replace_uses_shared_verification_and_redacts_mismatch`；保留共享清空、Unknown、日志 canary 测试 |
| 结构选择器、独立操作不受 AX prepare 阻断 | `crates/ictl-ios/src/{execution,actions,lib,wda/actions,device}.rs`；daemon `core/ios.rs`、`tools/input/search.rs` | `p1b_kind_only_taps_unlabelled_text_field_with_or_without_scroll`、`p1b_ax_failure_does_not_gate_independent_inputs_or_observation` |
| 复用 swipe 停止树 / settle 弹窗提示 | `crates/ictl-daemon/src/{core/ios,tools/input/search}.rs` | `p1b_settle_reuses_swipe_tree_and_retains_alert_note` |
| HDC 树证据、重复标签、替换、多行和慢滑 | `crates/ictl-hdc/src/{execution,parse}.rs` | `p1b_complete_layout_disappears_and_duplicate_labels_do_not_block_unique_target`、`p1b_hdc_zero_edge_and_quantized_slow_swipe`、`p1b_hdc_failed_clear_keeps_side_effects_and_never_inserts`、`p1b_hdc_multiline_verification_preserves_whitespace` |
| 控制台显式手势模式 | `crates/ictl-web/src/{interaction/safety,ui/screen}.rs` | `p1b_explicit_modes_use_supported_android_and_harmony_parameters`；保留 Node/WASM U1 状态机矩阵 |

## 后续审查回归（2026-12-10）

先补断言再改实现：可见高层窗口测试在修复前得到 `true` 而非 `false`；两处 scripted WDA 锁屏测试均只查询一次状态，缺失 HTTP 500 后的复核。失败日志为 `/tmp/p1b-followup-{cover,ios-lock,daemon-lock}-red.log`。

| 修复位置 | 回归测试 |
|---|---|
| `crates/ictl-adb/src/server.rs`：保留 BeforeSend 与原始诊断 | 加强已有 `server::tests::a_failure_says_why` 的类型断言；原诊断丢失由用户沙箱外失败结果确认 |
| `crates/ictl-adb/src/text.rs`：高层覆盖窗口检查可解析可见内容；缺区域或空/隐藏/无效节点仍未决 | `p1b_parsed_visible_overlay_is_not_unresolved_cover` |
| `crates/ictl-ios/src/wda/actions.rs`、`crates/ictl-daemon/src/tools/keys.rs`：锁屏报错后只读复核，不补按 | `p1b_wda_lock_500_rechecks_state_without_second_power_press`（双开关）、`p1b_daemon_lock_500_rechecks_state_without_second_power_press`；均覆盖 locked=true/false |

## 验证结果

构建、clippy 和 Rust 测试使用 `--offline --locked`。不把 fake/Node 测试当作真机物理释放证明。

上一轮：workspace 三端开关全 0 / 全 1 的无 socket 测试均 1413 通过、4 项既有 ignored；原生 node lib/bin 两档均 6/6，Node 无 socket 两档均 247/247。用户随后在沙箱外报告 gateway 开关 1 通过，workspace socket 测试仅 `a_failure_says_why` 失败；该项已按原始错误消息丢失修复。

| 本轮检查 | 结果 |
|---|---|
| workspace `clippy --all-targets -- -D warnings` | 通过 |
| `ictl-web` WASM `clippy -- -D warnings` | 通过 |
| workspace `cargo fmt --check`（不用 `--all`） | 通过 |
| `WASM_CARGO_ARGS=--offline sh browser-control/scripts/build-wasm.sh` | 通过，生成 web/Node 产物 |
| Android / iOS 全部无 socket 单测 | 64 / 88 项通过 |
| daemon P1-B 回归 | 6 项通过 |
| 三端开关全 0 / 全 1 的 P1-B 回归（adb、ios、daemon、node） | 每档 26 项通过；gateway 未被此筛选执行 |
| Node 无 socket 测试（使用本轮 WASM 产物） | 开关 0 / 1 均 247/247，无跳过 |
| `git diff --check` / vendor diff / commit | 通过 / 空 / 未提交 |

Node 无 socket 集合为 `browser-control/tests/*.test.mjs`，排除 `browser-ui.test.mjs` 与 `rust-gateway-*.test.mjs`。本轮日志：`/tmp/p1b-followup-{clippy,wasm-clippy,wasm-build,adb-green,ios-green,daemon-green,matrix-0,matrix-1,node-0,node-1}.log`。

本轮 fake ADB socket 用例仍因本地 listener 的 `Operation not permitted` 无法执行；沙箱外申请返回 `Rejected("approval request failed")`，进程未启动。因此不将修复后的 `a_failure_says_why` 登记为本地通过。临时 `p1b-sandbox-skips.txt` 已删除。
