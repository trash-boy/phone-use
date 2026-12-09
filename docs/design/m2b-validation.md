# M2b 第一切片：Android 文本验收（2026-12-09）

分支 `feat/m2b-android-full`，基于 M4；未 commit。按本次任务允许的拆分，**仅交付范围 1：字段解析／回读和共享文本策略**。范围 2 的 gesture/scroll/settle 未迁移，不宣称完整 M2b 或 v2。真机成本、可读性和物理释放尚未验证，继续阻塞默认切换。

## 开关、范围与兼容

native 启动前设 `PHONE_USE_ANDROID_EXECUTION_CORE=1`；浏览器连接前设 `localStorage.setItem("PHONE_USE_ANDROID_EXECUTION_CORE", "1")`，直接 WASM 构造器可设 `executionCore: true`。同一个 ictl-adb 执行器／core 策略同时供 native 和 WASM 使用；不要求 Send/Sync，不 spawn 输入 future。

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

[34 个共享场景](../../crates/ictl-adb/tests/fixtures/m2b.json) 覆盖普通、密码、掩码、缺 text/password/package/ID、focused 与 focusable 区别、失焦、重复 ID、截断、旋转／分辨率改变、唯一及歧义插入、标点不匹配、replace 清空失败、已相等、空文本、控制字符，以及 submit 分类和 1R/2R/3R 断言。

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

- `PHONE_USE_ANDROID_EXECUTION_CORE=0 cargo test --locked -p ictl-execution-core -p ictl-adb -p ictl-web -p ictl-ios`：155 项通过（core 33、ADB 44、web 18、iOS 60），doc tests 全部通过（0 项），无过滤／忽略。
- `PHONE_USE_ANDROID_EXECUTION_CORE=1 cargo test --locked -p ictl-adb -p ictl-web`：ADB 44/44、web 18/18，doc tests 全部通过（0 项），无过滤／忽略。共享 fixture 内又显式分别运行开关两侧，不依赖并发修改进程环境。
- `sh browser-control/scripts/build-wasm.sh`：成功重新构建 WASM，并生成本轮 web／Node wasm-bindgen 产物；`node --test browser-control/tests/android.test.mjs`：85/85，无跳过，包括原有 46 项和新增 39 项。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`：通过。
- `cargo check --locked --target wasm32-unknown-unknown -p ictl-web`：通过。
- 对修改的 Rust crate 执行 `cargo fmt`／`cargo fmt --check`（`ictl-adb`、`ictl-execution-core`、`ictl-web`，另检查仅注释变化的 `ictl-protocol`）；`git diff --check` 通过，vendor diff 为空，未 commit。
- 额外尝试启用 `--features ictl-adb/native` 的完整测试：44 项通过，3 项既有 socket 测试受沙箱阻断：`server::tests::{a_failure_says_why, lists_devices_and_runs_commands, no_server_is_a_clear_error}`。三项均在本地 listener bind 返回 `Operation not permitted`。立即请求沙箱外重跑，工具返回 `Rejected(approval request failed)`，无法完成该复验；这 3 项没有算作通过，也未修改 ignore 或断言。

没有 Android 真机测试；本轮实际 WASM/Node 结果不替代 §13.2 的同机原路径／新路径 p50/p95、2R/3R 时间成本、可读覆盖率或物理释放证据。
