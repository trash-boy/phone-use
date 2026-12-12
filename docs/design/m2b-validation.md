# M2b 第一切片：Android 文本验收（2026-12-09）

前半部保留范围 1 的历史验收；本轮范围 2 的最新实现、验证和未验证项见文末。

分支 `feat/m2b-android-full`，基于 M4；未 commit。按本次任务允许的拆分，**仅交付范围 1：字段解析／回读和共享文本策略**。范围 2 的 gesture/scroll/settle 未迁移，不宣称完整 M2b 或 v2。真机成本、可读性和物理释放尚未验证，继续阻塞默认切换。

## 开关、范围与兼容

native 启动前设 `PHONE_USE_ANDROID_EXECUTION_CORE=1`；浏览器连接前设 `localStorage.setItem("PHONE_USE_ANDROID_EXECUTION_CORE", "1")`，直接 WASM 构造器可设 `executionCore: true`。同一个 phone-use-android 执行器／core 策略同时供 native 和 WASM 使用；不要求 Send/Sync，不 spawn 输入 future。

开关关闭的执行器保留旧输入机制及提交行为。静止队列、核对设备后移除变量／localStorage 并重新连接即可回切。已有执行器的 Unknown 禁写屏障不会被关闭开关解除；本切片没有跨执行器重建或重启的持久屏障，重连必须人工核对，不能据重连成功自动重发。

新路径有意差异：

- `submit=true` 只接受唯一可编辑焦点、显式非密码、完整 text、可区分的字段身份及同前台／窗口／几何证据；密码、掩码、缺属性、重复 ID、截断等在 preflight 拒绝，`NotSent`。没有 AI 可开启的未核验提交豁免，遵循 §16 默认。
- 普通 `submit=false` append 做一次焦点检查后输入，不额外支付输入后 dump；返回 `field_verified=false`，文字提示查看屏幕。无可确认焦点则不输入。
- replace 同样迁入共享策略：已有值相同则不输入；否则显式执行 Ctrl+A 和 Delete 两个原语，各自检查 context、累计投递并 await cleanup；读回同字段确实为空后才插入。删除失败不插入，不再用固定 200 次退格回退。
- 没有光标的 append 采用 core 唯一精确插入判定；歧义、格式变化、不匹配、失焦、窗口或几何变化、超时及取消都不提交。不会删空白／标点凑成成功。含换行、Tab 等控制字符在 preflight 拒绝，避免通过 shell Enter 绕过提交门控。
- 已确认发送的输入保留 Sent；未知回执为 Unknown，绝不换机制重输。仅 paste 明确返回 `false`（未投递）才允许退至 shell ASCII／当前 ADBKeyBoard。新路径的错误和 Debug 不含输入、读回值或 SDK 错误内容。

## 解析、字段绑定与成本

`UiNode` 保留 `focused/password: Option<bool>`、显式 text 完整性、身份完整性、package 和多窗口 ID。保留既有 1024 字符显示投影，同时记录超过上限、缺值、显式截断和省略号的不可核验事实；空串和缺值不同。focusable 不作为 focused。独立严格 XML 解析检查坏 XML、属性重复、实体、原始节点数、隐藏重复 ID、唯一焦点及已知可编辑类型；不可读 WebView／自绘字段不推断为可读。

文本读取主动使用普通 `uiautomator dump --compressed`，不先试失败的 multi-window dump。每份树前后读取 `dumpsys window`，绑定完整 `mCurrentFocus=Window{...}` token 和前台 package；字段 ID／class／package／显式 window、设备 epoch、hierarchy 几何分别参与前后核对。每个写入前另查窗口并检查取消。多窗口 XML 的 window ID 有 fixture；实际文本路径依靠焦点窗口 token，OEM 格式或缺失信息无法确认时拒绝核验。没有永久 TrackId 或完整宿主 fence。

