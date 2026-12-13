# M0：P0 契约与真实性能基线

> 历史基线。下文保留测量时的包名和命令。当前的测量程序可用 `cargo build -p phone-use-daemon --example m0_baseline --release --locked` 编译。

依据：[execution-core.md](execution-core.md) §12、§13.1/13.2/13.4、§16。起点为
`95823cf`（P0）与 `5a2db35`（设计），分支 `feat/m0-baseline`。本登记不是 M1–M6、U1/U2/X1 的实现或验收通过声明。
维护者已接受全部推荐默认值；下文目标均是产品预算，**不是实测**。

## 测量工具与安全边界

工具为 [m0_baseline.rs](../../apps/daemon/examples/m0_baseline.rs)，采用 Rust example，
因为 daemon 已依赖本机 ADB、图像处理、协议类型及 Tokio；仅增加开发依赖 `ictl-mcp`，复用现有
`finish_response`，使 tap 的 no-then、then=screenshot、then=elements 包含原有弹窗检查、settle、回读与组装。
不向正式 CLI、协议或执行策略增加基准模式，不引入新 core、selector、settle 或提交核验语义。

```sh
cargo build -p ictl-daemon --example m0_baseline --release --locked
# 复制配置至临时目录，填写真实型号、OS、设备 ID、构建 SHA/profile、测试页及可见静态文字。
cp deploy/m0/android.json /tmp/m0-android.json
# Android：先启动本机 adb server；只选择配置中精确指定且状态为 device 的设备。
adb devices -l
target/release/examples/m0_baseline /tmp/m0-android.json /tmp/android-warm.json

# iOS：使用同一构建的 daemon，不另外启动第二个 daemon/WDA/debug 会话。
cp deploy/m0/ios.json /tmp/m0-ios.json
target/debug/phone-use status
target/release/examples/m0_baseline /tmp/m0-ios.json /tmp/ios-native-warm.json
# WDA：在真实 WDA 路线的 daemon 上将 route 改为 wda，再单独运行。
# 工具检查结构化 status.native，不把 native 数据登记为 WDA 数据。
python3 deploy/m0/report.py /tmp/android-warm.json --output /tmp/android-summary.json
```

配置默认 `allow_test_tap=false`、`allow_auto_unlock=false`，没有任意命令、输入文字、提交、打开 App、
签名、安装或更改设置的入口。`wait_text` 是当前可见静态标签；`absent_text` 必须人工确认不存在，
不能选输入框里的值。设备已由人打开到无敏感内容的测试页；所有动作前确认没有别的控制主体。
截图和树不落盘，只记录尺寸、字节量、计数；配置不能填密码、验证码或私人内容。

iOS 既有 screenshot/wait/部分 settle 路径可能隐式解锁。工具先要求 status 明确 unlocked，
默认仍跳过这些场景，防止中途锁屏导致隐式输入；要测试时显式设 `allow_auto_unlock=true`，
确认本实例的解锁配置和设备一致。默认 iOS 仅执行 `keep_locked=true` 的读树；跳过项以 unverified 输出。
读取/建立视频流会影响自动锁屏与设备资源，需在 `scenarios` 中显式加入 `video_frames`，结束即关流。

测试 tap 时，先在自带测试 App 的不改变状态按钮，或已选中的无害标签页上人工确认可重复点击：
配置 `allow_test_tap=true`、`tap_text` 和 `tap_index`，将 `scenarios` 改为
`["tap_none","tap_screenshot","tap_elements","tap_next_observe"]`。
iOS 还需显式允许可能的自动解锁。不要使用支付、发送、删除、账户、安全或隐私设置按钮。
工具不自动导航或复位页面；目标消失/页面改变的样本记失败，不将其算成成功 tap。

## 场景、样本与统计口径

每种机型、OS、构建、路线、传输、普通/复杂页、前后台、视频开/关分别成组。
热连接默认每场景 **30** 次；冷启动每场景至少 **5** 次独立外部复位。
冷配置 `temperature="cold"`、`samples=1`、`cold_reset_confirmed=true`，且 `scenarios` 只能含一项。
每次由人按同一流程重启测试 App/重建对应路线后单独调用工具；不允许把新建 Rust 对象冒充设备冷启动。
冷样本的 `ms` 包含身份/路线预检与所需坐标准备，另给 `setup_ms`、`operation_ms`；
热样本预检不计入操作时间。冷启动定义（App/daemon/WDA/USB 中哪些重建）写在 `page`/`transport` 说明中，不能混池。

