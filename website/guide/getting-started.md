# 快速开始

装好程序、接上手机、运行 `phone-use`，跟着引导走完，大约 15 分钟。Linux 和 Mac 的步骤相同，Mac 的细节见 [macOS](../deploy/macos)。

## 准备

- 一台主机：Mac（Apple Silicon 或 Intel），或 Linux（x86_64、aarch64）
- iPhone 或 iPad 和能传数据的线。**推荐 iOS 27 及以上**：原生控制，手机上什么都不装，不用 Apple ID；iOS 17–26 也能用，经 WebDriverAgent
- iOS 26 及以下还要一个免费 Apple ID（建议专门注册一个），用来给 WebDriverAgent 签名
- 主机能访问苹果服务器和 GitHub；国内网络一般要配代理（引导里会问）

::: warning 一部手机只接一份
不要同时运行两份 phone-use，或其他基于 usbmuxd 的工具（go-ios、pymobiledevice3 等）连同一部手机。
:::

## 1. 安装 {#install}

以普通用户从本仓库编译，需要 Rust 1.89+ 和 C 编译器（见[从源码编译](../deploy/source)，Mac 细节见 [macOS](../deploy/macos)）：

```bash
cargo install --path apps/phone-use --locked
```

本仓库目前不发布 Release。发布者可通过 `packaging/` 生成签名安装器、Homebrew formula 和 Debian 软件包；仅使用提供 `phone-use` 的发行版。

Linux 上请安装系统的 usbmuxd（`sudo apt install usbmuxd`，其他发行版使用对应的包管理器）。可选装 ffmpeg，让控制台使用 H.264 画面；macOS 无需另装。见[控制台的画面](./cli#viewer-picture)。

## 2. 接上手机，运行 phone-use {#first-run}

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
phone-use status   # 当前状态、控制方式（原生或 WDA）、最近日志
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

数据目录 `~/.local/share/phone-use`（Apple ID 会话、签名、自动解锁密码）会留着，不需要的话自己删除；用过 WDA 的话，手机上的 WebDriverAgent 在手机上删除。