| 调用 | 树读取（R） | 其他机制／限制 |
|---|---:|---|
| 普通 append，submit=true | 通常 2R | 前后字段；scrcpy 路线正常 6 次窗口守卫，paste 一次，Enter 一组 Down/Up；native shell Enter 退路另多一次窗口守卫。 |
| 普通 append，submit=false | 1R | 不读输入后字段，不声称 Verified；窗口守卫另计。 |
| 密码／未知 submit=true | 最多一次字段树后拒绝 | 无文字／Enter；焦点窗口本身不可读时可能零树即拒绝。 |
| replace，submit=false/true | 通常 3R | 前值／清空确认／最终值；选择、删除、窗口守卫、输入和可选提交另计。 |
| replace 已等于目标 | 1R | `delivery=NotSent, field_verified=true`；如要求提交，单独发 Enter。清空为空目标可只需前值和清空确认两份树。 |
| 无提交的核验 replace → then=elements/observe | 零额外树（1 秒内，一次复用） | 保留最终同字段 XML，兼容中间只等待的 Settle；新的输入／独立请求、过期、失败或开关切换使缓存失效。提交后使树失效，之后必要的页面读取成本单列。 |

8 秒总业务预算包含窗口、字段读取、输入和核验；读取通过 cx 传播剩余 deadline／取消，Shell 原子命令收到剩余 timeout，不重试或启动额外 fallback dump。树成本 2R/3R 是自动测试的 I/O 计数，**不是设备延迟实测**；R 的 1–3 秒假设及窗口守卫开销均未验证。不能宣称 text 是廉价能力。

## 取消、释放与未知

共享策略逐清空原语、输入、回读和提交检查 context，并显式 await cleanup；不取消整个输入 future。Shell input text/keyevent/keycombination 是有限原子 CLI，等待 bounded 回执，无法确认时 Unknown 并禁写；本切片不声称已中断 Android 上运行中的命令。

浏览器专用文本 key 路径在 Down 回执成功、失败、丢失或业务 Abort 后都单独尝试并等待 Up；Up 不使用业务 AbortSignal，独立上限 500ms。Down／Up 回执不确定时整个输入为 Unknown，同执行器后续动作拒绝。已确认 paste 回执之后的取消保留 Sent，停止回读／提交，不重复粘贴。等待期间仍持有执行器 mutex，后续请求不能穿插；不依赖 Drop 异步释放。

上述是按键的机制保证，**不代表触点 contact release 已迁移**。input motionevent 的 UP、长按／drag 清理、USB 断开后的物理释放、接管交权和取消→物理释放 p95 均留待范围 2 与真机验收。

## 测试先行与对照

先加入共享文本 fixture 并运行测试，实际观察到旧路径在普通提交场景 `reads=0`、期望 `reads=2` 的失败，再实现适配。没有删除原测试断言：原有三项 legacy 输入机制测试显式固定开关关闭；新同源 fixture 在 native 和真实 Node/WASM 下各跑开关两侧，固定兼容差异。

[34 个共享场景](../../platforms/android/tests/fixtures/m2b.json) 覆盖普通、密码、掩码、缺 text/password/package/ID、focused 与 focusable 区别、失焦、重复 ID、截断、旋转／分辨率改变、唯一及歧义插入、标点不匹配、replace 清空失败、已相等、空文本、控制字符，以及 submit 分类和 1R/2R/3R 断言。

额外 native/core 测试覆盖 ASCII 分段与 Unicode ADBKeyBoard 实际机制、字段回读错误／挂起及 8 秒总预算、窗口漂移、取消后无后续原语、clear 后取消必须 await release、Unknown 不 fallback／重放且跨开关回切禁写、post-read 缓存复用。WASM 额外验证取消 Down 后等待 Up、Down 失败仍发 Up、Up 失败／挂起 500ms 后禁写，以及已确认 paste 后取消不误判 Unknown。日志／错误使用合成秘密串检查脱敏。

## §12 B 面登记及剩余工作

