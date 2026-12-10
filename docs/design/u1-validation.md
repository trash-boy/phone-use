# U1 PR 1：A 面基本交互安全验收

日期：2026-12-09。分支：`feat/u1-interaction`，基于 M6a fence / WDA supervisor；未 commit。
范围对应 execution-core §13.4 U1 的第一个切片。列表稳定 key、阅读锚定、焦点恢复属于后续 U1 PR；本记录不宣布完整 U1 或 §12 的 34 项验收通过。

## 实现与配置 v1

- `interaction::safety` 为 native/WASM 共用的纯状态机，时钟由事件显式传入。iOS 自动模式使用设备 pt；截图通过 coordinateMapping，视频通过屏幕点尺寸映射。CSS 缩放、letterbox、裁剪 offset 与 DPR 不作为分类单位。Android/HDC 及缺几何的旧版截图没有可信 density 时，要求显式选择点击、长按、滑动或长按拖动，不猜测 CSS px 与 Dpt 的关系。
- 默认 slop=8 Dpt，长按=500ms、资格=6 Dpt。累计最大位移超过 8 后不退回 tap；6–8 候选区失去长按资格；先确认长按后移动只生成一次带 hold 的离散 swipe。一个 primary pointer；冻结几何，捕获后出界夹紧，连续出界 500ms 取消。相同几何的新截图不重建 image/capture；几何、owner、generation 改变取消旧输入。
- Rust 控制台保持 pointerup 后一次派发，**没有启用实时 Down/Move/Up**。取消尚未派发的手势不制造手机 Up。已经派发的有限原子手势由既有 M6a actor/backend 负责完成和 contact 收尾；UI 只停止后续、标 Unknown，不能声称已撤销原子动作，也不另发补偿 swipe。
- pointercancel、lostpointercapture、blur、hidden、pagehide、卸载、连接/WS 状态与 fence 改变统一清空普通输入，释放 DOM capture。旧 viewer 既有 touch 流仍保留原设备/view/gesture 的 Up；取消不被普通 busy/read-only 门挡住。Up 未确认后清空普通队列并禁止新 Down，要求核对/重建连接。
- 每设备 1 in-flight、4 个待发离散操作；排队超过 250ms 或超过上限变 NotSent 并提示。每个 move 参与滞回计算，只保留当前端点；坐标与 overlay 按 20ms/50Hz 发布，不积压离散 move。旧 viewer 额外保留单 latest move、50Hz 限流和 100ms 新鲜度；Up 越过未发 move，不合并 Down/Up。
- 本地按下立即创建 Pending，入队为“排队中”，收到协议接受/投递回执才为“已发出 · 未核验效果”。明确 NotSent 淡出 1.25s 并提示；传输异常、撤销在途或 Unknown 保留琥珀标记“先核对”，禁止自动重试。相同 operation 使用同一 keyed SVG group；重复/迟到 reply 不创建第二轨迹或覆盖 Unknown。人工核对按钮需要新截图与无在途操作，且仍受服务器 fence 约束。
- 帧 freshness 独立于 ready/status：实际 canvas 绘帧才写本地单调时间戳；视频 age>500ms 显示延迟、>2s 标过期并拦截；截图 >5s 标过期，须刷新。请求时间与服务器 age 保守计入传输等待，不跨机器相减墙钟。断线/撤权使旧 stamp 失效，重连必须新帧；重复缓存不刷新采集身份。fleet 使用服务器 frameAgeMs 加本地经过时间、独立时钟，失败/断线/超龄显示“过期 · 缓存画面”。图片/设备 ready/任务成功均不由 overlay 预测。

## 自动化记录

| 条目 / 面 / 路线 | 自动覆盖与样本 | 结果 |
|---|---|---|
| I01/I02/I04 A，Rust→WASM Node | 0.5×/1×/2×、letterbox、density=2、crop offset；7.9/8.1 往返 100 次；499/500/501ms、6/6.1 Dpt；hold→drag | Pass（逻辑） |
| I03/I05/I06/V07 A，虚拟时钟 | 首个 primary、几何代次变化、出界 500ms；9 类取消原因、迟到 reply；1 flight+4 pending、250ms 过期；1000Hz×10s move 始终 1 活动轨迹、0 待发 move | Pass（逻辑） |
| I03/I06 A，旧 viewer VM | 5 种 DOM 生命周期取消每次恰好 1 Up；feed 断开、任务撤权、read-only 撤权实际 handler 释放；1000 次 move 合并、50Hz、Up 优先；4 Down 上限、设备/view 改变后仍向原 contact 释放、Unknown release 禁新 Down | Pass（VM） |
| V01/V02/V04/V08/V09 A，Node/WASM | Pending→Queued→Sent/NotSent/Unknown、重复 reply 去重、Unknown 不被迟到成功覆盖；NotSent 淘汰、Unknown 保留；2s/5s 不同帧预算；新帧+显式核对不重放旧操作；HTTP delivery 事实保留 | Pass（逻辑） |
| V06 A，overlay | operation ID 为 key；同 operation 不重复建轨迹。fleet 稳定设备 key 属后续 PR | 逻辑 Pass；DOM 节点保持待运行 |
| 浏览器 DOM 接线 | `browser-ui.test.mjs` 新增 capture 取消、overlay 节点连续性/Unknown、虚拟时钟旧帧禁点击 | 环境阻塞：Chrome 启动 EPERM/SIGABRT；沙箱外运行申请被拒绝 |
| Fake TCP | daemon FakeAdb 无效 hex/UTF-8/空帧/截断帧关闭；有效帧仍可解析 | 无 TCP 的 duplex 解析回归 Pass；真实 accept-loop 回归环境阻塞 |

