# phone-use 执行内核与生命周期重构设计

状态：设计草案，供拆任务与评审；本文不包含实现变更。日期：2026-12-08。

## 1. 基线、目标与非目标

长期基线：**P0 修复合并后的提交（待填）**。维护者合并两批 P0 后填入该提交号，不能填旧审查的 main。当前核实快照为 `fix/p0-reliability` 的 HEAD `5976a9af786053e1c08e98c59517283890f4c838` 加两批暂存修复；该组合尚未形成新的提交号。下文行号对应这一修复后的快照，未来代码变化应同时按类型、函数名定位。暂存区摘要只用于本次操作校验，不再充当长期文档版本。

已阅读 `/tmp/codex-audit/arch-report.md`、`/tmp/codex-audit/principles-report.md`；它们是问题线索，**现状以重新读取的代码为准**。本文只做静态核实，未运行真机、故障注入或编译测试；平台系统行为中没有代码证明的部分标为“未验证”。第 3 节起所有新名字、数据结构、状态和接口均为提案。

目标按优先级排列：

1. 让 daemon iOS、浏览器 iOS、Android、HarmonyOS 对同一动作遵守同一后置条件；平台限制成为显式能力，不再成为隐含语义分叉。
2. 合并工具解析、组合执行与结果事实，建立可用 fake backend 验证的单一契约。
3. 统一能力、健康、观察版本、控制权和取消，明确“能接收请求”“能执行某动作”“结果已核验”的区别。
4. 核心档先统一运行期投递事实与控制屏障；按需增加轻量重启摘要或完整 durable 账本、可恢复会话。未知投递不触发自动重放是所有档位的共同约束。
5. 默认部署为**单人网关：一个实例＝一个互信主体**，预留主体和授权边界，执行层不依赖用户体系。

非目标：不重写 ADB/HDC/usbmux/RSD/AX/WDA 协议栈；不引入微服务、分布式消息总线或多副本调度；不统一所有宿主初始化流程；不把 Apple 登录、签名和私钥搬入 WASM；不实现离线动作缓存与重放；不承诺真实设备动作 exactly-once；不立即建设完整多用户产品；不要求所有平台具有相同原生能力；不以拆文件数量为验收标准。

## 2. 暂存后现状与问题证据

本节链接均指当前源代码的 `file:line`。旧报告中的“缺少接管屏障、iOS 不检查执行取消、远程单动作丢失 delivery”等结论，不能直接作为当前缺陷继续引用。

### 2.1 七项问题及剩余边界

| 优先项 | 当前证据 | 已解决／仍待解决 |
|---|---|---|
| 1. 四套执行语义 | daemon `Daemon::tap_element` 包含匹配、滚动、回滚和取消回调：[search.rs:154](/Users/liuyang/phone-use/crates/ictl-daemon/src/tools/input/search.rs:154)；浏览器 `IosExecutor::tap_element` 另行编排：[actions.rs:237](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:237)；ADB `AndroidExecutor::tap_element`：[executor.rs:757](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:757)；HDC `HdcDevice::handle/op_tap_element`：[executor.rs:188](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:188)。daemon 的 `platform::Executor` 只包装整条请求，未抽象原始设备能力：[platform/actor.rs:9](/Users/liuyang/phone-use/crates/ictl-daemon/src/platform/actor.rs:9) | 已有共同请求类型与局部算法，但策略仍由四处拥有，修复仍需同步。iOS 内部还有 native/WDA 两条实现，不能简单把其中一个整体改名为共享内核。 |
| 2. 两个解析器 | `/command` 使用 `tool_to_request(Strict)`：[commands.rs:10](/Users/liuyang/phone-use/crates/ictl-gateway/src/commands.rs:10)；MCP 使用 `to_request`：[mcp.rs:525](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:525)。前者把 `tap_element.scroll` 固定为空、selector 置默认：[tools.rs:283](/Users/liuyang/phone-use/crates/ictl-protocol/src/tools.rs:283)，后者解析组合选择器和 scroll：[args.rs:164](/Users/liuyang/phone-use/crates/ictl-mcp/src/args.rs:164) | `tool_to_request` 的 wait 只生成 appeared：[tools.rs:333](/Users/liuyang/phone-use/crates/ictl-protocol/src/tools.rs:333)；MCP 支持 disappeared：[args.rs:218](/Users/liuyang/phone-use/crates/ictl-mcp/src/args.rs:218)，并单独支持 `scroll_collect`：[args.rs:140](/Users/liuyang/phone-use/crates/ictl-mcp/src/args.rs:140)。兼容策略之外仍有能力漂移。 |
| 3. 能力与健康 | 浏览器 `DeviceState` 为 state/was_ready/busy 等字段；`accepting()` 在曾 ready 后放行多个过渡状态：[browser.rs:30](/Users/liuyang/phone-use/crates/ictl-gateway/src/browser.rs:30)。远程工具列表只按固定 BLOCKED_TOOLS 和是否可选设备过滤：[mcp.rs:186](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:186)。hello 只比较设备身份和 build，build 不同仅记 stale：[gateway.rs:1030](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:1030) | 已修正健康展示，仍没有逐项支持度、当前可用性、原因、语义版本与 revision 的统一契约。浏览器 WDA `maintain()` 只探测／prepare：[wda/mod.rs:395](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/mod.rs:395)，初次启动由 JS `prepareWda` 负责：[bridge.mjs:184](/Users/liuyang/phone-use/browser-control/web/ios/bridge.mjs:184)，两者尚未形成负责运行期重启的 supervisor。 |
| 4. 巨型 Session 与散落状态 | `Session` 同时拥有 token、state、attached、OnceCell controller、commands、control、队列、附件、MCP、任务和关闭 bool：[gateway.rs:162](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:162)。控制权另用计数和 owner：[control.rs:9](/Users/liuyang/phone-use/crates/ictl-gateway/src/control.rs:9)；接管另用 takeover/closed/needs_reobserve/generation：[mcp_activity.rs:54](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp_activity.rs:54) | 已有 task lease 与接管保护，但连接、控制权、业务任务的合法组合仍分散；应建几个相互约束的小状态机，而非一个总枚举。daemon 已有 `DeviceState`：[machine.rs:8](/Users/liuyang/phone-use/crates/ictl-daemon/src/machine.rs:8)，任务已有 `TaskPhase/StepState`：[tasks.rs:102](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:102)，应扩展而非抹掉。 |
| 5. 断线与幂等 | WebSocket 结束调用 close：[gateway.rs:1227](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:1227)；close 删除注册表、目录、缓存并 disconnect 任务：[gateway.rs:429](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:429)。`Commands` 是内存 HashMap/HashSet：[gateway.rs:103](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:103)；MCP 直接 enqueue：[gateway.rs:679](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:679)；fleet 请求字段没有操作 ID：[gateway.rs:269](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:269) | `/command` 已能订阅同 ID 同指纹结果、拒绝异指纹及淘汰后的重放：[gateway.rs:597](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:597)。网关任务保存在 Mutex<Option<Task>>，接管 responder 在内存：[tasks.rs:265](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:265)、[mcp_activity.rs:46](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp_activity.rs:46)；缺少跨入口、跨重启账本。本机 daemon 则已有 JSONL 历史及 Interrupted 恢复：[tasks/store.rs:142](/Users/liuyang/phone-use/crates/ictl-daemon/src/tasks/store.rs:142)。 |
| 6. 错误、追踪、敏感日志 | `ApiError` 仅 status/message，恢复判断读取双语前缀：[error.rs:8](/Users/liuyang/phone-use/crates/ictl-gateway/src/error.rs:8)、[error.rs:40](/Users/liuyang/phone-use/crates/ictl-gateway/src/error.rs:40)。MCP 设置 task-local：[mcp.rs:520](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:520)，`Job` 没有 trace：[gateway.rs:108](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:108)，work 在独立任务执行：[gateway.rs:407](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:407)、[gateway.rs:841](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:841)，controller 又读 task-local：[browser.rs:265](/Users/liuyang/phone-use/crates/ictl-gateway/src/browser.rs:265) | task-local 不随消息传播，真实队列路径不能可靠归属调用计数。controller 仍打印错误前 160 字符：[browser.rs:222](/Users/liuyang/phone-use/crates/ictl-gateway/src/browser.rs:222)；HDC 核验错误含读回值和期望输入：[executor.rs:731](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:731)，由代码可推导内容进入日志，未做动态泄露复现。 |
| 7. 部署信任域 | 网关要求单一 `config.token`，Apple/Services 用它派生 scope：[gateway.rs:221](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:221)；scope 是令牌哈希：[services.rs:75](/Users/liuyang/phone-use/crates/ictl-gateway/src/services.rs:75)。设备 namespace 由平台和序列号派生：[gateway.rs:357](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:357) | 当前这些路径没有 principal→设备 ACL 关系，不能把独立 session token 等同于多用户隔离。默认接受单主体部署；身份、scope、凭据命名空间仍应预留接口。跨 daemon/browser 对同一物理设备的完整互斥保证未验证。 |

### 2.2 两批 P0 修复后的保留项与未完成项

| 领域 | 已核实的修复 | 本设计还需完成 |
|---|---|---|
| 人工批准 | 独立生成 execution token 与 approvalToken：[gateway.rs:379](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:379)；批准路由拒绝仅持 execution token 的请求：[gateway.rs:1453](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:1453) | 将权限封装进 AuthContext；批准权与控制权、可观察性分别建模。 |
| 接管屏障 | `action_blocked/observed` 和 generation 防止旧观察清屏障：[mcp_activity.rs:75](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp_activity.rs:75)；MCP 入队前检查，并要求新读树：[gateway.rs:684](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:684) | 保护目前关联 McpActivity；统一为所有入口、所有原始写入前的 fencing，覆盖已排队及组合步骤。`Control::manual()` 仍允许多个准入计数：[control.rs:33](/Users/liuyang/phone-use/crates/ictl-gateway/src/control.rs:33)。不能把现有 MCP 屏障误述为已经拥有全设备接管 lease。 |
| MCP 结果 | 新共享 `ictl_mcp::finish_response` 保留 delivery、stage、field readback，并直接保留 ScrollCollect 响应：[result.rs:198](/Users/liuyang/phone-use/crates/ictl-mcp/src/result.rs:198)、[result.rs:336](/Users/liuyang/phone-use/crates/ictl-mcp/src/result.rs:336)；本机和远端都调用它：[server.rs:188](/Users/liuyang/phone-use/crates/ictl-mcp/src/server.rs:188)、[mcp.rs:902](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:902) | 不重做已共享的结果拼装。batch 仍逐条 dispatch 并将错误变成文本行：[mcp.rs:849](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:849)，组合操作的原子准入及逐步骤事实仍需内核计划支持。 |
| iOS 取消 | AbortSignal 已连接 `ictl_ios::Abort`：[session.rs:453](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:453)；`InputContext/CancellableTransport` 在输入边界检查并记录 delivery：[abort.rs:25](/Users/liuyang/phone-use/crates/ictl-ios/src/abort.rs:25)、[abort.rs:71](/Users/liuyang/phone-use/crates/ictl-ios/src/abort.rs:71) | 提升为跨平台执行契约：ExecutionContext 管预算／取消，Binding/PermitSource 管代次、观察与控制权；取消等待与执行器确认静止仍要区分。 |
| 健康／降级 | `onHealth`、请求后和维护后持续发布：[session.rs:414](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:414)、[session.rs:437](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:437)；JS 基于 DDI/prepare/WDA 生成 degraded：[health.mjs:2](/Users/liuyang/phone-use/browser-control/web/ios/health.mjs:2)；summary.ready 已读取真正 ready：[gateway.rs:673](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:673) | `IosExecutor::prepare` 仍必须 AX 成功：[lib.rs:181](/Users/liuyang/phone-use/crates/ictl-ios/src/lib.rs:181)，所有 Plan::Read/Act 仍经过它：[lib.rs:355](/Users/liuyang/phone-use/crates/ictl-ios/src/lib.rs:355)。截图／HID 可用而 AX 失败的真机组合未验证，但门槛耦合在代码上存在。 |
| 跨平台查找 | ADB/HDC `matching_nodes` 已精确优先：[executor.rs:83](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:83)、[executor.rs:64](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:64)；ADB 滚动保留 partial_at 并回滚：[executor.rs:767](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:767)；ADB wait 已排除 EditText：[executor.rs:937](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:937)；HDC 转屏拒绝不再消费 turned：[executor.rs:320](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:320) | 还需统一下面列出的 structure-only、消失证据、settle、手势与输入核验，不能把“匹配已修复”扩大成整个执行器一致。 |
| 签名、截图收敛、构建身份 | 签名文件和锁随 worker 结果转移、按指定账号签名、发布前校验 generation：[apple.rs:417](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:417)、[apple.rs:436](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:436)、[apple.rs:477](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:477)。fleet 已按 frameRevision 下载：[fleet.rs:155](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:155)。两条镜像工作流已传 build revision：[release.yml:39](/Users/liuyang/phone-use/.github/workflows/release.yml:39)、[publish-image.yml:45](/Users/liuyang/phone-use/.github/workflows/publish-image.yml:45) | 不再沿用旧的签名发布锁竞态／fleet 年龄阈值／未注入 revision 结论。IPA 与 metadata 仍两次 rename：[apple.rs:508](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:508)，断电原子性未保证；build 身份仍不能代替能力协商。 |

剩余行为差异的直接证据：

- ADB tap_element 仍要求 text/id，kind-only 被拒绝：[executor.rs:764](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:764)，HDC 接受 structure-only：[executor.rs:188](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:188)。
- ADB/HDC settle 仍只睡至多 400ms 后称稳定：[executor.rs:374](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:374)、[executor.rs:202](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:202)；iOS 实际轮询比较：[screen.rs:125](/Users/liuyang/phone-use/crates/ictl-ios/src/screen.rs:125)。
- iOS 消失等待要求完整、非空树：[observe.rs:181](/Users/liuyang/phone-use/crates/ictl-look/src/observe.rs:181)；ADB/HDC 等待分支本身只看无匹配：[executor.rs:951](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:951)、[executor.rs:1005](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:1005)。ADB 解析失败会先报错：[executor.rs:656](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:656)，不能把所有失败都称为空树；准确缺口是没有统一 completeness 证据契约。
- ADB replace 有固定 200 次删除回退且 submit 不依赖回读：[executor.rs:826](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:826)。HDC 有焦点、清空、回读检查，但读回 None 仍可提交：[executor.rs:668](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:668)。
- HDC long_press 忽略 seconds，hold 变 bool：[executor.rs:182](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:182)；ADB/HDC swipe 截至 5 秒：[executor.rs:739](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:739)、[executor.rs:539](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:539)，公共解析上限却为 10 秒：[tools.rs:18](/Users/liuyang/phone-use/crates/ictl-protocol/src/tools.rs:18)。

## 3. 目标分层与运行位置

箭头表示编译依赖；低层不反向依赖宿主。核心档只新增 **ictl-execution-core 一个 crate**；contract 和账本先放现有 crate 的模块。方框中的 `backend` 为现有 crate 内新增模块。

```mermaid
flowchart TD
    MCP["ictl-mcp：contract 模块、MCP 适配、结果拼装"] --> P["ictl-protocol：wire DTO、能力、错误、操作信封"]
    GW["ictl-gateway：会话、任务、operation_ledger 模块"] --> MCP
    GW --> P
    CLI["phone-use / phone-use-node"] --> D["ictl-daemon：发现、租约、宿主 supervisor"]
    D --> CORE["ictl-execution-core（新）：模型、DeviceBackend、策略、计划"]
    D --> IOS["ictl-ios::backend：native / WDA"]
    D --> ADB["ictl-adb::backend"]
    D --> HDC["ictl-hdc::backend"]
    WEB["ictl-web：WebUSB、页面、本地 DeviceActor、relay"] --> CORE
    WEB --> IOS
    WEB --> ADB
    WEB --> HDC
    IOS --> CORE
    ADB --> CORE
    HDC --> CORE
    CORE --> P
    CORE --> RT["ictl-rt：时间与宿主运行时接缝"]
    IOS --> STACK["现有设备协议栈与图像宿主接口"]
    ADB --> STACK
    HDC --> STACK
```

模块责任：

| 位置 | 拥有的事实／行为 | 不拥有 |
|---|---|---|
| `ictl-protocol::{execution,capabilities,error,operation}` | 可序列化的请求、响应、版本、能力快照、错误与操作信封；维持旧 DTO | 设备句柄、执行循环、授权数据库、磁盘账本 |
| `ictl-mcp::contract::{catalog,parse,policy}` | 一份工具目录及参数定义；生成 MCP schema、模型目录；转换成 ExecutionPlan 或宿主命令；模块内部不引用 rmcp | 设备发现、设备执行；外层 MCP 适配将中性定义转换为 rmcp 类型 |
| `ictl-execution-core::{model,backend,selector,wait,settle,scroll,text,plan,context}` | 标准节点与观察；共享策略；预算、取消及送达事实累计；顺序执行 Action→Settle→Readback | USB 连接建立、账号、principal、UI 提示、签名和启动进程 |
| 各 `backend` | 标准模型映射、原始输入、实际发送边界、截图、焦点／前台、能力探测；可保留平台输入机制 | auto 排序、wait 循环、滚动查找决策、提交策略 |
| daemon / `ictl-web::device_runtime` | 单设备 actor、设备 epoch、控制 lease、宿主初始化和 WDA supervisor；构造内核实例 | 重复解释工具选择器 |
| `ictl-web::interaction::{recognizer,buffer,feedback,view_state}`（现有模块内细分） | Dpt映射、单指手势状态、限流、触点反馈、阅读锚点与UI偏好；遵守§12的A面契约 | 模拟手机内容、判断业务动作成功、在UI本地生成设备ready／批准结果 |
| `ictl-gateway::{sessions,control,relay,tasks,fleet,apple_jobs}` | principal 授权、逻辑会话与传输会话、控制状态转换、任务／fleet 编排 | 远端屏幕选择器或低层输入恢复策略 |
| `ictl-gateway::operation_ledger`（可选） | 内存去重与轻量 JSONL 摘要；完整存储实现另按 §9 选择 | 自动重新派发动作 |

`ExecutionPlan/Action` 及其 wire 版本定义放在 `ictl-protocol::execution`，转换器和宿主都可引用；内核实现这些 DTO 的执行语义。包含设备句柄、敏感字段保护与观察算法的内部模型留在 core，避免工具转换模块为了构造计划而反向依赖 backend。

不新建 tool-contract crate：gateway、CLI 已依赖 ictl-mcp，见 [ictl-gateway/Cargo.toml:28](/Users/liuyang/phone-use/crates/ictl-gateway/Cargo.toml:28)、[phone-use/Cargo.toml:17](/Users/liuyang/phone-use/apps/phone-use/Cargo.toml:17)。浏览器和 daemon 执行的是 Request/ExecutionPlan，不需要工具名解析器；其当前依赖见 [ictl-web/Cargo.toml:12](/Users/liuyang/phone-use/crates/ictl-web/Cargo.toml:12)、[ictl-daemon/Cargo.toml:12](/Users/liuyang/phone-use/crates/ictl-daemon/Cargo.toml:12)。ictl-mcp 当前确实依赖 rmcp/tokio（[Cargo.toml:12](/Users/liuyang/phone-use/crates/ictl-mcp/Cargo.toml:12)），但不让 WASM/backend 依赖它即可，暂不做为假想使用方准备的 feature 拆分。protocol 不能反向依赖 MCP：旧 tool_to_request 在迁移期弃用，所有入口切换后删除独立解析逻辑，不能留一个制造依赖环的转发函数。只有未来出现确实需要解析器的 WASM/独立宿主，才抽取无 rmcp 依赖的 crate。

operation_ledger 的第一个使用方只有 gateway，轻量档不新建 operation-store；完整档确需 daemon 和 gateway 共用持久实现时，才评估提取 `ictl-operation-store`。共享 core 已明确有 iOS/ADB/HDC、daemon/WASM 多个使用方及 !Send 依赖边界，成立为独立 crate。原则是“第二个真实使用方或明确依赖隔离需求”，不是按概念数量建 crate。

`ictl-ui`、`ictl-look` 先保留为 iOS 树处理、展示与观察适配；逐个移出通用策略，避免让通用模型依赖 XCUI 类型。`ictl-mcp::finish_response` 保持单一结果呈现入口，内核返回完整事实，MCP 只格式化，不再另发独立的 settle/readback 设备作业。

### 3.1 WASM 与本机使用同一内核

现有 `ictl-rt` 已按 target 导出 tokio／wasmtimer 时间；native `spawn` 要求 Send，WASM 用 spawn_local：[lib.rs:8](/Users/liuyang/phone-use/crates/ictl-rt/src/lib.rs:8)、[lib.rs:41](/Users/liuyang/phone-use/crates/ictl-rt/src/lib.rs:41)、[lib.rs:109](/Users/liuyang/phone-use/crates/ictl-rt/src/lib.rs:109)。ADB 的 `Shell/Images` 已抽象宿主：[lib.rs:35](/Users/liuyang/phone-use/crates/ictl-adb/src/lib.rs:35)；HDC `Host` 提供 sleep、时钟、图像：[session.rs:47](/Users/liuyang/phone-use/crates/ictl-hdc/src/session.rs:47)；iOS 已有不带 Send 的 `LocalFuture`：[codec.rs:9](/Users/liuyang/phone-use/crates/ictl-ios/src/codec.rs:9)。这些边界继续利用。

提案约束：

- 内核的 backend 和 future **均不要求 Send/Sync**，不直接 spawn；在设备 actor 内被 await。WASM 按无工作线程、单线程执行器设计，不依赖线程、blocking I/O、原生 socket、tokio timer 或 std::time::Instant::now。
- 浏览器每设备一个本地 actor，WebUSB／JS Promise 留在页面线程；取消、撤权更新先写共享控制句柄，再唤醒执行器。避免仅把取消放进被长操作阻塞的普通消息队列。
- native 也可容纳 !Send backend：沿用 `platform::Actor` 的工厂在线程内构造设备、current_thread runtime + LocalSet 模式：[platform/actor.rs:63](/Users/liuyang/phone-use/crates/ictl-daemon/src/platform/actor.rs:63)。跨线程只发 Send 的 DTO／控制信号，绝不先构造 !Send 对象再搬线程。
- 宿主分别使用 `spawn_local` 或 LocalSet 的 `spawn_local`；不能直接用 native `ictl_rt::spawn` 承载 !Send 设备 future。必要时给 ictl-rt 增加明确的 local spawn 接缝，调用方保证处于 LocalSet；通用策略不依赖它。
- `Clock`/`Sleeper` 为可注入的本地 future 接口，生产实现包住 ictl-rt，契约测试用虚拟时间；长 CPU 工作分片让出事件循环，图像编解码仍交给现有 Images/ImageCodec/Host。CPU 阈值、后台标签页计时行为需浏览器基准验证。
- 不持有 RefCell 借用或同步 MutexGuard 跨 await；每设备执行队列拥有可变 backend。取消不能靠丢弃 future 来宣称动作未发出，宿主必须等待 stopped 确认或将设备封锁为待核对。

## 4. 统一观察模型与 DeviceBackend

以下为接口草案，只说明边界与类型关系，省略 derive、导入和辅助类型定义，不是可直接编译的实现。

```rust
type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;
type BackendResult<T> = Result<T, ExecutionError>;

struct ObservationStamp {
    device_epoch: u64,       // USB 重连、设备替换、执行宿主重建时递增
    control_generation: u64,// 控制权切换时递增
    geometry_generation: u64,
    revision: u64,           // 同一设备 epoch 内观察单调递增
}
struct UiNode {
    key: NodeKey,            // 仅在所声明的观察范围内有效，不冒充永久元素 ID
    parent: Option<NodeKey>, order: u32,
    window: Knowledge<WindowKey>, scroll_container: Option<NodeKey>,
    track: Option<TrackId>,  // 候选跨快照关联，不能直接用于授权或点击
    role: Option<NodeRole>, raw_type: String, platform: Platform,
    label: Option<String>, value: Option<SensitiveValue>,
    identifier: Option<String>, identifier_aliases: Vec<String>,
    backend_ref: Option<BackendElementRef>,
    editable: Knowledge<bool>, enabled: Knowledge<bool>,
    focused: Knowledge<bool>, secure: Knowledge<bool>,
    visibility: Knowledge<Visibility>, occlusion: Knowledge<Occlusion>,
    bounds: Rect, visible_bounds: Option<Rect>,
}
enum Knowledge<T> { Known(T), Unknown }
struct Snapshot {
    stamp: ObservationStamp, captured_at: MonotonicInstant,
    nodes: Vec<UiNode>, quality: SnapshotQuality,
    foreground: Knowledge<AppIdentity>, focus: Knowledge<FocusInfo>,
    geometry: ScreenGeometry, loading: Knowledge<bool>,
}
enum SnapshotQuality { Complete, Partial { reason: ReasonCode }, Unavailable }

trait DeviceBackend {
    fn descriptor(&self) -> &DeviceDescriptor;
    fn capabilities(&self) -> &CapabilitySnapshot;
    fn refresh_capabilities<'a>(&'a mut self, cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<CapabilitySnapshot>>;
    fn snapshot<'a>(&'a mut self, options: SnapshotOptions, cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<Snapshot>>;
    fn screenshot<'a>(&'a mut self, options: CaptureOptions, cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<CapturedImage>>;
    fn focus<'a>(&'a mut self, cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<Knowledge<FocusInfo>>>;
    fn foreground<'a>(&'a mut self, cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<Knowledge<AppIdentity>>>;
    fn stability_probe<'a>(&'a mut self, options: StabilityProbeOptions,
                           cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<StabilityEvidence>>;
    fn input<'a>(&'a mut self, op: RawInput, permit: InputPermit,
                 cx: &'a ExecutionContext)
        -> LocalFuture<'a, BackendResult<InputReceipt>>;
}
enum RawInput {
    Tap(TapSpec), TapElement(BackendElementRef), Gesture(GestureSpec), Key(KeySpec),
    InsertText(SecretText), ClearFocusedField(ClearMechanism),
    Launch(AppIdentity), Terminate(AppIdentity), OpenUrl(ValidatedUrl),
}
struct InputReceipt {
    delivery: Delivery, mechanism: InputMechanism,
    actual_gesture: Option<GestureSpec>, backend_sequence: u64,
}
```

