# M4 第一个 PR：daemon iOS wait / settle / 滚动查找（2026-12-09）

分支 `feat/m4-daemon-ios`，基于 M3 浏览器 iOS wait/settle/scroll/text；未 commit。本切片仅迁移 daemon 的 native/WDA `WaitFor`、`WaitForDisappearance`、`Settle`、带 scroll 的 `TapElement` 和 `ScrollCollect`。**daemon text、raw swipe/live touch 策略、完整 v2/fence 和 WDA supervisor 不在此 PR。** 旧策略仍完整保留，不满足真机默认切换条件。

## 开关与回切

- daemon 每次持有设备锁派发时读取 `PHONE_USE_IOS_EXECUTION_CORE`，只有 `1` 启用；未设置、`0` 和其他值均走旧路径。常规部署需设置宿主服务环境并重启 daemon。
- 浏览器仍沿用 M3 的环境变量/localStorage 与重连方式，见 [M3 验收](m3-validation.md)；没有把浏览器 `Plan` 或宿主/任务 dispatcher 套到 daemon。
- 静止请求队列后移除变量并重启即可回切。HID-only / unavailable 仍交原路由处理，不把 WDA Unknown 换成 HID 重发。
- 释放未知的设备保持禁写，关闭开关也不解除；新的连接/设备状态必须经现有重连与人工核对流程恢复。没有跨宿主重启的持久 contact/fence 账本，不声称重启自动恢复控制权。

## backend 与宿主服务边界（§3.1、§5.1–5.3、§13.3 B）

`phone-use-ios::execution::Host` 成为可注入的宿主/机制服务接缝，`ensure_unlocked`、`recheck` 和证据源声明有保持浏览器现状的默认实现；读页面、截图、原始搜索输入、连接发现及缓存发布由宿主提供。`Backend<Host>` 继续是唯一的 iOS DeviceBackend/ScrollBackend，wait/settle/find/collect 策略仍属于 execution-core。所有设备 future 都不要求 Send/Sync，不 spawn 设备操作；daemon 在原有 LocalSet 和设备锁内 await。

两宿主共用 `read_wda_page`（source、foreground、cover、结构树）、`native_page`（AX 完整性和结构投影）、`search_points`（1 秒低惯性搜索与 1/4 距离终点探测）及 `wda_gesture`（一次完整原子手势，等待含 Up 的回执）。native 的接触序列共用 `gesture::search_drag`、ContactGuard/CleanupPermit 和独立 500ms Up。WDA 的 `actions_once` 绑定已准备的 session generation，不创建/恢复 session、不重放 invalid-session/Unknown、不追加超预算健康请求；缺少已准备的 session 在发送前拒绝。

`core::ios::Services` 只适配 daemon 已持有的 Device、Tunnel、WdaClient、设备信息、PidCache 和元素缓存，不另开浏览器连接或运行浏览器准备计划。native AX 读取有剩余预算，不额外重连/重启 axauditd；失败/取消只 discard AX，截图失败只 discard screenshot，保留独立 HID 服务。连接重建改变本机 connection generation，拒绝在旧授权/观察上继续输入。