```sh
# 每次外部复位后各跑一次；重复到 cold-1.json … cold-5.json。
target/release/examples/m0_baseline /tmp/m0-cold.json /tmp/cold-1.json
python3 deploy/m0/report.py /tmp/cold-*.json --output /tmp/cold-summary.json
# 相同物理设备/配置/样本数，换构建后再测：
python3 deploy/m0/report.py /tmp/new-warm.json --reference /tmp/android-summary.json --output /tmp/comparison.json
```

JSON schema=1，含 metadata、每次原始样本、nearest-rank p50/p95、超时率、错误率、host 请求数和设备 I/O 数。
失败与超时样本保留在延迟分布中；样本不足不满足验收。聚合工具拒绝不同 metadata 混池。
设备 ID 仅保存摘要，测试目标/参数也保存摘要，避免换目标仍判“同场景”。输入配置保留在本机，不提交真实 UDID。
`timeout_rate` 记录可辨识的transport超时/原始shell截止失败；旧协议wait另以“返回错误且实际耗时≥5秒”
登记**观测截止失败率**。旧协议没有稳定timeout code，不能据此区分服务端wait超时与长时间传输故障。
取消样本不混入wait超时率。

| 场景名 | 具体测量与可解释边界 |
|---|---|
| screenshot | Android 原生 executor 的 screencap PNG→decode→crop/scale/JPEG；iOS daemon 现有自动截图路线，按 caption 记录 WDA/其他来源，不强行切后端。Android shell 阶段含采集+传输，不伪拆两者。 |
| screenshot_png | 配置 png_region 为整屏设备 pt 区域，走既有 full-resolution PNG 请求（尤其 WDA）；输出仍是 daemon 的 JPEG。native CoreDevice PNG 与普通截图另组记录，受 bounded policy 拒绝时保留失败。 |
| video_frames | iOS native ScreenStream 逐包记录 HEVC Key/Delta 到达间隔与字节量；WDA MjpegStream 解析单幅 JPEG，另测本机 decode。第一帧含建流，后续为到达间隔；无源采集时间戳，不能证明新鲜度、真实 FPS 或 T_glass。Android ADB adapter 无 scrcpy，不伪造视频样本。 |
| tree | max_age=0、limit=10000，避免缓存命中伪装原始读取；记录 matched_count/truncated/incomplete/returned_nodes。Android 每个 dump 的原始 node 数及 windows/plain 尝试单独记录。计数是树规模，不是 XML 正确性证明。 |
| focus_tree | 明确是同一次树读取的成本对照，**不是独立 focus API**。Android 记录 focused/password/text 属性覆盖数及 focused=true 数；不能据此宣布文本完整/密码可读。iOS list_elements 不暴露完整焦点事实，专用焦点读取仍未验证。 |
| wda_source / wda_focus / wda_png | route=wda时可显式选择，全部通过daemon现有WdaForward仅发GET，不创建/修改XCTest session。source读取原始XML计节点；focus从GET /sessions发现已有session，再读active/type/placeholder（单列1次发现+3次字段请求），没有已有session或runner不支持发现接口则失败并保留未验证；PNG直接读/screenshot，拆捕获传输、decode及候选thumbnail/hash成本。不会读取/保存字段值；不把候选hash当已接入settle。 |
| settle | 直接 Request::Settle(max_ms=400)，不换实现。Android 当前为固定 sleep，不将其成功文案当稳定证据；iOS 可能树/像素回退。现有协议没有结构化稳定质量，settle_quality=unverified_legacy_text，Stable 比例未知。 |
| wait_appeared / wait_disappeared | 当前页可见标签/确定不存在标签，5秒预算；后者是已消失即时命中。真正页面出现/消失事件的命中延迟需可控测试 App 的源时间戳，见后续补测。 |
| wait_timeout | 等不存在标签，保留实际截止耗时/超时率/I/O，可以暴露慢树越过5秒。不能声称 M0 已修好预算越界。 |
| cancel | 100ms 后请求取消。Android 测量包装器等待已发 shell 读完成、拒绝下一次读，计取消→host idle；这是读边界测量，不声称现有任意 shell 手势可被中断。iOS 丢掉 cancel_on_close 客户端，再以 keep_locked 的新树读作设备锁串行屏障；含屏障读成本，是保守上界，不是物理 contact 已释放的证明。 |
| tap_none / tap_screenshot / tap_elements | 相同目标，从调用到共享 MCP finish_response 完整返回；分记录 tap、settle、回读请求数。没有实际 MCP stdio/HTTP 编解码与 gateway RTT，不能当网关延迟。 |
| tap_next_observe | no-then 完成后紧接既有 Observe，包含下一观察成本；不启动模型任务，不混入模型思考时间。 |

