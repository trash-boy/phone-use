# M5 HDC 迁移验收（2026-12-09）

分支 `feat/m5-hdc`，基于 M2b，未 commit。HDC 可表达的有限点击/慢滑、selector/wait、settle、滚动查找/收集、文本门控均接入 `phone-use-execution`；缺失能力在机制边界拒绝。默认开关保持关闭，不宣布完整 v2 或真机验收通过。

## 开关与宿主

native 启动前设 `PHONE_USE_HDC_EXECUTION_CORE=1`；浏览器连接前设 `localStorage.setItem("PHONE_USE_HDC_EXECUTION_CORE", "1")`；WASM 构造器可传 `executionCore: true`。注册为 `phone_use_protocol::env::Kind::Experiment`。关闭时保留原 executor 的机制、参数和文案，包括旧 longClick/文本路径；新 metadata 不改变旧布局投影。原有 fixture 固定关闭，新 fixture 显式开启，不并发改进程环境。

`platforms/harmony/src/execution.rs` 的 DeviceBackend 映射 Layout、Host 单调时间/sleep、Abort 与 CancelHandle；不要求 Send/Sync、不 spawn 输入。开启时同 session mutex 串行化；daemon HarmonyExecutor/直接 HdcDevice 接入 Actor 已有的 `prepare_cancellation`，调用方退出后 signal 并 await 原输入 future，期间保留 admission pass。scope、发现、解锁和租约逻辑保持原样。

默认业务预算 8s；直接 swipe 为 8s 加请求时长；共享滚动 traversal 为 60s 总预算；wait 使用请求预算。每个读取受 remaining 限制；有限输入回执最长 min(remaining,15s)。没有重置总预算、无限循环或后台输入重放。

## 调研依据：只读源码，没有原生元素 API 试验

2026-12-09 经 web 读取 OpenHarmony 官方 `testfwk_arkxtest/master`；这是上游机制证据，不是当前手机安装版本或性能实测。网络 shell 下载的提权请求被工具拒绝，源码通过 web 只读取得。