`SensitiveValue/SecretText` 禁止默认 Debug/Serialize；wire 响应经明确投影才暴露既有返回需要的内容。保留 label、value、identifier 的区别，不能先拼成 label 再让内核猜来源。原始类型原样保留，`role` 是可缺失的通用分类；Android EditText 不必伪装成 XCUI TextField。

坐标使用 `ScreenGeometry` 统一表达 native pixels、对外截图坐标、缩放、旋转、裁剪与映射，保持 iOS 点坐标及 ADB/HDC 截图坐标的外部约定。截图与树分别有 stamp；只有同 epoch、同几何代次的观测才能组合。不能因为回读成功就把旧截图坐标重新标成有效。

`Snapshot` 节点另可带 `backend_ref: Option<BackendElementRef>`，引用是后端发放的 opaque handle，绑定 device/control/geometry/observation 及 WDA session 或 HDC driver generation，不允许客户端构造。`element_input` 能力声明 `availability`、引用有效范围、是否会自动滚动／等待 idle。共享策略仍决定 selector/index、遮挡保护和滚动；有效元素引用可优先原生点击，引用不可靠则在**尚未发送**时改用已校验坐标。原生元素调用如果可能自动滚动，须作为显式副作用纳入预算／取消；结果 Unknown/Sent 禁止再坐标点击。

并非所有当前后端已有原生元素句柄：vendored idevice 有 WDA `click(element_id)`（[wda.rs:182](/Users/liuyang/phone-use/vendor/idevice/src/services/wda.rs:182)），当前 ictl-ios WDA 元素点击实际仍调坐标 `client.tap(x,y)`（[actions.rs:260](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/actions.rs:260)），其 W3C actions 选择还包含现有性能取舍（[client/actions.rs:6](/Users/liuyang/phone-use/crates/ictl-wda/src/client/actions.rs:6)）。HDC 当前亦用 dumpLayout 后坐标 click（[executor.rs:596](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:596)）；可用原生元素 API、句柄稳定性、是否更抗遮挡／更快，均未由当前 HDC 路径验证。接受保留原生元素操作的扩展点，但默认不宣称已支持，也不为统一强制丢弃 iOS 保护；M0 测量可验证的 WDA 元素点击，HDC 在有可复现适配后再声明该能力。

### 4.1 各平台适配与缺失信息

| backend | 接入方式 | 原生缺口／当前适配缺口与能力声明 |
|---|---|---|
| iOS native | 提取 ictl-ios 中 Device/Tunnel、AX、HID、截图能力；daemon 使用同一个 backend，以宿主服务注入解锁、DDI、发现、缓存失效 | AX、截图、HID 分别探测，AX 失败只关闭 elements/text-target/wait-tree；截图和 HID 必须由各自探测建立可用性。已有统一 iOS Element 只有 kind/label/name/value/几何：[ictl-ui/lib.rs:107](/Users/liuyang/phone-use/crates/ictl-ui/src/lib.rs:107)，未提供的 enabled/遮挡不能推定 true/无遮挡。secure value 不可明文核验。 |
| iOS WDA | 包装 WdaClient；保留 CancellableTransport 的实际发送边界；宿主 supervisor 负责启动／重启 | 此实现针对 iOS 17–26，在该路线中不提供独立 native AX/HID：[wda/mod.rs:1](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/mod.rs:1)；WDA 失效时不能据此承诺独立坐标输入 fallback。/status 不能单独证明 XCTest 可用，现有 probe 已包含 xctest_responsive：[wda/mod.rs:265](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/mod.rs:265)。文本回读、焦点、遮挡按响应质量声明；无可靠值时 text_readback 为受限，不能假装核验成功。 |
| Android | 复用 Shell/Images、uiautomator、screencap/scrcpy、input/IME；平台模块只做机制选择与适配 | 当前 UiNode 无 focused/secure 字段：[text.rs:253](/Users/liuyang/phone-use/crates/ictl-adb/src/text.rs:253)，需扩展解析或声明 Unknown，不能把 focusable 当 focused。多窗口遮挡已有几何过滤：[text.rs:286](/Users/liuyang/phone-use/crates/ictl-adb/src/text.rs:286)，不是所有遮挡都可证明。Unicode 能力依赖 paste 或 IME：[executor.rs:838](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:838)、[executor.rs:870](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:870)。当前未处理的 scroll_collect 落 unsupported：[executor.rs:385](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:385)；共享算法迁入并通过测试后才声明 Emulated。 |
| HarmonyOS | 复用 HdcDevice/Host、dumpLayout、uitest uiInput；时间来源接入同一 Clock | 当前 LayoutNode 有 focused/editable/overlay 信息：[parse.rs:93](/Users/liuyang/phone-use/crates/ictl-hdc/src/parse.rs:93)，没有证据的 enabled/secure 仍 Unknown。当前 longClick 未传 seconds、swipe 用速度且范围受限：[executor.rs:182](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:182)、[executor.rs:539](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:539)，不能声明精确可配置 hold/duration；原生系统是否提供更精确接口未验证。 |

原生“不支持”、当前实现“尚未接入”和运行期“暂时不可用”必须区分。快照截断、焦点不可读或全屏覆盖均降低 quality，不得返回一个看似 Complete 的空结果。

适配器需在解析阶段保留原始字段：例如 Android 当前把 class 缩为最后一段（[text.rs:258](/Users/liuyang/phone-use/crates/ictl-adb/src/text.rs:258)），新映射必须额外保存完整 class 作为 raw_type，同时保留短名 alias；不能等数据丢失后由内核重建。

## 5. 共享执行策略

### 5.1 执行上下文与发送边界

```rust
struct ExecutionContext {
    cancel: CancelHandle, deadline: MonotonicInstant,
}
impl ExecutionContext {
    fn remaining(&self) -> Duration;
    fn checkpoint(&self) -> Result<(), BudgetOrCancelError>;
}
struct ExecutionBinding {
    operation: OperationId, semantics: ExecutionSemanticsVersion,
    expected_device_epoch: u64, based_on: Option<ObservationStamp>,
    capability_revision: u64,
}
trait PermitSource {
    fn authorize_input(&self, binding: &ExecutionBinding,
                       observed: Option<ObservationStamp>)
        -> Result<InputPermit, ExecutionError>;
}
async fn execute<B: DeviceBackend>(backend: &mut B, plan: &ExecutionPlan,
    cx: &ExecutionContext, binding: &ExecutionBinding,
    permits: &dyn PermitSource, trace: &TraceContext) -> ExecutionReport;
async fn execute_action<B: DeviceBackend>(backend: &mut B, action: &Action,
    cx: &ExecutionContext, binding: &ExecutionBinding,
    permits: &dyn PermitSource, trace: &TraceContext) -> ActionReport;
```

职责分开：cx 只管时间与取消；ExecutionBinding 是不可变执行身份／预期观察；PermitSource 管实时授权与 fence；TraceContext 管相关性；`DeliveryTracker` 在每次 execute 栈内创建，消费每个 InputReceipt 或错误事实，最终归入 ExecutionReport 返回。不能把 tracker 放进可复用 cx、在重入时 reset 或以追踪字段授予权限。下文策略函数为核心参数草案，实际实现放在绑定了 binding/permits/trace 的 Engine 中，不把这些资源再次塞回 cx。

WASM 本地也真实持有 cancel/deadline、Binding 与 PermitSource：即使没有网关，也生成本地 operation ID 和 trace root，供本地 UI、raw-input 序号、错误关联及 relay 接入时继续传播；没有连接时不承诺远端持久幂等，也不必上传 trace。来自网关的 ID 仅作关联，不能覆盖本地 device epoch、控制 fence 或信任策略。native 使用相同职责划分，PermitSource 的实现可不同。

`ExecutionAuthority` 是宿主准入后构造、由 PermitSource 持有的不可伪造句柄，不可从客户端 JSON 反序列化；包含 lease/fence 校验源，不包含具体用户身份。`InputPermit` 短期有效，backend 在**实际写 USB／HTTP／shell 前**重新检查，不是只在入队前检查。准备连接过程中的 await 之后也要检查；backend 不允许在一次 raw op 内藏着未受检查的多次输入。OS 原子命令内部不能中断的部分明确报告为 in-flight。

发送有明确的线性化点：在短临界区中校验 fence、预留 raw-input sequence 并登记 in-flight，再交给 transport；撤权与该预留使用同一权限源串行化。撤权之前已获发送资格的命令算在途，Quiescing 必须等待其停止／完成；撤权之后不得再获新资格。不能承诺撤权瞬间手机绝无后续物理效果，也不能以此为由允许下一条组合输入。标准 MutexGuard 不跨 I/O await，传输未写时的取消仍做最后检查。

每次循环、sleep、回读与发送前检查取消和预算。每个 I/O timeout 为该阶段上限与 remaining 的较小值；客户端传递的是剩余时长，不把不同机器的 monotonic timestamp 相互比较。网关扣除排队时间、浏览器再扣本地排队时间；重试不得重置总预算。设备 actor 的控制句柄可在执行 future 等待 I/O 时收到撤权／取消。

上述检查约束**普通业务输入**。对于已Down或可能Down的contact，必须执行§12.5的ContactGuard/CleanupPermit：cancel/fence撤销后仍准许仅对旧contact的Up/Cancel/释放按键，并有独立预算和优先通道；没有已确认release则不返回可交权的Stopped。这里是为防粘手的显式窄例外，不允许回滚滚动、重输文本或补下一步动作。

device_epoch 对应连接实例；control_generation 对应 owner 交接；geometry_generation 对应旋转／尺寸／坐标映射；revision 对应一次观察。这四者不能合并成一个含义不明的 revision。目标动作需要当前几何和当前控制代次的观察；非视觉按键仍需有效 lease。前台或焦点改变时失效目标绑定，重新观察或返回 `CONTEXT_CHANGED`，不继续输入。

HTTP/MCP 调用方停止等待，只取消其 waiter；是否取消逻辑操作由明确的 cancel operation 决定。任务停止、人工接管、设备断线会取消执行上下文；执行器返回 `Stopped{last_sequence,delivery,contact_release}` 且contact_release已确认才可释放当前动作的执行 fence。等待超时、释放未知或无stopped确认时，保持隔离、记 `SentUnknown/ReleaseUnknown`，不允许另一个 AI 立即接着操作；物理断USB无法兑现“已经抬起”，只能重新连通并核对。

### 5.2 选择器与等待

```rust
fn rank_matches(snapshot: &Snapshot, selector: &Selector,
                purpose: MatchPurpose) -> MatchSet;
fn select_index(matches: &MatchSet, index: usize) -> Result<Target, MatchMiss>;
fn wait_evidence(snapshot: &Snapshot, condition: &WaitCondition) -> WaitEvidence;
async fn wait_for<B: DeviceBackend>(backend: &mut B, condition: &WaitCondition,
                                   cx: &ExecutionContext) -> Result<WaitReport, ExecutionError>;
```

选择器规范：先按 kind/id 过滤，再匹配 text，最后应用从 0 开始的 index。kind 同时支持通用 role 与显式的平台原始类型别名；保留现有 iOS XCUIElementType 前缀兼容规则，其当前来源为 [query.rs:185](/Users/liuyang/phone-use/crates/ictl-ui/src/query.rs:185)。id 精确且区分大小写；不将未知 ID 当文本包含搜索。顺序使用 backend 映射的稳定可见树顺序 `order`，不按 HashMap 顺序或随意按坐标重排。

- `auto`：先生成精确组，非空则只在精确组应用 index；即使 index 越界也不回退包含组。无精确匹配才用包含组。
- `exact`：对明确的 label、identifier（含声明的 alias）及非可编辑静态文本 value 作字面相等比较；不按 kind 匹配文本。`contains` 对这些候选文本按统一 Unicode 小写规则包含匹配。不得偷偷去掉标点、空格或把输入内容当静态显示标签。
- `structure-only`：text 为空且 kind 或 id 非空即合法，包括无标签节点；全部为空才报参数错误。可编辑值的定位由结构选择器与焦点核验处理。
- 原有平台 text/name/value 的精确优先差异不能直接照搬为四套规则；上面的统一集合属于 execution semantics v2，旧路径差异以契约快照审查后切换。
- 元素点击先筛选可见、可用候选；明确 disabled 或 covered 拒绝。遮挡 Unknown 不等于无遮挡：先刷新，若仍无法确定且存在已知覆盖风险则拒绝；无覆盖证据可按声明的几何命中能力执行，回报保护级别。点击前核对目标位置与前台，漂移超阈值重新定位一次，不能沿用旧中心。

`wait_for` 同时支持 appeared/disappeared。文本等待排除可编辑节点及其输入值，防止刚输入的词冒充搜索结果；结构等待可明确等待输入框本身。快照映射时保留字段来源，避免编辑值被复制进 label 后绕过排除。消失成立需要 **Complete、原始树非空、无无法排除的全屏覆盖**，并且在满足条件的树中无匹配；不能用“过滤后集合为空”替代原始树非空。Partial/Unavailable/空树只能得到 `InsufficientEvidence`，继续在预算内观察。超时返回最后证据类型，不宣称消失；不要求曾经见过目标才可以判消失，以保留现有调用方式。

### 5.3 settle 与滚动查找

```rust
async fn settle<B: DeviceBackend>(backend: &mut B, policy: SettlePolicy,
                                 cx: &ExecutionContext) -> SettleReport;
async fn find_with_scroll<B: DeviceBackend>(backend: &mut B, query: &Selector,
    index: usize, search: ScrollSearchPolicy, cx: &ExecutionContext)
    -> Result<SearchReport, ExecutionError>;
async fn scroll_collect<B: DeviceBackend>(backend: &mut B, scan: &CollectPolicy,
    cx: &ExecutionContext) -> Result<CollectionReport, ExecutionError>;
```

#### 读树成本与证据来源

不能把“两次观察”默认解释为“两次完整读树”。成本模型为 `T_action_then = T_action + T_settle_incremental + T_requested_readback`；复用同一动作之后已取得的证据，避免重复支付。以下代码能证明机制、超时和历史注释，不能证明当前设备的延迟分布：

| 平台／路线 | 当前读树、截图路径与成本依据 | 默认候选证据源及待测项 |
|---|---|---|
| Android | `uiautomator dump --windows --compressed`，失败还可能再走普通 dump：[executor.rs:629](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:629)；LAYOUT 上限 10 秒：[executor.rs:23](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:23)。截图优先 Images.frame，无帧则 screencap+display：[executor.rs:437](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:437)。review 提到单树 1–3 秒：**未验证**，上限不等于典型耗时 | 首选已运行 scrcpy 的新帧指纹；无流时若截图低于预算才用截图指纹。已有 dumpsys window 仅解析前台：[executor.rs:206](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:206)，不能证明画面稳定；accessibility 事件订阅当前未接入、可用性与成本未验证，不作为迁移前提。 |
| iOS native AX | `ax_screen` 是遍历，WALK_LIMIT=400、WALK_BUDGET=4 秒：[ax.rs:17](/Users/liuyang/phone-use/crates/ictl-device/src/ax.rs:17)、[ax.rs:128](/Users/liuyang/phone-use/crates/ictl-device/src/ax.rs:128)；AX_WAIT=5 秒且失败可能重连重读：[device.rs:17](/Users/liuyang/phone-use/crates/ictl-ios/src/device.rs:17)、[device.rs:77](/Users/liuyang/phone-use/crates/ictl-ios/src/device.rs:77)。native 视频／PNG 分流见 [screen.rs:278](/Users/liuyang/phone-use/crates/ictl-ios/src/screen.rs:278) | 复用已到达且在动作之后的 AX 样本；AX 只有经 M0 证实符合廉价预算才主动采样，否则先视频新帧。不能宣称 AX 必然廉价或无条件“推送即稳定”；PNG 兜底成本也未验证。 |
| iOS WDA | read_tree 调 `/source`：[wda/screen.rs:155](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/screen.rs:155)、[client/screen.rs:291](/Users/liuyang/phone-use/crates/ictl-wda/src/client/screen.rs:291)。现有注释记录树约 0.2–2 秒、慢阈值 8 秒、快阈值 1.5 秒、source timeout 60 秒：[client.rs:191](/Users/liuyang/phone-use/crates/ictl-wda/src/client.rs:191)；这是历史经验与配置，当前复杂页面分布**未验证**，不能用别处“约 0.2 秒”注释作为承诺 | 首选已有 MJPEG 新帧／指纹；其次复用请求本就需要的 source。无廉价源时不为自动 settle 新发两次 source；PNG 注释也提示 WebUSB 秒级：[wda/screen.rs:173](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/screen.rs:173)，当前耗时需测。 |
| HarmonyOS | dumpLayout 经 shell，LAYOUT_MS=10,000；snapshot/screenshot 上限 20,000：[executor.rs:19](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:19)、[executor.rs:445](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:445)。单树／截图实际成本**未验证** | 只在实测可负担时用截图指纹，复用已有新布局；尚无经验证的廉价事件源时立即 Unverified，不启动双 dump。 |

现有 MCP 只在 then≠none 且 settle 标志有效时调用 Settle，默认 then_settle=1500ms：[result.rs:257](/Users/liuyang/phone-use/crates/ictl-mcp/src/result.rs:257)、[schema.rs:30](/Users/liuyang/phone-use/crates/ictl-mcp/src/schema.rs:30)。任务不是每步无条件调用同一个 Settle：它派发 command，下一轮才按计划／缓存走 observe（[tasks.rs:1562](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:1562)、[tasks.rs:1231](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:1231)），gateway 发 Observe（[gateway.rs:922](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:922)）。新内核不在这两个入口之间再叠一个隐含 settle；任务观察和 then 回读均可提供证据并复用结果。

#### 预算、结果与回读复用

自动 settle 选择能力声明的最低增量成本来源：**已有的新事件／视频帧 → 经测量廉价的 AX／截图指纹 → 复用必需的读树 → 显式长预算下的读树兜底**。`StabilityEvidence` 带 source、动作后时间／序号、stamp、evidence scope 和 quality；dumpsys 前台一致仅是 WindowUnchanged，不能充作 VisualStable。像素证据只报告 visual scope，不证明业务已完成／树完整／输入正确。

默认自动 settle 的**额外预算 400ms**，一次探测最多 200ms，像素样本间隔初值 100–150ms；均为提议上限、不是已测性能。预算扣除取得证据、解码与排队时间，两个样本不必来自两次 RPC。没有已知可在预算内完成的源时立刻返回 `Unverified(NoCheapEvidence)`，不白等满 400ms、不重试慢树；预算到期为 `Unverified(BudgetExceeded)`。一般动作结果不因 Unverified 变失败，也不阻塞 then 所要求的截图／元素返回；慢的必要回读成本单列，不能被称作“settle 免费”。`then_settle` 保留为用户显式最大等待，未显式指定时采用新的自动策略，而不是强制耗满旧 1500ms 默认；0 表示不探测。只有显式 Settle／滚动定位可申请更长预算（初值最大 1500ms／2500ms，受总 context 限制），超时返回 TimedOut，仍不得声称已稳定。

Stable 需要同 device/control/geometry、前台一致、动作后两个**不同采集序号**的可靠样本，在对应 evidence scope 内差异足够小；树证据还需无已知 loading，信息不足不能升级成业务稳定。树比较继续复用现有算法／容差基线（[settle.rs:21](/Users/liuyang/phone-use/crates/ictl-look/src/settle.rs:21)），阈值由 M0 校准。吸附／回弹还须满足§12 I02/I09/I10的观测窗与滞回：自动400ms预算内不能排除晚到运动时返回Unverified，不因两帧短暂停顿宣称End；实际内容指纹及TrackId关联见§12.7。滚动的共同节点比较不变；Unverified 时最终点击须独立刷新目标／原生引用并检查漂移，无法建立可信目标就返回未命中，不能以性能为由放松输入保护。

廉价探测必须可取消并把 I/O timeout 收紧至剩余预算；不能在外层 timeout 后留下并发读取与下一动作争用设备。当前 WDA source 的 60 秒时限、AX 的内部重连都不能直接用于 400ms 自动探测；适配器需预算可传播／可静止，否则该源不参加自动 settle。显式 wait_for 不受自动 settle 的 400ms 上限：其预算是调用者 timeout（默认 5 秒、上限 30 秒），按后端实测读树 p95 安排单个 in-flight read 与最多 400ms 的退避，复用动作后新快照／事件，不按 150ms 固定频率重复 dump/source。wait 超时不能越界等待一次默认 10/60 秒读树，亦不能把超时或空树当消失。

滚动搜索规则：

1. 起点先观察，`exact` 只查精确、`contains` 直接查包含；`auto` 在每屏先精确，记录首次有合适 index 的包含候选及 viewport 指纹。
2. auto 在前向预算／最大次数内继续寻找精确匹配；遇到可点击精确目标即停止。达到终点／上限且无精确时才回退包含。
3. 候选已离开当前屏时反向滚回，次数上限为前向次数加一次重叠余量，同时受总时间／总手势预算限制。回滚是**重新查找**，不保证恢复原始滚动位置，不点击记忆中的旧坐标。
4. 每次滚动后 settle 并刷新；识别重复 viewport、明显终点及连续无进展，避免无限循环。回滚途中出现精确匹配仍优先它。候选因虚拟列表变化消失则返回未命中。
5. 每个滚动和最终点击前检查 context；取消后不再自动“回滚恢复”，因为回滚本身也是动作。已滚动但未点击时分别报告 search 手势与目标动作的送达事实。

`SearchReport` 至少含 exact/contains、前向／回滚次数、终止原因、最终 stamp、target_delivery 与 side_effect_delivery。旧 `tapped_nothing=true` 继续表达目标未点击，不能抹去已经滚动的事实。`scroll_collect` 共享窗口去重、行归并、终点与取消规则，保留既有 ScrollCollection 字段；平台映射负责识别行和文本来源，不自行实现另一套搜索循环。

手势在内核中采用明确单位、有限数字、移动时长与按住时长分离；能力声明支持范围、精度及实现机制。超范围拒绝，不能静默截到 5 秒或把 hold 秒数变 bool。仅能实现系统默认长按的后端可接受明确标为默认的调用；自定义时长要求精确能力，无法实现返回 `UNSUPPORTED_PARAMETER`。允许近似的产品策略若获批准，必须通过独立协商选项及 actual_gesture 报告，不能暗改现有参数。

### 5.4 输入核验、提交与结果分类

```rust
async fn type_and_verify<B: DeviceBackend>(backend: &mut B, intent: &TextIntent,
    policy: VerificationPolicy, cx: &ExecutionContext) -> TextReport;
fn may_submit(report: &TextReport, authority: &ExecutionAuthority)
    -> Result<SubmitPermit, ExecutionError>;
fn classify(progress: &DeliveryTracker, failure: Option<&ExecutionError>)
    -> DeliveryFacts;
```

输入计划为：读前台／焦点 → 绑定字段 → 必要时清空并读回确认 → 输入 → 同字段回读 → 可选提交。append 比较 before/after 与光标信息，不能仅因 after 包含期望文本就证明本次已插入；缺少光标且有歧义记 Unverified。replace 若当前值已经等于目标可无输入成功，delivery=NotSent、field_verified=true；清空失败则不插入新文本，已经发送的清空仍计入副作用。

`ClearFocusedField` 仅指有原子清空接口的后端 primitive；选择全选再删除、多次退格等方案必须展开为逐项受 context 检查的计划，不允许 backend 隐藏一串键操作。文本内换行优先作为字面文本插入；若平台只能用 Enter 模拟且可能触发表单提交，就必须经过同一提交门控，否则明确拒绝该输入方式，不能借 multiline 绕过 submit=false。