Android `stages` 是真实 Shell 调用（包括 fallback）及 image decode/encode 的计时；
`io.device_calls` 为这些 shell 事务数，`io.host_requests` 为协议操作尝试数（含取消/失败尝试）；
未完整返回的请求保留completed=false/ms=null，不能理解为已经向设备发送。图像阶段不重复算设备 I/O。
iOS `io.host_requests` 可测，daemon 内部 AX/WDA 事务数、重连次数、解码/缩放拆分无法由当前 wire 取得，
以 **null** 表示未知，绝不填0。iOS 还需按相同样本窗口关联 daemon 的 WDA timing/HTTP trace 和原生 AX 日志，
做人工或后续测量适配后才能填底层 I/O 格。聚合比较在底层 I/O 未知时保持 gate=unverified。
显式 `wda_*` 场景例外：工具自身可逐次计GET，成功样本有确定底层事务数；失败时仍记未知，
它们是原始read成本，不能替代daemon自动路线的完整端到端成本。WDA配置可显式追加
`["wda_source","wda_focus","wda_png","video_frames"]`，这些只读GET无需允许自动解锁。

自动基准不做输入核验、提交，也不把候选 settle 策略接入运行路径。后续只读候选实验：
对已采带序号视频做 fingerprint，分别记录 decode/缩放/hash，与最后一次树的时间配对；重复旧帧不可作第二样本。
候选默认探测源需真实 p95≤200ms，自动额外 settle≤400ms；不满足则跳过/Unverified，不提升预算掩盖成本。
同语义且同 I/O 的重构门槛为 p95 增量≤max(100ms, 基线p95×10%)，先核对语义再看 report.py 的数值比较。
新增 submit 2R/3R 路径单列，不拿无核验路径作相同性能对照。

## 真机基线矩阵

2026-12-08 本次尝试 `adb devices -l`：adb server 绑定端口被沙箱拒绝（Operation not permitted）；
`target/debug/phone-use status`：访问 ctl.sock 被沙箱拒绝。两次沙箱外授权请求均返回 approval request failed。
**没有获得设备连接证据，没有真机数据文件；不能推断本机无设备。** 下表每格均未验证，阻塞对应路线切换。
常规页/复杂页、前后台、视频开关、冷/热所有组合都需按上节分别补样本。

| 平台×路线 | 截图机制 | 树/焦点 | 已有 settle | wait 命中/截止/取消 | tap no-then / screenshot / elements / next-observe | 取消→物理静止 | 缺失原因与补测 |
|---|---|---|---|---|---|---|---|
| Android 本机 ADB | 未验证：screencap PNG | 未验证：windows/plain、焦点属性 | 未验证 | 未验证 | 四项均未验证 | 未验证 | 沙箱无法启动ADB；外部运行 android.json，另以 getprop、wm density 核实 model/OS/density。 |
| Android 浏览器 WebUSB/scrcpy | 未验证：video/screencap | 未验证 | 未验证 | 未验证 | 四项均未验证 | 未验证 | 无浏览器授权与设备流；接现有 wasm 导出执行同一 Request，记录 relay frame 14/15/16、shell、scrcpy 序号及 performance.now；浏览器 trace 不拿墙钟跨机器相减。 |
| iOS native 本机 daemon | 未验证：CoreDevice PNG/HEVC | 未验证：AX；独立focus缺测量入口 | 未验证 | 未验证 | 四项均未验证 | 未验证 | ctl.sock被拒；ios.json，显式解锁许可后测；video_frames另开组，关联AX日志补底层计数。 |
| iOS native 浏览器 | 未验证：PNG/native video | 未验证 | 未验证 | 未验证 | 四项均未验证 | 未验证 | 无设备和源时间戳；同 wasm 操作+USB trace+decode/draw打点，不能复用daemon数字。 |
| iOS WDA 本机 daemon | 已测，见下方 2026-12-10 实测 | 已测 | 已测：未得到 Stable 证据 | 已测 | 四项均未验证（未授权测试点击） | 未验证 | focus 需已有 XCTest 会话，后台 WDA 无会话，未验证；video_frames 未测。 |
| iOS WDA 浏览器 | 未验证：MJPEG/PNG | 未验证 | 未验证 | 未验证 | 四项均未验证 | 未验证 | 无WDA会话；同版本runner按相同页面重复，额外对照元素click和坐标actions；不预设句柄更可靠。 |
| HarmonyOS native HDC | 未验证：snapshot | 未验证：dumpLayout/focus | 未验证 | 未验证 | 四项均未验证 | 未验证 | 工具未接HDC；复用 ictl-hdc::native Shell/Images 仿照CountShell计时，登记SDK/uitest版本与duration能力，不能把ADB命令改名当鸿蒙实测。 |
| HarmonyOS 浏览器 | 未验证：snapshot | 未验证 | 未验证 | 未验证 | 四项均未验证 | 未验证 | 无授权设备及有限手势API证据；wasm executor计hdc请求与真实屏幕，保持离散模式。 |

