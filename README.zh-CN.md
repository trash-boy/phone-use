<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.zh-CN.svg" alt="Phone Use：让 AI 操作真实设备" width="100%">
  </a>
  <p align="center">
    <img src="https://img.shields.io/badge/%E8%AE%BE%E5%A4%87-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="设备：iPhone、安卓、鸿蒙">
    <img src="https://img.shields.io/badge/%E6%B5%8F%E8%A7%88%E5%99%A8-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="浏览器：Chrome / Edge（WebUSB）">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>
  <p><a href="README.md">English</a> · <strong>简体中文</strong></p>
  <p><a href="#浏览器路线">浏览器路线</a> · <a href="#本机路线">本机路线</a> · <a href="#架构">架构</a></p>
  <img src="docs/images/demo-stopwatch.webp" alt="演示：AI 客户端调用工具，在真实 iPhone 上启动秒表。" width="900">
  <p><sub>演示：AI 客户端调用工具，在真实 iPhone 上启动秒表。</sub></p>
</div>

## 这是什么

Phone Use 让 MCP 客户端操作通过 USB 连接的 iPhone/iPad、Android 和 HarmonyOS NEXT 设备。
它适合开发 AI agent、验证移动端流程，以及需要让 AI 操作自己设备的用户：
先读截图或元素树，再定位目标、执行操作，并检查结果。
Claude Code、Codex、Cursor 等 MCP 客户端使用相同的设备工具和执行契约。

## 两种接入方式

| | 浏览器路线 | 本机路线 |
| --- | --- | --- |
| 谁持有设备 | 使用 WebUSB 的 Chrome/Edge 标签页 | `phone-use` daemon |
| 手机旁的电脑 | 支持 WebUSB 的浏览器，无需安装 Phone Use daemon | 安装了 `phone-use` 的 Linux 或 macOS |
| AI 如何接入 | 网关的 Streamable HTTP MCP | 经本机 Unix socket 连接的 MCP stdio |
| 设备传输 | 编译为 WASM 的浏览器 USB 协议栈，Android 配有 SDK 桥接 | 系统 usbmuxd、本地 ADB server、原生 USB HDC |
| 连接持续条件 | 标签页保持打开，手机保持连接 | daemon 前台运行，或作为用户服务常驻 |
| 适用场景 | 把浏览器旁的手机交给远程 agent | 常驻控制，以及本机 AI 客户端 |

浏览器网关与本机 Viewer 是两个独立的服务。
网关默认使用 **8787** 端口，`phone-use viewer` 默认使用 **8200**。
Viewer 也能通过 HTTP MCP 提供本机 daemon 的能力，见[远程使用](website/guide/remote.md)。

## 架构

```text
Remote MCP client -> gateway -> browser session (WebUSB/WASM) --+
Local MCP client -> phone-use mcp -> daemon (Unix socket) ------+
Local Viewer / CLI ----------------> daemon ------------------+
                                                              v
                           ictl_protocol::Request / Response
                                                              |
                           ictl-execution-core (shared policy)
                           ControlFence | selectors | wait
                           evidence settle | scroll | text | gestures
                                                              |
                     +--------------------+-------------------+
                     v                    v                   v
iOS: native HID / accessibility     Android: ADB         HarmonyOS NEXT:
     (iOS 27+) or WDA               + browser scrcpy     USB HDC
```

网关负责鉴权、浏览器会话和远程任务路由；daemon 负责本机连接与设备生命周期。
浏览器会话在 USB 设备所在的电脑上执行设备请求。
三个平台都通过后端适配器使用 `ictl-execution-core`，由宿主提供传输、图像编解码和运行时服务。
工具参数共用 `ictl-mcp` 中的契约。

共享执行内核统一以下规则：

- **控制栅栏 ControlFence：** 用控制权租约与代次同时约束请求准入和实际发送输入的边界。
  交接要等待执行器停止、触点释放；完成状态不确定时，需要先核对状态、重新观察，
  才能继续输入。
- **选择器与 wait：** 在取消、超时和设备、控制权、画面几何上下文的约束下，
  处理元素匹配、出现或消失，以及观察是否仍然有效。
- **settle 稳定检测：** 只对已有证据范围报告稳定，区分**元素树**与**像素**。
  自动检测使用可用的低成本证据；请求完成或等待了一段时间，都不能证明界面稳定。
  像素稳定也不能证明前台应用、焦点或目标身份正确。
