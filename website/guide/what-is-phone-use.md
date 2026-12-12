# 什么是 Phone Use？

Phone Use 让 AI agent 操作真实的 iPhone、安卓和鸿蒙手机，三个平台在一个网关、一套协议后面，用同一套 MCP 工具。接手机有两条路线：

| 路线 | 运行位置 | 手机 | 适用场景 |
| --- | --- | --- | --- |
| **浏览器路线** | 手机旁的 Chrome 或 Edge 标签页，连接网关 | iPhone / iPad、安卓、HarmonyOS NEXT | 远程 AI、交互式使用 |
| **本机路线**（`phone-use`） | 手机所接的 Linux 或 Mac 上的常驻守护进程 | iPhone / iPad、安卓、HarmonyOS NEXT | 单机、无人值守，本机 AI 客户端经 stdio 接入 |

本页以下内容介绍本机路线。浏览器路线见 [browser-control/README.md](https://github.com/trash-boy/phone-use/blob/main/browser-control/README.md)。

Phone Use 由 [Phone Use 仓库](https://github.com/trash-boy/phone-use)独立维护，源自 [Derrors/iphone-control](https://github.com/Derrors/iphone-control)（MIT）。

## 本机路线：phone-use

phone-use 让 AI agent（例如 Claude）操作一台用数据线接在 Linux 主机或 Mac 上的真实 iPhone/iPad、安卓或 HarmonyOS NEXT 手机：看屏幕、点按钮、输入文字、打开 App，就像人拿着手机一样。

它以 [MCP](https://modelcontextprotocol.io)（Model Context Protocol）工具的形式提供能力，支持 MCP 的客户端（Claude Code、Claude Desktop、Cursor 等）都能直接用。

核心是设备控制：一个常驻守护进程独占手机，不开浏览器的控制台也一直提供服务。控制台和远程接入都是可选的，见[控制台与远程使用](./remote)。

## 能用来做什么

- 让 agent 在手机上完成任务：查信息、填表、改设置、玩游戏。
- 在真机上测试自己的 App 或网页；用 Linux 主机就行，不需要 Mac。
- 把一台闲置 iPhone 变成可以远程脚本化的设备。
- 在浏览器的控制台里看画面、直接操作，或把任务交给本机的 Claude Code、Codex，每一步都能暂停、接管、确认；局域网和别的机器也能用，见[控制台与远程使用](./remote)。

## 怎么工作

![架构：AI 客户端经 stdio 调用 phone-use mcp，可选的控制台经 HTTPS 服务浏览器和远程 agent，两者都经 Unix socket 交给守护进程。守护进程是核心：经 USB 操作 iPhone 或 iPad，iOS 27 起用原生控制，iOS 17–26 用 WebDriverAgent，控制台关着也照常运行](/architecture-zh-light.svg){.light-only}
![架构：AI 客户端经 stdio 调用 phone-use mcp，可选的控制台经 HTTPS 服务浏览器和远程 agent，两者都经 Unix socket 交给守护进程。守护进程是核心：经 USB 操作 iPhone 或 iPad，iOS 27 起用原生控制，iOS 17–26 用 WebDriverAgent，控制台关着也照常运行](/architecture-zh-dark.svg){.dark-only}

- **守护进程**常驻：iPhone/iPad 经系统 `usbmuxd` 配对、挂载开发者镜像、建立隧道，再按 iOS 版本选择控制路线；安卓经本地 ADB server；HarmonyOS NEXT 经原生 USB HDC。
- **MCP 服务**由 AI 客户端按需拉起，只是无状态薄客户端，将工具调用转给守护进程。

### iPhone/iPad 的两条控制路线对比

| 维度 | iOS 27 及以上：原生控制（默认推荐） | iOS 17–26：WebDriverAgent |
|---|---|---|
| 手机端安装 | **免安装**，直接调用系统无障碍、HID 与 CoreDevice | 需在手机上签名安装 [WebDriverAgent](https://github.com/appium/WebDriverAgent) |
| Apple ID 与签名 | **不需要** | 需免费 Apple ID，7 天到期前自动重签 |
| 重启后操作 | 仅需人工解锁一次（BFU） | 除 BFU 解锁外，首次启用 UI 自动化需再输一次密码 |
| 就绪速度 | 几秒至半分钟 | 首次冷启动 10～60 秒；后台常驻切回几秒接管 |
| 控制台画面 | 手机硬件 HEVC（~60 fps，本机零编码） | WDA MJPEG → 本机 H.264（macOS 免 ffmpeg） |
| 切换方式 | 设 `ICTL_IOS_BACKEND=wda` 可切回 WDA（期间 WDA 不可用时有 HID 后备） | 固定使用 WDA，持续维护 |

## 兼容性

| | |
|---|---|
| 主机 | Linux，x86_64 或 arm64：一行命令安装、Homebrew 或 deb 包（Debian 12+、Ubuntu 22.04+），iPhone/iPad 要系统的 usbmuxd；也可以用 Rust 1.89+ 从源码编译<br>macOS 11 及以上，Apple Silicon 或 Intel（Intel 的包从 0.2.14 起提供）：一行命令安装或 Homebrew，也可以从源码编译，见 [macOS](../deploy/macos)<br>不支持 Windows |
| 手机 | iPhone 或 iPad，iOS 17 及以上（推荐 iOS 27+ 原生控制；iOS 17–26 经 WDA）；安卓；HarmonyOS NEXT |
| 已在真机验证 | iPhone 15 Pro Max，iOS 27.2.1，原生控制（Linux）<br>iPhone 15 Pro Max，iOS 27.0.1，WDA（Linux、macOS）<br>iPhone 12 mini，iOS 26.4.1（Linux）<br>iPad mini 5，iOS 26.6.1 / 26.7.3（Linux） |
| 账号 | iOS 27 及以上（原生控制）不需要；iOS 26 及以下要一个免费 Apple ID，建议专门注册一个 |

其他机型和 iOS 版本应该也能用，但还没测过，欢迎[反馈](https://github.com/trash-boy/phone-use/issues)。

::: tip 输出语言
命令行、`doctor` 的输出和 MCP 工具返回的文字默认是简体中文，设 `PHONE_USE_LANG=en` 切换英文，见[配置](./configuration)。
:::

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

`phone-use devices` 和 MCP 工具 `phone_list_devices` 列出三个平台的设备。iPhone/iPad 仍用 UDID，安卓用 `android:<serial>`，HarmonyOS NEXT 用 `harmony:<serial>`。用 `phone-use select android:<serial>`、`phone-use select harmony:<serial>` 或 `phone_select_device` 切换。也可在 `~/.config/phone-use/env` 中设 `IPHONE_UDID=android:<serial>` 或 `IPHONE_UDID=harmony:<serial>`，然后重启服务来固定设备。各平台沿用这个变量名；固定后不能切换。

签名/WDA、自动解锁、Web Inspector、App 日志、崩溃报告、安装/卸载 App **仅支持 iPhone/iPad**。安卓和鸿蒙共用屏幕、输入和 App 操作的 `phone_*` MCP 工具名。

完整启动步骤见[快速开始](./getting-started)，设备设置引导目前仅适用于 iPhone/iPad。

## 限制

**需要你在手机上操作**

- 不绕过任何 iOS 安全机制：信任电脑、打开开发者模式，都需要你在手机上亲自操作一次；用 WDA 时还要信任开发者证书、启用 UI 自动化。
- 手机重启后，第一次解锁（BFU）必须人工完成，这是 iOS 的要求；用 WDA 时还要再输一次密码允许 UI 自动化。

**使用**

- 一台主机可以接多个平台的设备，但一个守护进程同一时间只控制一台，见[多台设备](./multi-device)。不要让两份 phone-use 或其他基于 usbmuxd 的工具连同一台。
- 游戏、地图、视频这类界面没有元素树，agent 只能看截图按坐标操作。
- 原生控制（iOS 27 及以上）：屏幕外的列表行读不到，要先滑到才找得到；输入文字一律经剪贴板粘贴，守护进程会自动点「允许粘贴」，输完还原剪贴板。
- iOS 26 及以下全部经 WebDriverAgent 操作，没有 HID 后备，WDA 重启期间操作会失败。
- 用 WDA 时：免费 Apple ID 的描述文件 7 天有效。重签是自动的，但 Apple ID 会话失效后要运行 `login` 重新登录。
- 用 WDA 时，登录 Apple ID 默认用公共的第三方 anisette 服务，可以设 `ICTL_ANISETTE_URL` 换成自建服务，见[配置](./configuration)。

**macOS**

- Intel Mac 的包从 0.2.14 起提供，是在 Apple Silicon 上交叉编译的，只在 Rosetta 下跑过测试，还没在真正的 Intel Mac 上用过。
- 预编译二进制没有经过苹果公证，用浏览器下载的要先去掉隔离标记。
- 手机的充电上限要改成 100%，开着「80% 上限」时 USB 大约每分钟断开一次。

和 Linux 的其他区别见 [macOS 已知差异](../deploy/macos#已知差异)。

下一步：[快速开始](./getting-started)。