### 2026-12-10 实测：iOS WDA 本机 daemon（热连接）

iPhone 13（iPhone14,5）iOS 26.3.1，macOS USB，release 构建 `d9a696f` + `fix/ios26-ddi-supervisor`，
SpringBoard 主屏第一页（读元素树 25 个节点），前台、无视频，未配置自动解锁密码，手机已解锁。
每项 30 次，原始 WDA 读取每项 5 次。只读：未点击、未输入、未解锁。"旧路径"为默认开关，
"新内核"为同一 daemon 设 `PHONE_USE_IOS_EXECUTION_CORE=1`。

| 场景 | 旧路径 p50/p95 | 新内核 p50/p95 | 说明 |
|---|---|---|---|
| 读元素树（list_elements，max_age 0） | 428 / 442 ms | 428 / 460 ms | 0 错误 |
| 焦点树（同一读取） | 427 / 439 ms | 428 / 440 ms | 0 错误 |
| 截图 | 510 / 527 ms | 519 / 534 ms | 0 错误 |
| settle（显式，400 ms） | 703 / 732 ms | 403 / 404 ms | 旧路径超出预算约 300 ms；新内核守住预算，但 30 次全部 `timed_out`、0 个样本 |
| 自动 settle（400 ms，新内核单独 10 次） | — | 401–404 ms | 全部 `unverified/no_cheap_evidence`：MJPEG 单帧 5 次拿到 1 个样本，400 ms 内凑不齐两个 |
| wait 出现（"微信"） | 317 / 333 ms | 424 / 441 ms | 新内核 +107 ms p50，超出 §13.2 纯重构门槛 max(100 ms, 10%) |
| wait 消失 | 332 / 345 ms | 440 / 453 ms | 同上，+108 ms |
| wait 超时（5 s） | 5038 / 5333 ms | 5013 / 5016 ms | 旧路径越界一次读树；新内核守住截止 |
| 取消（读取中途，100 ms 后） | 741 / 766 ms | 739 / 773 ms | 取消→宿主空闲 p95 665 ms（旧路径） |
| WDA 完整 PNG（原始读取） | 450–491 ms | — | 1170×2532 |
| WDA `/source` 不限层级 | 4.7–5.4 s | — | 301 节点；daemon 自身读取限层级（上方 428 ms） |
| WDA 焦点读取 | 未验证 | — | 后台 WDA 没有 XCTest 会话，工具不新建会话 |

结论：新内核在 settle 和 wait 截止上更守预算，读树和截图无回退；wait 命中慢约 107 ms，略超门槛；
settle 在这台设备上拿不到 Stable 证据（自动和显式都是）。iOS 开关暂不切换默认，先解决 wait 延迟与 MJPEG 证据两项。

同次真机接入另暴露：新版 daemon 在 iOS 26 上 cryptexd 查询失败，开发者镜像挂载 25 秒内耗尽 WDA 崩溃额度（PR #51 修复）；
`m0_baseline` 的 `list_elements` limit 10000 超出 M1 上限 1000，所有读树请求发出前即被拒（本 PR 修正为 `MAX_LIMIT`）。

共同补测：提交核验目前先采普通/密码/WebView页面原始R，记录 focused/password/text 完整性，
随后在 M2b 比较 replace 3R/普通2R；dumpsys 前台只登记cost，不作稳定真值。
accessibility事件未接入廉价证据前记未验证。普通/动画/无廉价源页面分别记录settle探测数和真实画面结果。
吸附/回弹至少录制“短暂停顿后吸附”“回弹后回原”“回弹后加载新行”，包含手机和电脑同镜头视频，
记录源时间、几何、重复行身份，作为X1 fake脚本依据；本次无此硬件样本。

## I06 风险核实与本轮最小修复

已查路径：`apps/phone-use/web/js/screen.js` 实时指针经 **HTTP /api/touch**，不是 WebSocket；
本机 viewer 用视频流/事件流，断开任一观察流不等于触摸来源已结束。浏览器网关的 relay WS 是另一条路线，
其 ContactGuard/CleanupPermit 不在 M0 实现范围，仍未验证。

