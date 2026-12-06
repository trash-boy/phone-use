# 快速开始

本机路线支持 iPhone/iPad、安卓和 HarmonyOS NEXT。iPhone/iPad 装好程序、接上手机、运行 `phone-use`，跟着引导走完，大约 15 分钟；安卓和鸿蒙按下文直接启动守护进程。Linux 和 Mac 的步骤相同，Mac 的细节见 [macOS](../deploy/macos)。

## 准备

- 一台主机：Mac（Apple Silicon 或 Intel），或 Linux（x86_64、aarch64）
- 能传数据的线，以及 iPhone/iPad、安卓或 HarmonyOS NEXT 手机。iPhone/iPad：**推荐 iOS 27 及以上**：原生控制，手机上什么都不装，不用 Apple ID；iOS 17–26 也能用，经 WebDriverAgent
- iOS 26 及以下还要一个免费 Apple ID（建议专门注册一个），用来给 WebDriverAgent 签名
- iPhone/iPad 的准备和签名需要主机能访问苹果服务器和 GitHub；国内网络一般要配代理（引导里会问）

::: warning 一部手机只接一份
不要同时运行两份 phone-use 控制同一部手机。iPhone/iPad 不要与其他 usbmuxd 工具争用；鸿蒙的 HDC 接口由一个控制方独占；安卓共用本地 ADB server，可与 adb 工具共存。
:::

## 1. 安装 {#install}

以普通用户从本仓库编译，需要 Rust 1.89+ 和 C 编译器（见[从源码编译](../deploy/source)，Mac 细节见 [macOS](../deploy/macos)）：

```bash
cargo install --path apps/phone-use --locked
```

本仓库目前不发布 Release。发布者可通过 `packaging/` 生成签名安装器、Homebrew formula 和 Debian 软件包；仅使用提供 `phone-use` 的发行版。