- **本机租约/设备发现**：仍由既有 claim/discovery/selection 维护，backend 只使用锁内当前设备与对应 lease；没有自己的发现轮询或抢租约。其他实例持有 lease 时，零设备读取、零解锁、NotSent。
- **隐式解锁**：wait/search 的宿主钩子调用原 `Daemon::ensure_unlocked`，`Settle` 保持原 daemon 的只读行为，不额外查询/输入密码；保留配置的设备密码、错误停用记录、通知和解锁耗时说明；浏览器仍要求人工。已有解锁状态机必须 await 完成，不能取消时丢弃可能已经输了一半的密码；解锁耗时计入剩余业务预算，完成后如已取消/到期，不再执行迁移的读树或输入。解锁本身的可中断改造不在本 PR。
- **scope**：保留 dispatch 中原重校验，另外在共享 backend 的准备后、页面读取前后、搜索/目标输入准备后复查 scope/lease/task。scope 变化不再发送下一次滚动或目标 tap，不追加位置恢复手势。未知前台仍遵守既有单次 unknown_approved 规则，不扩大任务范围。
- **取消/清理**：原 caller/task 准入条件通过 20ms 本地控制轮询取消 Abort；执行 future 不被丢弃，必须 await 原子回执或 native Up。已发送事实累计为 Sent/Unknown，释放 Unknown 保留禁写，连旧路径的 text/touch 也被挡住。此轮询不是完整发送线性化 fence，跨 daemon/browser 的物理设备互斥仍未验证。
- **命中与结果**：原 tap 最后阶段抽成共用 finalizer，保留遮挡替代点/完全遮挡拒绝、旋转/前台检查、tapped_nothing、文字和 MCP Data。新 search 使用 M3 独立目标刷新/身份校验。text/replace、其他宿主和任务命令继续原 dispatcher。
- **缓存/截图策略**：页面写回原元素缓存；动作/独立树读取清除过期 stopped 证据。settle 的最后 PNG 最多保留 800ms，普通 then screenshot 可取走一次，动作、解锁或连接重建使其失效，区域截图另读。WDA bounded-remote 无许可的廉价源立即 Unverified，零完整 PNG、零 native fallback；不以 settle 绕过 P0 截图策略。WDA 读树沿用无冷却 polling，请求结束后在已确认且仍存在的 session 内，用最多 500ms 独立预算尝试恢复原 idle baseline；Unknown 时不为恢复设置创建 session，清理不发送新手势。

## 测试先行与同期期望

先加宿主钩子契约测试，实际观察到缺少 `Host::ensure_unlocked/recheck` 的编译失败，再接入共享 backend。M3 的原 native 重复 label 样本与 WDA 六场景提为共享 fixture；M3 原断言保留，daemon 使用同一组请求和期望。WDA 对照通过内存 HTTP + DeviceTransport 运行真实浏览器执行器与 daemon Services，比较 Response JSON 事实（仅去掉 wait 的宿主耗时文本）、actions 和 source 次数。native 用同一 AX fixture、真实投影和同一 Backend/策略验证匹配、滚动结果和 AX 读次数，输入机制用 fake；**未模拟完整 USB/RSD 握手，不等于两条真实 native 宿主端到端验收。**

已确认未锁屏的 scripted 场景，按单次请求增量统计（session/settings 等另计）：

| 共享场景 | source / AX 读取 | WDA actions | 说明 |
|---|---:|---:|---|
| 出现 Wi-Fi | 1 | 0 | native/WDA 同一选择器事实 |
| 消失 Absent | 1 | 0 | 完整非空、cover 已核验 |
| 初屏滚动查找 Bluetooth | 1 | 1 | 无搜索滑动，只有目标 tap |
| 原 M3 `max_scrolls=0` | 0 | 0 | 原 fixture 实际是参数拒绝，不伪称成功收集 |
| 一次滑动后命中 Page 1 | 5 | 2 | 初屏 1 + 落定 2 + 独立目标刷新 2；目标 tap 另计 |
| 一次滑动后 until 收集 | 3 | 1 | 初屏 1 + 落定 2，无位置恢复 |
| 新增合法初屏 until 收集 | 1 | 0 | Found、scrolls=0 |
| 自动/显式图片 settle | 0 | 0 | 两次独立 PNG；then 普通截图零额外 PNG |

native 搜索测试只执行 find，不把 fake 目标输入当成真实 HID tap 成本。表中次数只覆盖相同语义的树读取；解锁、lease/scope、foreground、rotation、settings、HID、PNG 解码成本独立，不把“零 source”宣传成零 I/O。没有真机 p50/p95 数据。

新增 daemon 回归还覆盖：FakeLockScreen 经设备专属密码真实调用旧解锁状态机；scope 在第一滚动后改变；另一实例持有本机 flock；取消后无下一动作；未知回执不重发、禁写旧 text/touch；连接代次变化；默认关闭及请求范围；bounded capture 和 PNG 复用。primitive 回归固定 invalid-session 只发一次 actions，不建新 session，不追加健康请求。M0 实时触摸 watchdog 与原 P0 测试不删除、不放宽断言。

## 自动验证

最终命令与计数见下表；依赖均从本机缓存解析，使用 `--offline --locked`，不修改 vendor。

