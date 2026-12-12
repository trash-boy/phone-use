<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.zh-CN.svg" alt="Phone Use：让 AI 操作真实设备" width="100%">
  </a>
  <p><strong>插上 iPhone/iPad、Android 或 HarmonyOS NEXT，让 Claude Code、Codex、Cursor 或任意 MCP 客户端操作你手边的真机。</strong><br>
  无需 Xcode、越狱或 root。用 Chrome/Edge 通过 WebUSB 直接连接，或让 Rust daemon 在 macOS / Linux 后台常驻。</p>
  <p>Phone Use 在本仓库独立维护。</p>
  <p align="center">
    <img src="https://img.shields.io/badge/%E8%AE%BE%E5%A4%87-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="设备：iPhone、安卓、鸿蒙">
    <img src="https://img.shields.io/badge/%E6%B5%8F%E8%A7%88%E5%99%A8-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="浏览器：Chrome / Edge（WebUSB）">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>
  <p><a href="README.md">English</a> · <strong>简体中文</strong></p>
  <p><a href="#为什么选-phone-use">为什么选 Phone Use</a> · <a href="#快速开始">快速开始</a> · <a href="#支持设备与环境要求">设备</a> · <a href="#mcp-工具与命令行">工具</a> · <a href="#架构与可靠性">架构</a></p>
  <img src="docs/images/demo-stopwatch.webp" alt="AI 客户端调用工具，在真实 iPhone 上启动秒表。" width="900">
  <p><sub>AI 客户端调用工具，在真实 iPhone 上启动秒表。</sub></p>
</div>

## 你可以让 AI 帮你做什么？

把任务交给 AI，在真机上看它一步步完成：

- **跑一遍移动端测试：**「打开购物 App，找一件商品，走到结算页。每一步留截图，付款前停下来。」
- **跨 App 整理信息：**「看看这两个 App 的活动列表，用 `phone_scroll_collect` 滚动收集文字，整理出日期和地点。」
- **排查 iOS 应用问题：**「先开始抓应用日志，复现这个报错，再检查 WebView 找线索。」使用本机路线并开启 `PHONE_USE_DEV_TOOLS=1`；WebView 需允许检查。
- **让远程 agent 操作桌上的手机：**「帮我验证这个流程，我看着实时预览。遇到密码、Face ID 或验证码就叫我接管，交回后再继续。」浏览器网关提供 `phone_request_human_takeover`。

## 为什么选 Phone Use？

- **三种平台，一套工具。** iOS 27+ 原生控制，不用 WDA，也不用 Apple ID；iOS 17–26 走 WDA。Android 8+ 走 ADB，浏览器端配合 scrcpy；HarmonyOS NEXT 内置 USB HDC，无需 DevEco Studio。
- **浏览器即连，也能后台常驻。** Chrome/Edge 通过 Rust/WASM 运行 USB 协议栈，手机所在电脑无需安装 Phone Use daemon。需要持续接入时，可将 macOS/Linux daemon 装为 launchd/systemd 用户服务。
- **能读元素树，也能看图操作。** 按文字、类型或 ID 定位，找不到就滚动查找；游戏、地图、画布则用截图坐标，小目标可裁剪放大后再看。
- **少几次调用，操作更连贯。** 带上 `then=elements` 或 `then=screenshot`，动作后先检测界面稳定情况，再在同一次调用里返回元素或截图。`phone_batch` 先校验最多 20 步，再依次执行，失败即停。
- **发送输入前后都有检查。** 共享 Rust 内核 `ictl-execution-core` 明确区分 `NotSent` / `Sent` / `Unknown`，不盲目重放 `Unknown`。元素树与像素稳定检测容忍光标闪烁、时钟等小范围变化，`ControlFence` 约束控制权交接。
- **人随时可以接手。** 在浏览器控制台或本机 Viewer 暂停任务、接管、交回；本机任务还可在敏感步骤前请求批准。Claude Code、Codex、Cursor 和任意 MCP 客户端共用相同的设备工具与执行契约。

## 快速开始

一分钟选好接入方式；首次编译和设备准备需要额外时间。