iPhone/iPad 在 Linux 上请安装系统的 usbmuxd（`sudo apt install usbmuxd`，其他发行版使用对应的包管理器）。可选装 ffmpeg，让控制台使用 H.264 画面；macOS 无需另装。见[控制台的画面](./cli#viewer-picture)。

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

## 2. 启动并连接 {#first-run}

### 安卓 / HarmonyOS NEXT

设备设置引导目前只处理 iPhone/iPad；安卓和鸿蒙按上面的要求准备并接好手机后运行：

```bash
phone-use service install   # 安装并启动；不装服务时在另一个终端运行 phone-use daemon
phone-use devices
phone-use select android:<serial>   # 鸿蒙用 harmony:<serial>；替换为实际 ID
phone-use mcp-config        # 按输出注册 MCP 到 AI 客户端
```

接着运行 `phone-use status`、`phone-use doctor` 检查授权状态。MCP 工具名仍为 `iphone_*`。可用 `phone-use setup --reconfigure` 单独配置语言、代理、通知或注册 MCP；不要选择 iPhone/iPad 的设备设置和自动解锁。

### iPhone / iPad：设置引导

![首次设置流程：安装程序、接手机配对与开发者模式，按 iOS 版本分流至 iOS 27+ 原生控制或 iOS 17–26 WebDriverAgent，最后注册 MCP 到 AI 客户端](/diagrams/setup-flow-zh-light.svg){.light-only}
![首次设置流程：安装程序、接手机配对与开发者模式，按 iOS 版本分流至 iOS 27+ 原生控制或 iOS 17–26 WebDriverAgent，最后注册 MCP 到 AI 客户端](/diagrams/setup-flow-zh-dark.svg){.dark-only}

用数据线接上手机并解锁，然后在终端里运行：

```bash
phone-use
```

第一次运行时，它会在终端里一步步带你完成设置。已经做好的步骤会跳过；中途退出了，再运行 `phone-use` 会接着做。它要在终端里交互运行。

iOS 27 及以上的手机走原生控制，引导会跳过登录 Apple ID 和签名安装 WDA，下表标了「iOS 26 及以下」的步骤都不用做。

| 步骤 | 你要做的 |
|---|---|
| 语言 | 选中文或 English |
| 代理 | 需要的话填代理地址，例如 `http://127.0.0.1:7890` |
| 后台服务 | 还没装服务时，回车装成后台服务并启动 |
| 等待手机连接 | 解锁手机 |
| 配对 | 手机上弹出「要信任此电脑吗？」时点「信任」，输入锁屏密码 |
| 开发者模式 | 手机上：设置 → 隐私与安全性 → 开发者模式 → 打开 → 重新启动；重启解锁后在弹窗里点「打开」 |
| 登录 Apple ID（iOS 26 及以下） | 在终端里输入 Apple ID、密码和双重认证验证码 |
| 签名安装 WDA（iOS 26 及以下） | 保持手机解锁 |
| 等待手机准备好（iOS 27 及以上） | 保持手机解锁，通常几秒到半分钟 |
| 等待 WDA 启动（iOS 26 及以下） | 手机上：设置 → 通用 → VPN 与设备管理 → 信任你的 Apple ID（要联网）；如果弹出「为 XCTest 输入 iPhone 密码」，输入锁屏密码 |
| 自动解锁（可选） | 要的话输入锁屏密码，见[自动解锁](./auto-unlock) |
| 通知（可选） | 选 Bark 或 Telegram，填 key 或 token，会发一条测试通知，见[通知](./notifications) |
| 注册 MCP | 找到 Claude Code 或 Codex 时，回车注册到它 |

看到「完成」就好了。设置保存在 `~/.config/phone-use/env`，见[配置](./configuration#settings-file)。

::: tip 密码只在这里输入
Apple ID 密码和验证码只在这个终端里输入，不会保存到磁盘；保存的只是登录后的会话。
:::

以后再运行 `phone-use` 只显示状态；守护进程没在运行时会先启动它。要改设置，运行 `phone-use setup --reconfigure`，选要重新设置的那一项，见[命令行](./cli#setup)。

## 3. 试一下

开一个新的 Claude Code 或 Codex 会话，说：

> 用 iPhone 打开设置，看看 iOS 版本是多少。

agent 会调用 `iphone_launch_app`、`iphone_tap_element`、`iphone_screenshot` 等工具完成。其他客户端见[接入 AI 客户端](./mcp-clients)。

也可以在浏览器里看画面、直接操作手机，或把任务交给本机的 Claude Code、Codex 执行：

```bash
phone-use viewer          # 控制台，开在 http://127.0.0.1:8200
phone-use viewer token    # 另开一个终端：点开它打印的链接就登录了
```

控制台要先登录，本机也一样；登录一次记住 30 天。局域网访问、只读令牌、从别的机器用，见[控制台与远程使用](./remote)。

## 检查状态

```bash
phone-use status   # 当前状态、控制方式、最近日志
phone-use doctor   # 逐层诊断，每项失败都给出修复办法
```

遇到问题看[常见问题](../troubleshoot/faq)。

## 卸载

源码安装先运行 `phone-use service uninstall`，再运行 `cargo uninstall phone-use`。发行包可按以下方式卸载：

| 安装方式 | 卸载 |
|---|---|
| 签名安装器 | 用上面下载的脚本运行 `sh phone-use-install.sh --uninstall`，若安装时指定了前缀，传入相同的前缀 |
| Homebrew | `brew services stop phone-use`，再 `brew uninstall phone-use` |
| deb 包 | `systemctl --user disable --now phone-use`，再 `sudo apt remove phone-use` |

数据目录 `~/.local/share/phone-use`（Apple ID 会话、签名、本机 HDC 密钥、自动解锁密码）会留着，不需要的话自己删除；用过 WDA 的话，手机上的 WebDriverAgent 在手机上删除。
