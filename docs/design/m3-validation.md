# M3 第一切片验收记录（2026-12-09）

分支 `feat/m3-ios-wait`，基于 M2a；未 commit。本 PR 只迁浏览器 iOS native/WDA 的 wait、settle、scroll_collect 和带 scroll 的 tap_element 查找。text、daemon 去重、完整 v2/fence 不在本次范围。没有 iOS 真机基线，**不满足 §13.2 默认切换条件**。

## 开关与回切

- native 宿主启动前设 `PHONE_USE_IOS_EXECUTION_CORE=1`。只影响 `phone-use-ios` 浏览器执行器，不改 daemon 的 iOS 策略。
- 浏览器连接前执行 `localStorage.setItem("PHONE_USE_IOS_EXECUTION_CORE", "1")`；重连时固定读取。存储不可访问、键缺失或值不是 `1` 都使用旧路径。
- 静止请求队列后回切：native 移除变量并重启；浏览器 `localStorage.removeItem("PHONE_USE_IOS_EXECUTION_CORE")` 后重连。已有执行器不动态跟随 localStorage。
- 释放未知的执行器保持禁写，即使关闭开关也不解除。必须先恢复连接并人工核对；本切片没有跨执行宿主重建的持久 contact/fence 账本，不声称自动恢复控制权。

## 机制和共享策略

`phone-use-execution` 增加 capability-gated settle、泛型 ScrollPage/ScrollBackend 遍历和显式 search contact 收尾。iOS 两种机制通过同一个 DeviceBackend 适配层提供 snapshot/独立 screenshot，分别实现 AX/HID 或 WDA I/O；仍不要求 Send/Sync，也不 spawn 设备 future。

wait 复用 core 的 selector/wait，400ms 退避、一个总 timeout 和主动唤醒的取消。AX 的一次读取受剩余预算约束，不重连隧道、不重启 axauditd、不进行第二次 AX fallback。失败/取消只同步丢弃 AX 连接及其 reader，不写额外 AX RPC；不关闭独立 HID/截图连接。已知屏幕几何时，AX readiness 失败不阻挡单独的截图或坐标 HID 请求。初始几何未知仍不能安全宣称坐标能力可用。

WDA source 和它的准备/lock/foreground 请求共用剩余 deadline；CancellableTransport 在实际发送边界缩短 timeout 并检查取消。外层取消会停止等待及后续读取，没有新 source 与下一动作并发。WDA 路线不宣称独立 native HID fallback。

原始树计数在过滤前保留；专用结构投影保留无标签输入框，显示/收集树继续沿用旧过滤。类型保留 XCUI 类型及短 alias；输入值仍放 SensitiveValue，文本等待排除可编辑节点。enabled/focus/secure 等统一树未携带的信息不伪造；enabled/遮挡证据不足仍为 Unknown。NodeKey 只在当前 snapshot 内有效。

settle 的自动额外预算 400ms、单次 probe 上限 200ms。可选证据按 AX 样本 → 新帧 → 截图 → 树排序；当前两个真实适配器都接入独立 PNG 截图候选：native 走 screenshot 服务，WDA 走 `/screenshot`。解码为 RGBA 后哈希（含尺寸，排除编码元数据），新采集序号的两次连续相同截图跨 250ms 窗口才为 Stable；预算内变化/超时返回 Unverified，显式等待到期为 TimedOut，0 禁用。

截图证据明确限制为 `scope=pixels`，不将未知前台/焦点/loading 伪造为已核验；它不能直接授权元素点击。树/AX 证据仍要求一致的已知前台及无 loading。native 超时仅丢弃截图连接，不关闭 AX/HID；WDA 的可选短截图探测不触发“长请求+额外健康探测”或污染 XCTest stall 计数。当前没有真机 PNG p95 数据，候选受硬预算约束，不声称截图必然廉价；功能继续默认关闭。

