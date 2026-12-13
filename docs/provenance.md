# Phone Use 代码来源审计

Phone Use 自行维护、构建、测试和发布。独立维护不等于独立创作全部源码。仓库保留了来自 [Derrors/iphone-control](https://github.com/Derrors/iphone-control) 的 MIT 代码和提交历史；新贡献不改变原有代码的版权归属。再分发时保留 [LICENSE](../LICENSE) 的完整文本以及适用的[第三方声明](../THIRD_PARTY.md)。

## 范围和方法

- 继承基线：`09a8758513b319dcea7c1f3ceec04788647059c1`（0.3.3），即历史合并 `76ae089` 的第二父提交。合并时的原生与浏览器代码取舍见[工程记录](dev/archive/upstream-0.3.3-validation.txt)。
- 审计快照：`78ceb9649daf13d07be5827895f91ce557317b48`，即这轮命名迁移前的主分支。28 个工作区包共 411 个 Rust 文件（含测试和示例）。不把后续为迁移新增的文件算入该快照。
- 对上述两个 Git 树的第一方 Rust 文件做内容对象 ID 对照和 `git diff --find-renames=50%`。19 个文件与基线的某个文件逐字节相同，Git 报告 159 对重命名。两项统计可重叠；均不是代码所有权或原创比例。拆分、复制、移植或大改会漏掉，零匹配不表示没有继承。下表的数量为快照文件数和 Git 识别的重命名对数。

```sh
base=09a8758513b319dcea7c1f3ceec04788647059c1
tip=78ceb9649daf13d07be5827895f91ce557317b48
git show -s --format='%p %s' 76ae089
git diff --name-status --find-renames=50% -l5000 "$base" "$tip" -- apps crates core interfaces platforms console/wasm
git ls-tree -r "$tip" -- apps core interfaces platforms console/wasm
```

## 模块核对

| 模块 | Rust 文件 | 重命名 | 来源证据与维护边界 |
| --- | ---: | ---: | --- |
| `apps/cli` | 71 | 59 | 原 CLI、安装引导和 Viewer；现有服务身份和本地控制台由本项目维护 |
| `apps/daemon` | 73 | 46 | 原设备守护与任务服务；后续接入多平台执行、租约和恢复策略 |
| `apps/gateway` | 39 | 0 | 本仓库的 Rust 网关（`5c3c568`），含浏览器设备会话和模型任务 |
| `apps/node` | 4 | 0 | Android 直连节点（`b5df9f7`）；守护进程桥接另在 CLI |
| `console/wasm` | 54 | 0 | 浏览器 Rust/WASM 迁移（`691d773`）；网页手势的额外来源见下文 |
| `core/auth` | 1 | 1 | 从 Viewer 提取的共享身份模块（`ca2ff02`） |
| `core/capabilities` | 1 | 0 | 平台能力与可用状态模型，0.7.0 拆包 |
| `core/execution` | 20 | 0 | 共享执行内核（`d5bcb4b`），不是平台传输实现 |
| `core/l10n` | 1 | 1 | 原语言选择与双语文本机制 |
| `core/perception` | 5 | 0 | 从多个设备实现提取的观察、截图和稳定性逻辑（`5eb1f2f`） |
| `core/protocol` | 12 | 6 | 原协议演化；保留旧连接兼容和设备回执 |
| `core/runtime` | 1 | 0 | 本机和浏览器运行时适配（`9651170`） |
| `core/scheduler` | 1 | 0 | 网关准入与设备租约拆包（`e6cdcae`） |
| `core/storage` | 2 | 0 | 任务回执持久化与恢复（`e6cdcae`） |
| `core/tasks` | 1 | 0 | 任务快照、步骤和回执模型（`e6cdcae`） |
| `core/ui` | 7 | 7 | 原界面树、匹配与定位算法 |
| `interfaces/http` | 1 | 0 | HTTP 路由策略拆包（`e6cdcae`） |
| `interfaces/mcp` | 14 | 5 | 原 MCP 接口演化；当前工具目录和跨平台参数策略由本项目维护 |
| `interfaces/relay` | 2 | 0 | 节点传输和取消语义拆包（`e6cdcae`） |
| `platforms/android` | 11 | 0 | ADB 后端（`9478baf`），另有网页 SDK 依赖 |
| `platforms/harmony` | 12 | 0 | HDC 后端（`71cf228`） |
| `platforms/ios` | 31 | 0 | 浏览器执行器（`3e5f5fb`）与后来共享的 iOS 执行逻辑；需连同原生设备层一起评估 |
| `platforms/ios-ax` | 6 | 6 | 原辅助功能协议实现 |
| `platforms/ios-device` | 12 | 10 | 原设备通信代码，另有 idevice 等来源 |
| `platforms/ios-inspector` | 1 | 1 | 原 Web Inspector 实现 |
| `platforms/ios-sign` | 7 | 5 | 原签名模块，另有 Impactor 等来源 |
| `platforms/ios-unlock` | 5 | 5 | 原自动解锁流程和失败保护 |
| `platforms/ios-wda` | 16 | 7 | 原 WDA 客户端及部分测试夹具；WDA 本体是 Appium 的独立项目 |

## 表外代码与后续决策

- 浏览器 JavaScript、CSS 和静态资源不在 Rust 统计内。早期手势/坐标转换改编自 `ff78e757`，见[控制台来源说明](../console/THIRD_PARTY.md)。迁移至 WASM 不会自动消除来源义务。
- 安装器、服务定义、发布脚本、文档与素材也不在 Rust 统计内。它们随仓库保留 MIT 声明。`vendor/`、Appium、设备型号数据库和各 SDK 另按[许可证清单](licensing.md)管理，不能用仓库 MIT 覆盖。
- 优先维护协议、服务迁移和分发边界；不以改名为由重写已验证的设备驱动。涉及驱动替换时，先记录行为契约、来源和回归证据，再决定是否淘汰实现。修改版权声明前必须单独核实来源，不能仅依据 Git 相似度。