核验结果为 `Verified | Mismatch | Unavailable(reason)`；密码／掩码、不可读 WebView、失焦不可标为 Verified。默认仅在 Verified 且焦点／前台／generation 未变时允许 `submit=true` 产生额外提交键；Mismatch、取消、预算耗尽均不提交。需要保留密码等不可读场景的提交时，必须由宿主提供单次 `AllowUnverifiedSubmit` 授权，绑定 operation/字段/当前控制代次，不能靠工具参数自行升级权限；默认不启用，列为维护者决策。旧版允许未核验提交的行为见 §2，属于语义版本变更，迁移前应公告。

**Android 的 M2b 回读是 v2 提交能力的前置任务，不以“以后再补”代替行为设计。** 当前 parser 只保留 focusable、不读 focused/password，且 text 最多取 1024 字符：[text.rs:374](/Users/liuyang/phone-use/crates/ictl-adb/src/text.rs:374)。实现路径：扩展 uiautomator XML 映射，分别保留 focused、password/可编辑证据、原始 text 完整性／截断信息与 window/resource-id；输入前找唯一获得焦点的可编辑节点，输入后只接受同一窗口、字段身份与前台下的新 text。focusable 不是 focused；属性缺失、重复 ID、截断、密码／掩码、不可读 WebView、自绘或焦点漂移均为 Unavailable，不能用猜测或删标点证明成功。字段安全标记的实际覆盖率、OEM 差异未验证，M0 需测、M2b 用真实格式 fixture 固定。

成本为通常至少**两次读树**（输入前／后），replace 清空确认还需一次；不能用 scrcpy paste 返回成功代替字段核验。设单树成本 R，则 submit 路径新增约 2R、replace 约 3R，R 的 1–3 秒假设尚未验证。普通 append 的 `submit=false` 不为取得 Verified 默认新增双 dump，可采用已有焦点证据并返回 Unverified；replace 的清空核验仍不能省略，无可靠清空证据则不插入替代文本。`submit=true` 显式选择核验路径，初值总核验预算 8 秒、受调用总预算限制，测得无法容纳时在发送前拒绝或关闭 submit_verified 能力，不伪装廉价能力。输入后的同一快照同时用于核验和 then=elements，不能再为 then/settle 加读两次；字段文字只在内存比较，不写摘要日志。

| Android 调用 | v1 当前行为 | v2 启用后的行为 |
|---|---|---|
| `type_text({text:"abc",submit:true})`，焦点为空的普通可读输入框 | 发送文本后直接按 Enter，无回读依赖，见 [executor.rs:826](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:826) | 先确认唯一可读焦点，输入后读回 abc 且字段未变才 Enter；返回 Verified，延迟包含两次树读取。 |
| 同调用，密码框或属性／完整性无法确认 | 仍可发送文本和 Enter | preflight 拒绝自动提交，NotSent；建议改 submit=false 输入后由人工确认，核心档不提供 AI 可自行开启的豁免。 |
| 输入前可读，输入后失焦／回读超时／不匹配 | 当前没有该门控 | 不按 Enter；已确认文本发送则 delivery=Sent/stage=Readback，无法确认发送则 Unknown，禁止自动重输。 |
| M2a 尚只迁 selector/wait，或设备未通过回读契约 | 沿用 legacy 已声明行为 | 仅声明迁移过的逐能力版本，**不宣布完整 v2**；需要 v2 提交保证的调用明确不支持，不悄悄退回无核验提交。 |

因此 v2 不保证每台 Android 都仍能 submit=true；支持普通可读字段需要上述适配与实测验收，不可读字段的兼容影响必须在工具说明和升级记录中明示。

字符串核验默认保留空格、换行、标点；只有字段明确声明 formatting profile 时才使用该规则，并在报告中标明，不能全局删除逗号／空白掩盖错输。文本比较只在进程内进行，日志记录长度与核验状态，不记录实际值。

现有 `Delivery::{NotSent,Unknown,Sent}`、`FailureStage::{Preflight,Connect,Send,Reply,Readback}` 保留为外部事实基础，定义来自 [response.rs:97](/Users/liuyang/phone-use/crates/ictl-protocol/src/response.rs:97)。统一分类规则：

| 情形 | delivery / stage | 允许的后续动作 |
|---|---|---|
| 参数／能力／lease／观察失效，且任何输入均未尝试 | NotSent / Preflight | 修正条件并建立新 context；不能直接绕过保护 |
| 连接准备失败，确认未写入 | NotSent / Connect | 可恢复连接，原操作仍需有效上下文 |
| 开始写入但不能证明未到设备 | Unknown / Send | 只观察／核对，不换机制重发 |
| 已写完但回复丢失／超时 | Unknown / Reply | SentUnknown，禁止自动重放 |
| 后端明确确认接受输入 | Sent / 无错误 | 只证明发送，不证明 UI 效果 |
| 已发送，字段不匹配／回读失败 | Sent / Readback | 不重输、不提交，重新观察 |
| 取消发生于已确认步骤之后 | 累计 Sent；若另有未知步骤则 Unknown / 所在失败阶段 | 停后续输入，保留已执行前缀 |

对多步骤动作，逐 raw input 记 progress；一旦出现 Unknown 不能被之后一次成功覆盖。保留 `primary_delivery` 与 `side_effect_delivery` 的内部区别，兼容外部 delivery 表示请求目标输入；新增 execution 事实可显示滚动、解锁、清空等副作用。解锁属于写操作，读取工具名不构成绕过控制权的理由。只有后端能证明 `NotSent` 时才允许同逻辑操作内回退另一输入机制；Unknown/Sent 永不触发回退重发。

## 6. 能力、健康与协商

### 6.1 数据与来源

```rust
struct CapabilitySnapshot {
    device_epoch: u64, revision: u64, observed_at: Timestamp,
    execution_semantics: VersionRange,
    entries: BTreeMap<CapabilityId, CapabilityState>,
}
struct CapabilityState {
    support: Support,                 // Unsupported / Native / Emulated
    availability: Availability,       // Unknown / Available / Degraded / Unavailable
    reason: Option<ReasonCode>,
    semantics: SemanticVersion,
    constraints: CapabilityConstraints,
    dependencies: Vec<CapabilityId>,
    source: CapabilitySource, valid_for_ms: u64,
}
struct HealthSnapshot {
    device_epoch: u64, revision: u64,
    transport: TransportHealth, device: DeviceHealth,
    capabilities: CapabilitySnapshot,
}
```

能力初始目录：screenshot、coordinate_input、element_input、elements、foreground、focus、text_insert、text_readback、replace_verified、submit_verified、gesture_duration、gesture_hold、gesture_velocity、streaming_touch、contact_release、scroll_search、scroll_collect、tree_stability、pixel_stability、cancellation_at_input_boundary。streaming_touch须同时声明采样速率、时间戳/序号、Dpt映射、lease/fence及已验证contact_release，缺一则不启用；见§12.5。stability 能力另含 evidence scope、来源、实测 cost class 与可取消性，未测来源不能标为 Cheap；human_takeover、approval、signing 属于宿主能力，同一信封但 source 为 Host，不冒充手机能力。

来源分三层：backend 静态支持矩阵（平台／实现）、宿主能力（WebUSB、解码器、签名服务、控制策略）、运行期探测（DDI、AX、WDA、IME、焦点可读性）。有效能力取三层约束交集。`Unsupported` 不会因一次探测成功而凭空提升；Emulated 必须有已通过契约的共享策略及所需 primitive。焦点值是否可读还受当前屏幕影响，operation 的 runtime preflight 比能力快照更严格。

刷新由初始化、USB/旋转、AX/WDA 故障及恢复、IME 改变、账号／宿主权限变化触发；健康后台定时探测补漏。每个 epoch 内 revision 单调递增，业务内容未变不增号；超过 valid_for_ms 未刷新转为 Unknown/Stale，不能无限保留 Available。初值建议健康 2 秒采样、10 秒过期，后台页面暂停可能延长，须基准验证后定稿。所有探测必须无输入；不能用“点击试试”探测能力。

`ready` 是产品展示的派生值：基础截图和坐标能力均可用、无必须人工处理的阻塞；`dispatch_allowed(request)` 则按该请求依赖、控制权、观察和新鲜度判断。AX 不可用仍可截图并在最新几何下坐标操作；AX 不可用就不能执行元素点击或树等待。读取能力存在不表示其隐含解锁副作用有权执行，隐含写入仍走 lease。

### 6.2 工具过滤、参数校验与 relay

- 工具列表由 ToolCatalog 的 requires 表达式与选定设备能力交集生成；Unsupported 工具隐藏，暂不可用工具保留支持事实并给出不可用原因／必要时暂时隐藏。调用时始终重新验证，列表缓存不构成授权。
- 未选设备的 pool MCP 先仅展示发现／选择／状态；选定后列表变化，支持客户端通知时发送 tools/list_changed。旧客户端不刷新列表时调用返回稳定 `CAPABILITY_UNAVAILABLE` 或 `UNSUPPORTED_CAPABILITY`，不能依赖通知实现保护。
- 参数约束按能力缩窄（如 hold/duration/Unicode），同时执行原有全局数值上限；宿主信任策略再取交集。对已选设备的 schema 可反映限制，但服务端校验不可省略。
- hello 增加 `wireVersions`、`executionSemantics`、`toolContractVersion`、`capabilities`、`healthRevision`、`deviceEpoch`、`relayEpoch`、`buildRevision`。网关选择交集并返回 negotiated；frame header 的现有 v1 格式与 payload 语义版本分开，当前帧版本来自 [relay.rs:1](/Users/liuyang/phone-use/crates/ictl-protocol/src/relay.rs:1)。
- 运行期先采用**完整快照**事件 `capabilities_updated/health_updated`，含 epoch 和 revision；同 epoch 只接受更大 revision，旧 epoch 一律丢弃。断线重连重新拿完整快照，不依赖可能漏掉的 delta。动作入队记录 capability revision，实际发送前重新校验最新依赖。
- 涉及取消、submit 门控、观察 fencing 的必需语义没有交集时拒绝相关写工具；允许安全的状态／诊断，提示刷新页面。buildRevision 仅诊断，不能成为兼容判据。

## 7. 单一工具转换器

转换器放入 `ictl-mcp::contract`，不新建 tool-contract crate；依赖理由见 §3。protocol 只保留可序列化契约与 Request 验证；`ictl_mcp::to_request` 可作薄转发，`ictl_protocol::tool_to_request` 只在入口迁移期保留旧实现并标记弃用，切换后删除，不能反向依赖 MCP。

```rust
struct ParseContext<'a> {
    args: ArgPolicy,             // Strict / Compatible
    trust: &'a TrustPolicy,      // URL scheme、工具范围、敏感动作授权要求
    capabilities: &'a CapabilitySnapshot,
    semantics: ExecutionSemanticsVersion,
}
fn convert_tool_call(name: &str, args: &Map<String, Value>, cx: &ParseContext)
    -> Result<ParsedInvocation, ToolContractError>;
enum ParsedInvocation { Device(ExecutionPlan), Host(HostCommand) }
fn advertised_tools(catalog: &ToolCatalog, cx: &ParseContext) -> Vec<ToolDefinition>;
```

一条转换流水线：查目录 → 读取参数并做兼容规范化 → 统一范围／交叉参数校验 → 构造 selector/action/batch/then 计划 → trust 校验 → 能力校验 → 返回强类型 invocation。宿主从已认证 AuthContext 选择 TrustPolicy，不能从任意 args 指定。`then/then_filter` 和 batch 的 wait 为目录中的正式组合字段，不再用“允许未识别参数”将它们留给另一解析器猜。`then_settle` 保留是否显式给定：缺省为 Auto，给定值为 Explicit(max)，0 为禁用探测；不能先填 1500ms 默认值再失去自动／显式的区别。

Strict 只接受 JSON 原生类型，拒绝未知键；Compatible 保留已支持的字符串数字／布尔兼容、历史别名及确定的扩展键容忍规则，记录无内容的弃用指标。两者有相同工具能力、默认值、范围和 selector 规则；**类型宽容不授予更高信任**。当前 ArgPolicy 同时控制 URL scheme 的耦合来自 [tools.rs:3](/Users/liuyang/phone-use/crates/ictl-protocol/src/tools.rs:3)，迁移时把它拆成显式 trust：本机既有 app URL 能力按本机策略保留，远程模型维持受限 scheme，不因使用 Compatible 而扩大。

目录需要包含标准工具、dev 工具、batch、then，以及宿主 select_device/human_takeover 的归属；宿主工具可走同一校验目录但不变成 DeviceBackend 方法。MCP schema、模型工具目录与解析器共用参数描述，文案仍可本地化。模型回复外层 schema 与执行工具参数目录分开，避免把可接受的模型输出当作执行授权。

契约对账：每个目录工具至少一条最小／完整有效请求与边界无效请求；原生 JSON 在 Strict/Compatible 下生成相同计划；字符串数字只在 Compatible 成功；每个 advertised 字段必须有解析用例，解析字段必须在 schema 中可见或登记为兼容别名；所有 Request 操作有明确的 Device/Host/Internal 归属。对旧两解析器做差分快照：已知不一致逐条登记“保留兼容／统一 v2／错误修复”，不能盲目以旧任一输出作正确答案。无副作用的解析可影子比对，设备动作禁止双执行。

## 8. 状态机与所有权

每个状态机提供纯转换 `transition(state, event, expected_revision) -> Result<Transition, Conflict>`；Transition 包含新状态、审计事件与待执行副作用。宿主 actor 顺序提交事件后执行副作用，再将完成事件送回；慢 I/O 不放在状态锁里。事件携带 entity_id、epoch/generation、operation_id 和 revision，迟到事件校验代次后拒绝。所有表未列出的转换均拒绝并保留原状态；终态只允许查询和显式创建新实体。

会话、控制权、WDA、账号、任务和 fleet 是正交状态机，通过版本与事件关联。SessionActor 可以有多个模块状态，不能把它们扩成所有组合的巨大笛卡尔积。取消句柄、oneshot、连接句柄是运行资源，不作为持久业务状态的唯一依据。

本节为目标状态设计，不代表一次性实施范围：**核心 M6a 只落实控制权 fence／接管静止确认和 WDA supervisor**，Session 先保留关闭式连接，现有 TaskPhase 继续使用；Apple 完整 job、任务／fleet 持久实体在 O6b/O7，可恢复 Session 的 Suspect/Suspended/Resuming 在 O8。轻量 L0 仅保存重启核对摘要。核心各阶段可以先以转换函数和兼容字段投影表达不变量，不要求先完成全 Session 重写。

### 8.1 逻辑会话与中继连接

```rust
enum SessionPhase {
    Registered, AwaitHello { relay_epoch: u64 },
    Active { relay_epoch: u64 }, Suspect { relay_epoch: u64 },
    Suspended { until: Timestamp, reason: ReasonCode },
    Resuming { relay_epoch: u64 }, Closing, Closed,
}
enum RelayPhase { Detached, Handshaking, Connected, Draining, Gone }
```

| 原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| Registered | AttachAuthorized，设备 ACL／连接凭据有效 | AwaitHello；relay=Handshaking | 分配 relay_epoch，设置 hello deadline |
| AwaitHello | HelloValidated，身份／语义交集通过 | Active；relay=Connected | 发布初始能力，建立 controller，允许按能力准入 |
| AwaitHello | InvalidHello／超时 | Closing | 拒绝动作，清理本次连接 |
| Active | 心跳超时／网络中断 | Suspect；relay=Draining | 立刻停止新写入，取消／隔离 in-flight，能力标 Stale |
| Suspect | 确认断线 | Suspended；relay=Gone | 保存业务检查点、操作事实，失效旧控制 fence |
| Suspended | ResumeAuthenticated，未超过保留期，同设备与主体 | Resuming；relay=Handshaking | 新 relay_epoch、device_epoch；取完整状态与本地执行日志摘要 |
| Resuming | HelloNegotiated + 新观察 + 未知操作已核对 | Active；relay=Connected | 更新控制机 Reobserving 状态，按需显式恢复任务 |
| Suspended | 保留期到期／用户关闭 | Closing | 终止等待者、回收资源，保留账本 tombstone |
| 任意非终态 | 明确关闭／权限撤销／服务退出 | Closing → Closed | 先撤普通权限，再以独立CleanupPermit释放旧contact、等待收尾至期限；未知则保存禁写核对事实，最后关闭transport；持久检查点仅相应档位需要 |

不变量：同一设备最多一个有效 relay epoch；旧连接回复不能完成新操作；网络断线与业务删除分开。建议初始重连保留期 10 分钟，可配置；过期后的历史仍可查，不能复用过期 lease。恢复 Active 不会自动续跑动作。

字段映射：`state: Mutex<String>`、`attached`、`hello` 完成信号、`controller: OnceCell`、`close_lock: bool`（现见 [gateway.rs:169](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:169)）分别收进 SessionPhase／RelayPhase 的合法变体与资源；controller 改为带 relay_epoch 的可替换资源。`cancel` 保留为 Closing 的执行效果；`close_reason` 成为首次关闭事件。namespace/鉴权移入 SessionIdentity/AuthContext；截图、附件、队列、MCP、任务各由专属 handle 管理，Session handle 仅引用它们。

### 8.2 控制权与人工接管

```rust
enum ControlPhase {
    Unowned, ActorOwned { owner: OwnerId, lease: LeaseId },
    TakeoverRequested { takeover: TakeoverId, previous: OwnerId },
    Quiescing { takeover: TakeoverId, awaiting: Vec<OperationId> },
    HumanOwned { takeover: TakeoverId, human: ControllerId },
    Reobserving { next_owner: OwnerId, generation: u64 },
    NeedsReconciliation { operations: Vec<OperationId> }, Closed,
}
```

| 原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| Unowned | ClaimActor，通过授权且无未决输入 | ActorOwned | 分配 lease 与 generation；同设备复合计划持有整个 lease |
| ActorOwned | RequestTakeover，可信控制方可见 | TakeoverRequested → Quiescing | 立即递增 generation，封住新 AI 动作；取消旧作业后续输入；显示接管请求 |
| Quiescing | ExecutorStopped，全部已派发输入已结束且投递事实可用、所有contact/按键已确认释放 | HumanOwned | 授予人工 lease；ReleaseUnknown时不得进入此状态，见§12 I06 |
| Quiescing | 超时／失联，仍有不确定输入 | NeedsReconciliation | 保持 AI 禁写，列出未知操作；不因网关 waiter 返回就释放 fence |
| HumanOwned | ReturnApproved，approval scope／takeover ID／revision 有效 | Reobserving | 失效人工 lease，再增 generation；要求新鲜观察 |
| HumanOwned／TakeoverRequested | 拒绝、超时、取消 | Reobserving 或 Unowned | 终止该请求；只要可能有人操作过就不得恢复旧观察 |
| Reobserving | FreshObservation，同 device/control/geometry 代次且质量满足后续动作 | ActorOwned | 绑定新观察、发放新 lease；仅观察成功不等于任务已获续跑授权 |
| NeedsReconciliation | ReconcileAuthorized，未知输入已核对并确认执行器静止 | Reobserving | 写核对记录，不重新执行旧操作 |
| ActorOwned | Release，执行器确认无输入在途 | Unowned | 注销 lease |
| 任意 | Disconnect／Close／Revoke | NeedsReconciliation 或 Closed | 若仍在途保留未知记录；所有旧 lease 立即失效 |

观察通常可在接管期间读取；若读取需要隐式解锁或其他输入，则只能使用当前 owner 授权的安全读取计划，禁止借只读工具绕过人控。人工直接本地 USB 操作将来也必须取得本地 DeviceActor 的同一个 lease，不只更新网关显示。

M6a 任务恢复核对：同一持有者的 WDA 恢复、fresh observation 与重新规划不推进控制代次。执行器已返回、无在途输入且无持有 contact 时，Unknown 之后开始的、身份核验通过的新观察本身就是结果核对，可解除写屏障；旧步骤保留 uncertain，不重放旧动作，Unknown 前签发的输入授权永久失效。旧观察、readiness/status、stop 本身均不能代替核对；执行器未确认静止、contact 释放未知或人工交接未完成时仍须明确核对。stop 释放任务 holder 后直接输入返回 409，完成有效新观察后才可发送新输入。

本地优先的落地位置为可选 **O6c**：人工截图／动作从页面直接进入同一 DeviceActor 和 core，不绕 HTTP→gateway→relay；先完成 M6a fence，再切 UI 路由。离线只开放明确 HumanOwned 的本地操作并失效旧远程写入，交还后重新观察；不依赖 O8 网关会话恢复，也不允许直接调用 transport 绕过 actor。

不变量：每次原始输入的 lease/generation 都有效；AI 与人工互斥；batch 和 then 属于同一 lease 区间；观察不能用旧 generation 清除 Reobserving。没有可靠 stopped 确认时，系统只允许核对与物理人工检查，不自动恢复 AI 写入。审批凭据不自动具有任意设备执行权限。

字段映射：`Control::State.manual/owner/waiting/closed` 变为 typed lease、队列等待者和 ControlPhase；等待者计数仅为运行指标。`McpActivity.takeover/needs_reobserve/control_generation/closed` 迁入同一控制 actor；McpActivity 只保留展示事件。`approval_token`、execution token 保留外部角色差异并映射 scope；`oneshot responder` 是按 takeover ID 订阅状态的 waiter，不再代表接管是否存在。当前字段依据为 [control.rs:9](/Users/liuyang/phone-use/crates/ictl-gateway/src/control.rs:9)、[mcp_activity.rs:46](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp_activity.rs:46)。

### 8.3 WDA 生命周期与宿主 supervisor

```rust
enum WdaPhase {
    NotRequired, Missing, Inspecting, Signing { job: JobId },
    Installing { artifact: ArtifactId }, Launching { attempt: u32 }, Probing,
    Ready { runner: RunnerIdentity }, Recovering { attempt: u32, due: Timestamp },
    NeedsHuman { reason: ReasonCode }, Failed { code: ErrorCode }, Stopped,
}
```

| 原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| Missing／启动时未知 | Prepare，平台需要 WDA | Inspecting | 检查已安装包、签名身份及当前 runner，优先采用可信实例 |
| Inspecting | 已运行且来源可验证 | Probing | /status、XCTest 响应和所需能力探测 |
| Inspecting | 无可用安装，已授权签名 | Signing | 创建可查询签名 job，绑定 credential generation |
| Signing | ArtifactCommitted，账号代次仍有效 | Installing | 安装不可变 artifact；失败不发布 ready |
| Inspecting／Installing | 安装有效、未运行／安装完成 | Launching | 宿主启动 runner，记录 runner identity |
| Launching | LaunchAccepted | Probing | 验证响应能力，不把进程启动成功当 ready |
| Probing | 必需探测成功 | Ready | 发布能力新 revision，失效旧观察 |
| Ready | 健康失败／stall／进程退出 | Recovering | 拒绝 WDA 依赖动作，将在途未知写入记账；退避启动修复 |
| Recovering | 退避到期且未取消 | Inspecting／Launching | 只重启服务，不重新执行业务动作；初值 1/2/4 秒至 30 秒并限尝试次数 |
| 任意准备态 | 需解锁、信任、自动化密码、Apple 登录 | NeedsHuman | 具体 reason 与所需人工步骤，不无限重启 |
| NeedsHuman | HumanRequirementSatisfied | Inspecting | 重新验证完整前置条件 |
| 恢复态 | 达重试上限／不可恢复错误 | Failed | 保留诊断和阶段；人工 Retry 才回 Inspecting |
| 任意 | 宿主关闭／设备拔出 | Stopped | 取消准备 job 订阅，回收资源；远端不可撤销 worker 独立收尾 |

supervisor 是**执行宿主**的一部分：daemon 使用进程／设备启动服务；浏览器由 `ictl-web::ios::runtime` 持有 setup/DVT/JS 回调完成同类操作。状态转换和退避策略可共享为纯模块，启动机制由宿主提供；gateway 只提供签名 job 并订阅健康，不直接通过网络代替浏览器 USB 启动 WDA。native iOS 则为 NotRequired，DDI/AX/HID 按独立能力准备。

不变量：一个设备同代次只有一个启动／恢复工作；runner identity 变化使旧观察失效；WDA 恢复不能清除 SentUnknown；可用截图 fallback 必须有独立健康证明。签名 worker 拥有临时文件和发布清理，调用者只是订阅者。IPA+metadata 的不可变 artifact 目录／原子 manifest 指针在可选 O6b 处理断电发布窗口，不作为核心 supervisor 的前置重写。

M6a 范围 2 默认值（2026-12-09）：共享纯策略在 `ictl-execution-core::wda_supervisor`；文档未规定次数，取保守的 **最多 3 次自动重启**，等待 **1/2/4 秒**（退避硬上限 30 秒）。初次准备不消耗自动重启次数；短暂 Ready 不重置次数，避免 flapping 无限重启；Failed 或 NeedsHuman 由人工 Retry 重置，重新连接设备建立新宿主生命周期。每次启动与探测合计最多 120 秒，签名/install 的既有 worker 生命周期不纳入业务重放或改由订阅者清理。daemon 保留既有健康误判抑制窗口，失败样本立即降健康，确认进程/stall/健康持续失败后才重启；检测时间和启动时间单列，不套暖恢复 SLA。