对外不输出 Rust Debug。Response 的 `outcome.settle` 给出 `status/scope/reason/samples`；MCP 保留主动作的 `settle` 和 then 的 `readback.settle_evidence`。成功滑动不拼额外文本；未确认停止时附带有换行的中英本地化提示。`readback.settle=ok` 兼容字段只表示请求完成，稳定事实以结构化证据为准。

`Request::Settle.automatic` 是兼容的可选字段（缺失/false 保持旧 wire）；ThenOpts 保留默认/显式意图，默认 then 在新 iOS 路径用 400ms，显式 `then_settle` 采用调用者上限（至多 1500ms）。旧 iOS、ADB/HDC/daemon 忽略该提示并保持原行为；0 仍禁用。MCP 的默认 1.5s 数值不再误当成新 iOS 的显式等待预算。

swipe 的截图稳定后仍读一次必要的列表快照；若截图不可用/超预算，则回退到至多 2500ms 的停止列表/target-at-rest 检查，使用共享 landed 策略，不能把 Unverified 当“已经停稳”直接跳过检查。截图候选额外预算和原有必要的列表读取成本分开记录；两者都失败则明确报告未确认，不宣称 Stable。已停止的树按原 1s freshness 缓存，后续 observe/settle 复用，不再支付额外 source；下一次动作或独立新树读取会失效该缓存。WDA 图像确认路径一份 source，树回退路径两份 source（rich list 原路径为两份）；observe 都为零额外 source，缺少树时不能伪造可复用结果。

滚动定位显式使用至多 2500ms 落定预算，必要时才读树。单个 in-flight，采样至少间隔 250ms；临时静止、过冲视口不进入结果收集。视口指纹包含实际有序内容、位置/尺寸、前台、几何和设备代次，不使用请求位移推断内容。第一次无进展之后，还需两次小幅同向探测，全部计入 max_scrolls/max；不足则 MaxScrolls 或预算错误，不能称 End。到底后的新内容会清除无进展计数。

命中仍走现有 Tree::tap_point：中心遮挡时点可见部分，完全遮挡拒绝。滚动后的目标另外刷新；同名/复用候选不能唯一确认身份时返回 ContextChanged，不点旧坐标。前台、几何或 WDA session generation 改变会中断遍历。保留原有引用接缝，不新增 TapElement/backend 原生句柄能力，不发明永久 TrackId。收集仍按邻接/重叠窗口保留同名不同行，不按文本全局去重。

native search 使用一秒低惯性、35% 屏高的 HID 接触序列，I/O 耗时计入轨迹时间；终点确认探测缩为该距离的 1/4。ContactGuard/CleanupPermit 只允许对当前旧 contact 发 Up，使用独立 500ms 清理预算；取消后不发 Move/新 Down/目标 tap。执行宿主必须 await 收尾，不能丢弃整个 search future 或依赖 Drop 异步抬手。释放失败/超时为 ReleaseUnknown 并禁写。

WDA 只发送含 pointerUp 的完整原子 actions（不启用 live touch）；取消时等待该请求的有界回执，再停止组合。若成功回执确认整个手势结束，不能再补第二个手势；Unknown 不重发，不能确认释放则禁写。不能把正在手机执行的 WDA 原子动作说成已被物理中断。

## 测试、对照和有意差异

先添加 core 契约测试并观察缺模块/trait 实现的编译失败，再补实现。FakeBackend/FakeClock 验证无廉价源零树读取、帧优先零树 probe、200/400ms 上限、不同采集序号、250ms 窗口、吸附/回弹、新内容重置、三次探测终点、max 限制、独立截图和 contact 收尾。取消注入覆盖 Down、第 2/25/51 次接触；最后事件只能是 Up，500ms 清理超时为 Unknown。

scripted WDA 对照两边运行 6 场景：出现、消失、初屏命中、零步收集、滑动后命中、滑动后 until 收集；比较完整 Response JSON 与 actions 次数。scripted native AX 比较旧匹配结果和新 snapshot 选择，确认重复 label 的 NodeKey 分离；另测无标签字段、输入值排除、重复候选歧义与几何/前台变化。