| 条目 | 本切片证据 | 后续边界 |
|---|---|---|
| I03 | 单个 &mut 执行器；WASM mutex 等待文本按键收尾，原语序列有界 | 完整 lease、缓冲与控制优先通道未实施。 |
| I04/I05/I06 | 文本不猜手势；按键取消独立 Up、未知禁写；字段 geometry 改变拒绝提交 | 手势独占、ContactGuard/CleanupPermit、motionevent UP 和长按结束未迁移。 |
| I08–I10、V05、C01/C02 | 文本取消／Unknown 不发恢复滚动或重试文字 | 共享低惯性 search、吸附／回弹、滚动恢复及速度证据属于范围 2。 |
| V06/V07 | 唯一字段／原始重复 ID、设备／窗口／几何绑定；歧义及变化拒绝核验 | 完整跨快照 TrackId、原生引用与 contact geometry 冻结未实施。 |
| C05 | 手机字段焦点与可读性决定输入／核验／提交，不采用 DOM 焦点 | OEM／WebView 真机覆盖率未验证。 |

范围 2 待做：gesture/scroll/settle 共享策略接入；廉价新帧／截图证据与自动 settle ≤400ms、零慢双 dump 计数；吸附／回弹／终点探测；motionevent UP／长按释放的取消注入；native/WASM 对照与对应 §12 B 面验收。现有 Android Settle 仍沿用旧实现，本次没有把其“等待结束”当成新的视觉稳定证据。

## 自动验证