浏览器通过 `openSession({wda:{restart}})` 接宿主 setup/DVT worker，轮询单个 future 而不在启动期间长期占用 executor 锁；JS worker 串行、取消后不再启动下一步并在 finally 回收 setup。Ready 必须经过 `/status` 与 XCTest 探测；启动确认后继续有界探测，不能因为服务尚未监听就立刻再次杀进程。daemon 的 `starting` worker 由同一策略门控，旧 `Backoff` 仅保留 native/DDI 其它路径。legacy WDA `in_session` 也仅允许读取在 invalid session id 后重建，输入第一次发送后即返回 Unknown，不能新建会话再发一次；输入前的准备若更换了会话代次，也必须在发送前拒绝原输入并重新观察。gateway task recovery 仍只等待宿主 Ready、fresh observation 和重新规划，不发送任何 restart 请求；宿主 Failed 会终止等待并提示人工 Retry。

重启/身份丢失保留任务 holder 与控制 generation，取消旧授权和旧观察，失效元素/几何/settle 缓存与 WDA session generation；新 Ready 不解除 fence。已返回、无 held contact 的 Unknown 仍按范围 1 的新观察规则核对；release 未知不因健康恢复而消失。M1 完整健康/能力快照含 revision、WDA phase/generation/attempt，UI/MCP 可见；截图无独立健康证明时随 WDA unavailable。浏览器健康每 2 秒验证并续 revision，daemon 缓存 Ready 到 10 秒 TTL 后投影 Stale。

字段映射：浏览器 WdaExecutor 的 Preparing/Ready/Error、checked_at、JS prepareWda 的启动步骤收敛为 supervisor state；客户端、log_watch、runner 句柄留在相应状态的资源中。daemon `Inner.runner/wda/starting/resigning`（[core.rs:344](/Users/liuyang/phone-use/crates/ictl-daemon/src/core.rs:344)）逐步挂到 WdaRuntime；现有 `DeviceState::NeedsSigning/WdaStarting/NeedsAutomationPin` 保留为兼容展示投影，不能再作为输入可用性的唯一判断。

### 8.4 Apple 登录与账号提交

```rust
enum AppleLoginPhase {
    SignedOut, Authenticating { job: JobId, generation: u64 },
    AwaitCode { job: JobId, challenge: ChallengeId, expires: Timestamp },
    Committing { job: JobId, generation: u64 },
    SignedIn { credential: CredentialRef, generation: u64 },
    Cancelling { job: JobId }, Failed { code: ErrorCode }, Interrupted,
}
```

| 原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| SignedOut／SignedIn | StartLogin，operation ID 去重通过 | Authenticating | 增 generation；启动 worker；旧 credential 在明确切换规则下只读可用 |
| Authenticating | NeedCode，代次仍匹配 | AwaitCode | 发布 challenge ID／期限，保持同一个 job |
| AwaitCode | SubmitCode，同 job/challenge 且未过期 | Authenticating | 将码仅送入对应 worker；重复 operation 返回原结果 |
| Authenticating | CredentialsPrepared | Committing | 在账号锁内校验 generation，准备原子提交 |
| Committing | GuardedCommitSucceeded | SignedIn | 更新 credential 引用，作废旧签名缓存索引 |
| 活跃登录态 | HTTP waiter 超时／断开 | 原状态 | 返回 job ID；不把 HTTP 超时当作 worker 已停止 |
| 活跃登录态 | Logout／ReplaceLogin／Cancel | Cancelling → SignedOut 或新 Authenticating | 先增 generation，再通知 worker；迟到结果不可提交 |
| Authenticating／AwaitCode | 错码、到期、服务错误 | Failed | 记录稳定码与重试建议，销毁码和密码内存 |
| 任意活跃态 | 网关重启 | Interrupted | 不恢复密码或验证码，需显式重新登录 |

不变量：旧 generation 不得提交凭据；签名使用 CredentialRef+generation 的快照，不能混用当前账号；验证码不跨 challenge 使用。blocking worker 不可强杀时，Cancelling 表示已撤销提交资格，资源管理器继续等待其收尾。独立查询 job 可显示 worker 尚未退出。

字段映射：当前 `Apple.busy/pending/generation`、Flow 的 prompts/code/done/expires（[apple.rs:63](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:63)、[apple.rs:99](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:99)）分成持久 LoginJob 状态和非持久 WorkerResources。generation 保护保留，其当前 guarded login 见 [apple.rs:262](/Users/liuyang/phone-use/crates/ictl-gateway/src/apple.rs:262)；不再依赖 pending Option 是否为 Some 推断全流程。`busy` 改为状态机冲突判断，速率限制独立。签名 job 采用同样的 Accepted/Running/Publishing/Completed/Cancelled/Interrupted 生命周期及 credential fence，不与登录枚举合并。

### 8.5 任务与步骤

```rust
enum TaskPhase {
    Observing, Thinking, AwaitingConfirmation { confirmation: ConfirmationId },
    AwaitingReply { question: QuestionId }, Executing { step: StepId }, Recovering,
    Suspended, NeedsReconciliation, Completed, Failed, Stopped, Interrupted,
}
enum StepPhase {
    Pending, AwaitingConfirmation { confirmation: ConfirmationId },
    Accepted { operation: OperationId }, Dispatching { operation: OperationId },
    Succeeded, Failed, Missed, Rejected, SentUnknown, CancelledBeforeDispatch,
}
```

| 任务原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| Observing | 有效新观察 | Thinking | 记录 observation stamp，开始模型计划 |
| Thinking | PlanReady，需批准／需用户回答／可执行 | AwaitingConfirmation／AwaitingReply／Executing | 保存计划与 confirmation/question ID；可执行步先写操作账本 |
| AwaitingConfirmation | Approve，主体、scope、plan revision 与观察仍有效 | Executing | 记录批准人和绑定计划指纹；观察过期则回 Observing 并重新确认 |
| AwaitingConfirmation／AwaitingReply | Reject／Answer／GoalUpdated | Stopped 或 Observing | 取消旧确认，更新 goal revision，丢弃旧计划 |
| Executing | StepCompleted | Observing 或 Completed | 保留步骤完整执行事实；不依据成功文案推断完成 |
| Executing | StepSentUnknown | NeedsReconciliation | 停止后续计划，恢复服务后只观察核对 |
| Observing／Executing | 可恢复的读取／连接故障 | Recovering | 有限恢复服务；已派发写入仍按账本归类，不自动重复 |
| Recovering | BackendHealthy | Observing 或 NeedsReconciliation | 未知写入存在则必须走核对 |
| 任意非终态 | 断线／接管 | Suspended 或 NeedsReconciliation | 取消自动推进，保留检查点与批准约束 |
| Suspended／NeedsReconciliation | 显式 Resume/Reconcile，通过新观察及授权 | Observing | 重新规划；不得按旧步骤索引继续发送 |
| 任意非终态 | Stop／不可恢复错误／进程重启 | Stopped／Failed／Interrupted | 收尾在途状态；终态仍可有未核对的 SentUnknown 步骤 |

| 步骤原状态 | 事件 | 新状态与副作用 |
|---|---|---|
| Pending | NeedsApproval／Admit | AwaitingConfirmation／Accepted；绑定 confirmation 或 operation ID |
| AwaitingConfirmation | Approve／Reject | Accepted／Rejected；批准记录与参数指纹绑定 |
| Accepted | BeforeDispatchCommit | Dispatching；写持久意图后才能发输入 |
| Accepted | Cancel／过期／撤权 | CancelledBeforeDispatch；证明没有发出 |
| Dispatching | ResponseKnown | Succeeded／Failed／Missed；保留 delivery、stage、readback |
| Dispatching | 丢响应／断线／无法证明的取消 | SentUnknown；禁止重放 |
| SentUnknown | ReconciliationRecorded | 保留原投递事实，附 Reconciliation；业务可决定结束或创建新步骤 |

不变量：任务终态不能覆盖步骤未知事实；确认 ID 必有对应计划和有效状态；观察／goal 变更后旧确认失效；“同内容新任务”不等于重试同任务。已发送操作不能被标为 CancelledBeforeDispatch。

字段映射：扩展现有 TaskPhase/StepState，而非并存新旧两套权威；现有 `Uncertain` 对外保留为 SentUnknown 的兼容投影。`TaskState.confirmation/question/recovery` 进入对应状态负载，`Task.confirmation: oneshot` 改为订阅资源，`lease/interrupt` 由运行上下文持有。当前定义见 [tasks.rs:102](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:102)、[tasks.rs:198](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:198)、[tasks.rs:265](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:265)。

### 8.6 fleet 请求与每设备子任务

```rust
enum FleetPhase { Accepted, Starting, AllStarted, Partial, Settled, Interrupted }
enum FleetChildPhase {
    Pending, Starting { operation: OperationId }, Started { task: TaskId },
    Rejected { code: ErrorCode }, StartUnknown { operation: OperationId },
    Settled { task: TaskId, outcome: TaskOutcome },
}
```

| 原状态 | 事件与条件 | 新状态 | 副作用 |
|---|---|---|---|
| 无记录 | StartFleet，operation ID／参数合法，ACL 已过滤 | Accepted | 持久 root ID、去重后的设备集合和固定 child ID |
| Accepted | BeginChildren | Starting | 对每设备通过同一账本创建任务，不直接调用无 ID 的 start |
| Starting | 子请求有明确结果 | AllStarted 或 Partial | 保存 task ID／拒绝原因；未知结果不能当失败重发 |
| Starting／Partial | 子创建回复丢失 | Partial；child=StartUnknown | 用 child operation ID 查询，不生成新 ID |
| AllStarted／Partial | 所有 child 启动结果明确且任务均结束／拒绝 | Settled | 保存部分成功与最终汇总 |
| 任意非终态 | 重复 root 请求、同指纹 | 原状态 | 返回同 root/children/task ID，仅查询现有工作 |
| 任意非终态 | 重启 | Interrupted | 逐 child 对账；未知 child 不再次创建任务 |

不变量：root ID→child ID 映射稳定，单设备最多创建一个对应逻辑任务；设备 A 已完成不意味着重试 root 可再次启动 A；Partial 不是事务回滚，不尝试撤销其他设备上已经完成的动作。明确要求“对失败设备再试”时创建新 root 或有审计的 child attempt，保留旧事实。

字段映射：当前 `Gateway::fleet_tasks` 只并行 start 并返回 results（[gateway.rs:269](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:269)），没有持久实体可直接替换；新增 FleetRequestStore，将这段函数收窄为校验／admit/query 适配器。前端显示 fleet 请求 ID 与各 task ID，刷新不触发重新 start。

## 9. 操作账本、离线与幂等（按档位实施）

### 9.1 身份、入口与现实保证

逻辑 `OperationId` 代表一次用户意图，传输 request ID 只关联一次 HTTP/MCP/relay 应答。参数相同的两次主动点击可以是两个操作，禁止按内容／短时间窗口猜测去重。核心档保留 /command 的既有运行期去重，为执行结果统一附服务端 operation ID 和 delivery；**不把“可关联”称为跨入口、跨重启幂等**。统一的内存账本在可选 L0 落地，完整 durable 去重只在 D 档提供。

| 入口 | 默认方案与保证范围 |
|---|---|
| HTTP `/command` | 保留 requestId，作为当前 session 内的逻辑键，底层 relay frame ID 独立。L0 将它接到统一内存账本；同键同参数订阅原结果、异参数拒绝。旧 session 关闭后拒绝其请求，不复活去重窗口。 |
| 浏览器手工动作 | 用户触发时生成一次 ID，网络重试复用；再次主动操作生成新 ID。本地／relay 共用设备执行门，不能绕过 fence。 |
| stdio／HTTP MCP | **现实默认是服务端每次调用生成 ID，返回 operationId、delivery/stage/readback，让 AI 结合观察判断；不能识别另一次 MCP 调用是不是业务重试。** 核心档不要求 Claude/Codex 等客户端发送自定义 `_meta.operationId`，不投入该扩展协商；JSON-RPC id 仅作相关性。主流客户端发送该扩展的覆盖率，本仓库无证据，未验证；因此不以其存在设计保证。 |
| 内置任务／batch | 用 task ID+固定 step ID 或 batch root+步骤序号标识逻辑子动作，L0 可复用其内存记录；计划变化产生新 ID，未知步骤不按原索引续跑。 |
| fleet／任务创建 | 需要业务重试时显式接受 Idempotency-Key／operationId；固定 root→设备 child 映射只在 L0 内存期保证，Apple/fleet job 跨重启可查询归可选 O6b/D。未升级的旧入口不宣称已幂等。 |
| Apple 登录／验证码／签名／登出 | 核心档保留 generation 与 P0 清理保护；可选 job 接入才提供可查询 ID。challenge/验证码不持久化，不能以重试重新提交秘密。 |
| 本机 daemon／CLI／node | 可选信封携带 operation ID；旧 Request 保留。核心内核无磁盘依赖，先返回投递事实；本机重启历史沿用既有 Interrupted 契约。 |

MCP 即使返回了 operationId，普通 AI 客户端也未必会主动查询它，服务端不能把“再次调用工具”解释成查询。Sent/Unknown 之后先观察、不自动重输；这是执行与结果契约，**不是 MCP 跨调用去重保证**。未来确有可控客户端需求时，另行设计元数据／query-operation 工具，不作为本次核心验收条件。

### 9.2 通用内存状态机

```rust
enum OperationPhase {
    Accepted, Dispatching, Completed,
    SentUnknown, CancelledBeforeDispatch,
}
struct OperationRecord {
    id: OperationId, parent: Option<OperationId>, resource: ResourceKey,
    phase: OperationPhase, revision: u64,
    device_epoch: u64, control_generation: u64,
    dispatch_sequence: Option<u64>, outcome: Option<ExecutionReportRef>,
    reconciliation: Option<Reconciliation>,
}
```

| 转换 | 运行期规则 |
|---|---|
| 无记录 → Accepted | 通过认证、参数／trust 检查后保留 key；L0 在内存比较规范化请求，不向磁盘写输入全文／裸 hash。重复同键订阅原结果，异参数为 OPERATION_ID_CONFLICT。 |
| Accepted → Dispatching | 取得有效 lease、动态能力与观察，预留发送序号；L0/D 的相应提交规则见下文。Dispatching 不等于已送达。 |
| Dispatching → Completed | 有明确响应，可为成功或失败；完整保留 delivery/stage/readback，不根据成功文案归类。 |
| Dispatching → SentUnknown | 断线、丢回复、无法证明未发出的超时／取消；停止后续输入并要求核对。 |
| Accepted → CancelledBeforeDispatch | 证明确无原始输入发送后才可如此记录。 |
| SentUnknown → 附核对结论 | 保留原投递事实，记录观察／核对人／revision；需要再次动作则新建操作并引用旧 ID，不伪造设备确认。 |

只有后端明确证明 NotSent 时，才可在有效预算／观察／lease 下记录受限 attempt；默认不自动重试写入。内存账本按 session+设备+操作 ID 隔离，当前 session 内保留 used-ID 集合至结束，结果缓存可淘汰但不能让旧 key 再执行；条数／字节配额满则拒绝新操作。MCP 无客户端稳定 key 的另一次调用不在这一保证之内。

### 9.3 L0：轻量替代，优先于完整 durable 账本

**可选档的第一选择**为 `ictl-gateway::operation_ledger`：统一内存账本，加一个单写者、顺序追加的简单 JSONL。只持久化 `Dispatching`、`SentUnknown` 摘要与任务摘要；记录 schema_version、顺序号、操作/设备/任务 ID、工具名、代次、阶段、送达事实和时间。没有持久结果索引、HMAC 指纹、签名 namespace、record checksum、tombstone 系统或目录 fsync；不新建 crate，不复制用户输入、字段值、token、验证码或完整截图。

- 对已存在日志，原始写入派发前追加 Dispatching 并 `write_all + sync_data`；失败则拒绝这次写入。文件句柄由单写者拥有。首次创建日志没有目录 fsync 的断电保证，这项限制明确保留；不能宣称 L0 是断电可证明的 exactly-once 账本。
- 任务摘要保存终态／最后一步／未决操作引用和核对进度；不保存可恢复执行计划或批准凭据。正常 Completed 的完整结果只在内存，不逐条落盘；所以重启后可能将其实完成的 Dispatching 也列为待核对，宁可误报不确定。
- 重启时任务统一 Interrupted，任何未被摘要明确核对的 Dispatching/SentUnknown 将设备置 NeedsReconciliation；旧 session/token/lease 全部失效。新认证控制方先看新观察、核对摘要，显式解锁执行；不恢复旧动作、不自动补发 Accepted。
- 读到尾部半行丢弃该尾行，内部坏行或日志不可读使受影响设备禁写并要求人工核对，不因解析失败清空屏障。核对结论进入任务摘要；无 task 的操作使用同一摘要格式的人工操作分组。按容量上限拒绝新增记录，不自动清除未决摘要；归档／压缩先保持人工可审计，暂不建设 checkpoint 协议。

**L0 放弃的保证**：跨重启同 ID 返回原结果、跨重启完整去重／参数冲突识别、所有 Accepted/Completed 的完整审计、Apple/fleet child 的 durable 状态、保留期后的旧 key 拒绝协议、突发断电下目录项持久性，以及无感恢复会话。重启后的业务重试是新操作；新的 MCP 调用更无法识别为重试。屏障与重新观察降低误操作风险，但不证明此前没执行。该档收益是保留“可能发送过什么”的低成本线索，而非建设一套恢复数据库。

### 9.4 D：完整 durable 账本，按需求再做

仅当明确需要跨 NAS 重启查询原结果、fleet 部分成功续查或审计保留时启用，不是共享内核、控制 fence、WDA supervisor 的前置条件。接口仍为 `admit → lookup_or_reserve → dispatch → complete`，账本 key 为 principal/resource/operation ID；所有入口只在能够复用稳定业务 key 时获得去重，MCP 客户端限制仍然存在。

D 档持久化 Accepted、Dispatching、Completed、CancelledBeforeDispatch、SentUnknown、root-child 映射、结果引用、批准／核对记录和 namespace 到期信息。重启 Accepted 转 CancelledBeforeDispatch，Dispatching 转 SentUnknown，活跃任务/账号 job 标 Interrupted/NeedsReconciliation；不持久化运行句柄或秘密，不重放动作。

存储在 O7 前根据实测二选一：SQLite WAL（事务／索引／检查点）或带 durable append、原子 checkpoint 的 JSONL。后者才需要序号、校验、sync_data、rename+目录 fsync 与可恢复压缩；不为“沿用 daemon”强制自建全部存储设施。现有 daemon append 没有 sync_data，只作警告：[tasks/store.rs:31](/Users/liuyang/phone-use/crates/ictl-daemon/src/tasks/store.rs:31)，不能直接当完整事务账本。

若记录参数指纹，避免持久化秘密的裸 hash，可用 HMAC 或受控密文；若清理 tombstone，需服务端可验证的有限寿命 namespace，在到期前保留去重记录。**这两项只属于 D 档的可选安全实现，不带入核心／L0。** 没有过期协议就不能删除旧 tombstone 后再次接受同一 key。建议最小结果 7 天、去重窗口 30 天、未决事实保留至核对；精确期限及存储方案在 O7 决定。

完整持久化启用后，落盘失败阻止新有副作用操作；降级只能回到可识别其旧 ID／未决记录的版本，不能删库重试。由于设备动作与本地日志没有共同事务，即使 D 档也不承诺真实动作 exactly-once。可恢复逻辑会话为更晚的 O8，只恢复状态和对账，禁止离线动作重放。

## 10. 错误模型与可观测性

### 10.1 稳定错误信封

```rust
struct ExecutionError {
    code: ErrorCode, recovery: RecoveryClass,
    delivery: Delivery, stage: FailureStage,
    operation: OperationId, trace_id: TraceId,
    reason: Option<ReasonCode>, message: LocalizedMessage,
}
enum RecoveryClass {
    FixArguments, Unsupported, RefreshObservation, WaitForCapability,
    RestoreTransport, NeedsHuman, Reconcile, Cancelled, Internal,
}
```

| 错误码族（稳定字符串） | 恢复类别 | 业务含义 |
|---|---|---|
| `INVALID_ARGUMENT`、`UNSUPPORTED_PARAMETER` | FixArguments／Unsupported | 修正请求；没有输入时 NotSent |
| `UNSUPPORTED_CAPABILITY`、`CAPABILITY_UNAVAILABLE`、`CAPABILITY_STALE` | Unsupported／WaitForCapability | 平台不支持、暂不可用、健康已过期分别表达 |
| `OBSERVATION_STALE`、`GEOMETRY_CHANGED`、`CONTEXT_CHANGED` | RefreshObservation | 建立新观察，不能复用旧坐标 |
| `CONTROL_BUSY`、`LEASE_REVOKED`、`HUMAN_TAKEOVER_PENDING` | NeedsHuman 或 RefreshObservation | 不通过另一个入口绕过控制 |
| `DEVICE_DISCONNECTED`、`WDA_UNREACHABLE`、`WDA_STALLED` | RestoreTransport | 只恢复服务；是否可重试业务由 delivery 决定 |
| `WAIT_TIMEOUT`、`INSUFFICIENT_OBSERVATION`、`TARGET_NOT_FOUND`、`TARGET_COVERED` | RefreshObservation | 明确等待／命中证据；目标未命中保留 tapped_nothing |
| `FIELD_MISMATCH`、`FIELD_UNREADABLE`、`SUBMIT_NOT_VERIFIED` | NeedsHuman／RefreshObservation | 不重复输入，不自行提交 |
| `CANCELLED`、`DEADLINE_EXCEEDED` | Cancelled | 必须结合累计 delivery 判是否有在途动作 |
| `DELIVERY_UNKNOWN`、`OPERATION_NEEDS_RECONCILIATION` | Reconcile | 原动作结果未知，禁止重放 |
| `OPERATION_ID_CONFLICT`、`OPERATION_EXPIRED`、`STORE_UNAVAILABLE` | FixArguments／Internal | 不得通过生成新 ID 自动规避 |
| `APPLE_AUTH_REQUIRED`、`APPLE_CHALLENGE_EXPIRED`、`CREDENTIAL_GENERATION_CHANGED` | NeedsHuman | 与 HTTP 错误文案无关的账号处理 |

code/recovery 决定机器行为，message 仅供人读；HTTP status 和 MCP isError 是投影。新错误先在 backend 产生，再经 Response/envelope、gateway、MCP 原样传播。旧消息识别仅留在 `legacy_error_adapter` 边界，测试固定已知文案，无法识别一律保守 Unknown/Reconcile；不得在任务循环继续增加中英文 contains 判断。恢复类别不授予重试权限，只有投递、观察和授权共同允许才可产生新 attempt。

### 10.2 追踪跨越队列

`TraceContext{trace_id,span_id,parent_span_id,operation_id,task_id?,step_id?}` 是显式消息字段，放入 gateway Job、relay 请求信封、浏览器本地队列、daemon CallCtx 和 backend raw-input 事件。当前 gateway Job 和 CallTrace 的缺口见 §2；daemon 已有诊断相关 ID 字段：[core.rs:50](/Users/liuyang/phone-use/crates/ictl-daemon/src/core.rs:50)，保留为兼容关联而不是再造第二套调用身份。

生产者入队时捕获上下文；消费者 dequeue 后重建 scope/span，不能依赖 task-local 自动继承。每次 raw input 和 read 都发 child span；队列等待、准备、发送、应答、settle、readback 分段计时，native/WASM 用本地单调时钟测各段，跨机器只比较明确标注的 duration，不用墙钟相减。

共享读取有多个调用者时，一个底层 read span 链接多个 waiter span；底层请求总数只计一次，各 waiter 单独记录等待耗时，避免把共享 I/O 重复累计。batch root 链接每个 child，fleet root 链接各设备任务。基数较高的 operation/trace ID 写结构化日志，不作 metrics label。

必须用真实 MCP→Session.enqueue→work→BrowserController→fake relay reply 验证 trace 归属和非零计数，再测两个同时调用及共享读取；不能只在 CALL_TRACE.scope 内直接调 controller。补充 daemon actor→backend 与 WASM 本地队列的同类测试。

### 10.3 内容、审计与日志脱敏

默认运行日志采用字段白名单：时间、工具名、平台、匿名设备标识、operation/trace、状态转换、错误码、delivery/stage、长度、字节数、耗时。不得写 args、文本输入、字段读回、元素 label、URL path/query/fragment、账号邮箱、配对记录、密码、验证码、Authorization、Cookie、token 或含这些内容的 SDK 错误。URL 如确有诊断需要最多记录允许域名与 scheme；固定错误码代替任何截短原错误。截断不是脱敏。