验证命令：

```sh
cargo test --locked -p ictl-web --lib
cargo test --locked -p ictl-daemon fake_adb_frame_parser_rejects_noise_without_tcp
cargo test --locked -p ictl-gateway u1_cached_preview
cargo test --locked -p ictl-adb --features native --no-run
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p ictl-web --target wasm32-unknown-unknown -- -D warnings
cargo check --locked -p ictl-web --target wasm32-unknown-unknown
cargo fmt -p ictl-web -p ictl-adb -p ictl-daemon -p ictl-gateway -p ictl-sign -- --check
sh browser-control/scripts/build-wasm.sh
node --test browser-control/tests/{u1-interaction,browser-client,android,harmony,relay,polling,task-actions,wasm-runtime,ios-health}.test.mjs
node --test tests/viewer/*.test.mjs
```

浏览器相关 Node/WASM 契约共 177 项，viewer VM 共 55 项；ictl-web native 21 项。上述逻辑测试不等同浏览器首绘或设备释放时延测量。vendor 既有警告保留，未修改 vendor；额外将 Android relay 的已有 timing 参数打包，满足 WASM clippy 参数数量检查。

Fake TCP 巡检还发现 ictl-adb scripted server 有同类 hex unwrap，已改为跳过无效连接、保留脚本槽位，并增加扫描后继续服务测试；ictl-sign HTTP fake 也改为读失败不 panic、非预期 HTTP 不消耗请求计数。gateway 的测试 HTTP 由 axum 解析；仅监听而不读取的停滞测试无帧解析 unwrap。TCP bind 在当前沙箱返回 `Operation not permitted`；要求沙箱外重跑被拒绝，未把这些运行结果记为 Pass。

## 必须补测与测量口径

| §12.6 指标 / 平台路线 | 预算 | 本次实际样本 |
|---|---|---|
| T_feedback（DOM→overlay 首绘） | ≤50ms | 未验证；虚拟时钟只证明状态/定时逻辑 |
| T_user_wait（按下→松手） | 单列，不计网络 SLA | 未验证 |
| T_device / T_glass | native 250ms、浏览器直连 300ms、gateway RTT≤100ms 500ms、WDA 1500ms 独立目标 | 四路线 p50/p95 均未验证，无真机样本 |
| 帧 interval/age、暖恢复各阶段 | 按实际路线记录；本地/直连 3s、gateway 5s p95 | 未验证，不声称视频 FPS 或恢复 SLA 达标 |
| 撤销→物理 release | 既有独立 cleanup budget 500ms；不能把 Unknown 算作已释放 | USB 断开、杀 WDA、后台、原子长手势结束均待真机验证 |

在允许启动 Chrome 和绑定 loopback 的环境重跑 DOM/TCP 测试；在真实 iOS native/WDA、Android/HDC 校验坐标网格、断连/撤权后 contact 数、旋转/缩放与恢复。没有这些证据，不启用 U2 实时流、不宣布 I05/I06 真机完成，也不宣称已实现完整 U1。

## Chrome 复验修订（2026-12-09）

维护者沙箱外复验报告：clippy、fmt、cargo test --workspace、viewer 55/55、Python 全过；原有三项 U1 Chrome 用例分别出现 4/4、1/4、3/4 失败，曾有一次手机布局失败。本次不把这些结果记为稳定通过。

- 画面消失的根因是 `DeviceSession::watch` 既有的 pagehide 无条件 disconnect，并非 `cancel_input` 清除了图片。最终离开页面仍取消并释放连接；`PageTransitionEvent.persisted=true` 的 BFCache 暂存只取消输入、保留图片/session。hidden/blur 不拆画面。生命周期测试每种事件使用独立 page，校验恢复后同一 image 节点/源、零 command/DELETE；最终 pagehide 用独立子用例验证关闭。
- 为 frame/input/operation 暴露显式 DOM 状态；解码完成不等于首个输入 freshness tick 已完成，测试等待 `fresh/ready` 后才按下，逐个等待 Pending→queued→Unknown，保持节点身份和调用次数断言。虚拟时钟在导航和 WASM 启动前安装，冻结后重新截图建立同一单调时钟基线，再按实际 frame stamp 推进到过期截止时间；不再在截图产生后重置 performance 时钟或固定推进 5100ms。
- U1 三项测试使用手机尺寸，覆盖 Pending、Unknown 提示和旧帧标记时的无横向溢出。控制区/select 可收缩、提示可换行、空提示不占行，SVG 明确裁剪至 viewport；原手机布局测试等待默认 flex-basis 动画实际到达 58%/30%，保留可用画面高度、面板边界、无横向溢出与展开位置全部断言。

修订后的 Chrome 文件仍须维护者在沙箱外连续至少三次全过才算稳定；本地仅记录可运行的 Node/WASM、格式和 Rust 检查，不预报 Chrome 通过。