| | 浏览器路线 | 本机路线 |
| --- | --- | --- |
| 适合 | 手机在手边，agent 在远端 | 设备常驻接入，本机 agent 使用 |
| 手机旁的电脑 | 支持 WebUSB 的 Chrome/Edge，无需 Phone Use daemon | macOS 11+ 或 Linux，安装 `phone-use` |
| 设备由谁持有 / 连接条件 | 浏览器标签页；保持页面打开、USB 连接 | daemon；前台运行或 launchd/systemd 用户服务 |
| USB 传输 | Rust/WASM 协议栈，Android 配有 SDK 桥接 | 系统 usbmuxd、本地 ADB server、原生 USB HDC |
| MCP 传输 | 网关 Streamable HTTP | 经 Unix socket 的本机 stdio；可选 Viewer HTTP 或网关节点 |
| 默认端口 / 端点 | **8787**：`/mcp` 或 `/api/sessions/{id}/mcp` | daemon 不开 TCP 端口；Viewer **8200**：`/mcp` |

Windows 仅走浏览器路线，需核实主机 USB 驱动兼容性。网关主机需安装 Docker 和 Compose，可以与浏览器不在同一台电脑上。

### 方式一：浏览器路线（WebUSB，8787 端口）

1. **构建并启动网关。** 在仓库目录中执行：

   ```bash
   cd browser-control
   cp .env.example .env
   # 编辑 .env，把 CONTROL_ACCESS_TOKEN 换成自己的长随机令牌。
   docker compose up --build -d
   ```

2. **连上手机。** 打开 `http://127.0.0.1:8787`，输入令牌并选择平台。插上 USB，在浏览器和手机上授权，按提示完成 iOS 配对、开发者模式或签名。
3. **接入 AI 客户端。** 保持页面打开。在 Claude Code、Codex、Cursor 或任意支持 HTTP 的 MCP 客户端中，配置 **Streamable HTTP**、完整端点 URL 和对应的 Bearer 请求头：

| 端点 | 鉴权 | 范围 |
| --- | --- | --- |
| `/mcp` | `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` | 已连接会话池；可用 `phone_select_device` 切换会话 |
| `/api/sessions/{id}/mcp` | `Authorization: Bearer <session token>` | 固定一个会话，不能切设备；会话结束后令牌失效 |

只想开放一台手机时，复制页面提供的会话端点和令牌。所有客户端使用相同的协议与权限规则；针对某个客户端的复制按钮只是配置辅助。

<details>
<summary>浏览器开发、HTTPS 与远程配置</summary>

Compose 会构建网关、浏览器资源和签名资源，手机仍接在打开浏览器的电脑上。

**HTTPS 与远程访问。** Compose 默认只绑定回环地址。从其他电脑访问时，用同一个 HTTPS origin 提供页面、API 和 WebSocket，并将 `PUBLIC_BASE_URL`、`ALLOWED_ORIGINS` 设为实际地址。WebUSB 要求 HTTPS 或 localhost。

手动控制和外部 MCP 不依赖模型后端。页面自身的 AI 任务支持 `LLM_BACKEND=cc`、`codex` 或 `openai`，需另行配置对应桥接或模型服务。详见[浏览器配置](browser-control/README.md)和[部署说明](deploy/README.md)。

**前端开发。** 使用仓库固定的 [Rust 工具链](rust-toolchain.toml)、Node 22.13+ 和 wasm-bindgen CLI 0.2.130。在仓库根目录执行：

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cd browser-control
npm ci
npm run build
npm start
```

启动前同样按上文创建 `.env`。`npm start` 通过 Cargo 运行 Rust 二进制 `iphone-control-gateway`。`npm run web:dev` 在 5173 端口启动开发前端。

</details>

### 方式二：本机路线（macOS / Linux daemon）

在仓库根目录用 Rust 和 C 编译器安装。workspace 最低要求 Rust 1.89，当前检出的开发工具链由 [rust-toolchain.toml](rust-toolchain.toml) 固定。原生构建依赖见[源码编译指南](website/deploy/source.md)。

```bash
cargo install --path apps/phone-use --locked
```

**iPhone / iPad：** 接线、解锁后运行引导。它会安装服务、处理配对与开发者模式，并在需要 WDA 时引导 Apple 登录和签名。

```bash
phone-use setup
```

**Android / HarmonyOS NEXT：** 开启并接受 USB 调试授权。Android 需先安装 platform-tools，运行 `adb start-server`，然后执行：

```bash
phone-use service install
phone-use devices
phone-use select android:SERIAL
# 鸿蒙改用 devices 列出的 harmony:SERIAL。
```

设备设置向导仅处理 iOS。macOS 服务使用 launchd，Linux 使用 systemd；也可用 `phone-use daemon` 在前台运行。检查就绪状态，打印 MCP 注册所需路径：

```bash
phone-use status
phone-use doctor
phone-use mcp-config
```

将下面的程序和 socket 占位路径替换为实际输出。

**Claude Code：**

```bash
claude mcp add phone -s user -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