- **滚动：** 有界查找与收集比较相邻视口的重叠内容，并报告停止原因。
  找到了某一行，与是否已向目标发送点击，是两件事。
- **文字：** 输入和替换会检查焦点输入框，并在可读取时回读核对。
  替换、提交受核验约束；受保护或无法读取的输入框会限制可提供的保证。
- **手势：** 取消或出错后仍尝试抬手收尾；无法确认触点释放时阻止后续输入。
  送达状态分为 `NotSent`、`Sent`、`Unknown`；**Unknown 不自动重放**。

WDA 生命周期采用共享 supervisor：验证就绪状态、最多三次自动崩溃重启、
有上限的重启延迟，以及 DDI 准备失败时独立的前置条件退避。
DDI 重试不消耗 runner 的崩溃预算；人工重试需要携带当前代次。

### Workspace 成员

下表按根目录 [Cargo workspace](Cargo.toml) 的实际成员列出；vendor 依赖另计。

| Workspace 成员 | 职责 |
| --- | --- |
| [`ictl-rt`](crates/ictl-rt/Cargo.toml) | 统一原生与浏览器的计时和任务调度。 |
| [`ictl-execution-core`](crates/ictl-execution-core/Cargo.toml) | 共享执行策略、控制栅栏和 WDA 生命周期策略。 |
| [`ictl-ax`](crates/ictl-ax/Cargo.toml) | iOS 27+ 原生无障碍协议和元素树。 |
| [`ictl-ui`](crates/ictl-ui/Cargo.toml) | 解析、筛选并统一无障碍元素。 |
| [`ictl-look`](crates/ictl-look/Cargo.toml) | 画面坐标、图像证据和界面观察辅助逻辑。 |
| [`ictl-device`](crates/ictl-device/Cargo.toml) | Apple 设备发现、配对、隧道、DDI 和 HID。 |
| [`ictl-ios`](crates/ictl-ios/Cargo.toml) | 对接原生及 WDA 后端，执行 iOS 请求。 |
| [`ictl-wda`](crates/ictl-wda/Cargo.toml) | WebDriverAgent runner 与设备 HTTP 传输。 |
| [`ictl-protocol`](crates/ictl-protocol/Cargo.toml) | 请求、响应、执行元数据与环境变量目录。 |
| [`ictl-l10n`](crates/ictl-l10n/Cargo.toml) | 工具、CLI 和服务的中英文消息。 |
| [`ictl-webinspector`](crates/ictl-webinspector/Cargo.toml) | iOS Web Inspector 目标发现与 JavaScript 执行。 |
| [`ictl-sign`](crates/ictl-sign/Cargo.toml) | Apple 账号会话、描述文件和 WDA 签名。 |
| [`ictl-unlock`](crates/ictl-unlock/Cargo.toml) | 按需启用的 iOS 密码解锁及出错停用。 |
| [`ictl-daemon`](crates/ictl-daemon/Cargo.toml) | 本机设备持有、监控、任务与 Unix socket 服务。 |
| [`ictl-mcp`](crates/ictl-mcp/Cargo.toml) | 工具目录、共享参数契约和 MCP 结果封装。 |
| [`phone-use`](apps/phone-use/Cargo.toml) | 本机 CLI、daemon 入口、stdio MCP 与 Viewer。 |
| [`ictl-gateway`](crates/ictl-gateway/Cargo.toml) | 浏览器会话、HTTP MCP 鉴权与任务路由。 |
| [`ictl-web`](crates/ictl-web/Cargo.toml) | Rust/WASM 浏览器界面和设备传输适配。 |
| [`ictl-hdc`](crates/ictl-hdc/Cargo.toml) | 原生与浏览器共用的鸿蒙 USB HDC 协议和执行器。 |
| [`ictl-adb`](crates/ictl-adb/Cargo.toml) | 共享 Android 执行器与本地 ADB server 客户端。 |
| [`phone-use-node`](apps/phone-use-node/Cargo.toml) | 把本地 ADB 设备接为网关执行会话。 |

## 支持设备与平台要求