| 命令/模式 | 结果 |
|---|---|
| `cargo test -p phone-use-ios`，开关关/开 | 两种模式均 60/60；doc tests 0，通过 |
| `cargo test -p phone-use-daemon`，开关关/开 | 两种模式均 254 通过、8 项权限错误；新增 M4 13/13；daemon doc tests 0，通过 |
| `cargo test -p phone-use-execution -p phone-use-ios-wda --lib` | core 30、WDA 82 通过（含新增单次手势回归） |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过；既有依赖/vendor 警告未修改 |
| `cargo fmt -p phone-use-daemon -p phone-use-ios -p phone-use-ios-wda --check` | 通过；共享 AX fixture 另经 rustfmt |
| `cargo check -p phone-use-console --target wasm32-unknown-unknown` | 通过 |
| `git diff --check`、vendor diff | 通过，vendor diff 为空；未 commit |

当前环境完整 daemon 测试的以下 8 项因 `Operation not permitted` 失败，均未改成 ignore、未按通过登记。已按要求请求沙箱外重跑，但工具拒绝创建提权进程（`approval request failed`）；**全量测试全通过的验收条件尚未达成，需有权限的环境复跑。**

- `platform::tests::discovery_selection_and_dispatch_use_the_local_server`
- `platform::tests::stalled_discovery_is_bounded_and_missing_server_is_quiet`
- `supervise::upkeep_tests::resign_error_follows_caller_language_without_polluting_daemon_log`
- `tests::a_resign_for_another_device_is_refused_before_signing`
- `tests::an_opened_task_holds_the_phone_until_its_lease_goes`
- `tests::no_task_opens_while_an_update_is_prepared`
- `tests::pin_current_keeps_its_device_over_the_socket`
- `watch::tests::unix_mock::usbmuxd_watcher_wakes_daemon_reconnects_after_drop_and_aborts_cleanly`

## §12 B 面登记与未完成项

| 条目 | 本 PR 自动证据 | 尚未验证/范围边界 |
|---|---|---|
| I01/I02/I04、I09/I10 | M3 命中保护、同一落定/身份/终点策略与预算；共享场景读树次数 | 小目标安全阈值、真实吸附/回弹/虚拟列表容差及漏目标率仍待真机；不声明这些设计条目已全部完成 |
| I03/I05/I06、V04/V05 | 单设备锁内一个 in-flight；native 独立 Up；WDA 原子回执；取消无恢复滑动；Unknown 禁写 | 完整 owner/fence、所有生命周期、物理断线 contact=0、取消到释放 p95 不在本 PR 证明范围 |
| I08 | 搜索继续低惯性 1 秒轨迹，末端小探测同 M3 | raw swipe/live touch 保留 M0 watchdog 与旧实现；不新增实时流能力 |
| V01/V02、V08/V09 | 图片 evidence 和 400/200ms 预算；无廉价源不读树；真实 Data/settle 事实；PNG 回读复用 | 截图/AX/source/解锁/scope/settings 同机 p50/p95 未验证；没有帧 mailbox 或新健康协商 |
| V06/V07 | snapshot-local NodeKey、WDA session/daemon connection generation、目标独立刷新与歧义拒绝 | 没有完整 TrackId 或原生句柄生命周期；daemon/browser 并行控制未验证 |
| C01/C02 | 只复用手机 search/collect，不触及控制台阅读锚点；collect 默认不恢复 | 取消/Unknown 后不为回原位发输入；额外恢复能力未做 |
| C05 | daemon text/replace 没迁移，也不借 settle 声称字段核验 | 后续 PR 才接入 daemon text；M3 text 的验收不能当成本 PR 的 daemon 证据 |
| C06、Q01/Q03/Q06/Q08 | 本机 core 不依赖 gateway；能力按原路由降级；禁写及代次拒绝 | 没有完整 warm 恢复 SLA、持久控制权恢复、跨宿主 fence 或 WDA supervisor |

未连接真机，没有运行硬件解锁/AX/HID/WDA 延迟与取消矩阵；§13.2 默认切换门槛仍未满足。构建产物未重新生成，不把历史 WASM/Node/viewer 的发布构建当成本轮验证。

# M4 第二个 PR：daemon iOS 共享文本策略（2026-12-09）

分支 `feat/m4-daemon-text`，基于上面的第一个 PR；未 commit。仅迁移 native/WDA `TypeText`，不迁移 `ReplaceText`、HID-only 输入或其他平台，不删除 `tools/input/text.rs` 的旧文本、自动补字和延迟剪贴板还原实现。真机成本基线未通过前，`PHONE_USE_IOS_EXECUTION_CORE` 仍默认关闭；只有值为 `1` 才接管迁移的请求，关闭后走原实现。Unknown 禁写与开关无关，回切不能清除隔离。