| 事件/边界 | 修复前证据 | 本轮行为/证据与剩余边界 |
|---|---|---|
| pointercancel | endPointer(cancelled=true) 在live分支 fingerUp，已有正确路径 | 维持；新增可执行handler测试断言恰好一条Up、原设备/视图。 |
| lostpointercapture / blur / hidden / pagehide（关页） | 无统一释放监听；100ms本地keepalive可能一直续着Down | 新增监听，停止本地指针/滚轮、丢待发move并排有序Up。页面关闭时HTTP不能保证送达，不以发请求为已释放。 |
| viewer进程退出/浏览器被杀/网络断开 | 没有独立来源watchdog；supervise的30秒HID_IDLE还要求screen_viewers=0，视频在看就可能不清理 | daemon独立100ms巡检，只认live Touch来源时间；≥500ms未更新则在同设备锁下close_hid，和正常注入串行。视频、AX、prepare不续触摸期限。失活后迟到Move没有rotation，不能重新Down。 |
| 几何变化/切设备/停流 | 已有cancelGestures和daemon display更新close_hid | 保留旧view拒绝，不放宽任意旧Up对新contact的资格；客户端Up若被旧几何拒绝由watchdog尝试收尾。 |
| HID写后丢回复 | HidSession::touch在成功回复后才记contact，首次Down可能已送达但close无记录 | 在发contact前登记，成功Up后才清除，使错误后的close仍尝试release。 |
| daemon正常退出 | shutdown→关闭tunnel/HID，HidSession::close尝试500ms release | 保留；不能由此证明 SIGKILL、USB拔除、WDA被杀后的物理抬手。Drop仍不能异步保证释放。 |

结论：**修复前确实有可能卡住手指的路径，不能宣称“一定抬起”。** 本轮仅修上述本机实时touch安全缺口。
500ms是来源失活阈值，另有至多一个100ms轮询间隔、设备锁等待和close清理时间；不冒充端到端500ms SLA。
watchdog与输入共用锁，无法越过仍在途的写入；物理断线、daemon被杀、release超时的结果仍未知。
本轮没有引入M6a的ReleaseUnknown持久禁写/ContactGuard，也没有开启新平台实时流。
需真机以无害按压区域分别测关页/杀viewer/断网/断USB，记录取消→release p50/p95和残留contact=0，
再在后续X1/M6a验收不能证明release时的禁写与核对。**I06完整验收未通过。**

## §12 全部34项 A/B 测量与适用性登记

所有真机项当前均为未验证；“M0可测”表示方法/接缝可用，非Pass。登记记录统一携带
条目ID、A/B、设备/路线/构建/几何、样本量、自动/真机、配置、p50/p95/计数与Pass/Fail/未验证/有理由不适用。
安全项I05/I06/Q05/Q06/Q08是一票否决，不以性能通过抵消。