| 设备 | 浏览器路线 | 本机路线 |
| --- | --- | --- |
| iPhone / iPad，iOS 17–26 | 信任与配对、开发者模式、Apple ID 及签名后的 WDA | 要求相同；Linux 需安装系统 `usbmuxd` |
| iPhone / iPad，iOS 27+ | 原生 HID/无障碍控制，无需为原生控制登录 Apple ID 或签名 WDA | 要求相同；Linux 需安装系统 `usbmuxd` |
| Android | Android 8+、shell v2、USB 调试，并接受浏览器的 RSA 授权 | 安装 platform-tools，启动本地 ADB server，接受 USB 调试授权 |
| HarmonyOS NEXT / OpenHarmony | 开启 USB 调试并接受 HDC 授权 | 要求相同；内置 USB HDC，无需安装 `hdc` 或 DevEco Studio |

iOS 设备需解锁、信任电脑并开启开发者模式；开发者服务还需对应的开发者磁盘镜像（DDI）。
签名和准备过程需要访问 Apple 服务。
本机主机支持 Linux x86_64/aarch64，以及 macOS 11+ 的 Intel/Apple Silicon 电脑。
Windows 不属于本机 daemon 的支持目标；浏览器 USB 驱动兼容性需要在主机上核实。

浏览器使用支持 WebUSB 的 Chrome 或 Edge，页面需在 HTTPS 或 localhost 上运行。
在 USB 选择框和手机上授权。连接前释放其他 USB 占用：Android 的本地 ADB、Android Studio、scrcpy，
以及鸿蒙的 `hdc`、DevEco Studio 或本机 daemon。本机 Android 路线可以共用 ADB server。
使用 Android 调试接口的 HarmonyOS 2/3/4 设备应选择 Android 路线。

Linux 上访问鸿蒙 USB 可能需要安装仓库中的 udev 规则，执行后重新插拔手机：

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

工具能否使用取决于后端能力。签名、自动解锁、应用安装/卸载、日志、崩溃报告和 Web Inspector
仅支持 iOS。鸿蒙预览使用截图。
Android 浏览器输入通过 scrcpy 剪贴板粘贴；本机非 ASCII 输入需要当前启用 ADBKeyBoard 输入法。
密码框、受保护画面和不可访问的控件会限制观察能力。
坐标以最近一次观察的截图几何信息为准；旋转后原坐标可能失效。

## 快速开始

### 浏览器路线

仓库中的 Compose 文件会构建网关、浏览器资源和签名资源。
网关主机需安装 Docker 和 Compose；手机仍接在打开浏览器的电脑上。

```bash
cd browser-control
cp .env.example .env
# 编辑 .env，把 CONTROL_ACCESS_TOKEN 换成自己的长随机令牌。
docker compose up --build -d
```

1. 打开 `http://127.0.0.1:8787`，输入令牌，选择设备平台。
2. 连接 USB，允许浏览器和设备访问，按提示完成 iOS 配对、开发者模式或签名。
3. 保持页面打开，按下表配置 MCP 客户端的地址和鉴权。

| 端点 | 鉴权 | 范围 |
| --- | --- | --- |
| `/mcp` | `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` | 已连接会话池；可用 `iphone_select_device` 切换会话 |
| `/api/sessions/{id}/mcp` | `Authorization: Bearer <session token>` | 固定一个会话，不能切设备；会话结束后令牌失效 |

只想开放一台设备时，使用页面提供的会话端点与令牌。
在 Claude Code、Codex 或其他支持 HTTP 的客户端中，配置 **Streamable HTTP**、完整 URL
和对应的 Bearer 请求头。所有客户端使用同一协议与权限规则。
页面针对某个客户端提供的复制按钮只是配置辅助。

从其他电脑访问时，用同一个 HTTPS origin 提供页面、API 和 WebSocket，
并把 `PUBLIC_BASE_URL`、`ALLOWED_ORIGINS` 配成实际地址。Compose 默认只绑定本机回环地址。
手动控制和外部 MCP 不依赖模型后端；页面自身的 AI 任务支持 `LLM_BACKEND=cc`、`codex`
或 `openai`，需要另行配置对应桥接或模型服务。
详见[浏览器配置](browser-control/README.md)和[部署说明](deploy/README.md)。

