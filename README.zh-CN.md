<div align="center">
  <a href="https://github.com/trash-boy/phone-use">
    <img src="docs/images/banner.zh-CN.svg" alt="Phone Use：让 AI agent 操作真实的手机" width="100%">
  </a>

  <p align="center">
    让 AI agent 操作真实的 iPhone、安卓和鸿蒙手机。手机插在任何装了 Chrome 的电脑上，在浏览器里直接控制；也可以在 Linux 或 Mac 上运行本机版 <code>phone-use</code>。一个网关、一套协议，以 MCP 工具交给 Claude、Codex 等任何 AI。
  </p>

  <p align="center">
    <img src="https://img.shields.io/badge/%E8%AE%BE%E5%A4%87-iPhone%20%C2%B7%20Android%20%C2%B7%20HarmonyOS-black?style=flat" alt="设备：iPhone、安卓、鸿蒙">
    <img src="https://img.shields.io/badge/%E6%B5%8F%E8%A7%88%E5%99%A8-Chrome%20%2F%20Edge%20(WebUSB)-0E7490?style=flat" alt="浏览器：Chrome / Edge（WebUSB）">
    <img src="https://img.shields.io/badge/MCP-remote%20%2B%20local-8A2BE2?style=flat" alt="MCP">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.89%2B-CE422B?style=flat&logo=rust&logoColor=white" alt="Rust"></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/trash-boy/phone-use?style=flat" alt="License"></a>
  </p>

  <p align="center">
    <a href="#浏览器路线"><strong>🌐 浏览器路线</strong></a>
    &nbsp;·&nbsp;
    <a href="#本机路线phone-use"><strong>💻 本机路线</strong></a>
    &nbsp;·&nbsp;
    <a href="docs/v2-browser-stack.md">📐 架构</a>
    &nbsp;·&nbsp;
    <a href="https://github.com/trash-boy/phone-use/issues">🐛 问题反馈</a>
    &nbsp;·&nbsp;
    <a href="README.md">🌐 English</a>
  </p>

  <br>
  <img src="docs/images/demo-stopwatch.webp" alt="左边 Claude Code 调用 iphone_launch_app 和 iphone_tap_element，右边 iPhone 上时钟的秒表正在计时" width="900">
  <p><sub>让 Claude Code「打开时钟，切到秒表并启动」。左边是 Claude Code 的工具调用（只截了前半段），右边是完成后的手机。</sub></p>
</div>

## 简介

AI agent 已经能操作浏览器和电脑桌面，但真实的手机难得多：每个平台都有自己的调试协议、驱动和签名，工具又是零散的几块，每一块都要单独安装、看护。