| ID | A面测量方法/适用性 | B面测量方法/适用性 | M0范围与后续验收 |
|---|---|---|---|
| I01 | 同Dpt轨迹在0.5/1/2倍、letterbox、DPR1/2/3回放，计分类差异 | 小目标/遮挡/边缘fixture点位及真机误触率，记录N | M0登记density/网格；分类修正在U1，命中在M2a/M3/M4。 |
| I02 | 7.9/8.1往返100次、499/500/501ms虚拟时钟，计翻转 | ±1–4Dpt树序列，计误Stable/End | M0可录噪声；状态/滞回U1及各平台阶段。 |
| I03 | 1000Hz move十秒+连点，计队列峰值/拒绝/Up/顺序 | 撤权后raw输入数与缓冲长度 | M0只固定既有取消契约；有界流U1/U2/M2–M6a。 |
| I04 | 长按/拖动/滑动边界逐事件比对，检查不双发 | 显式hold轨迹与有限原子手势实际时长 | M0录基线；U1/U2与各平台阶段实现消歧。 |
| I05 | 出DOM/另一指针/capture丢失/卸载/旋转，计Down…Up | 冻结contact/几何，检查输入不交叉 | M0可跑本机handler回归，真机未验证；完整lease在U1/U2/M6a。 |
| I06 | cancel/blur/hidden/pagehide/卸载/WS断开/撤权/几何事件注入 | 各原语前后、写后丢回复、断USB/杀WDA，测release p95、残留contact | M0核查及最小安全修复；本轮测试不是物理释放证据，X1/M3–M6a验收。 |
| I07 | stub功能检测/限频/取消；Android人工确认马达，Safari记录不支持 | 主动向目标手机震动不适用；只观察App自发反馈 | M0登记；U3可选，默认关闭。 |
| I08 | 真实长列表高速/低速Up录像，对照系统fling | search慢滑/显式fling后观察，计漏目标和停止时间 | M0可录；速度流U2，各平台search阶段验收。 |
| I09 | 对照真机画面，UI不预测吸附位置 | 100ms暂停180ms再snap、重复卡片，计误Stable/定位偏差 | M0收录三类运动序列；250ms窗/定位各平台+X1。 |
| I10 | 手机边界回弹时检查控制台容器无第二层spring | 过冲回原/再动/加载新行，计误End与探测次数 | M0收视频，后续2次探测及250ms窗在X1/各平台。 |
| I11 | hover延迟/半径、60秒新增source与Down=0，触屏不模拟hover | 缓存快照hit-test；AI hover意图不适用 | M0能盘点warm请求；坐标U1，缓存提示U3。 |
| V01 | performance.now测事件→overlay/提交/呈现，摄像对齐T_glass | 调用→注入→效果分段，长按意图另计T_user_wait | M0重点：工具测操作/阶段；T_glass必须摄像补测，各路线独立。 |
| V02 | 活动画面1000帧/慢解码/限带宽，计间隔/age/队列 | 新序号样本，不将重复帧作为稳定证据 | M0 video_frames测到达间隔；源age/真实FPS未验证，M3/M4/U1补齐。 |
| V03 | 检查装饰动画300ms内收敛/overshoot≤2CSSpx与reduced-motion | 额外给手机加spring不适用；App弹性仍按I09/I10观察 | M0登记；U3可选，无新物理库，默认现有ease。 |
| V04 | 动画中途反向/关闭，rAF内停且handler可用 | 中途cancel保留Sent/Unknown，cleanup不等动画 | M0已有取消用例；UI在U1/U3，手势在各平台/X1。 |
| V05 | 节流/弱网下末段50ms速度，误差与fling距离 | 合成轨迹速度连接、search/fling分组 | M0可录像；速度能力U2/各平台，不凭包间隔宣称速度保持。 |
| V06 | 十同名行/插拔/重连，DOM节点焦点保持率 | 重复label/复用id/一对多，错配/漏行数 | M0采身份样本；TrackId在M2a/M3/M4/U1，非M0实现。 |
| V07 | 旋转/裁剪/缩放/尺寸乱序，对网格测≤1Dpt映射 | 两次旧坐标都拒绝，新截图后重试 | M0复用P0旋转断言及density测量登记；原子几何U1/各平台。 |
| V08 | 延迟/失败/丢回复检查Pending/Sent/Unknown，不造帧 | MCP delivery/stage/readback，Sent不代表效果核验 | M0已有及新增MCP端到端断言；新事实DTO在M1，各平台/U1。 |
| V09 | 慢图快树/断网/旧尺寸，首屏及Stale可见性/禁写 | 旧观察不能清needs_reobserve，图树不拼代次 | M0补旧观察端到端；完整stamp/渐进渲染M3/M4/U1。 |
| C01 | prepend/append/变高/切任务100次，非follow锚点偏移≤2px | 重复行/固定栏/变高行的身份位移错配数 | M0录样本；U1及各平台滚动阶段。 |
| C02 | 刷新/重连后item+offset恢复一次，误差≤2px | 默认collect无额外恢复手势，取消无回滚 | M0固定既有取消不加回滚；UI恢复U1，B各平台阶段。 |
| C03 | 配额满/损坏JSON/隐私模式/登出扫描合成秘密 | 重启不恢复contact/lease/approval或待重放动作 | M0仅登记，U1/L0/O7；新状态存储非M0。 |
| C04 | 刷新/浏览器与网关重启/迟到WS，旧卡可看禁写 | 新epoch/新观察才解锁，旧批准不能复用 | M0接管凭据/旧观察断言；完整恢复U1/M6a/L0/O8。 |
| C05 | Tab/ShiftTab/Escape/IME/失焦/重连，屏幕阅读器人工核查 | focused/password/字段回读与误submit计数 | M0 focus_tree测成本/覆盖；无专用focus证据不宣称通过，U1/各平台实现。 |
| C06 | 网络恢复/可见开始到“可看/待核对/可继续”，人等待另计 | 鉴权→hello→新观察→授权分段，WDA活/重启分桶 | M0重点可人工注入并摄像；无样本，暖本地3秒/网关5秒目标未验证；U1/M6a/O8。 |
| Q01 | 视频/AX/WDA分别失败，检查降级标签与仍可用预览 | 健康撤能力、Unknown不换后端重发，计错误放行 | M0健康HTTP/fleet断言；逐能力降级M3/M4/U1。 |
| Q02 | 缺字段/旧页面/运行中撤能力，UI与backend拒绝一致 | Unknown支持度与真实能力协商 | M0只登记现状；M1/U1/U2阶段，不新增能力框架。 |
| Q03 | 断gateway保留USB，分别计本地/网关延迟 | 本地actor不绕owner，旧远程输入零发送 | M0分开基线；真正离线人工直达O6c依赖M6a，现状不宣传。 |
| Q04 | 离线/重启历史显示和离线标记 | 所有预排输入不重放，核对后才新计划 | M0登记；核心安全关闭，L0/O8按需。 |
| Q05 | 重复按钮/网络重试同意图ID，计原始执行次数 | 重复Down/Move/Up/丢回复/fleet部分成功 | M0复用现有command去重断言；普通MCP不声称跨调用幂等，M1/M6a/U2/L0/O7。 |
| Q06 | 两owner/active pointer交错，检查状态互斥 | 控制屏障/迟到代次/写前取消，计撤权后raw输入 | M0固定接管屏障；统一fence与release先交权M2–M6a/U1/U2。 |
| Q07 | 乱序revision/漏轮询后完整刷新，计旧状态覆盖数 | 旧健康/观察不能撤销新revision/屏障 | M0健康传播、旧观察断言；10秒TTL后台实测仍缺，M1/M6a/U1/O8。 |
| Q08 | 状态表与随机事件，UI不同时显示矛盾owner/contact | 每转换校验owner/epoch/contact，非法事件零输入 | M0仅既有状态回归；不建设通用FakeClock/FaultScript生态，M1/M6a/X1及各平台。 |

