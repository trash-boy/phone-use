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
cargo test --locked -p phone-use-console --lib
cargo test --locked -p phone-use-daemon fake_adb_frame_parser_rejects_noise_without_tcp
cargo test --locked -p phone-use-gateway u1_cached_preview
cargo test --locked -p phone-use-android --features native --no-run
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p phone-use-console --target wasm32-unknown-unknown -- -D warnings
cargo check --locked -p phone-use-console --target wasm32-unknown-unknown
cargo fmt -p phone-use-console -p phone-use-android -p phone-use-daemon -p phone-use-gateway -p phone-use-ios-sign -- --check
sh console/scripts/build-wasm.sh
node --test console/tests/{u1-interaction,browser-client,android,harmony,relay,polling,task-actions,wasm-runtime,ios-health}.test.mjs
node --test tests/viewer/*.test.mjs
```

浏览器相关 Node/WASM 契约共 177 项，viewer VM 共 55 项；phone-use-console native 21 项。上述逻辑测试不等同浏览器首绘或设备释放时延测量。vendor 既有警告保留，未修改 vendor；额外将 Android relay 的已有 timing 参数打包，满足 WASM clippy 参数数量检查。

Fake TCP 巡检还发现 phone-use-android scripted server 有同类 hex unwrap，已改为跳过无效连接、保留脚本槽位，并增加扫描后继续服务测试；phone-use-ios-sign HTTP fake 也改为读失败不 panic、非预期 HTTP 不消耗请求计数。gateway 的测试 HTTP 由 axum 解析；仅监听而不读取的停滞测试无帧解析 unwrap。TCP bind 在当前沙箱返回 `Operation not permitted`；要求沙箱外重跑被拒绝，未把这些运行结果记为 Pass。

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

## U1 PR 2：A 面状态连续性（2026-12-09）

分支 `feat/u1-continuity`，未 commit。接续 PR 1；只补 §13.4 U1 的 A 面连续性，不实现 O8 逻辑会话续接、离线输入重放或 U2 键盘流。

### 身份、阅读与焦点

- fleet 卡片 key 为平台+稳定设备 ID，认证组件构成 principal 边界；session ID、ready、frame revision 是响应式状态。快照反序不改变已有卡片顺序，新设备追加，移除只移除对应节点；会话更新撤销旧 session 选择及帧缓存资格。相同 session 的 frame revision 不回退，过期响应不提交到新主体/已删除的 session。任务步骤、MCP 日志和合并 feed 使用稳定 ID，状态变化只更新行内内容；feed 的任务 ID 仅进入步骤身份，不进入 MCP 事件身份。
- chat/MCP/fleet 日志使用 item ID+相对容器 offset 锚定；64 CSS px 近最新端 follow（chat 在底端，逆序日志在顶端），离开后追加、prepend、行变高不主动跳到最新，提示“新增N条”。恢复等待真实行呈现，原 ID 不在时尝试最近 20 个前驱；均不存在则安全默认，不把旧 scrollTop 套给新任务。ResizeObserver 跟踪可变行高，移除节点时解除观察；浏览器原生 overflow-anchor 关闭，避免双重补偿。
- 屏幕保留既有稳定 aspect-ratio 容器及同一 image 节点，加载完成后绑定像素/几何；只对新像素做 80ms 淡入。新的淡入取消旧动画并接续当前透明度；reduce=0；卡片/步骤重排直接布局，无等待动画的输入锁。
- 接管和步骤确认继续是 inline `role=status` / `aria-live=polite`，不自动换 tab、不自动聚焦/批准。现有“连接外部 AI”才是 modal：安全关闭按钮 autofocus、Tab/Shift+Tab 环绕、Escape 原生关闭，显式返回原触发元素且 preventScroll。canvas/image 可聚焦并关联“键盘归浏览器”说明；未开启全局键盘转发，聊天 IME 保护保留。

### 恢复/保留契约

| 场景 | 恢复内容 | 控制与任务 |
|---|---|---|
| 同标签刷新或重连 | 认证后按主体/设备/列表恢复锚点、tab、面板展开；只恢复存在的 item 身份 | 显示“正在重连…”→hello→能力→重新观察→“已恢复，请先核对”；新帧前禁输入，核对后仍校验服务器 owner/fence；不自动续跑 |
| 浏览器关闭/重启 | 新会话默认无 UI 上下文；若浏览器自身恢复 sessionStorage，仅恢复同一认证主体的非秘密偏好 | 不恢复 USB/session/contact/lease/confirmation；用户重新连接、新观察、核对 |
| 网关重启/401/404/断开 | 列表阅读锚点仍在当前 tab；旧 session 不自动复活 | 核心新建 session/epoch；旧输入不重放，L0/O8 保证未扩展 |
| 临时请求失败/WDA readiness 丢失 | 显式等待当前阶段，保留允许的阅读位置 | 恢复计时重新开始，新观察/人工核对；前台或 online 立即只读刷新，单路一在途，不等待 30s 退避 |
| 配额满/隐私模式/损坏或未知 schema | 丢弃无效状态，保持页面内默认行为 | 不影响取消或 fence，不从存储解锁操作 |
| 登出/更换主体 | 清除当前主体状态/内存列表及帧；不同主体命名空间隔离 | 不恢复旧批准、选择或输入 |

新状态包仅写 `sessionStorage`：schema v1、UTF-8 100KB/主体、最多 80 个列表、20 个前驱、200ms 节流；仅白名单 tab/布局/ID/offset/follow/“曾连接”布尔值。主体命名空间是 origin+会话随机盐+凭据的 SHA-256 摘要，凭据原文不入包、摘要不可用于认证；未提供服务器 principal ID 的现有协议用此隔离 UI。未新增 localStorage 偏好，也未改变原有用户主动勾选的记住 token 路径。截图/树/草稿/附言/密码/验证码、contact、批准与待发输入均不序列化。

阶段测量使用本页 `performance.now()`，UI 显示从本次恢复起算的累计点：重连开始、通过 relay connected 快照核验 hello 设备身份、ready 能力/兼容快照、解码后新观察、通过本地核对与控制门后的可操作。USB chooser descriptor 另记 usbHello，**不冒充 relay hello**。旧协议 ready 不是实时触摸能力声明。新观察→可操作的核对/授权等待单列，不计技术预算；截图可看不等于任务恢复。冷 WDA/USB 授权、真实系统核对/contact 释放仍由宿主完成，不以 DOM 状态证明。

### 本次自动化与未验证项

| §12 条目 / 面 / 路线 | 覆盖与样本 | 结果 |
|---|---|---|
| V06/Q07 A，Rust 纯逻辑 | 顺序反转、新增、session/ready 改变、同 epoch 旧 revision | Pass；包含在 phone-use-console 25 项单测中 |
| C04/C06/Q08 A，Rust 纯逻辑 | 恢复阶段与 64 种证据组合；缺 hello/能力/新帧/授权或待核对均不可 actionable | Pass；仅状态证据测试 |
| C02/C03/Q04 A，Node 纯逻辑 | 身份/前驱/失配；schema/JSON/配额/秘密白名单/非法 offset | Pass，3 项 |
| C06/Q06 A，Node/WASM | 30s 退避前回前台/online 立即刷新；重复唤醒不重叠；清理移除监听器和计时器 | Pass；包含在 59 项 Node/WASM 契约中 |
| V06/V07/V09/C01–C05 A，Chrome DOM | 6 个独立 page 场景：步骤节点/inline 焦点、modal Tab/Escape/返回、prepend/变高/刷新锚点、fleet 反序/换 session、转屏旧 pointerUp/reduce、隐私存储/接管 aria-live | 已编写、语法检查通过；按任务环境约束未启动 Chrome，不能记 Pass |
| V04/C01/C02/C05 A，真实浏览器/辅助技术 | 连续 100 次变化 offset≤2px、焦点保持、动画中断≤1rAF、读屏顺序、移动布局 | 未验证 |
| C06/§12.6 A，本地/直连/gateway/WDA | 暖恢复目标本地/直连 p95≤3s、gateway≤5s；冷 WDA、人等待单列 | 四路线 p50/p95/成功率均未验证；DOM 打点不是 SLA 达标证据 |
| Q01–Q08 A | 保留视频失败→截图、Unknown 禁重放、fence 与旧帧拦截；本次增加主体/迟到快照隔离与恢复证据门 | 现有逻辑回归通过；离线 USB 直达 O6c、完整 durable/O8、真实释放仍按 PR 1/M6a 留待验证 |

本次命令：`cargo test --locked -p phone-use-console --lib`；`cargo clippy --locked --workspace --all-targets -- -D warnings`；`cargo clippy --locked -p phone-use-console --target wasm32-unknown-unknown -- -D warnings`；`cargo fmt -p phone-use-console -- --check`；`sh console/scripts/build-wasm.sh`；`npm --prefix console run build:assets`；`node --test console/tests/{u1-continuity,u1-interaction,browser-client,polling,task-actions,rust-ui,wasm-runtime}.test.mjs`；`node --check console/tests/browser-ui.test.mjs`。vendor 既有警告保留，未修改 vendor。

维护者在可启动 Chrome 的环境运行 `npm --prefix console run test:browser`，按 PR 1 的要求至少连续三次全过；补四路线恢复实测与读屏检查后再升级相应条目。当前不宣布完整 U1 或 34 项全部验收通过。

## PR 2 key 身份复验修订（2026-12-09）

维护者沙箱外复验：clippy、fmt、workspace Rust、viewer 55 项、Python 均通过；Node 361 项中第 39 项连续两次失败，其余 5 个新浏览器场景通过。失败暴露了消息/步骤 DOM 锚点共用原始 ID 的实现缺陷，不能仅缩小 locator 后算通过。

- 新增统一纯逻辑 key 工厂，独立编码身份段，渲染 key、行查找、`data-item-key` 三处使用同一个 `_key`。消息 `chat:msg:id:<messageId>`、步骤 `chat:step:<taskId>:id:<stepId>`；旧步骤只允许稳定 domain number 回退，禁止数组索引。操作卡片按 task+前序会话边界标识，首步前插/重排不更换父卡片、不重建已有步骤。
- MCP 生产协议的 ID 是 session 内的 **u64**；修复原字符串读取将数字 ID 变成空字符串的问题。面板日志 `mcp:log:<sessionId>:seq:<id>`，fleet 卡片/步骤/日志、聚合 feed、overlay、toast 分别使用独立命名空间；日志包含 session，步骤包含 task 和所属设备。字符串/数字 ID 类型、实体类型、列表、任务、设备、会话及 ID 内的分隔符均不能互相别名。无可识别身份、缺少 scope 或快照内身份重复的行不以空/重复 key 渲染；设备列表也排除缺失/重复物理身份。
- 第 39 项使用精确实体 key，覆盖同一原始 ID 同时用于消息与步骤、首步前插/步骤重排/追加、消息重排/追加、数字日志状态更新/重排/追加，并逐 key 保存/比对 DOM 引用和检查全局锚点唯一性。fleet 场景进一步覆盖两设备复用相同 task/step/log ID、卡片内部及 feed 重排/追加时节点保持、重连沿用卡片而重新建立 session 日志身份。阅读恢复场景同步采用新的消息 key。

新增纯逻辑回归覆盖命名空间/类型/分隔符冲突、首步变化与分组恒常性、无效/重复身份及设备身份歧义；phone-use-console 共 29 项通过。重跑 native/WASM Clippy、fmt、WASM build、前端打包及 59 项 Node/WASM 契约；Chrome 在当前沙箱未启动，等待维护者连续三次复验，不预报修订后的浏览器 Pass。