有意差异：

- 自动 settle 增加预算内 PNG 哈希候选；截图不足时滑动仍做有界停止列表检查。成功 swipe 文本保持原样，新增稳定事实只放结构化字段；observe 的 stopped-list 复用不是有意差异，必须保留。
- 新 wait 包含准备/读树的总预算，空树、Partial 或覆盖未知不证明消失；结构等待支持无标签字段，文本等待不认输入值。
- 终点需要落定和两次小探测，短 max 可能得到 MaxScrolls；contains 回滚也计入总 max，不额外超限。
- 滚动后有额外的独立目标刷新/身份校验；歧义、变化或落定预算不足会拒绝点击，且截图不足时这一显式定位成本单列，不能称为免费 settle。
- 指纹采用严格内容/几何相等，宁可 Unverified/超时；未实现经真机校准的容差或完整三帧 TrackId 关联。

## 自动验证

- `cargo test -p phone-use-execution -p phone-use-ios -p phone-use-ui -p phone-use-ios-wda -p phone-use-console -p phone-use-android --lib`：修正前 260 项通过（core 21、iOS 49、UI 54、WDA 81、web 18、ADB 37）；本次复验见下文。
- `node --test tests/ios-health.test.mjs tests/device-identity.test.mjs tests/polling.test.mjs`：10 项通过。
- `cargo clippy --workspace --all-targets -- -D warnings`、本次 crate 的 `cargo fmt --check`、`cargo check --locked --target wasm32-unknown-unknown -p phone-use-console` 通过；vendor 不修改。
- `phone-use-ios-device --lib`：50 项通过，3 项 `watch::tests::unix_mock::*` 因沙箱禁止 Unix socket bind 失败；沙箱外重跑提权请求被工具拒绝（`approval request failed`），未计为通过。
- 维护者在本轮修正前已复验：clippy、WASM 构建通过，Node 263/263、viewer 48/48、Python OK。本轮不运行 `npm run wasm:build`，仍由维护者在沙箱外构建；不把上一次构建产物当作本轮端到端复验。

## §12 / §13.2 登记及未完成项

| 条目 B 面 | 自动证据 | 真机/剩余边界 |
|---|---|---|
| I05/I06、V04 | 单一 &mut 后端、冻结 HID rotation、取消后显式 Up/500ms CleanupPermit、Unknown 禁写 | USB 断开/页面销毁/物理 contact=0 和取消→释放 p95 未验证；完整 owner fence/生命周期矩阵后续做 |
| I09/I10 | 250ms 落定、吸附/回弹/加载序列、两次小探测、max 不越界 | 真机误 End/漏目标率及窗口校准未验证 |
| V01/V02 | 400ms 总额外预算、200ms probe、不同采集序号、截图哈希、预算耗尽 Unverified、停止列表复用 | 真实 p50/p95、帧 age、视频/PNG/AX/source 成本未验证；帧 mailbox 接入未实施 |
| V05 | search 低惯性轨迹及时间预算；不声称实时速度保持 | 真机速度、物理结束时间及额外探测开销未验证 |
| V06/V07 | snapshot-local key、WDA session generation、前台/几何变化拒绝、歧义不点击、邻接窗口收集 | 完整 TrackId/原生引用生命周期和复杂虚拟列表重复歧义提示未实施 |

text/粘贴/readiness 全面能力协商、daemon 去重（M4）、全入口 lease/send fence、raw swipe/live touch 安全迁移、持久控制权恢复及 §12 其余项目均不在此 PR 宣称完成。raw swipe 的自动落定已走 core，但其输入原语仍是旧实现；本次显式取消收尾保证限于迁移的 search/collect 输入。

§13.2 iOS native/WDA 同机同场景原路径/新路径延迟、I/O 次数、取消与截图坐标基线全部未验证。没有真机 p95 数据，不允许据 fake 结果默认切换或宣传实时控制/完整 v2。