采用的默认量纲/预算登记：iOS Dpt=设备pt；Android/HDC须验证density，缺指标不得等同CSS px。
slop8Dpt、长按500ms/资格6Dpt、单指；本地反馈50ms；热native250ms/直连300ms/
RTT≤100ms gateway500ms/WDA1500ms；活动视频目标30fps保底15，截图轮询1.8秒/fleet2秒另算age。
本机/直连暖恢复3秒、网关5秒，人批准/WDA重建单列；健康探测2秒/TTL10秒仍待后台实测。
这些是已接受的默认配置，不因本次缺设备而改动，也没有被写入新运行策略。

## P0 不变量→测试名与缺口盘点

盘点先查 `95823cf` 与现有 fixture；不复制已有算法测试、不建设§13.1最终全量套件。
“已有”覆盖原始发送序列/状态事实，mock/fixture能证明契约，不能证明手机物理行为。

| 不变量 | 已有测试名/入口 | M0补的端到端断言/仍缺证据 |
|---|---|---|
| 接管凭据隔离，MCP不能批准自己 | gateway `mcp_session_token_cannot_approve_takeover_or_task`；`takeover_blocks_mcp_inputs_until_human_returns_and_ai_observes`；Node task confirmation鉴权 | 新增 `http_mcp_old_observation_cannot_unlock_handoff_and_results_keep_delivery` 通过真实router+MCP initialize/tools/call与relay fixture，执行token批准403/controller批准200。 |
| 旧观察不能清重新观察屏障，排队动作重查 | `an_observation_started_before_handoff_cannot_clear_reobserve`；`queued_mcp_action_is_rechecked_at_dispatch_and_manual_input_is_allowed` | 同一新增HTTP MCP测试，将已派发截图回复延迟至交还后，后续tap为NotSent/Preflight且原始请求零发送；新截图后仅一个tap。 |
| 取消后无新输入，不丢Sent/Unknown | ictl-ios WDA fixture：`cancelled_scroll_search_sends_no_more_swipes_or_target_tap`、`cancelled_typing_does_not_send_return_and_reports_sent`、`cancelled_before_start_sends_nothing_and_reports_not_sent`、`cancelled_input_with_lost_reply_reports_unknown_without_retry`；Node Android timeoutMs | 已覆盖复合执行器至原始HTTP输入，无P0缺口，不重复新增；全原语ContactGuard另阶段。 |
| MCP delivery/readback/stage/ScrollCollection与then | `remote_and_local_response_contract_preserves_delivery_readback_stage_and_scroll_data`；`remote_then_screenshot_and_elements_preserve_primary_input_delivery`；本机 `input_delivery_is_independent_of_field_and_screen_readback` | 新HTTP MCP测试补NotSent/Preflight、then=screenshot的Sent/readback、输入回读失败的Unknown/Readback/field=failed及ScrollCollection行/停止原因经过wire不丢失，Unknown原始执行仅一次；then=elements继续复用已有断言。 |
| 旋转后连续两次拒绝旧坐标，新截图才恢复 | ictl-hdc `a_turn_refuses_every_coordinate_action_until_a_new_screenshot`；ictl-adb `a_turned_phone_stops_coordinate_actions_until_a_new_screenshot`；daemon `coordinate_from_a_previous_view_is_rejected_before_dispatch` | 已有executor fixture含原始shell发送，未新增；各平台真实旋转/网格仍未验证。 |
| 滚动精确优先，不提前点contains | ADB/HDC `scroll_search_defers_contains_until_exact_search_finishes`、`scroll_search_prefers_later_exact_and_backtracks_only_without_one`、`explicit_contains_scroll_search_taps_without_looking_for_exact`；iOS既有search测试 | 已有动态页面fixture检查实际swipe/tap序列，P0无端到端缺口；不在M0加入新的TrackId/snap语义。 |
| 健康降级可读但ready=false，恢复传播 | `degraded_device_is_dispatchable_but_not_ready_in_summary_or_fleet`；Node ios-health的DDI/prepare/WDA发布用例 | 新Node `device degradation reaches HTTP summary and fleet while safe observations remain dispatchable`，真实gateway进程接DeviceEvent，HTTP/fleet为false、预览仍200、恢复ready=true。 |
| 签名取消清临时文件，账号/设备锁到发布结束 | Apple fixture `a_cancelled_signing_cleans_its_temporary_files_when_the_worker_finishes`、`signing_rejects_an_account_changed_before_publication`；ictl-sign `the_scratch_directory_is_removed_when_dropped`、`account_tree_is_locked_down` | 已有worker取消→结束→文件/锁检查，不再触发真实Apple签名；真机账号签名不作为只读基准自动运行。 |
| 本轮I06安全修复：页面失活不继续保活，daemon独立清理 | 原有pointercancel；原有close有500ms release，Drop仅告警 | 新viewer `pointer and page lifecycle cancellation releases once and drops unsent moves`；daemon `live_touch_source_expiry_releases_even_with_video_and_recent_hid_activity`。物理断连/杀进程的release仍未验证。 |