**Codex：**

```bash
codex mcp add phone -- /absolute/path/phone-use --socket /actual/ctl.sock mcp --local
```

**Cursor 及其他 MCP 客户端（JSON）：**

```json
{
  "mcpServers": {
    "phone": {
      "command": "/absolute/path/phone-use",
      "args": ["--socket", "/actual/ctl.sock", "mcp", "--local"]
    }
  }
}
```

注册后开启新的客户端会话。

### 装好后试试第一句话

> 列出已连接的手机，看看当前屏幕，打开设置，查一下这台设备运行的系统版本。

想边看边操作？运行 `phone-use viewer`，再在另一个终端运行 `phone-use viewer token` 获取登录链接。Viewer 通过本机 daemon 提供实时画面与手动控制，地址为 `http://127.0.0.1:8200`，访问需令牌鉴权。

<details>
<summary>本机配置、注册说明与远程 Viewer</summary>

根目录的 `install.sh` 只打印安装指引，不会下载安装。发布者可用 [packaging](packaging/release.py) 制作发行包；请使用实际提供 `phone-use` 的发行版。

引导可为已安装的 Claude Code 和 Codex 注册 MCP。`mcp-config` 目前打印 Claude Code 命令，其中的程序和 socket 路径同样适用于 Cursor 及任意 MCP 客户端。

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