| 问题 | 文件/命令依据 | 本轮决定 |
|---|---|---|
| CLI 手势参数 | [`uitest/input/ui_input.cpp`](https://github.com/openharmony/testfwk_arkxtest/blob/master/uitest/input/ui_input.cpp)，`PrintInputMessage`、`CheckSwipeVelocityPps`；`uitest uiInput swipe x1 y1 x2 y2 velocity`，合法速度 200–40000 px/s，越界会自行退默认值；`longClick x y [displayId]` 无时长参数。 | 发送前检查速度，绝不钳制或让 CLI 退默认值。long_press 默认 1 秒及 1.5±0.25 秒走固定 longClick，兼容 drag 使用同一接受范围；结果文字/结构化 outcome 标记固定系统 hold。只有范围外的自定义时长前置拒绝，错误给出省略 seconds 或使用 hold=1 等替代。没有将 JS options API 当作当前 shell 能力。 |
| 慢滑名义时长 | [`uitest/core/ui_action.cpp`](https://github.com/openharmony/testfwk_arkxtest/blob/master/uitest/core/ui_action.cpp)，`DecomposeComputeSwipe` 使用整数距离/速度形成时间偏移，并包含正常 UP；`DecomposeLongClick` 使用 options 固定 hold。 | 共享 AtomicGesture::Stroke 以 native 整数端点计算速度，检查 MAX_GESTURE_SECONDS=10s，名义时长量化误差最多 5ms；不能表达则发送前拒绝。该容差不承诺 OS 调度或端到端耗时误差。 |
| dump 焦点/值/密码 | [`uitest/server/element_node_iterator_impl.cpp`](https://github.com/openharmony/testfwk_arkxtest/blob/master/uitest/server/element_node_iterator_impl.cpp)，`WrapperNodeAttrToVec` 导出 TEXT、ORIGINALTEXT、FOCUSED、HOST_WINDOW_ID、BUNDLENAME 等，未见密码/secure 属性导出。现有命令在 `platforms/harmony/src/executor.rs::LAYOUT_CMD`：`uitest dumpLayout -p $f`；本地解析在 `parse.rs::Layout::walk`。 | 焦点及文本可读不等于可安全核验。没有受支持的显式非密码标记、值完整性契约和可靠字段核验依据；不把掩码、originalText 或合成 password=false 当作非密码证明。保持 value=None，submit=true 在文字与 Enter 前拒绝；replace 同样拒绝。普通唯一焦点 append/submit=false 仍可输入一次，field_verified=false。 |

未在手机上执行调研命令，没有试验 `uiAction`/原生元素引用，没有安装测试应用或新增 RPC。原生 API 留作后续。

## 手势与取消收尾

直接 swipe 和搜索内部慢滑都经 core atomic gesture。请求先过既有 MAX_GESTURE_SECONDS 校验；明显不兼容的自定义 hold/long_press 在任何设备 I/O 前拒绝；默认/接近固定 hold 的调用走系统 longClick/drag，并声明非精确时长；速度不可表达在取得必要坐标后、输入发送前拒绝。成功慢滑返回名义速度换算说明。搜索全幅 stroke 约 1s；小幅终点探测距离不足 200px 时缩短时长以维持最低支持速度，而非生成快滑。

原子 CLI 发送前登记 Unknown/可能在途并封写，正常有限回执才解除临时屏障。输入使用独立 Abort 等待原回执；业务取消不 drop 已发命令，随后停止普通输入、回读、回滚和点击。core cleanup 对已确认完成的有限 gesture 视为正常 UP 已完成；未知回执没有经验证独立 Up 接口，返回 ReleaseUnknown 并保持 session 禁写，不伪造一条补偿 swipe 或 Up。

`delivery` 区分目标输入与 `side_effect_delivery` 滚动；目标尚未点击时可为 NotSent，同时 side 为 Sent/Unknown。Unknown 跨开关回切仍封写。即使嵌入宿主错误 drop future，发送前登记的屏障仍保留；完整 M6a 发送 fence、持久跨 session 屏障未实施。

回切须先静止队列、核对手机，移除变量/localStorage 后重新连接；重连不意味着允许自动重发未知动作。物理 USB 断开与真机释放时间未验证。

## 滚动成功路径与证据

`find_with_scroll`、`scroll_collect`、`landed`、endpoint hysteresis 直接复用共享实现。页面 context 绑定连接 session、foreground bundle、几何 generation/尺寸与 dump 中可得的 hostWindowId/bundleName。读树前后读取 `aa dump -l`，每次原语前再检查前台/几何；漂移报 ContextChanged，不点击旧位置。P0 turned 标志不被拒绝消费，旋转两次仍须新全屏截图。

视口指纹使用有序布局身份、坐标和 context；无效结构、空布局、已知弹层、Web、loading/progress、重复歧义行不提供指纹。没有窗口 ID 时只按已获得的前台/几何证据保护，不宣称完整窗口授权。可编辑文本不进入静态身份或文本 wait。NodeKey 只在快照内有效；没有永久引用或 TrackId。

无廉价帧源时，自动 settle 立即 Unverified/NoCheapEvidence，零额外 dump/截图；显式滚动定位的 landed 使用有界 2.5s、至少相隔 250ms 的布局样本比较。抖动/回弹重新采样，不把请求位移或一个样本当稳定；若无法取得相同指纹则失败而非继续点击。终点由第一次无进展后两次小幅同向探测确认，搜索/探测/反向恢复共同消耗 max 限额。取消或 Unknown 后不恢复位置。

滚动目标重新落定后校验唯一身份、邻居与位置；重复身份拒绝关联。collect 用相邻窗口序列重叠及固定头尾区分已见行，跨页序列 overlap 要求非空 ID；保留同名不同 ID，不做全局 label 去重。无身份时宁可保留重复；无法证明进展的重复歧义页拒绝滚动。collect 默认不恢复手机位置；返回 structured rows/stop_reason/scrolls，until 命中附最终视口的 bounds/point。

全局消失证据仍缺原始树完整性及全屏覆盖信息，DeviceBackend snapshot 保持 Partial/coverage Unknown，disappeared 到预算拒绝；局部布局结构有效性不冒充全局覆盖证据。

## 测试与检查

本轮先新增慢滑命令和共享滚动成功用例，实际观察到旧切片 UnsupportedCapability 失败，再实现。原 P0 断言保留；能力扩展后把“所有 capability 均 Unsupported”的旧断言收窄到确实未支持的 live touch。

fake shell 覆盖：native 端点/速度换算、10s 上限、过低速度、long_press/hold 的零输入拒绝；后屏精确优先、回弹再定位、两次小探测判底、包含匹配有界回滚、同名行序列去重；取消等待原子回执且不补发、Unknown 封写、窗口 context 变化、重复歧义行拒绝；真实字段名风格的 focused/text/window dump、缺/true/false 合成 password 均不绕过 submit 门控。原有转屏两次拒绝、结构 wait、空树/覆盖 Unknown 和零慢树 settle 用例继续运行。

- `PHONE_USE_HDC_EXECUTION_CORE=0/1 cargo test --locked --no-fail-fast -p phone-use-harmony -p phone-use-daemon -p phone-use-execution`：HDC 两侧各 57 项、core 两侧各 34 项通过；daemon 两侧各 264 项通过、8 项受当前沙箱 socket 限制。无过滤/忽略，doc tests 全通过（0 项）。
- 本轮沙箱外完整复验请求仍返回 `Rejected("approval request failed")`。用户提供 Claude 沙箱外的上一版 workspace、开关开启的 HDC/daemon/core、Node 321/321、viewer/Python 和 clippy 全通过证据；这解释旧版 8 个 socket 失败，不能冒充本轮新增代码的外部复验结果。
- 8 项受限项：`platform::tests::{discovery_selection_and_dispatch_use_the_local_server, stalled_discovery_is_bounded_and_missing_server_is_quiet}`，`supervise::upkeep_tests::resign_error_follows_caller_language_without_polluting_daemon_log`，`tests::{a_resign_for_another_device_is_refused_before_signing, an_opened_task_holds_the_phone_until_its_lease_goes, no_task_opens_while_an_update_is_prepared, pin_current_keeps_its_device_over_the_socket}`，`watch::tests::unix_mock::usbmuxd_watcher_wakes_daemon_reconnects_after_drop_and_aborts_cleanly`。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`；`cargo check --locked --target wasm32-unknown-unknown -p phone-use-console`；修改 crate 的 `cargo fmt --check`；`git diff --check` 均通过，vendor 无修改。

## §12 B 面登记及剩余项

| 条目 | 本轮自动证据 | 剩余边界 |
|---|---|---|
| I03–I06 | 有界原语、固定 hold 兼容及不兼容时长拒绝、Actor await 取消、Unknown 禁写 | 独立物理 Up/live stream 未支持；M6a 完整控制 fence 与持久屏障另阶段。 |
| I08–I10 / V05 | 慢滑、共享 landed、回弹/终点滞回、总滚动限额 | 不声明精确 fling/末速；真机吸附和释放 p95 未验证。 |
| V06/V07 | 连接/前台/几何/可得窗口 context、唯一目标/邻居、重复歧义拒绝 | 全局窗口覆盖和跨快照 TrackId 未实施；无窗口 ID 时保护级别受限。 |
| C01/C02 | 共享有界回滚；取消/Unknown 不恢复；collect 不恢复 | 真机虚拟列表和长列表性能未验证。 |
| C05 | focused/text 可读但密码证据缺失，submit preflight 拒绝 | 经验证的安全属性/完整回读来源缺失；核验提交和 replace 能力关闭。 |

仍未开放：精确可变 long_press/hold（CLI 无表达）、核验提交/replace（缺密码等证据）、原生元素 API、实时流、廉价稳定性证据、全局消失证据。真机同机新旧 p50/p95、物理释放/USB 故障与设备版本差异仍未验证，默认开关继续关闭。


## 固定长按兼容回归修复

本轮用户提供上一轮沙箱外复验全过证据。继续修复开启开关后普通长按整体不可用的回退，未 commit。

- `phone-use-protocol/src/tools.rs::DEFAULT_LONG_PRESS_SECONDS=1.0` 统一保留工具解析器和 `phone-use-mcp/src/schema.rs` 的既有默认。当前 MCP `contract::convert_tool_call` 按 schema 补默认值，旧 protocol rollback parser 也补默认；最终 `Request::LongPress.seconds` 是必需 f64，丢失“省略/显式 1 秒”的区别。MCP 测试明确验证二者产生相同 Request；没有改 DTO 或各平台默认值。
- HDC 接受 1 秒作为默认兼容别名，或名义系统 hold 1.5 秒的 ±250ms（含边界）。接受范围是降级策略，不是设备时长精度保证。通过共享 atomic gesture 执行有限 `longClick`，沿用实际发送前检查、回执等待、cleanup/Unknown 隔离；不以普通 tap 冒充长按。
- 检查旧 `executor.rs::op_swipe/swipe_native`：hold>0 只映射到 `uitest uiInput drag`，并未表达具体 hold。新路径恢复 hold=1 或 1.25–1.75 的固定 drag，移动速度/时长仍执行已有表示性检查；范围外时长拒绝并提示改用 hold=1/1.25–1.75，或省略 hold 做普通 swipe。不是所有历史任意 hold 都可精确恢复。按实际名义固定 hold 加移动再次校验 10 秒上限，防止默认兼容别名使总时间越界。
- 成功长按/拖动返回本地化说明“使用系统固定长按时长”，结构化 `Outcome.system_fixed_hold=true`；不回报精确 hold 秒数。字段默认 false 且跳过序列化，旧路径及其他平台结果不增加该字段。MCP 的直接结果与 then 回读完成后的 structured_content 均保留同名标记，新增测试覆盖。能力声明区分 long_press/drag 动作可用与精确 variable hold 不可用。
- fake shell 测试先观察旧实现默认长按 UnsupportedParameter 失败，再修复；覆盖默认解析、显式默认、容差上下界、中英文结果、longClick/drag 原始命令、明显不同的时长零 I/O 拒绝、实际总时长上限、开关两侧兼容、取消后等待已确认原子回执且不补发。
- 本轮 `PHONE_USE_HDC_EXECUTION_CORE=0/1 cargo test --locked -p phone-use-harmony --features native -- --test-threads=1` 各 59 项通过，无过滤/忽略；MCP 默认值和 fixed hold 结果投影测试通过。首次并发构建/测试时 3 项包含截图初始化的 HDC 用例触发原 8 秒预算（包括既有 host_cancel 用例）；未改生产预算，串行完整复验覆盖全部用例。
- workspace clippy `-D warnings`、WASM phone-use-console check、修改 crate 的 fmt/check 与 diff/check 通过，vendor 无改动。额外 MCP 全量 30 通过、1 项 socket 测试 `input_delivery_is_independent_of_field_and_screen_readback` 被沙箱阻断，沙箱外请求返回 approval request failed，不算全量通过。

## Review：坐标手势 I/O、本地化与结构整理

用户提供上一轮沙箱外全量通过证据；本轮继续修复 review，未 commit。

- 移除坐标 `LongPress` 和 `Swipe`（含固定 hold drag）发送前的 `Backend::read`：不再支付 layout dump 与两次前台读取，也不为后续 settle/observe 预取基准。新 `coordinate_view` 仅复用 ensure_view 的截图坐标空间、turned 保护与几何 generation；实际发送前再次核对 generation 和取消。已存在视图时零准备 I/O，无视图时沿用旧路径的一次截图初始化；没有新增前台查询，也不冒充已读取窗口/字段证据。
- 已观察转屏后的 P0 turned 连续拒绝、有限 CLI 回执等待和 Unknown 隔离保持。滚动定位、元素选择和文本门控按需读树，坐标原语不主动读树；自动 settle 仍是无廉价源就 Unverified，不改成双 dump。
- 先新增同源 fake shell 对照测试，实际观察旧实现因读取不可用布局返回 UnsupportedCapability；修复后在开关两侧逐项断言 longClick/swipe/drag 的 dumpLayout=0、aa dump=0，且原始输入命令序列相同。fixture 故意返回不可读布局，验证布局故障不阻塞这些坐标手势。
- `execution.rs` 所有面向用户/AI 的结果、参数拒绝理由、能力 reason 均通过 tr!/trf! 提供中英文；机器 capability ID、UI 命令和内部身份指纹不翻译。新增语言测试覆盖 tap、tap_sequence、慢滑、无匹配元素和无证据 settle；既有固定长按双语测试继续运行。
- 将长按/滑动拆为 `long_press`/`swipe`，坐标准备归 `coordinate_view`，分发归 `dispatch`；外层 execute 仅构造预算并汇总投递事实。拆出固定 hold 的消息表达式，rustfmt 能完整处理大 match 与参数列表。
- `PHONE_USE_HDC_EXECUTION_CORE=0/1 cargo test --locked -p phone-use-harmony --features native -- --test-threads=1`：各 61 项完整通过，零过滤/忽略；doc tests 通过（0 项）。workspace clippy `-D warnings`、WASM phone-use-console check、修改 crate fmt/check、git diff/check 通过；vendor 未改。