分三类存储：运行日志只含安全诊断；审计账本保存谁在何 revision 批准／接管／派发了哪条操作及其结果引用；用户内容存储保存明确需要的任务文本、图片等，按 principal 授权并有单独保留和删除策略。账本不直接保存输入全文。调试内容采集默认关闭、显式按会话限时开启；密码、验证码、令牌始终不采集，不能因为打开 debug 降低该规则。

这三类是数据边界，不强制核心档先实现持久审计数据库：核心只保留安全事件与运行期关联，L0 仅保存 §9.3 的最小摘要，完整批准／结果历史的 durable 查询属于 O7。日志脱敏在所有档位均必需。

测试使用合成秘密串贯穿错误、取消、核验失败、Apple 流程、模型服务失败和丢回复，再检查所有捕获的日志不含该串；同时验证授权的业务响应仍有正确字段。指标聚焦 queue_ms、operation latency、Unknown 比例、取消到停止延迟、健康过期、WDA 恢复次数、账本 fsync 延迟／失败，避免增加无用的正文日志。

## 11. 单主体默认与多租户扩展点

默认启动时创建固定 `PrincipalId("local-owner")`。全局控制令牌映射为该主体的管理员 scope；session execution token 仅映射到指定设备和允许操作；approvalToken 映射为批准／人工控制 scope。保留现有凭据输入方式，内部不再用 token hash 充当永久用户身份，轮换 token 不应隐式换凭据目录。

```rust
struct AuthContext {
    principal: PrincipalId, credential_namespace: CredentialNamespace,
    scopes: ScopeSet, device_grants: DeviceGrantSet,
}
trait DeviceAuthorizer {
    fn authorize(&self, auth: &AuthContext, resource: &DeviceId, action: Scope)
        -> Result<AuthorizedDevice, AuthorizationError>;
}
```

挂载位置：HTTP/MCP/CLI 入口先生成 AuthContext；Registry 发现／选择设备和 fleet 展示前用 DeviceAuthorizer 过滤；入操作账本、claim lease、人工批准、服务调用、附件读取前再按资源校验。令牌 scope 至少分 `observe`、`execute`、`task.manage`、`human.control`、`approve`、`device.register`、`credential.manage`、`fleet.start`。执行内核只收到已授权的 authority/lease，不感知 principal、HTTP 或用户数据库。

CredentialNamespace 挂在 Apple AccountDir、配对记录、签名缓存、附件与内容存储、操作账本上；设备稳定 ID 与凭据归属分开。SessionIdentity 记录 principal 与 device grant，hello 自报序列号仅校验连接一致性，不证明设备所有权。授权变更产生撤权事件并递增 fence，排队作业发送前校验。现有 token hash 目录升级通过一次迁移映射绑定 local-owner，不能简单重命名导致账号材料丢失。

若产品选择多用户，额外工作不包含在默认迁移估算中：

| 工作包 | 必需结果 | 粗估 |
|---|---|---|
| 身份与令牌生命周期 | 登录／主体管理、短期 token、撤销／轮换、会话绑定、批准人可审计 | 8–12 人日 |
| 设备所有权与共享授权 | 安全注册／认领、设备 ACL、转移／撤销、管理员边界，禁止自报 ID 获取他人凭据 | 8–12 人日 |
| 凭据与内容隔离 | namespace 迁移、跨主体访问拒绝、Apple 账号共享规则、加密／密钥轮换／备份隔离 | 8–15 人日 |
| 公网资源与运维 | 每主体及全局配额、限流、公网／代理边界、删除／导出、隔离测试和监控 | 8–12 人日 |

合计约 32–51 人日，需独立安全评审与跨主体负面测试；多副本和分布式设备锁另计。由于授权已收在宿主边界，这些工作不要求再改 DeviceBackend 和共享选择／输入策略。

## 12. 交互与体验原则

本章是维护者清单的**正式验收契约**：I01–I11 对应操作手感与交互精度，V01–V09 对应响应速度与动效，C01–C06 对应状态与体验连续性，Q01–Q08 对应软件架构与可靠性，共 **34 项**，不得只完成其中一组就称全部通过。A 面是人使用的 canvas／本机 viewer、接管、fleet、会话和任务／确认 UI；B 面是执行内核对真机的输入和观察。表内每项均分别说明 A/B、现状、要求与验收；跨项细节集中在 §12.5–12.7，避免两处定义相互矛盾。

所有新数值均是**拟定默认值与可调范围，不是实测结果**；依据为现有实现基线、设备机制和明确的体验预算。M0 记录路线／设备／浏览器的实际分布，未测格标“未验证”，不能把默认目标或代码注释写成已达到。用户可调只影响体验参数，不能调整 fence、抬手清理、投递未知不重放等安全不变量。UI 源码范围中的“未实现”仅指已查路径，平台行为不能由仓库证明时另行注明。

**单位与映射统一规则 U**：阈值使用 `DevicePoint(Dpt)`，不是 CSS px。iOS 是设备 pt；Android/HDC 的原生像素需用已验证的 density／逻辑显示指标换算，动作输出仍保持原 API 的截图坐标约定。新增 `InputGeometry{css_rect,letterbox,device_transform,dpt_scale,geometry_generation}`；现有映射考虑 letterbox（[interaction.rs:21](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:21)），但手势距离目前仍按 CSS 位移判断（[interaction.rs:37](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:37)）。Android/HDC density 的获取与可靠性未验证，M0 测；缺指标时必须显示校准单位并要求显式手势模式／校准，不能默认为“一个 CSS px 等于一个设备点”。缩放、旋转和裁剪仅改变映射，不改变 Dpt 阈值；一个手势冻结同一几何代次，代次变化先抬手再接受新输入。

这些阈值控制UI的离散分类及意图反馈，不改手机OS内部的触摸识别阈值；实时模式由手机判定真实tap/long press/fling，UI不得在判定后追加第二次动作来“纠正”它。性能矩阵以可控测试App的可见响应为基准，同时单列第三方App自身动画/处理时长，不能承诺所有App都在250ms响应。

### 12.1 操作手感与交互精度（11 项）