## 接缝与安全语义（§5.4、§13.4 M4）

- `phone-use-ios::text_execution::NativeHost` 和 `phone-use-ios::wda_text::WdaHost` 扩展现有 M4 `execution::Host`。浏览器与 daemon 都实例化原 M3 的 `NativeText` / `WdaText`，再调用同一个 `phone-use-execution::text::type_and_verify`；没有在 daemon 复制核验、修复或提交策略，也没有包装浏览器的整条 dispatcher。共享策略本身未改，调整只在共享机制适配层。
- daemon `Services` 注入当前设备的隧道、HID、WDA client、AX 渲染／PidCache、缓存、租约和 scope。准备后、字段读取前后、剪贴板暂存前和每次文本／提交 chord 或 WDA keys 前重查宿主授权；连接 generation 改变拒绝后续输入。scope 拒绝不发送 Return 或恢复手势。沿用 M4 的 20ms 本地取消轮询，不声称这是完整发送线性化 fence 或跨宿主互斥。
- 自动解锁沿用本机配置的设备专属密码和原状态机；浏览器仍要求人工解锁。解锁在共享文本的 8 秒计时开始后执行，**不会以取消／到期丢弃正在输入密码的 future**；解锁完成后检查剩余预算和取消，再决定是否读字段／输入。解锁自身可能超过 8 秒，不能把 8 秒当成整个含解锁调用的硬上限；保留自动解锁耗时说明、失败停用和通知。
- 保留 M3 的 Verified / Mismatch / Unavailable 分类和既有 `outcome.field_verified`、delivery、结构化 error/reason/stage。密码、掩码、缺值或不完整字段的 `submit=true` 在输入前拒绝；普通字段必须同字段、前台、geometry/session generation 核验后才能 Return。`submit=false` 可向已确认但不可读的焦点输入，并明确未核验。WDA 控制字符在发送前拒绝，native 剪贴板按字面输入；截断、空白变化、选区／重复串歧义不补字、不冒充 Verified。
- native 继续共用 M3 的 `prepare_text_paste` / `stage_text_paste` / `restore_text_paste`、原对象焦点 guard、粘贴提示和 `HidSession::text_key`。先保存可原样恢复的完整剪贴板，失败则不粘贴；输入／取消／部分失败后显式 await 清理，只在自己的文字与 change count 仍匹配时还原。新路径立即清理，旧路径的延迟还原代码保留。每个文本键／Cmd 的 Up 独立最多 500ms，一个失败仍尝试另一个；允许粘贴提示的触点也显式 await Up。清理预算独立于业务取消；无法取得原隧道或无法确认还原／释放时设置 Unknown 并禁写。
- WDA 单次 keys 绑定字段读取时的 session generation，等待有界原子回执；不因 invalid session、Unknown 或取消重建会话重打文字，不自动降为 HID。共享机制补上 daemon 的 Sent/Unknown 累计；浏览器继续使用原 CancellableTransport。再次复查 scope 后若 session generation 已变，同样拒绝。文字、读回和不可信 SDK 错误只在内存中处理，错误采用固定文案，TRACE 只保留事件／成本事实。
- native 输入后树供 `then=elements` / `observe` 在一秒内复用，保留过滤和完整性标记；提交、下一动作、实际解锁、连接重建、共享页面读取或独立重新读树使它失效。开关关闭、过期和 `keep_locked` 都不走该复用。WDA targeted value 核验没有整页树，then 的必要 source 成本另计，不增加文本核验双 dump。

## 测试先行与同一期望

先补路由和 daemon 宿主 fixture 测试，分别实际观察到 `selected(true, TypeText)` 断言失败与旧 `Services::run` 未接管 TypeText 的失败，再接入生产分支。原 M3 WDA 字段设置和六个请求／期望提为 `phone-use-ios/tests/fixtures/m3-text.rs`，M3 原核验、读次数和旧开关断言保留；daemon 通过内存 HTTP + DeviceTransport 跑真实 `Services`，对照真实浏览器执行器的 Response JSON，仅去除各调用不同的 operationId/traceId，其他结果事实完全一致。

