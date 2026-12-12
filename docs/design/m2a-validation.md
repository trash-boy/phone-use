# M2a 验收记录（2026-12-09）

分支 `feat/m2a-android-core`，基于 M1；未 commit。实现的是默认关闭的最小 Android 切片，真机基线未验证，**不满足默认切换条件，不宣布 v2**。

## 实现与开关

- 按设计 §3/S1 新增唯一的 `phone-use-execution`，不新增 contract/store crate；模型、DeviceBackend、LocalFuture、Clock、cx、binding/permit/trace 分开。
- DeviceBackend 暂只接 snapshot，backend/future 无 Send/Sync、core 不 spawn。daemon 沿用 Actor/LocalSet；node 补 current-thread/LocalSet，设备 future 不跨线程搬运；浏览器同样调用 phone-use-android 的同一份策略。
- cx 只管一个总预算及取消，读树、fallback、sleep、几何读取均使用剩余预算；零预算不发 I/O。取消唤醒挂起读取及轮询 sleep，取消后不启动下一次读取。已在手机运行的 uiautomator 命令不因此被宣称物理停止。
- DeliveryTracker 在 wait 栈内，随 WaitReport 返回；只读 wait 为 NotSent，Unknown 不被后续 Sent 覆盖。TraceContext 独立传入/返回，沿用有效 trace，缺失时生成进程本地相关 ID，不提供跨重启幂等保证。
- Android 保留完整 class、短类型 alias、ID alias、原始树数量和字段来源；EditText 内容放入 Debug 脱敏的 value，不复制为显示 label，文本等待排除整个可编辑节点。结构等待可显式等待输入框。
- NodeKey 仅是 snapshot 内 ordinal；stamp 分开记录本地 device epoch、geometry generation、revision。control generation 暂为 0，M2a 不据此授权。没有 TrackId、跨快照关联或可复用原生引用，重复 label 不合并。
- 输入 permit 仅为后续接缝，检查 binding/stamp；没有迁移 raw input 或实现发送 fence。tap_element 只替换 selector 排序，旧点击、滚动编排和 P0 回滚规则继续使用。

默认路径仍是旧实现。native daemon/node 启动前设 `PHONE_USE_ANDROID_EXECUTION_CORE=1`；浏览器设 `localStorage.setItem("PHONE_USE_ANDROID_EXECUTION_CORE", "1")` 后重连。直接 WASM 构造器可传 `executionCore: true`。
回切前静止队列；native 移除变量并重启，浏览器 `localStorage.removeItem("PHONE_USE_ANDROID_EXECUTION_CORE")` 后重连。既有执行器不动态切换。

## 契约和对照

先写 fake 契约并确认缺实现时失败，再接内核。`test-support` feature 提供 !Send FakeBackend/FakeClock，生产使用 phone-use-runtime 的 monotonic clock/timer。
native 和 WASM 的 AndroidCommands 读取同一份 [16 场景 fixture](../../platforms/android/tests/fixtures/m2a.json)，在开关两侧运行；共同场景逐项比较响应 kind、text/message、outcome 及实际 tap 指令。
新语义差异显式标记 `parity: false`，不能拿它们伪称旧实现也通过：kind-only tap、结构等待 EditText、完整 raw type/role、声明的 ID alias 精确匹配，以及空树/Partial/未知覆盖不能证明消失。
auto 精确组优先、组内 index 越界不回退，text/description/identifier 三种 P0 样例均保留；contains 及滚动精确优先仍跑既有测试。输入值不冒充搜索结果。
测试还覆盖非空原树过滤后为空、禁用节点、截断/坏 XML、挂起 I/O、轮询 sleep 中取消、fallback 前取消、剩余 timeout、stale stamp/permit、Unknown delivery、trace 保留及敏感值 Debug。

| §12 条目（B 面） | 本切片证据 | 保留边界 |
|---|---|---|
| I01/I02 | 精确/结构/alias 排序、index 消歧和 P0 滚动对照 | 命中容差、目标漂移、落定/回弹与新手势保护未迁移，真机未验证 |
| V06 | snapshot 内唯一 NodeKey，重复文本不合并，stale stamp 被 permit 接缝拒绝 | TrackId、虚拟列表跨快照关联未实施 |
| V07 | device/control/geometry/revision 分离，旧 geometry permit 拒绝 | 截图与输入原语同代次的完整宿主 fence 尚未接入 |
| Q05 | wait 无输入重放；operation/trace 只相关；Unknown 累计不降级 | 不承诺普通 MCP 跨调用幂等或新账本 |
| Q06 | cancel/预算截止后无下一次 read/fallback；WASM AbortSignal 直接唤醒 | 发送线性化、撤权、contact release 属后续输入/fence 阶段 |
| Q08 | WaitEvidence 显式 Pending/Appeared/Disappeared/InsufficientEvidence；取消/预算终止 | 未迁移的手势和控制状态机不宣称通过 |

## 验证

结果：core 7 项、ADB 37 项通过；ADB 完整单测在新开关开启时也为 37 项通过。实际 WASM `android.test.mjs` 为 46 项通过。workspace 去除本次 71 项沙箱受限测试后 1099 项通过、4 项既有 ignored（不重复计入 CLI 子进程自身的测试摘要）；下列 fmt、clippy、WASM 编译均通过。

- `cargo clippy --workspace --all-targets -- -D warnings`。
- 已执行 `cargo fmt --all`，撤回其递归产生的 vendor 格式变化；随后用 workspace 的 `cargo fmt` / `cargo fmt --check` 验证，最终 vendor diff 为空。
- native core/ADB 单测，开关默认及 `PHONE_USE_ANDROID_EXECUTION_CORE=1` 两侧；workspace 排除下述受限项目后运行其余测试。
- `cargo check --locked -p phone-use-console -p phone-use-execution --target wasm32-unknown-unknown --features phone-use-execution/test-support`；实际 build-wasm + wasm-bindgen Node 产物执行 `android.test.mjs`，含共享 fixture 和取消/预算测试。
- workspace 全量已尝试：71 项因沙箱禁止 TCP/Unix socket 或依赖它的子进程而受限。完整名单见 [本次排除项](m2a-sandbox-skips.txt)，没有修改测试 ignore 属性。升级事务 fixture 的超时来自其子进程 UnixListener 无法 bind；不列为通过。既有 4 项 ignored 仍为 ignored。

可复现其余 workspace 测试：

```python
from pathlib import Path
import subprocess
names = [s for s in Path('docs/design/m2a-sandbox-skips.txt').read_text().splitlines()
         if s and not s.startswith('#')]
args = ['cargo', 'test', '--workspace', '--no-fail-fast', '--']
for name in names:
    args += ['--skip', name]
subprocess.run(args, check=True)
```

## 未验证与未实施

§13.2 同机同场景 Android 真机基线（延迟、读树、取消、截图坐标）全部未验证，阻塞默认切换。测试为自动 fake/Node-WASM，不能代替真机 p50/p95 或物理停止确认。
multi-window dump 尚不能排除全屏覆盖，新路径的 disappeared 保持 InsufficientEvidence 至预算结束；不将几何过滤后的空集合当作消失证据。
完整 raw input/lease/fence、元素跨快照追踪、focused/secure 回读属于后续阶段。按本次范围不做两树 settle、text 机制、手势、滚动策略、iOS、HDC 或 v2 发布声明。