| 条目与 A/B 含义 | 现状与证据 | 设计要求：默认／范围／依据、模块与阶段 | 验收方式与指标 |
|---|---|---|---|
| **I01 触摸容差**。A：小幅手抖不把点击误判为滑动；B：在可靠的可见命中区内选点，不扩大到相邻控件。 | A 已映射设备坐标，但 slop 是8 CSS px：[interaction.rs:33](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:33)。B 中心被遮挡时在可见区寻找替代点，inset≤4、7×5采样：[query.rs:64](/Users/liuyang/phone-use/crates/ictl-ui/src/query.rs:64)。 | A slop 默认8 Dpt，范围4–16，依据现有8阈值但修正单位；见 U。B 默认安全内缩2 Dpt（0–4，最多短边1/4），中心可信则优先中心，否则选未遮挡区域中距边界最远点；不足4 Dpt短边的可见区默认拒绝自动坐标点击／优先有效原生元素引用，阈值2–8待测。不是把元素外扩8点。`interaction`/core target；M2a、M3/M4、U1。 | 浏览器在0.5×/1×/2×、letterbox、DPR1/2/3回放同一Dpt轨迹，分类一致；fake 小目标、屏幕边缘和部分遮挡，点必须在允许区域；真机测小目标误触率并标样本量，未测前不承诺百分比。 |
| **I02 滞回机制**。A：阈值附近反复抖动不切换手势；B：漂移／稳定／终点不能因单帧噪声反复翻转。 | A 目前只在 up 按首尾距离分类，无中间状态：[screen.rs:139](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:139)、[interaction.rs:37](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:37)。B 有树位置容差3与相邻 viewport 比较：[settle.rs:21](/Users/liuyang/phone-use/crates/ictl-look/src/settle.rs:21)、[scroll.rs:10](/Users/liuyang/phone-use/crates/ictl-ios/src/scroll.rs:10)。 | A Idle→Pressed→Moving/LongPressed→Releasing 单向判定：累计最大偏移>8 Dpt进入Moving，此次不退Tap；长按资格仅偏移≤6 Dpt（slop的0.75，比例0.5–0.9），6–8为候选区，到up才按“未确认长按则tap”结算。B 位移>3 Dpt为Moving，连续可靠样本≤2才可稳定（默认3/2，外阈2–6、内阈1–4且内<外）；吸附/回弹遵守I09/I10。模块 interaction/settle，U1、M3/M4、M2b/M5。 | 虚拟时钟输入7.9/8.1往返100次仍只转Moving一次；长按边界不双发；fake ±1–4Dpt序列不把中间静止误判终点，统计状态翻转次数。 |
| **I03 输入缓冲**。A：快速点击保序、move不积压，撤权立即丢缓冲；B：计划原语有界且与lease绑定。 | A command 在busy时拒绝：[session.rs:511](/Users/liuyang/phone-use/crates/ictl-web/src/ui/session.rs:511)，尚非实时流；旧本机viewer已有单in-flight与尾部move合并：[screen.js:125](/Users/liuyang/phone-use/apps/phone-use/web/js/screen.js:125)。网关普通队列256：[gateway.rs:373](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:373)。 | 按§12.5：每设备单in-flight；move默认50Hz（20–60Hz），保留最新待发点及短速度窗口，不合并Down/Up；待发离散点击最多4个（1–8），超过或排队>250ms（100–500）拒绝并提示，不静默吞点击。AI计划仍按§5/§9，不把move逐个写durable账本。actor优先控制／cleanup通道，不能让Up排在256个普通job之后。U1/U2、M2–M6a。 | 1000Hz move 10秒、连点、混合任务压力：队列恒定有界、最终Up不丢、点击顺序与拒绝数可对账；撤权后buffer普通输入=0，cleanup≤§12.5期限。 |
| **I04 手势消歧**。A：tap、长按、swipe、长按后drag明确区分；B：意图明确的计划不靠UI启发式猜。 | A 已有up后≤500ms点击、否则长按与滑动分类：[interaction.rs:36](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:36)，无实时长按后drag状态。B native区分drag/held_drag：[actions.rs:108](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:108)。 | A 长按默认500ms（350–800），超slop前松手为tap；500ms内先Moving=swipe，保持长按资格越时后Moving=drag；一次gesture只发一种语义。实时native模式从Down起由手机辨认，UI状态只反馈，不能500ms时再补一条long_press；降级模式up后生成带hold的复合手势，明确延迟差异。B 显式GestureIntent及hold，无随机重分类。interaction/gesture，U1/U2、M3/M4、M2b/M5。 | 499/500/501ms、6/8Dpt边界、长按再拖和普通滑动的浏览器／fake序列逐事件校验；实时Down不得被再发long_press，真机检查长按菜单、图标拖动与滚动。 |
| **I05 指针捕获**。A：出canvas后仍能结束当前手势；B：一个手势独占contact与设备几何，不与其他输入交叉。 | A canvas和img已setPointerCapture：[screen.rs:143](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:143)、[screen.rs:263](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:263)，映射出界返回None：[interaction.rs:28](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:28)。B touch_rotation锁到up：[actions.rs:147](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:147)。 | 同时只认首个primary pointer（固定上限1，未来多指需新能力）；成功Down后离画面默认夹紧至设备可输入区域、不重复制造边缘Down；系统自身的边缘行为仍可能发生，须新帧核对；出界500ms（100–1000）则Release；lostpointercapture统一I06。B GestureLease冻结device/geometry，其他原语不得插入。U1/U2、M3/M4/M6a。 | pointer离开DOM、另一个pointer、释放capture、旋转、canvas卸载，均只有一组Down…Up；捕获不等于授权，撤权后不继续move；浏览器与fake交叉测。 |
| **I06 指针取消**。A：cancel/blur/hidden/断网/撤权/卸载都必须收起手机手指；B：组合手势取消同样清理contact/按键，绝不因cancel挡住Up。 | A canvas cancel仅清本地起点：[screen.rs:163](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:163)；native touch每次before_send检查：[actions.rs:175](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:175)。HID close尝试500ms release，Drop只警告：[hid.rs:393](/Users/liuyang/phone-use/crates/ictl-device/src/hid.rs:393)。现有这些路径不足以证明端到端不粘手。 | **必需安全要求**：§12.5 ContactGuard+CleanupPermit，撤权后只允许对旧contact做Up/Cancel/释放按键，不允许新Down/Move。可达宿主默认500ms清理预算（200–1000），cleanup完成前不交给新owner；不可达则ReleaseUnknown+禁写核对，不虚报“已抬起”。无释放能力的流不启用。core backend/runtime，M2–M6a、U1/U2/O6c。 | 每个原语前后及写后丢回复注入取消；事件必须以已确认release结束或明确ReleaseUnknown且禁止新Down。浏览器8类生命周期事件、真机断USB/杀WDA/切后台；测取消→release p95与残留contact数，允许后者为0才宣称通过。 |
| **I07 触觉反馈**。A：操作者终端的可选轻震，非手机动作成功证明；B：不适用“由内核额外震动目标手机”，会改变用户环境且无必要执行能力。 | 本章查过的canvas反馈是视觉SVG：[screen.rs:298](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:298)，未接震动。外部核实：navigator.vibrate受硬件／用户激活限制，[MDN](https://developer.mozilla.org/en-US/docs/Web/API/Navigator/vibrate)；[MDN兼容数据](https://github.com/mdn/browser-compat-data/blob/main/api/Navigator.json)将Safari/iOS标不支持，桌面多数无震动硬件；具体终端未真机验证。 | 默认关闭，移动端有能力且用户开启时仅接管确认／危险拒绝震10ms（5–30），全局≤1次/秒（固定上限），返回true也不当作物理震动证明；无能力只用视觉/可访问文字，不模拟iOS Safari“支持”。B 只观察设备本来产生的反馈，不主动注入。ui feedback，可选U3。 | browser stub检查功能检测、用户激活、限频和vibrate(0)取消；Android移动浏览器人工确认、Safari无API无异常、桌面无震不影响操作；不能自动化证明马达振动，记录未验证设备。 |
| **I08 惯性滚动**。A：真实手指速度交给手机系统产生fling，不让canvas假滚；B：精确找目标默认低惯性，浏览大列表才显式fling。 | native HID按20ms合成drag：[hid.rs:219](/Users/liuyang/phone-use/crates/ictl-device/src/hid.rs:219)；search慢滑1秒、35%屏高：[search.rs:6](/Users/liuyang/phone-use/crates/ictl-ios/src/search.rs:6)、[search.rs:38](/Users/liuyang/phone-use/crates/ictl-ios/src/search.rs:38)。当前canvas只记录起终点，不能保留末段速度：[screen.rs:151](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:151)。 | A U2实时流按V05保留最后50ms速度，不人为等停再Up、不追加canvas惯性；系统是否fling由手机决定。B Search默认1秒（0.7–1.5）、行进30–40%可视区，依据现有策略降低越过目标风险；显式Fling仅非精确探索，触发后先观察再定位，不把fling用于提交/拖图标。能力gesture_velocity，M3/M4、M2b/M5，U2。 | 真实长列表手指高速/低速抬起，对比手机原生fling与视频；fake验证search无隐藏fling、显式fling后不立即点旧坐标，记录停止时间与漏目标率，未测平台不声明速度保持。 |
| **I09 滚动吸附**。A：远端页面吸附时忠实展示，不把画面拉到预测位置；B：请求滑动距离≠实际位移，终点与定位以落定视口为准。 | B 当前以相邻树close_to判无变化：[scroll.rs:10](/Users/liuyang/phone-use/crates/ictl-ios/src/scroll.rs:10)，没有单独snap语义；A展示新帧：[ios/session.rs:310](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:310)。 | 默认滑动后运动观察窗250ms（150–500），区分Moving/Settling/Stable/Unverified；两份廉价证据需跨此窗或有可信结束事件，不能把snap前短暂停顿当稳定。自动400ms预算不延长，无证据即Unverified；准确定位需显式长预算／新引用。fingerprint按实际内容/相对锚点，不按请求位移推行数。core scroll/settle，M3/M4/M2b/M5；A U1显示“画面仍在变化”。 | fake在100ms停、180ms再snap、重复卡片／分页吸附，预算内不得提前目标点击；真机分页与轮播，测误Stable率和定位偏差；只靠稀疏截图无法判吸附时必须Unverified。 |
| **I10 橡皮筋效应**。A：远端回弹是画面内容，控制台容器不再额外叠一层回弹；B：边界回弹不是新内容，也不是一帧即可证明到头。 | iOS unchanged_viewport要求完整非空，但只比较两树：[scroll.rs:9](/Users/liuyang/phone-use/crates/ictl-ios/src/scroll.rs:9)；canvas事件面声明touch-action:none：[styles.css:247](/Users/liuyang/phone-use/browser-control/web/styles.css:247)。设备回弹时序未验证。 | 到底证据：动作前后落定内容相同、无新增身份，且至少2次小幅同向探测仍无进展（2–3次，沿用搜索总步数预算）；明确原生end事件可省探测。回弹位移只作运动，需跨250ms观测窗；证据不够返回NoProgress/Unverified而非End。A不对真机像素做spring扭曲。core scroll/settle、ui viewport，M3/M4/M2b/M5、U1。 | 构造过冲→回原、短暂静止→再移动、回弹后加载新行等fake序列，不能误判End或不断重复；真机iOS边界、Android overscroll与HDC各测，指标误终止和额外探测次数。 |
| **I11 悬停意图**。A：鼠标坐标即时、提示延迟，元素高亮不向手机发输入；B：不适用“AI鼠标悬停意图”，语义为按已有快照命中测试；原生hover只在将来明确能力支持时执行。 | canvas pointermove已更新坐标：[screen.rs:148](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:148)；本机旧viewer有hover点及20秒限频warm：[screen.js:207](/Users/liuyang/phone-use/apps/phone-use/web/js/screen.js:207)、[screen.js:178](/Users/liuyang/phone-use/apps/phone-use/web/js/screen.js:178)，不能等同DOM元素提示。 | 坐标读数≤1次/rAF；停留200ms（100–500）且半径≤4 Dpt显示缓存元素轮廓，提示400ms（250–800），离开80ms（0–150）隐藏。仅用当前epoch且≤1秒（0.25–2秒）的既有树；禁止每hover读AX/source，树旧显示“元素信息过期”。触屏不模拟hover，warm只有无输入prepare且可关闭。interaction/overlay，U1基本坐标，U3可选元素提示。 | 虚拟时钟、鼠标穿过按钮、touch pointer、旧树、缩放测延迟/命中；静止hover60秒新增source/dump次数=0、原始Down次数=0；屏幕阅读器仍有独立标签。 |

### 12.2 响应速度与动效（9 项）

| 条目与 A/B 含义 | 现状与证据 | 设计要求：默认／范围／依据、模块与阶段 | 验收方式与指标 |
|---|---|---|---|
| **V01 感知延迟**。A：局部反馈立即出现，设备效果按路线诚实计时；B：队列、输入、观察分别有预算，不用本地动画假装已执行。 | BrowserClient人工命令实际走/command：[client.rs:381](/Users/liuyang/phone-use/crates/ictl-web/src/client.rs:381)，gesture到up才发：[screen.rs:151](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:151)。B已有时间分段：[browser.rs:243](/Users/liuyang/phone-use/crates/ictl-gateway/src/browser.rs:243)，无端到端触摸到屏幕实测。 | 采用§12.6路线矩阵；local feedback默认p95≤50ms（16–100），设备效果目标按native视频、WDA、截图分开，不能把500ms长按等待计成通信。参数源ui telemetry/TraceContext；M0、各平台迁移、U1/U2/O6c。 | performance.now测事件→overlay/提交/新帧；跨设备绝对延迟用同画面高帧率摄像或可对齐时间戳，报告p50/p95；fake只验预算，不能证明真实延迟；超目标明确降级标签。 |
| **V02 帧间隔稳定性**。A：稳定的新帧优于排队旧帧；B：用于settle的样本必须有新采集序号，掉帧不冒充稳定。 | native viewer MJPEG共享watch仅保留最新：[hub.rs:1](/Users/liuyang/phone-use/apps/phone-use/src/video/hub.rs:1)；WDA canvas忙于draw时跳帧：[session.rs:302](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:302)；Android mailbox带sequence/epoch：[video.rs:67](/Users/liuyang/phone-use/crates/ictl-web/src/android/video.rs:67)。精确名“iphone-preview-backpressure”在当前仓库未定位，以上是已核实接缝。 | 优先视频；显示端最多1个解码in-flight+1个待呈现最新帧（固定安全上限），不可任意丢H.264/HEVC依赖帧，背压在解码／源端或重建关键帧。活动视频默认目标30fps、保底15（15–60按能力），p95帧间隔≤2个目标周期；截图/Fleet不套视频FPS，见§12.6。video/mailbox/observe；M3/M4、U1。 | 带宽限制、慢解码、1000帧突发，测新帧间隔p50/p95、age、丢帧、队列峰值和解码错误；静态画面去重不算卡顿，需采集心跳／运动场景；重复旧序号不能为settle提供第二样本。 |
| **V03 弹簧动画**。A：只用于侧栏／卡片的可选柔和位移；B：不适用“给手机强加spring”，内核只观察目标App自身的弹性运动。 | A已有CSS rise/pulse/ring和reduced-motion规则，未采用spring：[styles.css:444](/Users/liuyang/phone-use/browser-control/web/styles.css:444)。B当前用树／像素运动判断：[settle.rs:53](/Users/liuyang/phone-use/crates/ictl-look/src/settle.rs:53)。 | 默认UI采用现有120–180ms ease，无新增物理库；U3可选spring归一化mass1、stiffness240（160–320）、damping28（22–36），仅transform/opacity，300ms内近似收敛且overshoot≤2 CSS px。Dpt不用于DOM装饰。reduced-motion=0位移动画；B不预测弹簧终点为真实坐标。 | 虚拟时钟／浏览器动画检查收敛、遮挡和禁动效模式；目标手机弹簧序列由I09/I10检验，不得因UI视觉spring更新device state。 |
| **V04 可中断动画**。A：任务切换、卡片移动或弹窗出现时可立即反向／终止；B：cancel终止后续计划，但正在动的手机仍需观察与释放。 | CSS已有短transition和全局reduced-motion：[styles.css:118](/Users/liuyang/phone-use/browser-control/web/styles.css:118)、[styles.css:456](/Users/liuyang/phone-use/browser-control/web/styles.css:456)；B InputContext取消只检查输入边界：[abort.rs:40](/Users/liuyang/phone-use/crates/ictl-ios/src/abort.rs:40)。 | 动画不禁用按钮/输入；新的状态从当前视觉值接续，取消/关页在1个rAF内停止UI动效（16–50ms目标），reduce时≤1次布局更新。B按I06收尾，无“等动画结束才允许取消”的锁。UI animation、core gesture；U1/U3、M3/M4/M6a。 | 动画50%时关闭／反向／新确认到达，输入handler立即可用、无迟到回调改旧视图；fake取消中途保持已发送事实，cleanup不被动画预算阻塞。 |
| **V05 速度连续性**。A：实时拖动末段速度不因网络节流被归零；B：合成轨迹连接点不突变，search与fling意图区分。 | native HID固定20ms采样drag，held阶段100ms保活：[hid.rs:219](/Users/liuyang/phone-use/crates/ictl-device/src/hid.rs:219)；现有canvas只传首尾和时长：[interaction.rs:33](/Users/liuyang/phone-use/crates/ictl-web/src/interaction.rs:33)。 | A末段速度窗口50ms（30–100），保留最近4–8带本地单调时间样本供合并；Up前最后Move和Up同批优先送，不额外hold等待“稳定”。B需要速度控制的后端用连续分段轨迹、相邻速度变化≤已声明加速度限额；默认无速度能力则只声明路径／时长近似，不假称精确fling。不得回放迟到轨迹赶进度；>100ms新鲜度丢失即I06。U2、core gesture M3/M4/M2b/M5。 | fake不同采样率的同轨迹，末端速度误差目标≤20%（10–30，未验证）；真机测fling距离／断续，低带宽未达则禁用速度保持能力并提示降级，不造假插值成已执行。 |
| **V06 对象恒常性**。A：fleet设备／步骤更新不重建成另一个对象；B：跨快照身份用于漂移／去重，但不得把重复文本当同一元素。 | fleet keyed For已按session id：[fleet.rs:436](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:436)，重连id可变；chat也keyed：[chat.rs:220](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:220)。B现有收集key为kind/name/label/value：[scroll.rs:68](/Users/liuyang/phone-use/crates/ictl-ios/src/scroll.rs:68)，NodeKey草案仅观察内有效。 | 按§12.7：A用稳定设备ID+principal，session epoch是状态不是card key，手动排序不因ready变化跳位；B区分SnapshotNodeKey与带置信度的TrackId/BackendRef，唯一id优先、父路径／邻居／实际位移次之，歧义即失配，绝不跨device epoch沿用。core identity、ui registry；M2a/M3/M4、U1。 | 同名10行、列表复用、重连、设备插拔，检查DOM节点/焦点保持率及身份错配=0（测试集）；fake一对多歧义必须Unknown，scroll_collect不因重复label漏行。 |
| **V07 空间连续性**。A：旋转／分辨率／缩放时画面保持稳定容器，输入映射与像素同代次；B：旧几何下坐标不随新帧自动变有效。 | canvas尺寸/landscape会更新、Android转向触发截图：[screen.rs:63](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:63)；B target_drift检查方向/前台：[search.rs:73](/Users/liuyang/phone-use/crates/ictl-ios/src/search.rs:73)。 | 新frame+geometry_generation原子提交；先I06释放旧手指再切换，绝不在旋转插值中启用点击。容器aspect-ratio预留，默认crossfade80ms（0–120）只淡入新像素，不把旧坐标旋转冒充新观察；reduce=0；映射错误目标≤1 Dpt（0.5–2，经校准）。U1/U2、M2–M6a。 | 横竖、裁剪、窗口缩放、解码尺寸先后到达的浏览器测试；旧pointerUp不变成新几何tap；真机定位网格测误差，generation不符必拒。 |
| **V08 乐观更新**。A：可先画触点/轨迹和“发送中”，不能预测手机内容／ready／任务成功；B：发送确认≠效果核验。 | TouchOverlay只展示最近MCP point：[screen.rs:304](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:304)；fleet先sending再看结果：[fleet.rs:188](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:188)；B已有Delivery定义：[response.rs:97](/Users/liuyang/phone-use/crates/ictl-protocol/src/response.rs:97)。 | UI在50ms内显示Pending轨迹；本地入队标“排队中”、传输确认后才“已发出”，Sent仅代表输入接受；NotSent将轨迹淡出并提示未发送，Unknown保持琥珀标记+“先核对”，不得自动重试；真实frame只由新采集更新。fleet允许占位/禁重复按钮，task/approval/控制权须服务端确认。U1、M1/M3/M4/M6a。 | 延迟/失败/丢响应时检查颜色与文字、无伪造frame或成功状态；同operation overlay去重；UI误报成功数=0，返回delivery与overlay状态一致。 |
| **V09 渐进式渲染**。A：先骨架、可选低清旧帧、再可信新帧；B：截图与树可以渐进返回，但质量和版本不能混淆。 | Frame::Empty/Still/Stream切换：[screen.rs:201](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:201)；fleet按revision加载图：[fleet.rs:150](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:150)；B observe已有图像与elementsError并存：[look.rs:110](/Users/liuyang/phone-use/crates/ictl-ios/src/look.rs:110)。 | 首屏壳p95≤200ms（100–500）；已有同设备旧帧可先显示低清但必须常显“旧画面·时间/已断开”，禁止点击；新frame+有效几何到达原子去旧标；图像、树分别带stamp/quality，不拼跨代次快照。默认旧图仅内存，缓存权限见C03。UI/render/observe；U1、M3/M4、O8。 | 慢图／快树、旧图／新尺寸、404/断网/重连场景，检查首屏时间、标记可见性与禁写；旧帧不得清needs_reobserve，用户内容不得出现在未授权恢复页。 |

### 12.3 状态管理与体验连续性（6 项）

| 条目与 A/B 含义 | 现状与证据 | 设计要求：默认／范围／依据、模块与阶段 | 验收方式与指标 |
|---|---|---|---|
| **C01 滚动锚定**。A：新步骤/日志不抢走正在阅读的位置；B：滚动观察锚点是内容身份与相对位置，非请求的像素数。 | A chat距底<64 CSS px自动follow，否则保留位置：[chat.rs:173](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:173)、[chat.rs:203](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:203)；fleet feed按时间排序：[fleet.rs:594](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:594)。B scroll按重叠行归并：[scroll.rs:80](/Users/liuyang/phone-use/crates/ictl-ios/src/scroll.rs:80)。 | A保留64px near-bottom（32–96；这是DOM阅读单位）规则，非follow时用首个可见item ID+offset锚定，并显示“新增N条”；fleet新增卡片不重排已有位置。B用V06身份+滚动容器相对坐标，固定栏排除；锚点歧义不能据此点击。ui list/core scroll，U1、M3/M4/M2b/M5。 | prepend/append、长内容变高、任务切换各100次，非follow锚点DOM偏移≤2px（1–4）；fake重复label／固定栏／变高行的位移估计不可误关联，记录漏行与误锚定。 |
| **C02 滚动位置恢复**。A：刷新/重连恢复的是控制台列表阅读位置；B：是否回滚手机界面必须是明确动作，不能假装撤销。 | A查过的会话/列表以signal为主：[console.rs:87](/Users/liuyang/phone-use/crates/ictl-web/src/ui/console.rs:87)、[chat.rs:173](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:173)，未见阅读锚点存储。B search会反向找候选（§5.3），scroll_collect停止直接返回当前位置：[actions.rs:1001](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:1001)。 | A sessionStorage按principal/device/list保存item ID+offset，节流200ms（100–500），等项目渲染后恢复一次；无item用最近前驱，不把旧scrollTop套新任务。B Search默认仅为命中候选回滚；scroll_collect默认**不恢复手机起点**，返回实际停点。若未来加restore_position显式选项，只在同owner/epoch、未点击／输入且有锚点预算内尝试；取消/接管/Unknown后不恢复。U1、M3/M4/M2b/M5；可选恢复手机位置须新契约。 | 页面刷新后锚点偏移≤2px；fake验证默认收集无额外手势、取消零恢复输入；可选恢复失败不得报原位置已复原，真机虚拟列表/吸附位置需人工检查。 |
| **C03 状态持久化**。A：布局/筛选/阅读位置与敏感设备内容分层；B：持久的是事实摘要，不是待重放动作。 | A仅可选记住access token：[console.rs:27](/Users/liuyang/phone-use/crates/ictl-web/src/ui/console.rs:27)，fleet token也读取localStorage：[fleet.rs:13](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:13)。B网关任务内存与daemon JSONL差异见§2/§9。 | 默认sessionStorage保存非秘密布局/筛选/锚点，localStorage持久偏好需opt-in，最长30天（1–30）；截图/树/输入草稿默认仅内存，草稿会话保存需单独开关，不保存密码/验证码/token到新状态包。L0仅§9.3摘要，D档另开；UI偏好schema版本化、限定100KB/主体（20–200KB）。U1、L0/O7。 | 隐私模式/配额满/损坏JSON/登出/切主体，UI退回安全默认且不影响release；存储扫描无合成秘密串；浏览器重启只恢复已授权偏好，不恢复contact/lease/approval。 |
| **C04 状态恢复**。A：恢复阅读上下文不等于恢复手机控制；B：重启后旧观察/动作/批准失效，先对账。 | pagehide当前disconnect：[session.rs:804](/Users/liuyang/phone-use/crates/ictl-web/src/ui/session.rs:804)，close结束任务/会话：[gateway.rs:429](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:429)；daemon未结束任务恢复Interrupted：[store.rs:142](/Users/liuyang/phone-use/crates/ictl-daemon/src/tasks/store.rs:142)。 | 核心重连新session、新epoch、新观察；A可显示旧卡片/摘要但V09标旧、禁写。L0重启只Interrupted/NeedsReconciliation，不能声称恢复运行；O8才允许原逻辑session续接。恢复顺序为鉴权→清理旧contact→hello/能力→新观察→核对/批准，C06给预算。ui restore/runtime，U1/M6a/L0/O8。 | 刷新、浏览器重启、网关重启、迟到WS回复分别注入；旧frame/旧confirmation不能解锁执行，旧contact从不序列化恢复，跨主体状态泄漏=0；真机核对状态与物理屏一致。 |
| **C05 焦点管理**。A：浏览器输入焦点和“向手机转发键盘”是显式不同模式；B：type_text核验的是手机字段焦点。 | A chat已有IME组合保护：[chat.rs:272](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:272)，确认/接管目前是inline role=alert：[chat.rs:103](/Users/liuyang/phone-use/crates/ictl-web/src/ui/chat.rs:103)、[mcp.rs:40](/Users/liuyang/phone-use/crates/ictl-web/src/ui/mcp.rs:40)；连接AI用原生dialog：[mcp.rs:190](/Users/liuyang/phone-use/crates/ictl-web/src/ui/mcp.rs:190)。B回读见§5.4。 | 默认无全局键盘转发；手动开启“控制手机键盘”且canvas有焦点/owner有效才转发，输入框/聊天/IME/快捷键不转发，Escape先退出转发并释放已按键。modal才trap focus、初焦点放安全取消按钮、关闭回触发元素；inline确认不强行trap，aria-live提示并可快捷聚焦，永不自动批准。B按§5.4同字段核验/提交门控，不以DOM focus证明手机焦点。U1；键盘流扩展U2，M2b/M3/M4/M5。 | Playwright类浏览器测试Tab/ShiftTab/Escape/IME/失焦/重连；屏幕阅读器人工检查顺序/标签；fake字段换焦时无submit；全局无焦点键盘转发次数=0。 |
| **C06 任务恢复延迟**。A：及时显示“可看/待核对/可继续”，人等待时间单列；B：技术重连完成后新观察与授权满足才可继续。 | 浏览器轮询退避最高30秒、hidden暂停：[polling.rs:6](/Users/liuyang/phone-use/crates/ictl-web/src/polling.rs:6)、[polling.rs:60](/Users/liuyang/phone-use/crates/ictl-web/src/polling.rs:60)，网关目前断线关闭而非resume（§8.1）。现状无恢复SLA，未验证。 | 暖重连技术目标见§12.6：本地/直连≤3秒、经网关≤5秒p95；读取很慢/重启WDA不套暖目标。人工核对时间无上限、不计入SLA，界面100ms内显示NeedsHuman/NeedsReconciliation。core会新建session，不称自动恢复任务；O8须先对账再显式续跑。首次恢复尝试可见时立即发，不等30秒退避。M0/U1/M6a/O8。 | 网络故障恢复、后台→前台、WDA仍活/需重启两类，分解计时并报p95与成功率；fake检验并行关系、旧输入零重放；统计“技术就绪”和“用户批准后可继续”两个时钟。 |

### 12.4 软件架构与可靠性（8 项，交叉引用为主）

| 条目与 A/B 含义 | 现状与证据 | 设计要求／归属阶段 | 验收方式与指标 |
|---|---|---|---|
| **Q01 优雅降级**。A：视频→截图、旧帧标记；B：逐能力失效，不把AX坏扩大成所有能力坏。 | canvas on_end退截图：[screen.rs:83](/Users/liuyang/phone-use/crates/ictl-web/src/ui/screen.rs:83)，iOS prepare仍绑AX：[lib.rs:181](/Users/liuyang/phone-use/crates/ictl-ios/src/lib.rs:181)。 | 按§4/§6/V09；默认只使用已证明可用能力，未知输入不换后端重发；无额外可调安全例外。M3/M4、U1。 | 注入视频/AX/WDA分别失败，能力/视觉标签一致、仍可用路径通过；静默丢失能力和Unknown后重发次数=0。 |
| **Q02 渐进增强**。A：先截图/离散操作，再实时流/元素hover；B：支持度、可用性、语义和成本分别协商。 | 工具列表仍静态过滤：[mcp.rs:186](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp.rs:186)，Touch API只native支持：[wda/mod.rs:693](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/mod.rs:693)。 | §6/§12.5；默认能力Unknown，不让有canvas即有streaming_touch；先M1+U1，U2逐平台门控，TTL/范围沿§6。 | 缺字段/旧页面/运行期撤能力，UI禁用与backend拒绝一致；未验证平台不得展示“实时拖动已可用”。 |
| **Q03 本地优先**。A：人工画面和动作在本地USB闭环；B：同一core不依赖gateway。 | 本地live可直接取session：[client.rs:398](/Users/liuyang/phone-use/crates/ictl-web/src/client.rs:398)，人工command仍HTTP：[client.rs:392](/Users/liuyang/phone-use/crates/ictl-web/src/client.rs:392)。 | §3/§8.2/O6c；默认core local actor，A直达USB是可选O6c且必须M6a fence；离线人工不跳过owner检查。 | 断gateway但USB仍在线，O6c人工输入可工作、旧远程输入被挡；分开测local与gateway延迟，不虚称现状已直达。 |
| **Q04 离线优先**。A：可读非秘密历史/草稿与明确离线状态；B：保存检查点，绝不离线重放输入。 | 当前close销毁内存会话：[gateway.rs:429](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:429)，UI disconnect清attempt：[client.rs:960](/Users/liuyang/phone-use/crates/ictl-web/src/client.rs:960)。 | §9/C03–C06；默认核心安全关闭，L0恢复线索、O8恢复逻辑业务；不把离线队列改成自动动作缓存，固定不变量。 | 浏览器/网关离线重启，所有预排动作不重放；离线显示、恢复权限与存储档位一致。 |
| **Q05 幂等性**。A：重复按钮/网络重试复用同意图ID；B：operation与transport ID分离。 | /command已有去重：[gateway.rs:597](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:597)，MCP直接入队：[gateway.rs:679](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:679)。 | §9/I03；gesture root+有序sample sequence只执行一次，Up重复只能释放同contact；普通MCP新调用仍无业务去重，D档也不掩盖这一点。M1/M6a/U2、L0/O7。 | 重复Down/Move/Up、丢回包、重复click ID、fleet部分成功；可识别同key的原始执行次数=1，无法识别的MCP重试明确限制。 |
| **Q06 竞态条件**。A：同一设备只能一个有效owner/active pointer；B：fence校验与发送线性化，release先于新owner。 | control与takeover状态分散：[control.rs:9](/Users/liuyang/phone-use/crates/ictl-gateway/src/control.rs:9)、[mcp_activity.rs:54](/Users/liuyang/phone-use/crates/ictl-gateway/src/mcp_activity.rs:54)。 | §5.1/§8.2/I06；固定权限源与ContactGuard，不可由UI参数调松。M2–M6a、U1/U2。 | 屏障强制“撤权/Down回复丢失/新owner”交错，未清理前新Down=0；旧generation普通输入=0，cleanup资格只对旧contact有效。 |
| **Q07 最终一致性**。A：frame、卡片、任务按revision收敛；B：能力/观察完整快照对账，不把迟到消息覆盖新状态。 | fleet已按frameRevision更新：[fleet.rs:155](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:155)，健康持续发布：[session.rs:437](/Users/liuyang/phone-use/crates/ictl-web/src/ios/session.rs:437)。 | §6/§8/V09；同epoch只前进revision，断线先Stale；默认健康TTL10秒待M0验证。旧图可显示但不可授权。M1/M6a/U1/O8。 | 丢事件/乱序/漏一次轮询后取完整快照，1个成功刷新周期内展示最新revision，旧帧／旧健康回退次数=0。 |
| **Q08 有限状态机**。A：按下/发送中/未知/接管/恢复可见且无互相矛盾；B：状态转换显式、非法事件拒绝。 | 已有TaskPhase/StepState但Session仍混合bool/字符串：[tasks.rs:102](/Users/liuyang/phone-use/crates/ictl-gateway/src/tasks.rs:102)、[gateway.rs:162](/Users/liuyang/phone-use/crates/ictl-gateway/src/gateway.rs:162)。 | §8及§12.5；新增GesturePhase，不把34项合成巨大枚举；默认所有未列转换拒绝，活动contact上限1。核心只执行M6a控制/WDA，业务持久FSM仍可选。 | 状态表覆盖、随机事件序列与虚拟时钟；每条转移校验owner/epoch/contact不变量，非法转换无输入，UI状态与事实报告一致。 |

### 12.5 触摸流与取消收尾：跨 A/B 的执行契约

**选择**：U1先修现有离散交互和安全反馈；U2按能力把canvas升级为实时Down/Move/Up，首个平台为iOS native。U2不改变所有平台为“假实时”：不支持者保持抬手后整段手势并显示“离散模式”。既有本机viewer实时队列是可复用机制，不是浏览器Rust界面已拥有此保证的证据。

| 路线／能力 | 已核实事实 | 默认方案与未知项 |
|---|---|---|
| iOS native HID | ictl-ios touch每次一个报告，Down锁rotation、Up清除：[actions.rs:140](/Users/liuyang/phone-use/crates/ictl-ios/src/actions.rs:140)；HID touch记录contact：[hid.rs:258](/Users/liuyang/phone-use/crates/ictl-device/src/hid.rs:258)。 | 可作为streaming_touch首个平台，但须先通过I06；prepare只建会话，不能混成Down。保活默认100ms（50–150），依据现有HID长按和viewer路径，不能用保活掩盖来源已失活。 |
| iOS WDA | 当前touch_unsupported明确只接收整段手势：[wda/mod.rs:693](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/mod.rs:693)；client采用W3C actions：[actions.rs:15](/Users/liuyang/phone-use/crates/ictl-wda/src/client/actions.rs:15)。 | 默认离散模式。WebDriver规定[Release Actions](https://www.w3.org/TR/webdriver2/#release-actions)，但它也要等待action队列，**不能据规范推定WDA能即时中断已提交手势**；实际WDA版本的DELETE actions／结束session释放行为未验证，M0/M3真机验证后声明contact_release能力。未确认停止的原子手势先等执行器结束或ReleaseUnknown，不授权新owner。 |
| Android | 当前ADB只shell swipe/draganddrop：[executor.rs:739](/Users/liuyang/phone-use/crates/ictl-adb/src/executor.rs:739)，没有暴露实时contact流。外部[AOSP Android16 InputShellCommand](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android16-release/services/core/java/com/android/server/input/InputShellCommand.java)可核实motionevent DOWN/MOVE/UP/CANCEL，但每次发送重建时间戳。 | 命令存在≠跨shell过程保持downTime/低延迟可靠流；OEM、版本、fling和取消保障未验证。默认不逐move启动shell；U2优先评估已有scrcpy控制通道或持久注入器，验证身份／时间戳/取消后才启用，不能仅凭input help放行。 |
| HarmonyOS | 当前uitest只合成click/swipe/drag：[executor.rs:531](/Users/liuyang/phone-use/crates/ictl-hdc/src/executor.rs:531)。上游已合入[有限手势CLI](https://gitee.com/openharmony/testfwk_arkxtest/pulls/612)，包含fling类命令，不能证明分离down/move/up流。 | 保持离散模式；实时流/释放的SDK、版本与权限未验证，需可复现API和真机证据。不通过重复click或长按来模拟持续contact。显式fling也只在适配／测量后声明。 |

新增内核原语签名草案，不改现有MCP工具名：

```rust
struct GestureSample { gesture: GestureId, sequence: u64, at: MonotonicInstant,
                       phase: ContactPhase, point: DevicePoint }
enum GesturePhase { Idle, Pressed, Moving, LongPressed, Releasing, Released, ReleaseUnknown }
trait ContactBackend {
    fn contact<'a>(&'a mut self, sample: GestureSample, permit: InputPermit,
                   cx: &'a ExecutionContext) -> LocalFuture<'a, BackendResult<InputReceipt>>;
    fn release_contacts<'a>(&'a mut self, permit: CleanupPermit, budget: CleanupBudget)
        -> LocalFuture<'a, ReleaseReport>;
}
```

`ContactGuard`由设备actor拥有，从Down“可能写出”即登记，不能等收到成功才记录。它保存gesture、sequence、旧owner/epoch、最后已知点、按键/contact状态。实现不能仅靠Rust Drop里异步收尾；外层future结束／取消只发事件，由仍存活的actor执行并await release，再终结ExecutionReport。已有HidSession::Drop仅警告，close才尝试release（见I06），因此迁移必须显式接管资源所有权。

backend的普通abort包装（包括现有CancellableTransport）必须给经过CleanupPermit验证的释放操作单独入口，不再先用已cancel的InputContext拒绝该Up；绝不能通过重置共享abort、暂时放开全部POST或允许调用者传`ignore_cancel=true`实现。释放序列与原gesture/trace关联，只登记清理事实，不变成可被网络业务重试的另一次点击。

**CleanupPermit是普通取消规则的窄例外**：撤销普通InputPermit后仍可对本actor旧contact执行Up/Cancel、释放该手势按下的键或关闭其注入session。它不允许新坐标动作、Move、Down、输入文字、确认弹窗，也不允许旧epoch去抬新owner手指；绑定原设备实例与contact代次、一次性完成，重复请求只返回原清理事实。新owner只有在Released或经授权核对后才能获得Down资格。清理使用独立500ms预算，不受已cancel的cx或过期业务预算挡住；超时记录ReleaseUnknown，不把业务delivery改成NotSent，系统继续禁写并显示“需确认手指已释放”。

“优先”只越过未发送的普通job，不越过尚未静止的在途transport写入：actor进入Releasing后拒绝迟到Move/Down，等待当前写入可证明完成／中止，再在同一有序注入通道发release。不能让旧Move在Up之后到设备，无法证明顺序就ReleaseUnknown并禁写。Cleanup也不受UI的busy/disabled门挡住。平台有已验证的Cancel时优先它，否则Up可能让系统结束并识别此前的tap/long press；释放成功不等于业务被撤销，仍保留原delivery并要求观察，不补反向动作。

触发事件固定包含pointercancel、lostpointercapture、window blur、visibility hidden、pagehide、组件卸载、USB/WS关闭、owner/fence撤销、geometry改变、最后move来源超时。响应顺序是**停止普通入队→丢未发普通样本→优先release→确认静止/未知→结束overlay/交接**。网络故障时由连接USB的本地actor处理，不依赖已经断开的网关发送Up；host watchdog在源心跳失活500ms（250–1000）时触发同一流程，不能由持续本地keepalive无限延长。页面进程被系统杀死或USB物理断开时无法保证立即送达Up：必须明确ReleaseUnknown，重建注入会话并核对／释放所有旧contact后才允许新输入，真机验证断连清理行为；不得把未知伪报为成功。

AI复合手势同样由ContactGuard包住每次按下，取消只停止后续普通步骤，release不算“业务重放”。有安全释放能力的轨迹分段采样并可中止；原子OS手势已经下发的部分不能撤销，要等可验证完成或执行已验证的release机制。没有可验证取消收尾的长时流不开放；已支持的有限原子swipe可保留，但停止请求显示“停止后续，当前手势待结束”，静止前不交权。

**缓冲与ID**：gesture root是一个逻辑operation；样本sequence严格单调且有小型收据缓存，重复样本不重新注入、乱序普通样本拒绝，Up可以幂等收尾但不能跨contact代次。一个in-flight+一个latest Move；为速度估计另存50ms/最多8样本的环形历史，不是等待回放队列。新鲜度默认100ms（50–200）之后不赶工重播旧move，直接release并提示流降级；ACK串行不足维持目标速率就降低声明能力。Down/Up与cleanup在有界优先通道，离散tap队列上限见I03，不能让move占普通256项job队列。L0仅在gesture root派发／未知时记摘要，不每50Hz落盘；MCP新调用仍遵守§9.1的现实幂等限制。

### 12.6 延迟、帧率、恢复的测量口径

时间分三类：`T_feedback=DOM事件→本地overlay首绘`；`T_device=开始注入Down/离散手势派发→目标手机出现可见效果`；`T_glass=派发→含该效果的新帧在控制台呈现`。离散模式另报`T_user_wait=pointerdown→pointerup`，长按意图等待和模型思考不能混入网络延迟；“已排队”不等于“已发出”。无法可靠对齐不同机器时钟时使用同机持续时间/往返及高速摄像，不能拿gateway和浏览器墙钟相减。所有路线目标均未验证，M0采基线，各平台切换和U阶段记录完整样本。

| 路线／前提 | T_glass 拟定p95目标与可调预算 | 帧间隔／方式 | 测量与降级规则 |
|---|---|---|---|
| 本机daemon/viewer native HID+设备视频，健康热连接 | 250ms，产品预算可选150–500ms；输入/USB80+设备反应70+采集/显示100是初始分配，不是测量 | 目标30fps，可协商15–60；活动画面p95间隔≤2/f秒 | 同机trace+手机与电脑同镜头录像；WDA转码不套native250ms目标；超标显示受限模式，不改变输入事实。 |
| 浏览器直连本地USB+native视频／Android已验证实时控制，O6c/U2启用 | 300ms，可选200–600ms；注入100+设备70+采集/显示130 | 同上；HDC仅截图时不宣称该档 | 当前BrowserClient人工仍绕网关，所以这是目标路径而非现状；DOM→USB与decode/draw分别打点，移动Safari/Chrome是否提供所需USB/视频能力逐机验证，不凭外壳可打开就宣布支持。 |
| 经gateway/relay，往返RTT≤100ms的健康热连接视频路径 | 500ms，可选300–1000ms；相应本地基线+实际RTT/排队，必须报告RTT | 视频仍按协商帧率，排队深度不因网络慢而增长 | 弱网RTT>100ms单独分桶，不能以丢帧隐藏高frame age；超过500ms持续2秒（1–5秒）提示链路慢并禁用精确实时拖动，仍可离散操作。 |
| 任何WDA坐标actions路线 | 独立目标1500ms，可选1000–3000ms；操作本身的idle/cooldown/截图成本单列 | 优先MJPEG，源声明上限不是实际FPS；30fps目标同样需实测，不能提高编码fps伪造新帧 | 当前WDA actions注释有0.4–0.9秒等历史实测：[actions.rs:6](/Users/liuyang/phone-use/crates/ictl-wda/src/client/actions.rs:6)，不是本机/HID250ms预算。复杂App与source昂贵场景另报Unverified，不强发两树。 |
| 无视频：截图轮询／fleet缩略图 | 不承诺连续操控延迟；目标新预览age≤max(2×轮询间隔,单次截图p95+间隔)，默认截图1.8秒、fleet2秒 | 当前周期依据[polling.rs:7](/Users/liuyang/phone-use/crates/ictl-web/src/polling.rs:7)、[fleet.rs:14](/Users/liuyang/phone-use/crates/ictl-web/src/ui/fleet.rs:14)；可调1–5秒，仅在成本可承受时缩短 | 单in-flight、返回后再排下一次；显示采集时间和“截图模式”，无新帧即Stale。fleet没有拍新图的职责，若手机无新观察可永久旧图，必须标旧而非承诺固定刷新SLA。 |

首屏壳／卡片可以与鉴权并行准备，但设备信息不得在未授权前恢复。旧帧默认同设备内存保留5秒（0–30），超过或失联立刻标Stale；**任何缓存帧一开始就带“旧画面”标记**，5秒不是允许旧图假装实时的宽限。视频frame age默认>500ms（250–1000）标延迟，>2秒（1–5）禁用精确输入；截图模式是否可操作按新观察stamp、手动刷新和lease判断，不沿用视频age阈值一刀切。

**暖恢复目标**：从用户网络恢复可用／标签可见开始，技术可继续状态p95本地/直连≤3秒、网关≤5秒（可调2–10）。预算分解：连接/重新鉴权0.5/1秒、hello+能力0.5/1秒、新观察1/2秒、系统核对/发lease1/1秒；人批准时间与WDA重新签名/启动、USB重新信任单独展示、不计入暖预算。可并行准备UI、建立视频与无输入能力探测；hello身份通过前不得把结果交为新设备观察，清理旧contact、generation核验与人工批准不可并行越过。若AX/source超过新观察预算，可先进入“截图可看/元素未就绪”，按能力只解锁有证据的操作，不能为达到5秒指标跳过NeedsReconciliation。O8恢复原任务时同样先核对再重新规划。

### 12.7 元素身份与验收归档规则

保留`NodeKey`只在一份Snapshot内有效，新增内部`TrackId`表示跨相邻快照的**候选关联**，绝不直接作为授权或永久设备对象ID。匹配优先级为同backend session的有效原生引用→同app/window/父结构下的唯一identifier→同role/原始类型、文本来源、祖先/邻居结构及共同滚动位移的一对一关联。只凭label、屏幕绝对坐标或“第N个”不得判同一元素；列表复用同ID、重复文本、前台／几何改变均降低置信度并可能产生新TrackId。

默认最多跨3份快照且5秒（2–5份、1–10秒）追踪；device epoch／WDA session更换清空；control generation改变可留历史用于展示但必须新观察重绑定，不能持旧TrackId点击。关联置信度默认≥0.9（0.85–0.98）且唯一才用于位移估计，置信度是算法输出而非真实正确率，M0数据集校准；不满足时返回Ambiguous，停止自动点击。scroll_collect用行身份+邻接关系/重叠窗口保留同名不同记录，无法区分时显式标重复歧义，宁可少合并，不凭text全局去重。

34项验收统一记录`条目ID、A/B、平台/路线、构建与几何、自动/真机、样本量、p50/p95/计数、阈值配置、Pass/Fail/未验证/有理由不适用`。未验证不是Pass；不适用只限明确无对应面的能力，例如B主动触觉、B控制台装饰弹簧，相关观察要求仍必须测。核心实现阶段完成其B面及U1基本安全要求；可选U2/U3/O6c未启用可以保留“未实施”，UI不得广告该能力已具备。每次发布列出已启用能力的条目矩阵，安全项I05/I06/Q05/Q06/Q08为一票否决，性能不足优先关能力／标降级，不降低fence或补发未知输入。

## 13. 迁移计划与验证

M2a 实现记录（2026-12-09）：已接入默认关闭的 Android selector/wait 切片，采用本设计允许的独立 `ictl-execution-core`；本机环境变量与浏览器 localStorage 开关均为 `PHONE_USE_ANDROID_EXECUTION_CORE=1`。§13.2 真机基线仍未验证，阻塞默认切换。边界、契约测试和未验证项见 [M2a 验收记录](m2a-validation.md)，不代表整个草案或 v2 已实施。

X1 增量实现记录（2026-12-09）：已完成逐路线覆盖审计，并补触点清理身份、释放未知的 fence、短期候选身份/歧义去重及同源取消/生命周期测试；默认开关不变。软件证据、先失败后修复、真实浏览器/设备未验证边界见 [X1 验收记录](x1-validation.md)。不代表 U2 实时流或物理释放验收通过。

### 13.1 跨平台契约套件（逐阶段补齐）

这是最终测试目录，**不是 M0 的一次性前置工作**。M0 只固定两批 P0 已修复的不变量并采性能基线；selector/wait 的新增语义在 M2a、输入与 settle 在对应平台阶段、持久化在可选档各自先补测试。真实队列 trace 属于 M1，不塞入 M0。

新增测试支持模块 `ictl-execution-core::test_support`（仅 test feature），以 `FakeBackend + FakeClock + FenceHandle + FaultScript` 驱动**同一份场景与期望**。FakeBackend 返回脚本快照、焦点、前台和能力，记录每个 raw input 的序号／参数／实际发送时间，并可在“已准备、写入前、已写未回、回读前”暂停注入事件；期望同时检查响应事实与原始输入序列，不能只断言一段成功文案。

| 场景组 | 共同期望 |
|---|---|
| 选择器 | 精确在后仍优先；精确组 index 越界不落入包含组；kind/id 联合过滤；无标签 structure-only；raw type／ID alias 映射；禁用、遮挡、漂移 |
| wait | appeared/disappeared；输入值不命中；结构等待输入框；空树／Partial／覆盖不证明消失；完整非空无匹配才消失；每次 read 受剩余预算限制 |
| settle | 相同旧帧不算新样本；位置抖动、loading、空树、不可读、稳定两次；预算到期返回 TimedOut/Unverified |
| 滚动 | 后屏精确胜过前屏包含；显式 contains 立即停；无精确再回滚重找；index、重复 viewport、终点、虚拟列表替换；取消后不回滚、不点击 |
| 输入 | replace 已等于目标时零输入；清空失败不插入；错字段、失焦、密码、格式化、append 歧义；Verified 才 submit；无核验时提交被挡 |
| 手势与上下文 | seconds/hold 的单位和范围一致；不能精确实现则明确拒绝；转屏后连续两次旧操作都拒绝；旧 device/control 代次永不输入 |
| 取消与投递 | 派发前取消零输入；已写丢回复 Unknown；确认后取消保留 Sent；多步中途取消无下一输入；Unknown 不被后续成功覆盖 |
| 能力与错误 | Unsupported/Unavailable/Stale 分别验证；能力更新撤销排队动作；不同语言完全相同 code/recovery/delivery；安全字段可见、秘密不入日志 |

一份场景运行四类 backend profile（iOS native、iOS WDA、Android、HarmonyOS）；能力缺失时有明确 Unsupported/Unavailable 期望，不能简单 skip。通用算法本身只测一次；平台适配另用真实格式的 AX/WDA JSON、uiautomator XML、dumpLayout JSON 验证映射，再接同一场景断言。fake 无法证明系统输入实际行为，因此每个平台迁移还需少量真机回归：截图坐标、Unicode、焦点、旋转、WDA 退出／USB 断开、提交门控。

native 测试使用 current_thread/LocalSet，WASM 浏览器测试通过实际 wasm 导出执行同一序列，比较去除时间戳后的事实 JSON 和 raw input 顺序。CI 分别检查 native 与 wasm32-unknown-unknown，无 native feature 泄入 WASM。不以两个分别编写的“平台预期”代替共享契约。

### 13.2 M0 性能基线：测什么、怎样阻止回退

M0 只做 P0 契约固定与基准测量，不建设全量 fake 生态／状态机矩阵。已有接管凭据隔离、旧观察不能清屏障、取消后无新输入、MCP 结果字段、旋转拒绝、滚动精确优先、健康降级和签名清理回归，优先复用已有 fixture，缺的端到端断言才补。完整套件随迁移增长。

四类 profile 均登记：Android（本机 ADB 与 WebUSB/scrcpy）、iOS native（daemon/浏览器）、iOS WDA（daemon/浏览器）、HarmonyOS（native/浏览器）。测量前记录机型/OS、构建、传输、树大小、普通与复杂页面、前后台、视频开启／关闭、冷启动／热连接；每场景至少 5 次冷启动、30 次热样本，保存 p50/p95、超时率和 I/O 次数，不只报均值。硬件缺失的格子保留“未验证”，明确阻塞对应平台切换；不能拿 fake 时钟或 timeout 常量当实测。

| 每平台必测项 | 方法与输出 |
|---|---|
| 单次截图 | 分视频／MJPEG、PNG、screencap、HDC snapshot；拆采集、传输、解码、缩放与指纹耗时，计字节量和帧新鲜度。 |
| 单次读树／焦点读取 | AX walk、WDA source、uiautomator windows/plain fallback、HDC dump；记录重连／重读次数、截断和完整性。Android 同时记录 focused/password/text 完整性覆盖率，核实 §5.4 的可读字段假设。 |
| settle | 单测已有实现，以及可验证的“新帧/指纹→树”候选策略；记录增量耗时、Stable/Unverified 比例、探测次数，静止／动画页面／无廉价源分别测。dumpsys 前台只测 cost，不作为画面稳定真值；accessibility 事件未接入则明确未验证。 |
| wait_for | appeared/disappeared 命中延迟、5 秒默认预算的真实到期／取消静止延迟、单次在途读树次数；空树不误报消失，慢 source 不越界占用下一动作。 |
| tap_element 端到端 | 同一测试界面，从调用到完整返回；分别 no-then、then=screenshot、then=elements、任务下一观察，记录定位、输入、settle、回读、队列和网关往返。WDA 有可用适配时对照元素 click 与现有坐标 actions，不能先假定原生句柄更可靠。 |
| 提交核验与中止 | Android 普通／密码／WebView 字段，before/after 两树与 replace 三树的成本；取消到读取静止、budget 到期后是否仍占设备。未接入回读时先测原始 read 成本，不在 M0 实现完整输入功能。 |

本轮M0还需按§12矩阵登记Dpt/density映射、事件到overlay、按路线T_glass、活动帧间隔/age、capture丢失到release、暖重连阶段耗时、吸附/回弹及重复行身份样本。先增加测量/复用现有录制，不在M0实施U1/U2全部交互；无硬件或无原始流时间戳的格子保留未验证，阻塞相应能力宣称。滚动稳定性至少录制“短暂停顿后吸附”“回弹后回原”“回弹后加载新行”，作为X1跨平台fake脚本的来源。

当前所有机型的 p50/p95 都是**未验证**；WDA 历史 0.2–2 秒、Android review 的 1–3 秒仅作为待检验假设。M0 基线表必须逐项填入样本或缺失原因，不能复制注释补数。若无真实设备，M0 的文档／P0 测试可先合并，但对应性能验收保持未通过。

**M2a/M2b 的硬门槛**：Android 原路径与新路径在同机同场景测量齐全；M2a selector/wait 不新增双树 settle，等待截止时间包含一次读树与取消收尾；M2b 自动 settle 额外预算≤400ms，没有廉价证据立即 Unverified，不允许慢 dump 侵占下一动作。有效 source 需测得单次 p95≤200ms 才成为默认廉价主动探测候选；否则只能用已到达的事件／帧或跳过。该 200/400ms 是拟定产品上限，达不到就禁用该证据源，不修改测量结果。

取消原“所有健康链路 p95 增长≤10%”的统一承诺。对**语义与 I/O 次数相同**的 no-then/截图/定位路径，暂以 p95 增量≤max(100ms, 基线 p95×10%) 作为纯重构门槛；自动 settle 按独立 400ms 预算验收，完整端到端 p95 也必须报告，不能借拆指标掩盖回退。新增核验的 submit 路径单列 2R/3R 与可读性成功率，先由维护者接受实际成本再开放该能力；不与旧无核验提交宣称同一性能 SLA。M3/M4/M5 对各自平台应用相同门槛，M1 后可按实测调整阈值并记理由，不能无测量切换。

### 13.3 迁移顺序评估：缩短 iPhone 受益路径

以本次 review 提供的“线上主力为 iPhone、单维护者+AI 编码”为规划输入；生产流量比例未由仓库验证。旧审查约 400 行重复为历史统计，当前未重新计数；当前 daemon/browser 同时拥有 tap/text 策略的证据见 §2，足以支持优先去重，不能把旧行数当工期依据。

| 方案 | 收益 | 风险与判断 |
|---|---|---|
| A：先完整 Android，再 HDC，再 iOS（原方案） | 现有 Shell/Images 与 fake shell 适合验证通用抽象，见 [lib.rs:35](/Users/liuyang/phone-use/crates/ictl-adb/src/lib.rs:35)、[tests.rs:577](/Users/liuyang/phone-use/crates/ictl-adb/src/tests.rs:577) | iOS 收益被 Android 输入／HDC 细节推迟；不推荐原顺序。 |
| B：daemon 先整体改用 ictl-ios，暂不引入通用 trait | 可较早减少 iOS 双实现，不等跨平台抽象 | 不是简单换 dispatcher：浏览器 WDA 只人工解锁（[wda/screen.rs:104](/Users/liuyang/phone-use/crates/ictl-ios/src/wda/screen.rs:104)），daemon 动作会 ensure_unlocked（[text.rs:6](/Users/liuyang/phone-use/crates/ictl-daemon/src/tools/input/text.rs:6)）；daemon 有 scope 重校验（[dispatch.rs:576](/Users/liuyang/phone-use/crates/ictl-daemon/src/core/dispatch.rs:576)），ictl-ios 明确不处理宿主／任务请求（[check.rs:50](/Users/liuyang/phone-use/crates/ictl-ios/src/check.rs:50)）。先整体替换仍要做宿主接缝，随后引入 trait 又做一次；不推荐独立完整过渡层。可在 iOS 迁移中直接抽出已有纯算法。 |
| C：M2a 仅 Android selector+wait，马上进入 iOS，Android 其余稍后补 | 用 2–3 人日最小切片检验模型／!Send 边界；把核心工作尽早转向主力 iPhone；避免 B 的整体宿主替换 | 早期暂有新旧策略并存，必须按能力版本标识，M2a 不宣称完整 v2；推荐。 |

**推荐顺序：M0 → M1 → M2a（最小 Android）→ M3（浏览器 iOS）→ M4（daemon iOS）→ M2b（Android 完整）→ M5（HDC）**。M6a fence 的最小接缝随 M2a/M3 接入，WDA supervisor 可在 M3 后单独合并；不让 M6a 变成 iOS 去重的前置巨型项目。预计 M0+M1+M2a 后约 7–11 人日开始 iOS，浏览器 iOS 首批共享策略约在累计 13–20 人日完成；是范围估算，非生产交付承诺。M3 先迁 wait/settle/search，text 分小 PR 接入，daemon 在 M4 使用同一 backend/策略，保留本机解锁、租约与 scope。

### 13.4 核心档：必须做，含本轮新增验收共39–60人日

核心交付共享内核、单解析器、逐能力语义、控制权 fence、WDA supervisor，以及本轮U1界面基本安全/连续性和X1跨平台交互不变量；不等待完整Session/Apple/fleet状态存储，也不强制启用实时拖动／装饰动效。每阶段可独立合并、发布和切换；每个阶段按 1–3 人日 PR 拆分，相关测试先于运行路径切换，不双执行真实动作。新策略优先复用已有代码，不重做已有图像算法／协议栈。

| 阶段 | 改动范围／先补测试 | 验收标准 | 风险与回滚 | 规模 |
|---|---|---|---|---|
| M0：P0 契约+性能基线 | 仅两批 P0 端到端缺口与 §13.2 的四平台测量计划／可用硬件样本 | 不扩展成全套新语义测试；Android 与主力 iOS 的切换需对应真实基线，缺失格未验证且阻塞对应切换；本轮条目验收：§12全部34项建立A/B测量/适用性登记，重点I06、V01/V02、C06真机基线；不在M0实现全套新功能 | 无运行行为变化，可撤测量接缝；不为赶阶段填假数据 | 2–3 人日 |
| M1：单解析器+最小事实 | ictl-mcp::contract，入口切换、能力/错误 DTO、显式 trace 入 Job；先 schema/Strict/Compatible、旧 payload、队列归属与秘密串测试 | 目录／解析对账，trust 不扩大；operation ID 只相关，MCP 不声称幂等；保留既有结果字段；本轮条目验收：§12 V08、Q02/Q05/Q07/Q08及trace关联 | 旧解析路径短期可开关，protocol 不反向依赖 MCP；日志脱敏／P0 保护不回退 | 3–5 人日 |
| M2a：通用内核最小 Android | core 模型、cx/permit/trace 边界，仅迁 selector+wait；先精确/index/structure-only、空树消失与预算取消测试 | native/WASM 同期望；§13.2 Android 基线通过；不新增两树 settle，不改变 text 默认机制，不宣布完整 v2；本轮条目验收：§12 I01/I02(B)、V06/V07(B)、Q05/Q06/Q08；尚未迁手势不宣称I06全部平台已通过 | 抽象不够时用实际 iOS 需求调整；静止队列后可切回旧 selector/wait，保留 P0 下限 | 2–3 人日 |
| M3：浏览器 iOS 优先 | native/WDA 分小 PR 迁 wait/settle/search，再 text；保留现有命中保护和元素引用接缝；先 scripted WDA/AX、取消／粘贴、readiness 分离与证据预算测试 | iOS 率先使用 core，cheap evidence/Unverified 端到端测量通过；AX 坏不绑死独立健康截图/HID；不因 Unknown fallback 重发；本轮条目验收：§12 I01–I06(B)、I08–I10(B)、V01/V02/V04–V09(B)、C01/C02/C05/C06(B) | 元素／粘贴风险高，按能力切换；保留旧路径一版，切换前静止并重新观察，不删除保护 | 6–9 人日 |
| M4：daemon iOS 去重 | 注入解锁／scope／发现／缓存宿主服务，复用 M3 backend/策略；先本机租约、隐式解锁、scope、fallback 与 MCP 结果契约 | 相同 native/WDA 场景事实一致；保留本机功能，删除迁移完的重复策略；达到相同语义路径性能门槛；本轮条目验收：§12 I01–I06(B)、I08–I10(B)、V01/V02/V04–V09(B)、C01/C02/C05/C06(B)，复用同一期望 | 不能整体套浏览器 Plan；分机制路由回滚，不降低 scope/fence/delivery | 6–9 人日 |
| M2b：Android 完成 | 先扩展 focused/password/text 完整性解析与字段回读，再迁 text/gesture/scroll/settle；先 §5.4 普通／密码／失焦／截断和成本测试 | 可读字段验证后提交；未知／密码默认不提交；submit 的 2R/3R 实测成本获接受；自动 settle≤400ms／无慢双 dump；只在契约通过后声明 v2；本轮条目验收：§12 I03–I06/I08–I10(B)、V05–V07(B)、C01/C02/C05(B)；取消后必须释放而非只停止等待 | 回读覆盖不足时关闭 submit_verified；回滚不得恢复已协商的无保护提交，必要时禁用该能力 | 4–6 人日 |
| M5：HarmonyOS | 映射布局、Abort/Host 与同一策略，先转屏两次拒绝、时长限制、焦点／覆盖／回读 None 测试 | 同能力共享同一期望，缺失能力明确拒绝；HDC 原生元素 API 未验证前不宣布支持；实测基线通过；本轮条目验收：§12 I03–I06/I08–I10(B)、V05–V07(B)、C01/C02/C05(B)，未支持实时流明确不适用但原子手势清理仍需验证 | 按设备切回旧适配，保持 P0 fence 和参数拒绝；原生 API 试验不阻塞核心 | 4–6 人日 |
| M6a：控制 fence+WDA supervisor | 只收拢控制机与 WDA 生命周期，保留 session 断线关闭、现有 TaskPhase；先迟到代次、接管静止确认、WDA 退出／重启不重放测试 | 全入口原始输入前同一权限源；未知在途保持禁写；WDA 有宿主负责有限退避重启，资源清理仍归 worker；本轮条目验收：§12 I05/I06、C04/C06、Q03–Q08，ContactReleased是交权前置条件 | 不搞全 Session/Apple 状态重写；旧字段改投影，可回展示层，控制权不能双权威；不确定则封写核对 | 4–6 人日 |
| U1：A面基本交互与连续性（核心） | interaction模块修Dpt/滞回、capture生命周期、bounded buffer、overlay状态、旧帧标签、稳定key、列表锚定/恢复、焦点与恢复提示；先浏览器虚拟时钟/键盘/缩放/断网测试 | §12 I01–I06(A)、I11坐标、V01/V02/V04/V06–V09(A)、C01–C06(A)、Q01–Q08(A)；不启用未经验证的实时流；无focus抢夺/伪成功/旧图授权 | 细分1–2日PR；可回离散操作但capture取消、旧帧标记和fence保护不回退；隐私存储默认不扩展 | 5–8人日 |
| X1：跨A/B交互安全增量（核心、分摊各平台） | ContactGuard/CleanupPermit、释放优先级/超时未知、吸附/回弹序列、TrackId歧义/去重；先fake原语取消与乱序、跨快照身份、浏览器生命周期矩阵 | §12 I05/I06/I09/I10、V06/V07、C01/C02、Q05/Q06/Q08；每个迁移后端必须通过对应B面，真机release未验证者关闭实时/长时流 | 不重写协议栈；rollback可禁用流，不得取消release要求；不得以Drop保证异步收尾 | 3–5人日 |

软件架构核心原估算31–47人日保持为基数；本轮新增U1 5–8人日、X1 3–5人日，扩展后的核心合计 **39–60人日**。X1分摊到M3/M4/M2b/M5/M6a的清理、吸附/回弹与身份验收小PR，不是等所有迁移后才补安全的尾阶段；其增量单列，避免偷偷塞进旧估算。U1可随M1先合并展示/离散交互，触及执行fence时依赖M6a对应接缝。估算含相关测试与集成、不含等待硬件；AI编码不能省行为验证。完整durable/会话恢复仍可选，U2/U3另计；每个已验收能力即可灰度发布。

M6a 分步实现记录（2026-12-09）：范围 1 控制 fence 已合入；范围 2 宿主 WDA supervisor 在 `feat/m6a-wda-supervisor` 实现，保留 Session 断线关闭与现有 TaskPhase。自动契约覆盖有限恢复、Unknown 禁写/不重放、健康 revision 和人工 Retry；真机释放、跨宿主互斥和冷恢复性能仍待测，不据自动测试宣布 §12 全部完成。自动化、环境阻塞与真机边界见 [M6a 验收记录](m6a-validation.md)。

### 13.5 可选档：按需求触发，不阻塞核心

| 阶段／触发需求 | 范围与先补测试 | 验收、风险与回滚 | 额外规模 |
|---|---|---|---|
| L0：需要重启线索，优先推荐 | 内存统一 admit + Dispatching/SentUnknown/任务摘要 JSONL；先重复键、落盘失败、进程重启、半行／坏行和“已完成却被保守列未知”测试 | 重启 Interrupted/NeedsReconciliation，不冒充 durable 去重；可关闭摘要功能但未决屏障须显式核对，不能直接删日志继续写；本轮条目验收：§12 C03/C04/C06、Q04/Q05/Q08，不恢复contact或待发输入 | 3–5 人日 |
| O6b：需要 Apple/fleet 可查询 job | 逐步落实 §8.4–8.6 的业务实体，复用已有 generation；先部分成功、重复开始／验证码、HTTP 超时与 worker 收尾 | ID 稳定、旧 generation 不提交；是否 durable 明确分档。可回旧 API 但未决 job 保留查询／拒绝重复；持久化细节另接 O7；本轮条目验收：§12 V08、C03–C06、Q05/Q06/Q08 | 4–7 人日 |
| O6c：本地人工操作直达 USB | 依赖 M6a 本地 DeviceActor fence；USB runtime 生命周期与 relay 分开，页面手工截图／点击／输入直接到同一 actor；先离线人控、远程已排队动作撤权、交还重观察测试 | 断网仅允许明确 HumanOwned 的本地人工操作，远程 AI 禁写；无 O8 时新建网关 session 并重新观察后才交还。关开关可回网关路径，旧 lease 全失效。不包含离线自动动作重放；本轮条目验收：§12 I03/I05/I06、V01/V02/V05、C05/C06、Q03/Q04；U2实时模式优先依赖此路径 | 2–4 人日 |
| O7：确需跨重启去重／结果查询／完整审计 | §9.4 D 档，先评测 SQLite WAL vs 完整 JSONL；先所有提交点 crash、磁盘满、结果淘汰、tombstone／旧 key、fleet 子映射测试 | 稳定 key 重试只查询原工作；MCP 另一次无 key 调用仍无保证；durable 启用后只回兼容存储版本，不能删库降级；本轮条目验收：§12 C03/C04、Q05/Q07/Q08，MCP现实限制仍不变 | 8–12 人日，替代或升级 L0，不能机械相加 |
| O8：确需短时断线续接业务 | 依赖 M6a、O7 与对应任务检查点；Session Suspend/Resume、epoch 对账；先并发重连／旧回复／页面丢 receipt／到期测试 | 新观察与显式续跑才恢复任务，不重放未知动作；可关 resume 回断线关闭，持久历史／未知记录保留；本轮条目验收：§12 V09、C02–C06、Q04/Q07/Q08，按暖恢复预算测量、不省人工核对 | 6–10 人日 |
| U2：实时触摸与速度保持（可选，首iOS native） | 依赖M3/M6a/X1，优先配O6c；Down/Move/Up专用有界通道、同gesture序号、末速采样与keepalive；逐平台能力门控，先1000Hz输入/50Hz输出、断网释放、真机fling测试 | §12 I01–I06/I08、V01/V02/V05/V07、C05/C06、Q03/Q05/Q06；无capability则显式离散模式，不能把shell循环当实时流；帧age/输入延迟通过路线预算；风险/回滚：每平台开关，可安全降回离散；关流前先release，投递未知不合成一条补偿swipe | 4–7人日，Android/HDC专有注入器若需新协议另估 |
| U3：可选动效/hover/haptics | 缓存元素hover、可中断spring、端点触觉；先reduced-motion/无VibrationAPI/hover无设备I/O测试 | §12 I07/I11、V03/V04(A)，B的不适用理由保留；无权限/硬件/支持就退视觉与可访问文本；风险/回滚：不影响操作结果；可整项关掉，禁动画时不关闭状态反馈 | 2–4人日 |

默认选择核心档；有 NAS 重启排障需求先选 L0，不先买入 O7/O8。多用户工作量单独见 §11，仅在产品方向明确后重估，不并入核心排期。O6c 的本地优先不依赖完整 durable 账本／可恢复网关会话，但**必须**依赖控制 fence，不能简单让页面绕过网关直接发 USB。

共同合并门槛：变更相关 native/WASM 契约与 P0 回归通过；对应平台实际性能样本通过 §13.2。影子模式只比较纯解析／既有快照，不双执行输入。切换在队列静止、无未决输入时停止旧 runtime、递增 epoch、重新观察。approvalToken、取消、delivery、接管屏障与 v2 已启用的输入保证是回滚下限，旧路径达不到就关闭相应能力。

## 14. 对外兼容与升级

| 边界 | 策略 |
|---|---|
| MCP 工具名与参数 | 保留 iphone_* 和 phone_request_human_takeover 名称、现有参数、selector/wait 默认值，将 REST 缺失参数补齐。Strict/Compatible 类型策略保留，trust 显式拆开。不依赖客户端 `_meta.operationId`；服务端生成关联 ID，普通 MCP 新调用无跨调用幂等保证。语义要求由宿主／relay 能力及工具说明表达，不假设主流客户端支持自定义协商。 |
| MCP 返回 | 保留 content、structuredContent 中既有 delivery/readback/stage/elements/screenshot/ScrollCollection 字段及含义；新增 operationId、error.code/recovery、capabilityRevision、execution 副作用事实均为可选。默认 message 文案可改，不能继续被内部恢复逻辑解析。单动作继续使用共享 finish_response，batch 增逐步事实同时保留旧文本摘要。 |
| 执行语义变化 | v2 影响见下表，按能力迁移；M2a 不宣布完整 v2。安全门槛不能因旧客户端缺协商放宽；无法满足的旧调用明确 NotSent/Unsupported，不暗中换 legacy 机制。 |
| 旧浏览器 → 新网关 | 无新 hello 字段视为 legacy/v1，使用保守能力映射；现有健康事件继续读取。可只开放无需新保证的读取／诊断；依赖新取消、fence、提交门控的自动动作拒绝并提示刷新。保留一版 legacy wire payload，不宣称旧页面有新安全保证。 |
| 新浏览器 → 旧网关 | 识别旧 hello ack，无协商不能启用 resume/durable 幂等等特性；使用旧信封时保留本地取消／输入保护。产品需要强保证的任务显式要求升级，不猜测新字段会被旧服务端处理。 |
| relay 线格式 | 首期保持现有 v1 frame header，payload 加可选字段／能力事件；未知事件兼容性要用旧页面 fixture 验证。必须不兼容的 header 变更才增加 wire version；语义版本与 build hash 独立。 |
| 本机 daemon 用户 | CLI/MCP、socket 路径和旧 Request/Response 保持兼容；缺新字段按 legacy 处理。升级前静止队列、核对在途，已有任务 JSONL 按 Interrupted 读取；核心档不要求先引入新检查点／durable 库，L0/D 的独立目录与 schema 按需启用。 |
| 回滚与数据 | 核心回滚遵守 P0／已声明 v2 下限；L0 回滚必须保留未知摘要并核对；D 启用后只回可识别其 ID／未决记录的版本，不能删状态重试。账号 token-hash 目录迁移映射独立保留，不以重新登录掩盖材料丢失。 |

v2 对外影响清单（均需升级说明／契约测试）：

| 调用／字段 | 变化与用户可见结果 |
|---|---|
| `tap_element` kind-only、auto/index | kind-only 补齐；index 在精确组中越界时不退包含组；普通合法匹配参数不变。 |
| `wait_for(disappeared)` | 空树／部分树不再立刻成功；可能等到 timeout，错误给出证据不足。 |
| then／settle | 缺省自动 settle 额外预算 400ms，无廉价源立即 Unverified；显式 then_settle 数值仍为最大等待，0 关闭探测。新增 evidence/status 表达 Stable/Unverified/TimedOut；`readback.settle=ok` 如为兼容保留，只表示请求完成，不能再被消费者当作稳定证明。 |
| Android `type_text(submit=true)` | 按 §5.4 普通可读字段先补前后回读，验证后 Enter，增加 2R（replace 约3R）成本；密码／不可读字段 preflight 拒绝自动提交；输入后回读失败时文本可能已发送，但 Enter 不发。 |
| `type_text(submit=false)` | 不为满足核验默认多做双 dump；可返回字段 Unverified，换行不能借 Enter 暗中提交。 |
| seconds／hold | 不再静默截断／降布尔；超后端精度或范围明确 UNSUPPORTED_PARAMETER，系统默认长按仍按能力声明。 |
| delivery／错误 | 名称与已有事实含义保留；增加稳定 code/recovery、证据状态与副作用事实，未知投递仍不得重放。 |

兼容矩阵测试至少覆盖旧页面/新网关、新页面/旧网关、新旧 daemon/MCP、缺失字段／未知可选字段、v1/v2 语义无交集和能力运行期撤销。旧页面 fixture 固定实际发布产物的 payload，而不是只用新实现伪造一个旧 build 字符串。

## 15. 备选方案与取舍

| 方案 | 优点 | 代价／不足 | 决策 |
|---|---|---|---|
| **共享执行 crate + DeviceBackend trait** | 同一策略、同一期望在 native/WASM 执行；逐平台迁移；平台限制可保留 | 必须做好 !Send、模型质量和宿主服务边界；初期有适配成本 | 选择。共享行为比共享 DTO 更能消除本次重复，同时保留设备协议资产。 |
| 在 ictl-protocol 描述完整计划，各后端自行解释 | 协议集中、后端可独立发布，改动较局部 | 四个解释器仍实现 wait/settle/输入与取消，语义漂移继续；protocol 承担过多执行细节 | 仅用 protocol 承载计划 DTO 和版本，不把解释策略继续分散。 |
| **同一内核在 WASM 与 daemon 本地执行** | 靠近 USB，减少每次观察／输入往返；断网时本地仍能停止输入；能本机测试 | WASM 不能假设线程和 Send，需要本地 actor；页面丢失导致 receipt 不完整 | 选择；核心靠 epoch/fence 禁止旧输入，L0/D 按需求增强记录，不依赖 durable 才能共享策略。 |
| 将所有策略放到 gateway，浏览器只做原语 RPC | 集中更新策略，浏览器更薄 | 每轮等待／滚动增加网络往返，失联取消难闭环；daemon 要依赖远程策略或保留另一内核 | 不选为主执行位置；gateway 保留任务级规划与授权，不处理设备级组合策略。 |
| L0 简单 JSONL vs 完整 SQLite WAL／durable JSONL | L0 最少依赖、快速保留重启线索；完整存储提供跨重启查询与去重 | L0 放弃结果恢复／断电完整性；完整方案有索引、迁移与运维成本，仍无设备 exactly-once | 默认核心无新持久层，有排障需求先 L0；确需完整保证在 O7 测后选 SQLite 或 durable JSONL，不预先建设 HMAC/namespace/checkpoint 系统。 |

不选择“先把大文件拆成多个模块，再考虑行为”：可以作为局部机械准备，但验收必须是策略所有者收敛、事实契约一致与状态不变量成立，不能只统计文件变小。

## 16. 维护者需要决定的事项（按阻塞阶段排序）

默认值可直接用于拆任务；只有需偏离默认时才阻塞后续实施。尚无设备数据的性能项不靠拍板补成“已验证”。

### 16.1 既有架构决策

| 顺序／阻塞阶段 | 决策事项 | 推荐默认值 |
|---|---|---|
| 1／M0 | 部署定位、主力平台与基准覆盖 | 单人网关，一个实例一个互信主体；按 review 输入优先 iPhone。先测 Android 与主力 iOS 的截图／读树／settle／tap_element；其余缺硬件标未验证并阻塞对应切换，多用户不进入核心。 |
| 2／M1 | 工具目录与能力／健康刷新方式 | contract 放 ictl-mcp；逐能力版本，健康先完整快照。探测初值2秒、TTL10秒均待后台浏览器实测；过期标 Stale，不凭曾 ready 放行。 |
| 3／M1 | 旧页面与普通 MCP 客户端的支持边界 | 支持一版 legacy wire 读取／诊断；需要新输入保证时要求刷新。MCP 服务端生成 ID、回传 delivery，不要求自定义 _meta、不宣称跨调用幂等；暂不新增 query-operation 工具。 |
| 4／M2a | 通用 role、raw type alias 与匹配顺序 | 采用 §5.2，先结构过滤、精确组、再 index；原始类型保留、ID alias 明确；空树不证明消失。样例有冲突就逐项登记，不增加隐式模糊匹配。 |
| 5／M3 | WDA 恢复参数、已有 runner 采用与元素引用 | 复用可信 runner 后 probe；有限退避，初值最多3次、1/2/4秒后 NeedsHuman。元素引用为可选能力，先验证 stale/遮挡/延迟，不盲目替换现有 actions。 |
| 6／M4、M6a | daemon/browser 对同一物理设备的互斥 | 默认一次只选一个执行宿主；跨路线互斥当前未验证，在未验证前不宣传同时控制。保留本机 lease/scope，接入同一 fence 来源，不用网关 namespace 代替 USB 占用证明。 |
| 7／M2b | Android submit_verified、回读开销与密码例外 | 先实现 focused/password/完整性映射并实测；普通可读字段核验后提交，核验总预算初值8秒；密码／未知 preflight 拒绝自动提交。核心不提供 AI 可自行打开的豁免；不接受成本则关闭能力。 |
| 8／M5 | HDC 手势精度与原生元素能力 | 自定义 duration/hold 无证据就拒绝；元素 API 未验证前不声明支持。共享核心仍保留可选元素原语，不为此阻塞坐标适配与已有 P0 保护。 |
| 9／M6a；O6c 依赖它 | 接管静止超时、交还与本地人工 USB | 超时转 NeedsReconciliation，不自动归还 AI；交还须新观察。核心先 fence/supervisor；本地直达 USB 单列 O6c，只允许 HumanOwned，本地离线操作不依赖 O8。 |
| 10／L0、O6b | 是否现在建设持久化／Apple/fleet job | 默认先完成核心；有重启排障需求加 L0，仅派发／未知／任务摘要，无 HMAC/签名 namespace。账号保持单主体现有命名空间、密码／验证码不持久化；业务 job 按明确需求逐个接入。 |
| 11／O7、O8 | 完整存储、旧 key 保留、重连续跑 | 先测 SQLite WAL 与 durable JSONL 再选，不预设存储 crate。若启用完整去重，结果初值7天、key窗口30天、未知事实至核对；重连暂停期初值10分钟，须新观察与显式续跑，永不重放未知动作。 |
| 12／各平台稳定一版后 | 删除旧策略及升级支持周期 | 契约与性能矩阵通过、灰度稳定一版后删对应旧分支；保留可读的历史数据与 P0 下限，避免长期双实现。多用户若成为确定需求，另按 §11 排期和安全评审，不再重构执行层。 |

### 16.2 本轮体验参数与取舍（按阻塞阶段排序）

以下是拟定的产品默认，需要维护者在相应能力上线前用M0数据确认；更改要记录配置版本和理由，不能把“可调”作为跳过验收的方式。

| 阻塞阶段／参数 | 推荐默认与取舍 | 需维护者确认的边界 |
|---|---|---|
| M0→U1：单位与分类 | iOS Dpt=设备pt；Android/HDC先核实density或显式校准。slop8Dpt（4–16）、长按500ms（350–800）、长按资格6Dpt，单指模式 | 是否接受缺density时降为显式模式；不得继续用CSS位移作为全平台阈值。 |
| M0→各平台/U1：路线延迟 | 热native本机250ms、浏览器直连300ms、RTT≤100ms的gateway500ms、WDA独立1500ms目标；本地反馈50ms；30fps目标按能力调整 | 用哪些机型/测试App达标，截图模式不套视频目标；目标未验证前是否只发布受限能力。 |
| M3/M4/M6a/X1：取消收尾 | CleanupBudget500ms（200–1000）、源失活watchdog500ms（250–1000），ReleaseUnknown禁新Down，清理后才交权 | 是否已有可复现WDA释放/原子手势终止证据；没有证据就不启用可中断长时流，不允许用业务取消挡住Up。 |
| M3/M4/M2b/M5/X1：滚动落定与身份 | snap/回弹最小观察窗250ms（150–500）、2次无进展探测、原始search慢滑1秒；NodeKey只本快照，TrackId高置信一对一关联 | 选哪些吸附/回弹/虚拟列表样例校准；不能接受歧义的目标应选择拒绝而非继续点击；默认scroll_collect不恢复手机位置。 |
| U1：阅读、焦点与保留 | 列表64px近底follow，sessionStorage只存非秘密偏好/锚点；键盘转发默认关，inline确认不强行trap | 是否需要持久草稿/截图，默认不保存；modal才trap并回焦点，不能为自动化方便放开全局键盘转发。 |
| U2/O6c：是否启用实时拖动 | 可选、iOS native先行，优先本地actor；50Hz move（20–60）、1in-flight+1latest、100ms新鲜度、4个离散待发点击 | 是否现在投入U2及O6c；Android/HDC/WDA缺能力保持离散，不能把有限shell手势当实时流。 |
| U3：装饰与反馈 | 默认无新增spring库、haptics关；可选缓存hover200/400ms；reduced-motion关闭所有非必要位移 | 是否值得2–4人日；任何动效不得改变设备状态，Safari/无马达时不宣传触觉支持。 |
| U1/L0/O8：恢复预算 | 暖技术恢复本地/直连3秒、网关5秒p95，人工核对无限期单列；新画面和fence通过才可继续 | 若WDA重启/慢树超预算，接受“截图可看/待人工”，不能跳过核对；是否确需O8自动续接逻辑会话。 |

## 17. 修订记录（回应 review）

以下保存上一轮review的逐条处理记录；新增§12后已统一调整章节引用。本轮四组原则的处理结果追加在§17.2。各轮仅修改本文，未测性能均保留“未验证”。

### 17.1 上一轮 B/S/N 意见

| 意见 | 处理结果与落点 |
|---|---|
| **B1 必须：settle/wait 性能** | **接受并落实**。§5.3 给出四平台机制、超时／历史注释依据及未验证成本，新增按能力选择的 stability_probe；自动 settle 额外400ms、单次200ms、无廉价源立即 Unverified，不再默认双树。明确 then／任务的实际调用区别、回读复用和 wait 总预算；§13.2 将每平台截图／读树／settle／tap_element、焦点与取消纳入 M0，作为 M2 和各平台切换门槛；删除不区分语义的统一 p95≤10% 承诺。 |
| **B2 必须：规模与优先级** | **接受并落实**。§13.4 核心仅共享内核／单解析器／控制 fence／WDA supervisor，上轮重新估算31–47人日（本轮增量后39–60，见本节后续记录）；§13.5 将 L0、Apple/fleet job、完整 durable 账本、可恢复会话、本地人工直达拆成可选项。§9.3 提供简单 JSONL 轻量版并明确放弃的保证，HMAC/签名 namespace/checksum/checkpoint 不再是核心或 L0 要求。 |
| **B3 必须：迁移与主力错位** | **接受并落实**。§13.3 比较 A（完整 Android 先行）、B（先整体替换 daemon iOS）、C（Android 最小切片）；推荐 C：M2a 只 selector/wait，随即 M3 浏览器 iOS、M4 daemon iOS，再 M2b Android 完整、M5 HDC。未采用 B 的整体过渡层，理由是解锁／scope／宿主功能不等价且会二次适配，证据与估算均在表中。 |
| **S1 重要：新 crate 过多** | **接受并修改**。§3／§7 只新增 execution-core；解析器放 ictl-mcp::contract，说明 gateway/CLI 已有依赖、WASM/daemon 不需工具解析器，protocol 旧入口弃用删除而非反向转发。轻量账本是 gateway 模块；第二个真实持久使用方出现后才考虑抽 crate。 |
| **S2 重要：原生元素操作** | **接受扩展点，并收紧现状前提**。§4 增可选 TapElement(BackendElementRef)、节点句柄和 element_input 能力，约束代次、自动滚动、副作用和未知后不 fallback。代码证实 vendor WDA 有 click，但当前 ictl-ios/HDC 都走坐标；HDC 原生 API 与更高可靠性／成本未验证，不直接写成已支持或必然更好。 |
| **S3 重要：v2 Android submit 影响** | **接受并修改**。§5.4 指定 M2b 扩展 focused/password/原始 text 完整性与同字段回读，列明普通／密码／失焦／未迁移前后的行为。两树约2R、replace约3R，当前R未验证；M0测量、M2b实现及验收通过才开放能力，§14提供完整对外变化清单。 |
| **S4 重要：ExecutionContext 过载** | **接受并修改**。§5.1 将 cx 缩为预算／取消；ExecutionBinding、PermitSource、TraceContext 分离，DeliveryTracker 在 execute 栈内累积并随报告返回，不是 cx 成员。说明 WASM 本地 ID／trace 的用途、权限不由远端 ID 授予。 |
| **S5 重要：MCP 自定义操作 ID 不现实** | **接受并修改**。§9.1／§14 不再以 _meta 扩展为核心方案，定义服务端生成 ID+delivery/回读事实、AI先观察的现实保证；普通客户端另一次调用无法业务去重。客户端扩展覆盖率未由仓库验证，不依赖该能力；完整 durable 档也不凭空解决此限制。 |
| **N1 改进：开放问题排序与默认值** | **接受并处理**。§16 按实际阻塞阶段排列12项，全部给出推荐默认值；可选阶段决策不阻塞核心拆任务。 |
| **N2 改进：本地优先位置** | **接受并处理**。§8.2 明确路由，§13.5 新增 O6c，依赖 M6a 本地 fence，人工操作直达同一 DeviceActor/USB；不依赖完整持久化或 O8，不允许绕过控制权。 |
| **N3 改进：限制 M0 膨胀** | **接受并处理**。§13.1／§13.2 明确 M0 仅 P0 不变量+性能基线；trace、selector/wait、输入、生命周期和 durable 故障测试分别在引入它们的阶段先补，不要求 M0 完成最终全部套件。 |
| **N4 改进：长期基线** | **接受并处理**。§1 改为“P0 修复合并后的提交（待填）”，保留当前修复快照定位说明，移除暂存摘要作为长期基线；未伪造尚不存在的合并提交。 |

### 17.2 本轮维护者完整清单与关键设计点

| 要求 | 处理结果与验收落点 |
|---|---|
| 四组逐项、A/B双面 | 新增正式§12，11+9+6+8共34项，每行含A/B含义、源码现状、默认/范围/依据、模块阶段、自动或真机验收；I07/B主动触觉、V03/B装饰spring、I11/B悬停说明不适用原因，相关观察要求仍保留。 |
| 1. 容差/消歧/滞回 | I01/I02/I04定义Dpt而非CSS距离、8/6Dpt阈值和500ms长按、单向状态；保留中心/未遮挡部分选点，并增加小目标/边缘保护。纠正当前已有capture和抬手后长按分类的现状，未误述为完全没有。 |
| 2. 捕获/取消必须抬手 | I05/I06、§5.1/§8.2/§12.5补ContactGuard/CleanupPermit、独立release预算、优先通道与ReleaseUnknown；列出cancel/blur/hidden/WS/撤权等触发。物理断开无法保证送达时禁写核对，不虚报成功；AI组合手势同规则。 |
| 3. 输入缓冲与幂等 | I03/§12.5规定单in-flight、latest move、50Hz/新鲜度、离散4项/250ms上限，Down/Up不合并，撤权丢普通buffer并提示。gesture root+sample sequence关联，不每move写账本，不夸大MCP跨调用幂等。 |
| 4. 实时拖动/末速/惯性 | I08/V05/§12.5按平台核实：native HID可作首试点，WDA当前不支持live touch，AOSP有motionevent但非已验证可靠流，HDC仅证明有限手势CLI。U2可选，手机自身产生fling，canvas不造惯性；B搜索保留低惯性慢滑。 |
| 5. 吸附/回弹/终点 | I02/I09/I10与§5.3统一廉价settle证据；最小观测窗、运动滞回、实际内容/锚点和重复无进展探测，不以请求位移或单帧判断End；400ms不够返回Unverified，不暗中加双慢树。 |
| 6. 悬停意图 | I11：即时坐标、200ms缓存元素高亮、400ms提示、旧树标过期，不新增每hover的设备读树；基本坐标U1，元素hover属可选U3。 |
| 7. 感知延迟/帧稳定/渐进渲染 | V01/V02/V09、§12.6区分反馈/设备/新帧时钟及本机/直连/gateway/WDA/截图路线；复用真实watch/mailbox/跳帧背压接缝，未定位的“iphone-preview-backpressure”名称未伪造引用。新帧seq/age、旧帧常显过期且禁写，M0测基线。 |
| 8. 乐观更新 | V08仅允许触点/轨迹Pending/已发出反馈，NotSent清除、Unknown提示核对；不预测手机像素、ready、任务成功或批准结果；fleet/任务占位与真实状态分开。 |
| 9. 动效/恒常性/空间 | V03–V07保留可中断/reduced-motion；fleet稳定设备key、rotation原子几何切换；§12.7区分Snapshot NodeKey、短期TrackId与原生引用，歧义禁止自动关联/点击。 |
| 10. 两类滚动恢复 | C01/C02：控制台ID+offset阅读锚点与刷新恢复；手机search只为命中回滚，collect默认不恢复。取消/接管/Unknown后不得为了恢复位置发额外手势。 |
| 11. 持久化/恢复延迟 | C03/C04/C06对齐核心/L0/D/O8保证，不保存contact/lease/批准；§12.6给暖恢复3/5秒目标及连接、hello、能力、观察、核对分解，人等待与冷WDA重启单列。 |
| 12. 焦点管理 | C05区分DOM焦点/手机字段，键盘转发默认关、IME保护、modal trap/返回与inline确认策略；B交叉引用§5.4字段回读/提交门控。 |
| 13. 软件可靠性八项 | Q01–Q08逐项补A/B与现状，直接引用§3/§5/§6/§8/§9，不再复制长篇架构论述；纳入同一条目矩阵和安全否决标准。 |
| 阶段/范围/规模 | §13所有阶段验收列引用§12条目；新增核心U1 5–8、跨平台X1 3–5人日，原31–47扩为39–60；实时U2 4–7、动效/hover/haptics U3 2–4明确可选，O6c依fence。未将额外工作藏进原估算。 |
| 待决值与证据 | §16（原§15）增加按阶段排序的体验参数/推荐默认。外部能力用MDN兼容数据、AOSP源码、OpenHarmony上游CLI和WebDriver规范核实；规范存在不等于目标设备验证，无法证明者标未验证并进入M0/平台门槛。 |