开发前端需要仓库固定的 [Rust 工具链](rust-toolchain.toml)、Node 22.13+，
以及 wasm-bindgen CLI 0.2.130。在仓库根目录执行：

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cd browser-control
npm ci
npm run build
npm start
```

启动前同样按上文创建 `.env`。`npm start` 通过 Cargo 运行 Rust 二进制 `iphone-control-gateway`。
`npm run web:dev` 可在 5173 端口启动开发前端。

### 本机路线

在仓库根目录用 Rust 和 C 编译器安装。workspace 的最低 Rust 版本是 1.89；
当前检出的开发工具链由 `rust-toolchain.toml` 固定。

```bash
cargo install --path apps/phone-use --locked
```

根目录 `install.sh` 只打印安装指引，不会下载安装。
发布者可以用 [packaging](packaging/release.py) 制作发行包；使用实际提供 `phone-use` 的发行版。
原生构建依赖见[源码编译指南](website/deploy/source.md)。

**iPhone/iPad** 接线并解锁后，运行交互引导：

```bash
phone-use setup
```

引导处理服务安装、配对、开发者模式，以及使用 WDA 时的 Apple 登录与签名。
**Android** 先安装 platform-tools，运行 `adb start-server`。
**Android 或鸿蒙** 接线、接受调试授权后运行：

```bash
phone-use service install
phone-use devices
phone-use select android:SERIAL
# 鸿蒙改用 devices 列出的 harmony:SERIAL。
```

设备设置向导只处理 iOS。不安装服务时，可用 `phone-use daemon` 在前台运行。
macOS 用户服务使用 launchd，Linux 使用 systemd。执行操作前检查设备是否就绪：

```bash
phone-use status
phone-use doctor
phone-use mcp-config
```

为任一客户端注册本机 stdio MCP；程序和 socket 路径换成上述输出中的实际值：

```bash
claude mcp add iphone -s user -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
codex mcp add iphone -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

其他客户端使用相同的程序和参数。采用 JSON 格式的客户端可配置为：

```json
{
  "mcpServers": {
    "iphone": {
      "command": "/absolute/path/phone-use",
      "args": ["--socket", "/actual/ctl.sock", "mcp", "--local"]
    }
  }
}
```

引导能为已安装的 Claude Code 和 Codex 注册 MCP；`mcp-config` 目前打印的是 Claude Code 命令。
其中的程序和 socket 路径适用于其他客户端。注册后开启新的客户端会话，
可以先让 AI 列设备、读屏幕，再打开应用并核对结果。

### 配置与本机 Viewer

配置文件为 `~/.config/phone-use/env`，修改后执行 `phone-use service restart`。
普通用户数据默认在 `~/.local/share/phone-use`，root 默认在 `/var/lib/phone-use`。
隔离设备或服务时可指定 `--data-dir`、`--socket` 或 `--instance`。
`PHONE_USE_LANG=en` 或 `zh` 控制消息语言。完整环境变量目录见
[`env.rs`](crates/ictl-protocol/src/env.rs)，用法见[配置](website/guide/configuration.md)。

```bash
phone-use viewer
# 在另一个终端打印登录链接和令牌：
phone-use viewer token
```

Viewer 在 `http://127.0.0.1:8200` 提供控制台和 `/mcp`，本机访问也要令牌鉴权。
`viewer --lan` 通过 HTTPS 开放局域网访问。另一台机器上的 stdio 客户端可用
`phone-use mcp --url https://HOST:8200` 转接 Viewer；设置 `PHONE_USE_VIEWER_TOKEN`，
使用自签证书时加 `--ca cert.pem`。这个桥接命令连接的是 Viewer。

## MCP 工具一览

下表按 `crates/ictl-mcp/src/schema.rs` 中的工具名生成，并加入任务确认和人工接管条目；
远程禁用项取自 `contract.rs`。三个平台共用 `iphone_*` 前缀。
远程列指**浏览器网关** MCP。本机开发者工具需 `PHONE_USE_DEV_TOOLS=1` 且连接 iOS 设备；
`iphone_confirm` 只在本机任务调用中列出。