## 本轮 review 修正复验

- 环境变量已在 phone_use_protocol::env 注册为 Kind::Experiment，Rust 两处读取统一引用常量；architecture 文档同步登记。
- 复现了开关开启下原有的 swipe Debug 文本和 observe source 增加失败；两者均修复，没有删除或放宽原测试断言。
- 新增 FakeBackend 截图稳定/变化/挂起、零读树计数测试；WDA 覆盖正常两图稳定、最后截图复用、截图失败的 stopped-list 回退、source 复用、双证据超时、本地化、截图短超时不污染健康、默认/显式预算；MCP 覆盖证据保留及 Unverified 不阻挡截图。
- 时间预算测试使用 RuntimeClock 对应的虚拟时钟，而非只断言真实 CPU 耗时。
- `cargo test --locked -p phone-use-execution -p phone-use-ios -p phone-use-ui -p phone-use-ios-wda -p phone-use-console -p phone-use-android --lib`：默认路径 266 项通过（core 23、iOS 53、UI 54、WDA 81、web 18、ADB 37）。
- `PHONE_USE_IOS_EXECUTION_CORE=1 cargo test --locked -p phone-use-ios`：53/53，通过且无过滤；doc tests 0。原来的两个失败测试保持原断言通过。
- protocol 单测 32 项通过（含全部 4 项 env 契约及 Settle wire 兼容），MCP 单测 29 项通过。仅分别跳过已知需要沙箱外 Unix socket 的 `clients_wait_for_a_restarting_daemon_only`、`input_delivery_is_independent_of_field_and_screen_readback`；没有标为通过或修改 ignore。
- `cargo clippy --workspace --all-targets -- -D warnings`、修改 crate 的 `cargo fmt --check`、`cargo check --locked --target wasm32-unknown-unknown -p phone-use-console` 通过；`git diff --check` 通过，vendor diff 为空；未 commit。
- 浏览器 iOS health / identity / polling Node 测试仍为 10/10。当前改动未重新生成 WASM/Node/viewer 构建产物，维护者先前的 263/263、48/48、Python OK 仅作为本轮修正前复验记录。

# M3 第二个 PR：浏览器 iOS type_text（2026-12-09）

分支 `feat/m3-ios-text`，基于第一切片；未 commit。本次仅迁移浏览器执行器的 `TypeText`，复用同一个 `PHONE_USE_IOS_EXECUTION_CORE` 开关及上述回切方式。`ReplaceText`、daemon iOS（M4）、Android text（M2b）、完整 owner/fence 与 WDA supervisor 均不在本 PR 范围，不宣称完整 v2。第一切片的历史验收记录保持原样。

## 策略、提交与兼容差异