## 验证记录

| 检查 | 本次结果 |
|---|---|
| 格式 | 执行过cargo fmt --all；该命令也格式化了路径依赖vendor，已仅还原本轮vendor格式变化，再按CONTRIBUTING的包列表排除vendor执行fmt及检查。vendor最终无diff。 |
| cargo clippy --workspace --all-targets -- -D warnings | 通过；上游vendor警告及本机rust-objcopy缺libLLVM的build-script警告未改动。 |
| cargo test --workspace | 未通过：首个ADB crate 33过/3失败，均为fixture绑定本机端口被拒。 |
| cargo test --workspace --all-targets --no-fail-fast | 补跑以获得其余目标结果：1061过、71失败、4忽略。新增HTTP MCP屏障用例、daemon失活清理、example两项测试通过。socket相关失败覆盖ADB、daemon、device、gateway、MCP、protocol、sign、CLI/viewer和node gateway；另有5个升级transaction fixture deadline超时及update_viewer的viewer退出，需沙箱外复跑才能判定。未删除/放宽现有断言。 |
| cd browser-control && RUST_GATEWAY_BIN=/Users/liuyang/phone-use/target/debug/iphone-control-gateway node --test tests/*.test.mjs | 88过、155失败；gateway/HTTP fixture监听被EPERM拒绝，Chrome启动失败及其子测试连带失败。无跳过。 |
| node --test tests/viewer/*.test.mjs | 48/48通过，含新增生命周期释放测试。 |
| python3 -m unittest discover -s deploy/tests -p test_m0_report.py | 2/2通过；未知I/O、样本不足不能通过回退门槛，条件不同拒绝比较。 |
| python3 tests/check_regression_cases.py | 297 cases / 446 names，0 missing；34项登记ID唯一且本地链接存在。 |

完整Rust/Node及设备探测均尝试请求沙箱外重跑，授权接口返回 `approval request failed`，未能执行。
维护者可在沙箱外按上表原命令重跑；另建议单独运行
`cargo test --workspace http_mcp_old_observation_cannot_unlock_handoff_and_results_keep_delivery`
与 `cargo test --workspace --examples` 快速检查本轮新增契约/统计测试。
真机检查受限，基线矩阵保持未验证；不能以fixture、`cargo test`成功或代码注释中的历史经验值补格。
合并前仍需完成相关真机验证，尤其I06 before/after与对应设备切换前的原路线基线。