把守护进程当前控制的手机接入网关：设置 `CONTROL_ACCESS_TOKEN` 后运行
`phone-use node --gateway https://GATEWAY`。支持 iOS、Android 和 HarmonyOS，并跟随设备切换；
见[网关节点配置](docs/v2-browser-stack.md#connect-this-machines-phones-to-a-gateway)。

</details>

Viewer 的 `/` 现在跳转到 `/console/` 舰队控制台，共用登录和当前设备，旧界面已移除。发行版内嵌完整资源；仅开发/源码构建需要在 `browser-control` 运行 `npm ci && npm run build` 后指定 `--console-dir browser-control/dist`（或 `PHONE_USE_CONSOLE_DIR`），也可通过 `PHONE_USE_CONSOLE_EMBED` 在编译时内嵌。参见 [Viewer 控制台说明](docs/viewer-console.md)。

## 支持设备与环境要求

| 设备 | 浏览器路线 | 本机路线 |
| --- | --- | --- |
| iPhone / iPad，iOS 27+ | 原生 HID/无障碍控制，无需为原生控制登录 Apple ID 或签名 WDA | 要求相同；Linux 需系统 `usbmuxd` |
| iPhone / iPad，iOS 17–26 | 信任与配对、开发者模式、Apple ID 和签名后的 WDA | 要求相同；Linux 需系统 `usbmuxd` |
| Android 8+ | shell v2、USB 调试、浏览器 RSA 授权 | platform-tools、运行中的本地 ADB server、USB 调试授权 |
| HarmonyOS NEXT / OpenHarmony | USB 调试和 HDC 授权 | 要求相同；内置 USB HDC，无需主机 `hdc` 或 DevEco Studio |

- **iOS 准备：** 解锁、信任电脑、开启开发者模式。开发者服务需对应的开发者磁盘镜像（DDI）；签名和准备过程需访问 Apple 服务。
- **本机主机：** Linux x86_64/aarch64，或 macOS 11+ 的 Intel/Apple Silicon 电脑。Windows 仅走浏览器路线，需核实主机 USB 驱动兼容性。
- **浏览器连接：** 支持 WebUSB 的 Chrome 或 Edge，页面运行于 HTTPS 或 localhost。在 USB 选择框和手机上授权，连接前释放其他程序的 USB 占用。

<details>
<summary>Linux 鸿蒙 udev 规则、USB 占用与平台限制</summary>

**Linux 鸿蒙 USB 权限。** 需要时安装仓库中的 udev 规则，执行后重新插拔手机：

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

**USB 占用。** 浏览器连接 Android 前，释放本地 ADB、Android Studio、scrcpy 的占用；连接鸿蒙前，释放 `hdc`、DevEco Studio 或本机 daemon 的占用。本机 Android 路线可共用 ADB server。使用 Android 调试接口的 HarmonyOS 2/3/4 设备请选择 Android 路线。

**平台能力。** 签名、自动解锁、应用安装/卸载、日志、崩溃报告和 Web Inspector 仅支持 iOS。鸿蒙预览使用截图。Android 浏览器输入走 scrcpy 剪贴板粘贴；本机非 ASCII 输入需当前启用 ADBKeyBoard 输入法。

密码框、受保护画面和不可访问的控件会限制观察能力。坐标以最近一次观察的截图几何信息为准；旋转后原坐标可能失效。

</details>

## MCP 工具与命令行

三个平台共用 `phone_*` 工具名，实际可用项取决于后端和接入路线。

MCP 工具统一使用 `phone_*` 名称。所有 `iphone_*` 名称永久作为输入别名保留，`phone_batch` 的步骤也兼容。`tools/list` 默认只列出新名称；在本地 MCP 或网关服务端环境中设置 `PHONE_USE_LEGACY_TOOL_NAMES=1` 可只列出旧名称。批量步骤的 schema 仍显示新名称。

Claude Code 权限白名单请将 `mcp__phone__iphone_tap` → `mcp__phone__phone_tap`，迁移期间也可同时保留。中间的 `phone` 要换成实际注册的服务名（已有注册可能为 `iphone`）。旧白名单和权限示例可配合旧名称开关继续使用。phone-use 不会重写用户保存的权限白名单。

- **观察与等待：** 就绪状态、截图与局部放大、元素树、等待文字、滚动收集。
- **点击与手势：** 坐标或选择器点击、自动滚动查找、长按、滑动和拖动。
- **文字与按键：** 当前输入框输入/替换、可选提交，以及平台支持的设备按键。
- **应用与链接：** 列出、启动、结束应用，打开 URL。**多设备与批量：** 发现/选择设备，一次执行最多 20 个已校验步骤。
- **iOS 开发与人工接管：** 本机日志、崩溃报告、IPA 安装/卸载和 Web Inspector；本机任务确认或网关人工接管。

<details>
<summary>完整 MCP 工具目录（26 项）</summary>

下表依据 `crates/ictl-mcp/src/schema.rs` 的工具名整理，并加入任务确认和人工接管条目；
远程禁用项取自 `contract.rs`。三个平台共用 `phone_*` 前缀。
远程列指**浏览器网关** MCP。本机开发者工具需 `PHONE_USE_DEV_TOOLS=1` 且连接 iOS 设备；
`phone_confirm` 只在本机任务调用中列出。

| 工具 | 用途 | 本机 stdio | 网关远程 MCP |
| --- | --- | --- | --- |
| `phone_status` | 查看设备就绪状态和当前控制方式。 | 是 | 是 |
| `phone_screenshot` | 截取全屏或放大指定区域。 | 是 | 是 |
| `phone_list_elements` | 读取可见界面元素及其位置。 | 是 | 是 |
| `phone_scroll_collect` | 边滚动边收集文字，可在找到指定内容时停止。 | 是 | 是 |
| `phone_tap` | 按截图坐标点击，支持连续多次点击。 | 是 | 是 |
| `phone_tap_element` | 按选择器查找并点击元素，可滚动查找。 | 是 | 是 |
| `phone_long_press` | 在指定坐标长按。 | 是 | 是 |
| `phone_swipe` | 在两个坐标之间滑动或拖动。 | 是 | 是 |
| `phone_type_text` | 输入或替换当前输入框的文字，可选择提交。 | 是 | 是 |
| `phone_press_button` | 按主屏幕、返回、音量或锁屏键，以平台能力为准。 | 是 | 是 |
| `phone_list_apps` | 列出已安装应用及其标识。 | 是 | 是 |
| `phone_launch_app` | 按应用标识启动应用。 | 是 | 是 |
| `phone_terminate_app` | 按应用标识结束应用。 | 是 | 是 |
| `phone_open_url` | 在设备上打开链接。 | 是 | 是 |
| `phone_wait_for` | 等待匹配的文字出现或消失。 | 是 | 是 |
| `phone_list_devices` | 列出本机设备或网关会话。 | 是 | 是 |
| `phone_select_device` | 选择后续调用操作的设备。 | 是 | 仅 `/mcp` |
| `phone_batch` | 预检后依次执行最多 20 步，失败即停止。 | 是 | 是 |
| `phone_app_logs` | 读取 iOS 应用或设备日志。 | 开发者工具 | 禁用 |
| `phone_crash_reports` | 列出或读取 iOS 崩溃报告。 | 开发者工具 | 禁用 |
| `phone_install_app` | 将本机 IPA 安装到 iOS 设备。 | 开发者工具 | 禁用 |
| `phone_uninstall_app` | 卸载 iOS 应用。 | 开发者工具 | 禁用 |
| `phone_web_targets` | 列出 iOS 上可检查的网页和 WebView。 | 开发者工具 | 禁用 |
| `phone_web_eval` | 在可检查的 iOS 网页中执行 JavaScript。 | 开发者工具 | 禁用 |
| `phone_confirm` | 在本机任务中等待用户批准敏感操作。 | 仅任务内 | 禁用 |
| `phone_request_human_takeover` | 请求人工接管网关会话，交回后继续。 | 不提供 | 是 |

目标有可访问文字时，优先使用 `phone_list_elements` 的结果构造选择器。
`phone_tap_element` 支持 `text`、`kind`、`id`、`match` 及可选的 `scroll`、`max_scrolls`；
`phone_wait_for` 用 `state=appeared|disappeared` 选择等待出现或消失。
动作工具可用 `then=screenshot|elements|none` 和 `then_settle` 请求后续观察。
`phone_type_text` 用 `replace=true` 替换全文，用 `submit=true` 按回车。
完整参数及边界以当前公布的 schema 为准，另见[工具说明](docs/tools.md)。

</details>

<details>
<summary>完整 CLI 命令参考</summary>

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

</details>

## 架构与可靠性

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

网关负责鉴权、浏览器会话和远程任务路由，daemon 管理本机连接与设备生命周期；浏览器请求在 USB 设备所在的电脑上执行。三个平台共用 **`ictl-execution-core` 执行内核**，宿主适配器提供传输、图像编解码和运行时服务，工具参数共用 `ictl-mcp` 契约。

`ControlFence` 在请求准入和实际发送输入时检查控制权，交接需等执行器停止、触点释放。送达状态明确区分 `NotSent`、`Sent` 和 `Unknown`，**Unknown 不自动重放**。稳定检测会说明证据来自元素树还是像素；画面静止本身不能证明应用、输入框或业务结果正确。

WDA supervisor 验证就绪状态，允许最多三次自动崩溃重启，并限制重启延迟。DDI 准备失败单独退避，不消耗崩溃预算；人工重试需携带当前代次。

<details>
<summary>Cargo workspace crate（21 个成员）</summary>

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
| [`phone-use`](apps/phone-use/Cargo.toml) | 本机 CLI、daemon 入口、stdio MCP、Viewer 与 `node --gateway`。 |
| [`ictl-gateway`](crates/ictl-gateway/Cargo.toml) | 浏览器会话、HTTP MCP 鉴权与任务路由。 |
| [`ictl-web`](crates/ictl-web/Cargo.toml) | Rust/WASM 浏览器界面和设备传输适配。 |
| [`ictl-hdc`](crates/ictl-hdc/Cargo.toml) | 原生与浏览器共用的鸿蒙 USB HDC 协议和执行器。 |
| [`ictl-adb`](crates/ictl-adb/Cargo.toml) | 共享 Android 执行器与本地 ADB server 客户端。 |
| [`phone-use-node`](apps/phone-use-node/Cargo.toml) | 共用的 relay 后端接口和 Android 直连网关节点。 |

</details>

<details>
<summary>读懂结构化可靠性结果（structuredContent）</summary>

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

**这些结果背后的执行规则**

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

</details>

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