| 共享场景（已确认解锁、无 task scope） | 文本／Return keys | value 读取 | active-element 读取 | 新增 source |
|---|---:|---:|---:|---:|
| 普通输入，submit=false / true | 1 / 2 | 2 | 4 | 0 |
| 密码，submit=true | 0 | 0 | 2 | 0 |
| 密码，submit=false | 1 | 0 | 4 | 0 |
| 输入后 value 缺失 / 截断 | 1 | 2 | 4 | 0 |

解锁、前台／旋转／尺寸／session/settings 和 scope 成本单列，不把零 source 宣传成零 I/O。scoped 任务会增加前台重查；表中次数不代表真实 p50/p95。

原 M3 native 的可读／缺值／不完整／密码／重复焦点 AX fixture 提为 `m3-native-text.rs`，daemon 验证同一个共享字段投影及同一期望；native 读回树缓存另测复用、过期、回切和 keep_locked。**没有模拟完整 native USB/RSD/HID/剪贴板握手，这些投影／缓存测试不等于 daemon native 端到端输入验收**；物理按键释放与剪贴板保障沿用同一个 M3 机制实现和 core 清理契约，仍待真机验证。

新增 daemon 回归共 9 项，连同第一个 PR 的 13 项 M4 测试为 22 项：覆盖真实旧解锁状态机完成后核验输入／提交；scope 在输入前、输入后和提交前变化均拒绝下一输入；取消／8 秒回读截止仅一次文本、零 Return；invalid-session 和丢回执不重打、不重新建 session；release_unknown 后新路径与公共旧路径入口都禁写；控制字符、失焦、TRACE／错误合成秘密串脱敏；以及上述共享 fixture 和缓存。原 M0/P0 测试未删除、未 ignore、未放宽断言。

## 第二个 PR 自动验证

所有命令均 `--offline --locked`，依赖来自本机缓存。`tracing-subscriber` 只新增为 daemon 测试依赖，用于捕获 TRACE 脱敏证据。

| 命令／模式 | 结果 |
|---|---|
| `PHONE_USE_IOS_EXECUTION_CORE=0/1 cargo test --offline --locked --no-fail-fast -p phone-use-daemon -p phone-use-ios -p phone-use-console -p phone-use-execution -p phone-use-ios-wda` | 两种模式均 daemon 263 通过、8 项权限失败；iOS 60、web 18、core 30、WDA 82 全通过；全部 doc tests 0 项，通过。无过滤／忽略 |
| `cargo clippy --offline --locked --workspace --all-targets -- -D warnings` | 通过；既有依赖／vendor 警告未修改 |
| `cargo fmt -p phone-use-ios -p phone-use-daemon -- --check` | 通过；两个新增共享 fixture 另经 `rustfmt --edition 2024 --check`，不格式化 vendor |
| `cargo check --offline --locked --target wasm32-unknown-unknown -p phone-use-console` | 通过 |
| `git diff --check`、vendor diff | 通过、vendor diff 为空；未 commit |

daemon 的 8 项权限失败与第一个 PR 上方列出的完全相同，均为 `Operation not permitted`。两种模式均请求沙箱外重跑，工具都以 `Rejected("approval request failed")` 拒绝创建进程；没有把这些失败登记成通过，**“开关双态全量测试全部通过”的验收条件仍受环境阻塞**。补充运行 `phone-use-ios-device` 全量测试为 50 通过、3 项同类 socket 权限失败（`watch_devices_at_errors_when_listen_rejected`、`watch_devices_at_streams_usb_and_filters_network_over_usbmuxd_plist_protocol`、`watch_devices_at_times_out_when_handshake_stalls`）；该补充命令的提权重跑同样被工具拒绝。

本 PR 没有真机或浏览器端到端测试，§13.2 的 native/WDA 同机旧／新路径、普通／密码／WebView 可读率、核验 2R、解锁／scope／prompt／剪贴板成本、then 端到端 p50/p95 与取消到物理释放均未验证。§12 C05 的自动证据新增为共享焦点／提交门控，C06 保持 Unknown 禁写、不重放；完整 fence、任务续跑、WDA supervisor、持久恢复及 replace 的 3R 验收仍不在本切片。默认切换门槛尚未满足，不生成 WASM/Node/viewer 发布产物。