Phone Use 把 iPhone、安卓和鸿蒙放到**一个网关、一套协议**（`ictl_protocol::Request`/`Response`）后面，三个平台用同一套 MCP 工具。它源自 [Derrors/iphone-control](https://github.com/Derrors/iphone-control)（MIT），基于 [idevice](https://github.com/jkcoxson/idevice)、[Impactor](https://github.com/claration/impactor)、[WebDriverAgent](https://github.com/appium/WebDriverAgent)、[Tango ADB](https://github.com/yume-chan/ya-webadb) 和 [scrcpy](https://github.com/Genymobile/scrcpy)。

接手机有两条路线：

| 路线 | 设备代码在哪运行 | 支持的手机 | 适合 |
| --- | --- | --- | --- |
| **浏览器路线** | Chrome 标签页里，Rust 编译成 WebAssembly；手机接在这台电脑的 USB 上（WebUSB） | iPhone / iPad、安卓、鸿蒙 NEXT | 手机插在任何电脑上，电脑上什么都不用装；远程 AI 经网关的 MCP 接入 |
| **本机路线**（`phone-use`） | 手机所接的 Linux 或 Mac 上的常驻守护进程 | iPhone / iPad、安卓、HarmonyOS NEXT | 单机、无人值守，本机 AI 客户端经 stdio 接入 |

## 浏览器路线

```
 手机 ─USB─ Chrome 标签页（Rust → WebAssembly）
              │  iPhone：usbmux → lockdown → WebDriverAgent（iOS 17–26）或原生 HID / 无障碍（iOS 27+）
              │  安卓：ADB + scrcpy        鸿蒙：HDC
              │  每个会话一条鉴权过的 WebSocket，只传高层请求和压缩后的结果
              ▼
 网关（ictl-gateway）：会话、MCP（/mcp、/api/sessions/{id}/mcp）、AI 任务、OCR、模型调用、WDA 签名
```

- **手机旁边什么都不用装**：用 Chrome 或 Edge 打开页面，选手机、允许 USB 即可。设备协议栈在页面里运行，网络上只走命令和压缩后的结果。
- **三个平台一个样**：截图、元素列表、点击、滑动、长按、输入文字（含中文）、按键、App 和链接，iPhone、安卓、鸿蒙用同样的工具和坐标。
- **页面里的实时画面**：iPhone 用 WebDriverAgent 的 MJPEG 或 iOS 27 的视频，安卓用 scrcpy 的 H.264，在本地直接绘制，不绕网关；可以直接在画面上点和滑。鸿蒙目前显示截图。
- **AI 从哪都能接**：`/mcp`（所有会话，用 `iphone_select_device` 切换）和 `/api/sessions/{id}/mcp`（单个会话）提供 Streamable-HTTP MCP；页面里也能把任务交给 Claude、Codex 或其他模型，所有 AI 后端一视同仁。
- **人始终说了算**：网关同一时间只让一方控制，页面可以随时接管任务，agent 遇到短信验证码、面容 ID、付款等情况可以用 `phone_request_human_takeover` 请人接手。

### 支持的手机

| | iPhone / iPad | 安卓 | 鸿蒙 NEXT（纯血鸿蒙） |
| --- | --- | --- | --- |
| 系统版本 | iOS 17+（推荐 iOS 27+） | Android 8+ | HarmonyOS 5+ / OpenHarmony；HarmonyOS 2/3/4 请选 **安卓** |
| 手机上要做的 | 信任电脑、打开开发者模式；iOS 17–26 用免费 Apple ID 给 WebDriverAgent 签名（网关的签名服务） | 打开 USB 调试，允许浏览器的 RSA 授权 | 开发者选项 → 打开 USB 调试，允许调试授权弹窗 |
| 页面里的协议栈 | usbmux、lockdown；WebDriverAgent（iOS 17–26）或原生 HID / 无障碍（iOS 27+） | ADB（Tango）+ 临时推送的 scrcpy 3.3.3 server，不装 APK | HDC，纯 Rust 实现（RSA-3072 握手、通道复用） |
| 画面和元素 | MJPEG 帧或截图；WDA / 无障碍元素树 | scrcpy H.264 帧或 `screencap`；`uiautomator` | `snapshot_display` JPEG；`uitest dumpLayout` |
| 输入 | WDA 手势或 HID | `input` 和 scrcpy 控制通道（文字经剪贴板粘贴） | `uitest uiInput`（手势、中文文字、按键） |
| 按键 | Home、音量、锁屏 | Home、返回、音量、锁屏 | Home、返回、音量、电源 |
| 实时画面 | ✅ | ✅ | 暂为截图 |
| 状态 | 验收环境实测可用 | 验收环境实测可用（含实时画面） | 实验性 |

纯血鸿蒙在电脑上**什么都不用装**：不需要 DevEco Studio，也不需要 `hdc`。连接前先退出本机的 `hdc` 或 DevEco Studio，让页面能占用手机的 USB 接口。支付、密码这类受系统保护的画面无法截图，网关会提示 agent 调用 `phone_request_human_takeover` 请人接手。

要求：Chrome 或 Edge（Safari、Firefox 不支持 WebUSB）和能传数据的线。目前在 macOS 上开发和测试；Windows 上安卓装好厂商的 USB 调试驱动应该可用，iPhone 需要把苹果驱动换成 WinUSB，尚未验证。网关的运行与部署见 [browser-control/README.md](browser-control/README.md)，设计与线协议见 [docs/v2-browser-stack.md](docs/v2-browser-stack.md)。

## 本机路线：phone-use

配置保存在 `~/.config/phone-use`，数据保存在 `~/.local/share/phone-use`。旧 `iphone-control` 安装没有自动迁移，请先按[手动升级说明](CHANGELOG.zh-CN.md#unreleased)停用旧服务并移动配置/数据。

本机路线分三层，核心是设备控制：

| 层 | 做什么 | 要不要开控制台 |
| --- | --- | --- |
| **设备控制**（核心） | 常驻守护进程独占手机，提供 MCP 工具；断线、重启后自动恢复；AI 任务的暂停、接管和人工确认 | 不要 |
| **接入** | 本机的 AI 客户端经 stdio 接入；别的机器经 HTTP MCP（`/mcp`）、`mcp --url` 接入 | 本机不要，远程要开控制台服务 |
| **控制台**（可选） | 浏览器里看实时画面、直接操作、下达 AI 任务 | 就是它 |

iPhone/iPad 的设备控制有两条路线，按 iOS 版本自动选：

- **iOS 27 及以上：原生控制（默认）**。读界面用系统的无障碍服务，点按、滑动、按键走 HID，启动 App 走 CoreDevice。手机上什么都不装，不用 Apple ID、不用签名，几秒就绪。
- **iOS 17–26：WebDriverAgent**。用免费 Apple ID 签名后装到手机上，7 天到期前自动重签。这条路线继续维护。

> [!TIP]
> **推荐用 iOS 27 及以上的设备**，或者把手机升级到 iOS 27：不用登录 Apple ID、不用签名，重启后也不用在手机上输「UI 自动化」的密码，更没有签名过期、证书被吊销、WebDriverAgent 卡死这类问题。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/public/architecture-zh-dark.svg">
    <img src="website/public/architecture-zh-light.svg" alt="架构：AI 客户端经 stdio 调用 phone-use mcp，可选的控制台经 HTTPS 服务浏览器和远程 agent，两者都经 Unix socket 交给守护进程。守护进程是核心：经 USB 操作 iPhone 或 iPad，iOS 27 起用原生控制，iOS 17–26 用 WebDriverAgent，控制台关着也照常运行" width="900">
  </picture>
</p>

### 功能特性

<p align="center">
  <img src="docs/images/features.zh-CN.svg" alt="设备控制（核心）：iOS 27 原生控制、18 个 MCP 工具、少走往返、无人值守、人工把关、诊断与通知。接入：本机接入、远程接入。控制台（可选）" width="900">
</p>

**设备控制（核心）**

- **看屏幕、点屏幕**：截图（可放大某块区域）、点击、滑动、长按、输入文字（支持中文）、硬件按键
- **按界面元素操作**：读元素树、按文字点击（自动避开悬浮栏、键盘挡住的部分）、启动和结束 App、打开链接、等某段文字出现
- **省往返**：任何操作都可以等界面稳定后顺带返回操作后的样子，说明界面变没变，并提示页面是否还在加载、有没有弹窗挡着；`iphone_batch` 一次执行最多 20 步
- **无人值守**：拔插、手机重启、连接中断后自动恢复，不开控制台也一直提供服务；WebDriverAgent 卡死会被重启，签名到期前自动重签
- **人工把关**：AI 任务可以随时暂停、接管、停止；付款、删除、发消息之前要你确认，Agent 不能批准自己的任务
- **多台设备**：接多台 iPhone / iPad、安卓、HarmonyOS NEXT，随时切换控制哪一台
- **可选的自动解锁（仅 iPhone/iPad）**：每输一位都核对，密码错了只试一次就停用
- **告警通知**：手机离线、重启后需要输密码、重签失败、守护进程异常重启时，经 Telegram 或 Bark 推送
- **诊断**：`doctor` 从 USB 起逐层检查，每项失败都告诉你怎么修

**接入**

- **本机**：Claude Code、Codex 或任何 MCP 客户端经 stdio 接入；`task run` 让任何 agent 平台在任务里运行，你能看到每一步
- **远程**：控制台服务同一端口上有 HTTP MCP（`/mcp`），对局域网开放时走 HTTPS、要登录令牌（可以是只读的）；`mcp --url`、`task --url` 操作另一台机器上的手机

**控制台（可选）**

- **iPhone/iPad 实时画面**：iOS 27 起直接用手机自己的视频（约每秒 60 帧），其他情况用 H.264；有弱网模式
- **直接操作**：鼠标像手指一样点按、拖动；看不到的系统弹窗画在画面上，也能点
- **下达任务**：把任务交给本机的 Claude Code 或 Codex，看着它做，随时接管

### 各平台要求

需要能传数据的线，以及 Linux 主机或 Mac（macOS 11 及以上，Apple Silicon 或 Intel）。

- **iPhone / iPad：** iOS 17 起支持，推荐 iOS 27 及以上的原生控制，不用 Apple ID 和签名。需信任电脑、打开开发者模式；iOS 17–26 需免费 Apple ID 给 WebDriverAgent 签名。Linux 上需安装系统的 `usbmuxd`。
- **安卓：** 安装 Android platform-tools（`adb`），运行 `adb start-server`，打开 USB 调试，并在手机上接受 RSA 授权提示。守护进程使用本地 ADB server，可与其他 adb 工具共存。
- **HarmonyOS NEXT：** 电脑上什么都不用装，原生 USB HDC 不需要 `hdc` 或 DevEco Studio。打开 USB 调试，第一次在手机上点「允许 USB 调试」。本机路线有自己的密钥，与浏览器路线分开，保存在 `~/.local/share/phone-use/hdc`。Linux 的 Debian 包会安装 `70-phone-use-hdc.rules`；签名安装器会放好规则文件并打印需要提权执行的安装命令。从源码安装时，在仓库根目录执行一次，重载规则后重新插拔手机：

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

**一台手机一个控制方：** 本机守护进程占用鸿蒙手机的 HDC 接口时，这台电脑上的浏览器路线、`hdc`、DevEco 都不能使用它。交给其他控制方前先停止守护进程（`phone-use service stop`，前台运行时按 Ctrl-C）；重新启动守护进程前先关闭其他连接。安卓则共用 ADB server。

### 选择设备

`phone-use devices` 和 MCP 工具 `iphone_list_devices` 列出三个平台的设备。iPhone/iPad 仍用 UDID，安卓用 `android:<serial>`，HarmonyOS NEXT 用 `harmony:<serial>`。用 `phone-use select android:<serial>`、`phone-use select harmony:<serial>` 或 `iphone_select_device` 切换。也可在 `~/.config/phone-use/env` 中设 `IPHONE_UDID=android:<serial>` 或 `IPHONE_UDID=harmony:<serial>`，然后重启服务来固定设备。各平台沿用这个变量名；固定后不能切换。

签名/WDA、自动解锁、Web Inspector、App 日志、崩溃报告、安装/卸载 App **仅支持 iPhone/iPad**。安卓和鸿蒙共用屏幕、输入和 App 操作的 `iphone_*` MCP 工具名。

### 快速开始

**从本仓库编译本机命令**（需 Rust 1.89+ 和 C 编译器；iPhone/iPad 在 Linux 上还需安装系统的 usbmuxd）：

```bash
cargo install --path apps/phone-use --locked
```

本仓库目前不发布 Release，详见[从源码编译](website/deploy/source.md)。

**iPhone/iPad：首次设置引导**

用数据线接好手机，运行：

```bash
phone-use
```

第一次运行时，它在终端里一步步带你完成设置：语言、代理、后台服务、配对、开发者模式（iOS 26 及以下还有 Apple ID、签名并安装 WebDriverAgent），可选的自动解锁和通知，最后注册到 Claude Code 和 Codex。按提示在手机上操作即可。做过的步骤会跳过；设置好以后再运行 `phone-use` 只显示状态。

然后打开一个新的 Claude Code 或 Codex 会话，试着说：「打开时钟，切到秒表并启动」。到这里设备控制就完整可用了，控制台不是必需的。想在浏览器里看着手机，可以运行 `phone-use viewer` 打开浏览器里的控制台（http://127.0.0.1:8200，用 `phone-use viewer token` 打印的链接登录），在实时画面上直接操作，或把任务交给本机的 Claude Code 或 Codex；局域网和别的机器也能用，见[控制台与远程使用](website/guide/remote.md)。

更多：[分步指南](website/guide/getting-started.md) · [从源码编译](website/deploy/source.md) · [macOS 指南](website/deploy/macos.md) · [其他 MCP 客户端](website/guide/mcp-clients.md)

**安卓 / HarmonyOS NEXT：直接启动守护进程**

设备设置引导目前仅适用于 iPhone/iPad。安卓和鸿蒙按上面的要求接好手机后，运行：

```bash
phone-use service install   # 安装并启动后台服务；或在另一个终端运行 phone-use daemon
phone-use devices
phone-use select android:<serial>   # 鸿蒙用 harmony:<serial>；替换为实际 ID
phone-use mcp-config        # 打印 MCP 注册命令，按输出注册到 AI 客户端
```

用 `phone-use status`、`phone-use doctor` 检查设备状态。

### MCP 工具

| 工具 | 作用 |
| --- | --- |
| `iphone_status` | 连接状态、是否锁屏、前台 App、屏幕尺寸 |
| `iphone_screenshot` | 截图（单位为点）；给出 `x/y/width/height` 时放大这块区域 |
| `iphone_list_elements` | 带文字的元素和中心点坐标；可按文字或类型筛选 |
| `iphone_tap` / `iphone_tap_element` | 按坐标或按元素文字点击 |
| `iphone_swipe` / `iphone_long_press` | 滑动（列表停稳后返回）、长按 |
| `iphone_type_text` | 在当前输入框输入文字；输完读回核对，丢字会补上 |
| `iphone_press_button` | `home`、`volume_up`、`volume_down`、`lock` |
| `iphone_list_apps` / `iphone_launch_app` / `iphone_terminate_app` | 管理 App：iPhone/iPad 用名字或 Bundle ID；安卓/鸿蒙用包名 |
| `iphone_open_url` | 打开链接或 URL Scheme |
| `iphone_wait_for` | 等某段文字出现（或用 `state: "disappeared"` 等它消失），代替反复截图 |
| `iphone_scroll_collect` | 一次调用里滑过一个列表、收集各行文字，或滑到某段文字出现为止 |
| `iphone_batch` | 一次执行最多 20 步，出错就停 |
| `iphone_list_devices` | 列出 USB 上接着的 iPhone/iPad、安卓、HarmonyOS NEXT，标出正在控制哪台 |
| `iphone_select_device` | 改为控制另一台，或改回自动选 |

设 `PHONE_USE_DEV_TOOLS=1` 增加 6 个仅限 iPhone/iPad 的[开发者工具](docs/tools.md#developer-tools-opt-in)（英文）：日志、崩溃报告、安装和卸载 App，以及 Web Inspector 的两个工具（列出网页、在网页里执行 JavaScript）。默认关闭，开启前先看[安全说明](SECURITY.md#developer-tools)（英文）。

操作类工具可以带 `then: "elements" | "screenshot"`，顺带返回操作后的界面。截图的像素就是点击坐标，agent 看到哪里就能点哪里。游戏、地图、视频自己绘制界面，没有元素树，只能看截图按坐标操作。完整参数见 [docs/tools.md](docs/tools.md)（英文）。

工具说明和结果、命令行输出、日志默认是简体中文；设 `PHONE_USE_LANG=en` 改成英文（见[配置](website/guide/configuration.md)）。

### 常用命令

| 命令 | 作用 |
| --- | --- |
| （不带命令） | 第一次是设置引导；设置好以后显示状态（后台服务没在运行时先启动它） |
| `setup [--reconfigure]` | 重新走一遍设置引导；`--reconfigure` 只改其中一项（语言、代理、后台服务、Apple ID、手机、自动解锁、通知、注册 MCP） |
| `service install\|uninstall\|start\|stop\|restart\|status` | 后台服务（macOS 是 launchd，Linux 是 systemd 用户服务） |
| `daemon` | 常驻守护进程；由后台服务运行，也可以手动启动 |
| `mcp [--url <控制台>]` | MCP 服务，由 AI 客户端拉起；加 `--url` 时转接到另一台机器的控制台 |
| `status` | 守护进程状态、描述文件还剩多久、最近日志 |
| `doctor` | 逐层诊断，每项失败都给出修复办法 |
| `login` | Apple ID 会话失效时重新登录（只有用 WebDriverAgent 的设备需要） |
| `sign` | 立即签名并安装 WebDriverAgent（同上） |
| `resign [--force]` | 快过期才重签 WebDriverAgent（或立即重签）（同上） |
| `passcode set\|clear` | 开启或关闭一台 iPhone/iPad 的自动解锁（密码按设备分开存） |
| `unlock-reset` | 自动解锁被停用后恢复（仅 iPhone/iPad） |
| `devices` / `select <UDID\|设备名\|auto>` | 列出接着的设备 / 切换控制哪一台 |
| `notify-test [事件]` | 发送测试通知 |
| `mcp-config` | 打印注册 MCP 的命令 |
| `wda-bridge [--port]` | 把 WebDriverAgent 桥接到 127.0.0.1 给别的工具用，用完就停（只用于 WebDriverAgent 设备） |
| `viewer [--port] [--lan]` | 控制台页面，地址 127.0.0.1:8200，要登录（`viewer token` 显示令牌和登录链接，可以加只读令牌）：实时画面可直接点击、滑动、输入，设备面板，还能把任务交给本机的 Claude Code 或 Codex 执行。`--lan` 对局域网开放（HTTPS），同一个端口上还有 MCP over HTTP（`/mcp`） |
| `task run [--url <控制台>] -- <命令>` | 给别的 agent 平台用的 AI 任务；`--url` 时手机在另一台机器上。`task list`、`pause`、`approve` 等查看和控制任务 |
| `viewer token [add <名字> [--read-only]\|list\|show <名字>\|remove <名字>]` | 控制台的登录令牌：显示 owner 的令牌，或者加有名字的、只读的令牌 |
| `service viewer install\|uninstall\|start\|stop\|restart` | 把控制台装成单独的后台服务 |
| `update [check\|apply\|policy\|unpin\|recover]` | 不带子命令：检查并安装更新；也可以分步做；`unpin` 解除安装时固定的版本（不会因此打开自动更新），`recover` 把中断的替换做完或退回 |
| `completions <shell>` | 生成 Bash、Zsh 或 Fish 的补全脚本 |

全部命令和参数见[命令行](website/guide/cli.md)。

运行 `phone-use update` 检查最新稳定版。有新版时，受管服务安装签名更新，Homebrew 安装通过原来的 tap 升级，Debian 软件包通过 apt 升级。版本已是最新时会直接提示。源码安装请按[源码升级说明](website/deploy/source.md#升级)操作。

只想检查版本，可打开 Viewer 的「关于与更新」，或运行 `phone-use update check --json`。受管服务可用 `phone-use update policy auto-patch` 开启空闲时自动安装签名补丁，用 `phone-use update policy notify` 改回只检查。升级前请阅读[更新日志](CHANGELOG.zh-CN.md)。

源码安装用 `phone-use service uninstall` 和 `cargo uninstall phone-use` 卸载，数据保留。设置在 `~/.config/phone-use/env`，由设置引导写好；手改后运行 `phone-use service restart`，见[配置说明](website/guide/configuration.md)。所有状态都在 `~/.local/share/phone-use`：Apple ID 会话和签名私钥、本机 HDC 密钥，开启自动解锁时还有锁屏密码。**要备份，不要提交或分享。**

## 文档

| | |
| --- | --- |
| 入门 | [什么是 Phone Use](website/guide/what-is-phone-use.md) · [限制](website/guide/what-is-phone-use.md#限制) · [快速开始](website/guide/getting-started.md) · [接入 AI 客户端](website/guide/mcp-clients.md) · [工具一览](website/guide/tools.md) |
| 使用 | [配置](website/guide/configuration.md) · [命令行](website/guide/cli.md) · [多台设备](website/guide/multi-device.md) · [通知](website/guide/notifications.md) · [自动解锁](website/guide/auto-unlock.md) · [控制台与远程使用](website/guide/remote.md) |
| 安装 | [安装](website/guide/getting-started.md#install) · [从源码编译](website/deploy/source.md) · [macOS](website/deploy/macos.md) · [数据与备份](website/deploy/backup.md) |
| 问题 | [常见问题](website/troubleshoot/faq.md) · [排错（英文）](docs/troubleshooting.md) · [Issues](https://github.com/trash-boy/phone-use/issues) |
| 安全 | [安全与隐私](website/guide/security.md) · [SECURITY.md](SECURITY.md)：存了什么、谁能访问、怎么报告漏洞 |
| 开发 | [贡献指南](CONTRIBUTING.md) · [架构](docs/architecture.md) · [关键取舍](docs/decisions.md) · [更新日志](CHANGELOG.zh-CN.md) |
| 许可证 | [THIRD_PARTY.md](THIRD_PARTY.md)：vendor 组件、版本和许可证 |

> [!WARNING]
> 这个工具能完全控制你的手机，agent 可能点到付款、删除、发送这类按钮，请在 MCP 客户端里保持工具调用确认。本项目与 Apple 无关；只在你自己的设备和账号上使用。开启自动解锁前请先读 [SECURITY.md](SECURITY.md)。

## 参与贡献

欢迎通过 [Issues](https://github.com/trash-boy/phone-use/issues) 反馈问题、提交 Pull Request，详见[贡献指南](CONTRIBUTING.md)。

## License

[MIT](LICENSE)。Phone Use 基于 [Derrors/iphone-control](https://github.com/Derrors/iphone-control)（MIT）；第三方组件见 [THIRD_PARTY.md](THIRD_PARTY.md)。