- `phone-use-execution::text::type_and_verify` 拥有焦点绑定、单次输入、显式清理、同字段回读与提交门控；`TextBackend` 和已有 `ScrollBackend`/`ContactBackend` 一样提供独立机制接缝，无 Send/Sync 要求、不 spawn 输入 future。iOS 继续在实际发送处使用 InputContext 检查取消；本 PR 不将它冒充完整 lease/fence 权限源。
- 核验分类为 `Verified / Mismatch / Unavailable(reason)`。成功结果写既有 `outcome.field_verified`、`outcome.delivery`；失败写既有 `error.code/reason/delivery/stage` 和 `failure`，不拼 Rust Debug、输入值或 SDK 原错误。值只在 SensitiveValue 内存中比较；字段绑定本身也不实现 Debug。
- 按 §5.4 / §16 默认，密码、掩码、缺值或不完整字段的 `submit=true` 在 preflight 返回 `SUBMIT_NOT_VERIFIED / NotSent`，不先输入。`submit=false` 可向已确认焦点的不可读字段输入，但 `field_verified=false`。无唯一手机字段焦点则拒绝输入。没有 `AllowUnverifiedSubmit` 或工具参数豁免。
- 输入后不一致为 `FIELD_MISMATCH`；字段、前台或代次改变为 `CONTEXT_CHANGED`；回读失败、预算耗尽、取消和 Unknown 均不提交。输入已确认发送保留 Sent；未确认发送保留 Unknown，绝不重发文字。空文本不发文字，只有可读焦点通过核验才允许单独提交。
- 无光标时只接受一次唯一、逐字相等的插入；原值已含文本、选区替换有歧义、重叠匹配、数字格式化、空白变换和掩码均不冒充 Verified。截断仍被检测；新路径不再执行旧 WDA 的缺尾自动补字，避免不确定时二次输入。WDA `/wda/keys` 可能把换行/Tab 当提交或切焦，因此含控制字符的文本在发送前拒绝；native 使用剪贴板字面文本。上述都是仅开关开启时的有意语义差异。
- WDA 的真正字段焦点取代“键盘可见即能输入”的推断，因此硬件键盘隐藏屏幕键盘时仍可输入；没有字段焦点时即使键盘可见也拒绝。原取消回归测试改为提供可读焦点，让新旧路径都能进入输入，再保留原来的 Sent、仅一次输入和无 Return 断言；另外单测对照密码框旧路径两次 keys、新路径零次 keys，固定回切差异。

## 机制、取消与成本

native 保留 AX 原生对象绑定、粘贴读回检查、允许粘贴提示和剪贴板还原。AX 显式保留 value_readable，缺失／推断出的值不当成可读空串。每次键盘 chord 前再用原对象属性和 frontmost RPC 核对焦点，不在 AX 重连后重新认领旧字段。提示保留 2500ms 观察宽限与 800ms 可点击等待；失败不重启 axauditd，也不为继续输入更换目标。

新剪贴板事务先取得可原样还原的全部内容；取不到则拒绝，不采用旧路线“无法还原仍粘贴”的降级。还原 token 在写入前即由适配器持有，部分写入、取消、键盘错误及 prompt 读取失败均走显式 awaited cleanup。仍按文字和 change count 避免覆盖用户期间新复制的内容；SET 是整项替换，不把丢失回执当成未写。正常读/写受剩余 8 秒总预算限制；清理独立于业务取消，剪贴板检查最多 5 秒、还原最多 10 秒。无法确认还原或释放则 Unknown 并禁写，关闭开关也不解除隔离；物理断线无法保证还原，须重连核对，不虚报清理成功。

HID chord 的每个 Down 前检查取消，文本键与 Cmd 各自有独立 500ms Up 预算；一个 Up 失败/超时仍尝试另一个。允许粘贴的提示点击也显式等待 Up，保留原隧道用于还原，不在取消时丢弃整个输入 future。WDA 按完整原子 `/wda/keys` 处理，在途请求等待有界回执；绑定原 session generation 的单次发送不重建 session、不因 invalid session 或 Unknown 重发、不追加超预算健康请求。不能宣称取消中断了手机正在执行的 WDA 原子输入。

| 路径 | 核验与额外 I/O（提交成本单列） |
|---|---|
| 普通 native append，submit=false/true | 正常两份 AX 字段快照（约 2R），prompt 的 overlay 探测与每个 chord 前的 frontmost/字段属性 RPC 另计；剪贴板正常 3 次读取、2 次写入，另有一次粘贴 chord；submit=true 再加一次焦点 guard 和 Return chord。无不一致修复输入。 |
| 普通 WDA append，submit=false/true | 两次 targeted value 读取、4 次 active-element 检查；type/placeholder、前台前后检查、旋转和尺寸 RPC 另计；热 lock 状态下零 `/source`。text keys 一次，submit=true 再一次 Return keys。定向字段读取不能被宣传成零 I/O 或免费的核验。 |
| 密码／不可读 preflight，submit=true | 一次逻辑焦点读取即拒绝，零文本／提交；密码值本身不读。 |
| then=elements / observe | native 复用一秒内同一份输入后树，包括列表过滤；输入开始、提交、下一动作或独立新树读取使旧树失效。WDA 定向属性回读没有整页树，因此 then 的一份必要 source 成本另列，不为 type_text 新增双 dump。自动 settle 仍用第一切片证据预算，不为文本核验追加双树。 |
| replace | 本 PR 没有迁移，不用 append 的两读宣称已满足清空核验；后续切片按 §5.4 单列约 3R。 |