| 工具 | 用途 | 本机 stdio | 网关远程 MCP |
| --- | --- | --- | --- |
| `iphone_status` | 查看设备就绪状态和当前控制方式。 | 是 | 是 |
| `iphone_screenshot` | 截取全屏或放大指定区域。 | 是 | 是 |
| `iphone_list_elements` | 读取可见界面元素及其位置。 | 是 | 是 |
| `iphone_scroll_collect` | 边滚动边收集文字，可在找到指定内容时停止。 | 是 | 是 |
| `iphone_tap` | 按截图坐标点击，支持连续多次点击。 | 是 | 是 |
| `iphone_tap_element` | 按选择器查找并点击元素，可滚动查找。 | 是 | 是 |
| `iphone_long_press` | 在指定坐标长按。 | 是 | 是 |
| `iphone_swipe` | 在两个坐标之间滑动或拖动。 | 是 | 是 |
| `iphone_type_text` | 输入或替换当前输入框的文字，可选择提交。 | 是 | 是 |
| `iphone_press_button` | 按主屏幕、返回、音量或锁屏键，以平台能力为准。 | 是 | 是 |
| `iphone_list_apps` | 列出已安装应用及其标识。 | 是 | 是 |
| `iphone_launch_app` | 按应用标识启动应用。 | 是 | 是 |
| `iphone_terminate_app` | 按应用标识结束应用。 | 是 | 是 |
| `iphone_open_url` | 在设备上打开链接。 | 是 | 是 |
| `iphone_wait_for` | 等待匹配的文字出现或消失。 | 是 | 是 |
| `iphone_list_devices` | 列出本机设备或网关会话。 | 是 | 是 |
| `iphone_select_device` | 选择后续调用操作的设备。 | 是 | 仅 `/mcp` |
| `iphone_batch` | 预检后依次执行最多 20 步，失败即停止。 | 是 | 是 |
| `iphone_app_logs` | 读取 iOS 应用或设备日志。 | 开发者工具 | 禁用 |
| `iphone_crash_reports` | 列出或读取 iOS 崩溃报告。 | 开发者工具 | 禁用 |
| `iphone_install_app` | 将本机 IPA 安装到 iOS 设备。 | 开发者工具 | 禁用 |
| `iphone_uninstall_app` | 卸载 iOS 应用。 | 开发者工具 | 禁用 |
| `iphone_web_targets` | 列出 iOS 上可检查的网页和 WebView。 | 开发者工具 | 禁用 |
| `iphone_web_eval` | 在可检查的 iOS 网页中执行 JavaScript。 | 开发者工具 | 禁用 |
| `iphone_confirm` | 在本机任务中等待用户批准敏感操作。 | 仅任务内 | 禁用 |
| `phone_request_human_takeover` | 请求人工接管网关会话，交回后继续。 | 不提供 | 是 |

目标有可访问文字时，优先使用 `iphone_list_elements` 的结果构造选择器。
`iphone_tap_element` 支持 `text`、`kind`、`id`、`match` 及可选的 `scroll`、`max_scrolls`；
`iphone_wait_for` 用 `state=appeared|disappeared` 选择等待出现或消失。
动作工具可用 `then=screenshot|elements|none` 和 `then_settle` 请求后续观察。
`iphone_type_text` 用 `replace=true` 替换全文，用 `submit=true` 按回车。
完整参数及边界以当前公布的 schema 为准，另见[工具说明](docs/tools.md)。

## 常用命令

下表列出公开 CLI 操作；参数细节用 `phone-use <command> --help` 查看。

| 命令 | 用途 |
| --- | --- |
| `phone-use` / `setup [--reconfigure]` | 首次引导或显示状态；重新设置指定项目 |
| `daemon` / `mcp [--local]` | 启动设备 daemon / 本机 stdio MCP |
| `mcp-config` | 打印注册所需的程序和 socket 信息 |
| `status [--all]` / `doctor` | 查看当前或全部实例，执行诊断 |
| `devices` / `select <device>` | 列设备；按 ID、名称或 `auto` 选择 |
| `service install\|uninstall\|start\|stop\|restart\|status` | 管理 daemon 用户服务 |
| `instance add <name> --device <ID>` / `instance list` / `instance remove <name>` | 为设备管理独立的命名实例 |
| `viewer [--port 8200] [--lan]` / `viewer token` | 运行本机控制台，查看登录信息 |
| `viewer token add\|list\|show\|remove` | 管理命名令牌；`add` 可加 `--read-only` |
| `service viewer install\|uninstall\|start\|stop\|restart` | 管理 Viewer 服务 |
| `task run -- <command>` / `task list` / `task events <id>` | 启动外部 agent 任务，查询任务与事件 |
| `task pause\|resume\|takeover\|handback\|stop <id>` | 控制任务状态 |
| `task approve\|reject <id>` / `task finish` | 处理确认请求，报告任务结束 |
| `login [email]` / `sign` / `resign [--force]` | Apple 账号与 WDA 签名 |
| `wda-retry --generation <n>` | 对当前代次的 WDA 发起人工重试 |
| `reconcile --generation <n> --executor-stopped --contact-released` | 确认执行器已停、触点已释放，之后仍需新观察 |
| `passcode set\|clear` / `unlock-reset [--device <UDID>]` | 设置或重新启用 iOS 自动解锁 |
| `wda-bridge [--port 8100]` | 显式向本机回环地址开放 WDA |
| `notify-test [event]` | 测试已配置的通知 |
| `update` / `update check [--json]` | 检查或安装当前安装方式支持的更新 |
| `update apply\|unpin\|recover` / `update policy <policy>` | 管理验证后的更新、版本固定与更新策略 |
| `completions <bash\|zsh\|fish>` | 输出 shell 补全脚本 |