- `PHONE_USE_ANDROID_EXECUTION_CORE=0 cargo test --locked -p phone-use-execution -p phone-use-android -p phone-use-console -p phone-use-ios`：155 项通过（core 33、ADB 44、web 18、iOS 60），doc tests 全部通过（0 项），无过滤／忽略。
- `PHONE_USE_ANDROID_EXECUTION_CORE=1 cargo test --locked -p phone-use-android -p phone-use-console`：ADB 44/44、web 18/18，doc tests 全部通过（0 项），无过滤／忽略。共享 fixture 内又显式分别运行开关两侧，不依赖并发修改进程环境。
- `sh console/scripts/build-wasm.sh`：成功重新构建 WASM，并生成本轮 web／Node wasm-bindgen 产物；`node --test console/tests/android.test.mjs`：85/85，无跳过，包括原有 46 项和新增 39 项。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`：通过。
- `cargo check --locked --target wasm32-unknown-unknown -p phone-use-console`：通过。
- 对修改的 Rust crate 执行 `cargo fmt`／`cargo fmt --check`（`phone-use-android`、`phone-use-execution`、`phone-use-console`，另检查仅注释变化的 `phone-use-protocol`）；`git diff --check` 通过，vendor diff 为空，未 commit。
- 额外尝试启用 `--features phone-use-android/native` 的完整测试：44 项通过，3 项既有 socket 测试受沙箱阻断：`server::tests::{a_failure_says_why, lists_devices_and_runs_commands, no_server_is_a_clear_error}`。三项均在本地 listener bind 返回 `Operation not permitted`。立即请求沙箱外重跑，工具返回 `Rejected(approval request failed)`，无法完成该复验；这 3 项没有算作通过，也未修改 ignore 或断言。

没有 Android 真机测试；本轮实际 WASM/Node 结果不替代 §13.2 的同机原路径／新路径 p50/p95、2R/3R 时间成本、可读覆盖率或物理释放证据。

## 范围 2：Android gesture/scroll/settle（2026-12-09）

分支 `feat/m2b-android-gesture`，承接已提交的范围 1；本轮不 commit。native 与 WASM 在同一个 `phone-use-android::gesture_execution` 适配器调用 core 的 atomic gesture、settle、landed、find_with_scroll 和 scroll_collect；开关与回切沿用上文，默认关闭。没有 Android 真机基线，**不宣称完整 v2 或实时触摸能力**。

### 手势、取消与宿主所有权

- 迁移 tap、多次点击、tap_sequence、swipe、long_press、tap_element（含滚动）、scroll_collect 和 Settle。core 明确区分单点和带 Duration 的有限 stroke；Android 保留一次 `input tap`／`input swipe` 的系统机制，不逐 Move 启动 shell，不把不可靠的跨进程 downTime 冒充实时流。
- swipe／long_press 的合法时长不再静默截成 5 秒。`draganddrop` 的固定系统长按无法精确表达现有可变 hold，所以 `hold>0` 新路径在任何设备 I/O 前返回 `UNSUPPORTED_PARAMETER / NotSent`，不暗改 hold、不 fallback 为普通 swipe。开关关闭的旧路径保持原有行为。
- 在实际发送前就登记可能存在的 contact 并封写；正常原子回执／UP 确认才解除本次临时屏障。即使不遵守接缝的嵌入宿主强行 drop 在途 future，也不能开始另一次输入；这种情形不虚报已释放。
- 每个有限原语前核对取消和冻结的几何／焦点窗口；长按、滑动的在途回执必须 await。取消只停止后续输入，**不能声称即时中断已经下发的原子 OS 手势**。取消完成可能包含该动作剩余时长；500ms 仅为随后清理 RPC 的独立预算。
- 发生取消、投递未知或原语失败后，core 使用不可由工具请求构造的 CleanupPermit，对本 actor 的旧 contact 单独发送 `input motionevent UP`。此前发送先收到有界回执／确认失败，才启动清理；不在普通 Move 之后留可重放队列。清理不继承已取消的业务 AbortSignal、不重置全局取消；Up 收尾也不等于撤销手机已经识别的 tap／长按。
- 浏览器有限 gesture 与 UP 各持独立 shell AbortController；成功的输入回执不因同时到达的业务取消被重分类为 Unknown。500ms 清理超时、错误或原输入未知均保留 Unknown，并封锁同执行器后续写入；关闭实验开关不能解除。同步 Drop 仅 abort 旧 transport，真正的 UP 是显式 awaited 清理，不能靠异步 Drop 保证释放。
- native daemon 的 foreign Actor 现在按开关获取本地取消句柄：reply 丢失后信号取消并 await 执行 future，清理前不释放 admission pass 或进入下一请求。node relay 的 CANCEL、停止及断连／解析失败同样 await 收尾；CLI 对启用 core 的设备发送停止信号并等待任务，清理期间保留 serial，不直接 abort 设备任务。关闭开关保留旧宿主取消行为。

### settle、像素证据与成本

自动 settle 总额外预算 400ms，单探测最多 200ms，0 禁用；显式 Settle 至多 1500ms。没有可用廉价来源立即返回结构化 `Unverified(NoCheapEvidence)`；超时／变化返回 Unverified 或显式 TimedOut。请求完成不再伪报“画面已稳定”。自动路径没有任何 uiautomator dump／dumpsys 前台探测，也不启动 screencap 兜底。

浏览器直接读取已经运行的 scrcpy FrameMailbox，使用原始 sequence、decoder epoch、单调 capturedAt 和尺寸；不调用可能等待 1800ms、附带双 viewport RPC 的 video.snapshot。对已到达画面采样 64×64 RGBA，调用与 iOS 同一个 `pixel_fingerprint`；重复复制旧帧不会制造新采集序号。两份可靠新样本须跨 250ms 且设备／来源代次／几何一致才 Stable，报告 `scope=pixels`。像素证明不授权业务成功、字段或目标身份。

Frame 与 Screenshot 都是像素范围，允许前台／loading 为 Unknown；不把它们伪装为树证明。native NativeImages 目前没有已测 p95≤200ms 的主动截图证据源，默认立即 Unverified；Images 接缝允许宿主提供有 provenance、可取消的廉价像素证据，native fake 覆盖同一 RGBA 哈希策略。不以默认启动双 PNG 或双慢树代替成本验收。

一次 swipe 的自动证据（包括 Unverified）会被紧接着的默认 then-settle 一次复用，避免两次支付 400ms。显式定位取得的 landed 树在 1 秒内供 Settle／elements／observe 复用；新输入、独立观察过期或回切使缓存失效。像素来源的几何变化只更新像素证据代次，不污染滚动树的 geometry generation。

本轮 WASM 压力序列暴露嵌套截止时间／轮询定时器问题：child 预算现在直接限制在父绝对 deadline，sleep 使用一份已受剩余预算限制的可取消 timer，不再为每次短 sleep 另建 deadline timer。没有修改 vendor／registry 文件。无外加保活 timer 的完整实际 Node/WASM 测试用于验证该修正。

### 滚动、吸附／回弹与投递事实

- 复用 iOS 已使用的 `ViewportFingerprint`、core landed 与 Endpoint 策略：指纹来自实际有序节点内容、位置、字段 provenance、前台窗口和设备／几何代次，不来自请求滑动距离。Partial、空树、可见 ProgressBar 或无法排除覆盖的 multi-window 投影不能证明落定／终点。
- 搜索默认一秒、35% 可视区的低惯性系统 stroke；小探测为四分之一距离。滚动后先尝试廉价视觉证据，再由共享显式 landed 做必要列表读取（至多 2500ms，可靠样本跨 250ms）。这些定位读树单独计成本，**不属于自动 settle 的零 dump 承诺**；慢 dump 无法容纳时拒绝定位，不能因性能放松点击保护。
- 瞬停后继续吸附、过冲后回原位置都不直接成为新行或 End。完整无进展后还需两次同向小探测；新内容重置计数，max 不足只能 MaxScrolls。回滚和小探测均计入总手势上限，取消／Unknown 后不恢复位置。
- auto 每屏精确优先；contains 可立即命中。候选回滚后重新查找，最终点击独立落定／刷新；重复身份或目标／前台／几何变化拒绝点击。没有跨设备永久 TrackId。
- collect 按相邻窗口的固定边缘和有序 overlap 去重，保留同名不同节点，不按 label 全局去重；默认停在实际位置，不自动回起点。复杂虚拟化列表的原生引用／TrackId 与行归并覆盖仍需真机及后续身份工作。
- `Outcome.side_effect_delivery`／错误信封 `sideEffectDelivery` 是可选新增事实；正常旧响应省略，兼容旧 JSON。搜索取消时目标 tap 可以是 NotSent，同时已滚动为 Sent／Unknown。MCP 保留主 delivery、独立 side-effect delivery、稳定证据和 collect 数据，不用 tapped_nothing 抹去已执行前缀。

### 测试先行与契约登记

首先观察自动 settle 缺失结构化 Unverified、长按取消仍返回成功且没有 UP 的失败，再实现迁移。新增 [14 个同源 native/WASM fixture](../../platforms/android/tests/fixtures/m2b-gesture.json)：初始命中／contains、新旧瞬停点击对照、吸附、回弹、短预算、晚到内容、歧义、几何变化、重复行、精确优先、反向重新查找和总预算不越界。原有断言保留；旧的“max 之外还能额外回滚”机制测试显式固定 legacy，core 的总上限由新 fixture 验证。带新原始写入守卫的 scripted phone 补真实焦点窗口证据，几何 fixture 补完整根节点。

native/core 还覆盖哈希稳定／变化／挂起／重复采集序号／几何变化、零 dump 与 200/400ms 计时、取消后 Up、释放未知禁写、Unknown 不 fallback／重发、合法长时长和不可表示 hold、落定快照／自动证据复用。WASM 真实执行 fixture，另外验证旧帧无效、无廉价源零 shell、两次 settle 不重复探测、取消时等待在途命令回执及隔离的 UP、UP 失败／挂起后禁写和 transport abort。

| §12 B 面 | 自动证据 | 仍未验证／未实施 |
|---|---|---|
| I03–I06 | 单 actor／mutex，逐原语检查，native 宿主持有 future 和 pass 至收尾；UP 独立入口，Unknown 禁写 | 全入口 lease/fence、实时队列／控权优先通道、完整生命周期矩阵、物理 contact=0 未验证。 |
| I08–I10、V05 | 慢滑／小探测、瞬停／吸附／回弹／新内容、总手势预算及反向刷新 | 不提供实时 shell Move／速度保持能力；真机漏目标率、误 End 和物理时长未测。 |
| V06/V07 | 原始窗口／字段 provenance、邻接与几何指纹、歧义／代次变化拒绝；旧采集序号不能 Stable | 永久 TrackId、OEM overlay 与复杂复用列表未完成；像素 hash 不是输入授权。 |
| C01/C02/C05 | 不预测滚动位置，取消无恢复手势；沿用范围 1 字段焦点／提交门控 | 控制台阅读锚点属 A 面；全局控权恢复仍属 M6。 |

### 本轮验证

本节末记录最终复验命令和结果。真机 p50/p95、截图／树实际成本、取消到物理释放、UP 对 OEM／Android 版本的覆盖、拔 USB／杀页面释放均**未验证**；仍阻塞默认切换和完整 v2 宣告。

最终复验结果（与范围 1 的历史数目分开登记，不重复累计）：

- `PHONE_USE_ANDROID_EXECUTION_CORE=0 cargo test --locked -p phone-use-android -p phone-use-execution -p phone-use-ios -p phone-use-console`：164 项通过（ADB 52、core 34、iOS 60、web 18）；doc tests 全部通过（0 项），无过滤／忽略。
- `PHONE_USE_ANDROID_EXECUTION_CORE=1 cargo test --locked -p phone-use-android -p phone-use-console`：ADB 52/52、web 18/18，doc tests 全部通过（0 项），无过滤／忽略。共享 fixture 还在测试内部显式分别运行新旧路径。
- 本轮重新运行 `sh console/scripts/build-wasm.sh`，同时生成 web 与 Node wasm-bindgen 产物；实际 `node --test console/tests/android.test.mjs`：104/104，通过且无跳过／取消。包含此前 85 项、14 个同源滚动 fixture 和 5 项 WASM 机制测试；未以旧构建产物代替本轮复验。
- `cargo test --locked -p phone-use-node --lib --bin phone-use-node`：3/3，包括真实 Android 适配器的 cancel/stop/disconnect 收尾、CLI 保留 core 任务等待释放、legacy 保留 abort 行为；全部使用本地 future／channel，无 TCP。
- `cargo test --locked -p phone-use-daemon m2b_actor_cancel --lib`：1/1；验证 caller future 丢失后 actor 仍完成 cleanup，下一请求只能在释放之后进入。其余 daemon 测试未在本轮整体复验，不把过滤项当作通过。
- `cargo test --locked -p phone-use-mcp m2b_scroll_side --lib`、`cargo test --locked -p phone-use-mcp pixel_settle_status --lib`：各 1/1；保留错误／未命中／collect 的独立滚动投递，以及 Unverified 不阻挡必要截图。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo check --locked --target wasm32-unknown-unknown -p phone-use-console`：通过。
- `cargo fmt` 及 `cargo fmt --check` 仅覆盖修改的 workspace crate：`phone-use-android`、`phone-use-execution`、`phone-use-console`、`phone-use-protocol`、`phone-use-mcp`、`phone-use-daemon`、`phone-use-node`。`git diff --check` 通过；vendor diff 为空；未 commit。
- 另执行 `PHONE_USE_ANDROID_EXECUTION_CORE=0 cargo test --locked -p phone-use-android -p phone-use-node --features phone-use-android/native --no-fail-fast`。4 项既有 TCP 测试在 listener bind 返回 `PermissionDenied / Operation not permitted`：ADB 的 `server::tests::{a_failure_says_why, lists_devices_and_runs_commands, no_server_is_a_clear_error}` 和 node 的 `the_gateway_drives_an_android_phone_through_the_node`。立即请求沙箱外重跑，工具返回 `Rejected(approval request failed)`。这 4 项未计通过、未删除／放宽断言、未改 ignore；不能用上述无 TCP 单测代替完整 gateway→node→ADB 集成验证。