8 秒是初始总核验上限，不是延迟实测。§13.2 的 native/WDA 同机原路径对照、普通／密码／WebView 可读成功率、submit 的 2R（后续 replace 的 3R）、prompt/剪贴板/焦点 RPC、then 端到端 p50/p95 和取消到物理释放均**未验证**。没有真机样本，仍不满足默认切换条件；不能拿 fake 的 I/O 次数或时限代替成本验收。

## 契约测试与验收条目

先添加 FakeBackend 测试，实际观察到缺少 `crate::text` 的编译失败，再实现共享策略。覆盖正常核验、密码/无值/不完整、截断/不一致、选区与重复串歧义、焦点/前台/代次变化、粘贴前/剪贴板写后/输入后取消、await 释放与还原、cleanup 失败、Unknown 不重发、零预算和提交分类矩阵；断言正常两次、preflight 一次、Unknown 及取消无后续回读/提交。失败报告 Debug 不含合成秘密串。

scripted WDA 覆盖新旧开关对照、两次 value/四次 focus/零 source、不可读 preflight、失焦、8 秒总截止和 50ms 取消、invalid session 不重发、Unknown 跨回切仍禁写，以及 TRACE 日志/错误中无输入、读回和恶意 SDK 秘密串。native fixture 覆盖唯一焦点、密码、缺值与截断；AX fixture 固定显式空串与缺值的区别。

| §12 B 面 | 本 PR 证据／边界 |
|---|---|
| C05、焦点管理 | 前后同字段/前台/geometry/session 绑定、native 发送前属性 guard，失焦零提交；不使用 DOM focus 作为手机焦点。 |
| C06 | 取消不自动恢复或重放输入；Unknown 禁后续写。技术重连与实际物理释放延迟仍未验证，不实现任务续跑。 |
| I08–I10、V05 | 本 PR 无滚动/轨迹改动，沿用第一切片 B 面证据和未验证项；text 不追加 fling、回滚或恢复手势，取消后仅允许旧按键/触点释放和剪贴板清理。 |

最终自动验证命令和结果见本节下方；vendor 不修改，不生成浏览器 WASM/Node/viewer 发布产物，不 commit。

## 第二个 PR 最终自动验证

- `PHONE_USE_IOS_EXECUTION_CORE=0 cargo test --locked -p phone-use-execution -p phone-use-ios -p phone-use-console -p phone-use-ios-wda -p phone-use-ios-ax`：215 项通过（core 30、iOS 59、web 18、WDA 81、AX 27）；全部 doc tests 通过（0 项），无过滤/忽略。
- `PHONE_USE_IOS_EXECUTION_CORE=1 cargo test --locked -p phone-use-ios -p phone-use-console`：iOS 59/59、web 18/18，doc tests 通过（0 项），无过滤/忽略。新测试显式切换路径，不依赖并行修改进程环境变量。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`：通过。
- `cargo fmt -p phone-use-ios-ax -p phone-use-ios-device -p phone-use-execution -p phone-use-ios -p phone-use-ios-wda` 及同范围 `-- --check`：通过，只格式化修改 crate，不动 vendor。
- `cargo check --locked --target wasm32-unknown-unknown -p phone-use-console`、`git diff --check`：通过；vendor diff 为空，未 commit。
- 本 PR 没有真机或浏览器端到端测试；上述结果不能代替 §13.2 的延迟、取消静止与可读性门槛。第一切片记录的旧 Node/viewer/Python 结果没有当作本 PR 的复验。