## 如何理解可靠性结果

调用方应读取 MCP `structuredContent`，包括 `operationId`、`trace`，无需解析中英文提示文字。
字段按实际情况提供；没有证据不能视为成功。

| 字段 | 含义与调用方处理方式 |
| --- | --- |
| `delivery=not_sent` | 主操作未送出输入；只读调用也使用此值。仍需检查已报告的副作用，解决原因后再决定是否重试。 |
| `delivery=sent` | 输入已送达，不代表界面或业务目标已完成，需要检查结果。 |
| `delivery=unknown` | 无法确定送达状态。不要自动重放，应先观察并核对执行状态。 |
| `readback.screen`、`readback.settle` | `ok`、`failed`、`not_requested` 表示后续读取状态；读取失败不会撤销已输入的内容。 |
| `readback.field` | 有核验结果时，以 `verified`、`unverified`、`failed` 表示输入框回读情况。 |
| `settle`、`readback.settle_evidence` | `status` 为 `stable`、`unverified`、`timed_out`；已知时 `scope` 为 `tree` 或 `pixels`，同时检查 `reason`、`samples`。 |
| `error.code`、`error.stage` | 机器可读的错误及发生阶段，结合 delivery 决定恢复动作。 |

`readback.settle=ok` 只说明稳定检测请求返回了结果，仍要检查证据中的状态。
仅有像素稳定，不能确认输入框、应用身份或提交成功。
超时或回读失败后，应单独读屏，再决定是否需要继续输入。
批量操作出错后会停止后续步骤，已经执行的步骤不会回滚。

## 文档索引

| 主题 | 文件 |
| --- | --- |
| 入门与客户端 | [快速开始](website/guide/getting-started.md) · [MCP 客户端](website/guide/mcp-clients.md) |
| 日常使用 | [CLI](website/guide/cli.md) · [配置](website/guide/configuration.md) · [远程与 Viewer](website/guide/remote.md) |
| 设备与任务 | [多设备](website/guide/multi-device.md) · [命名实例](website/guide/instances.md) · [任务控制](docs/task-control.md) |
| 可选服务 | [自动解锁](website/guide/auto-unlock.md) · [通知](website/guide/notifications.md) |
| 内部设计 | [架构](docs/architecture.md) · [浏览器协议栈](docs/v2-browser-stack.md) · [执行内核设计与迁移记录](docs/design/execution-core.md) |
| 构建与部署 | [源码编译](website/deploy/source.md) · [浏览器开发](browser-control/README.md) · [部署](deploy/README.md) |
| 排错与安全 | [故障排查](docs/troubleshooting.md) · [安全说明](SECURITY.md) |
| 变更与许可 | [更新记录](CHANGELOG.zh-CN.md) · [第三方声明](THIRD_PARTY.md) · [许可细节](docs/licensing.md) |

设计与迁移记录包含历史基线；当前行为以源码和工具 schema 为准。
部分内部文档目前仅提供中文。

## 贡献

开发与验证方式见 [CONTRIBUTING.md](CONTRIBUTING.md)。
提交 [issue](https://github.com/trash-boy/phone-use/issues) 时，请附可复现步骤和设备、平台信息。

## 许可证与致谢

Phone Use 采用 [MIT 许可证](LICENSE)，源自
[Derrors/iphone-control](https://github.com/Derrors/iphone-control)（MIT）。
项目使用了 [idevice](https://github.com/jkcoxson/idevice)、
[Impactor](https://github.com/claration/impactor)、
[WebDriverAgent](https://github.com/appium/WebDriverAgent)、
[Tango ADB](https://github.com/yume-chan/ya-webadb) 和
[scrcpy](https://github.com/Genymobile/scrcpy)。
各组件许可证与声明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
