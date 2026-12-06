# 从源码编译

从本仓库编译本机命令 `phone-use`。本仓库目前不发布 Release。Mac 用户另见 [macOS](./macos)。

## 准备

- Rust 1.89 以上（[rustup](https://rustup.rs)）和 C 编译器
- iPhone/iPad 在 Linux 上要系统的 usbmuxd（它由 udev 在插上手机时拉起）。守护进程不会自己启动 usbmuxd

## 编译安装

```bash
sudo apt install build-essential git usbmuxd     # 其他发行版用对应的包管理器
git clone https://github.com/trash-boy/phone-use && cd phone-use
cargo install --path apps/phone-use --locked   # 装到 ~/.cargo/bin/phone-use
```

## 平台准备

安卓需 Android platform-tools（`adb`）：运行 `adb start-server`，打开 USB 调试并接受手机的 RSA 提示。HarmonyOS NEXT 经原生 USB HDC，不需 hdc 或 DevEco；打开 USB 调试并点「允许 USB 调试」，本机与浏览器密钥分开。Linux 的源码安装还需安装 udev 规则，重载后重新插拔手机：

```bash
sudo install -m 644 packaging/70-phone-use-hdc.rules /etc/udev/rules.d/70-phone-use-hdc.rules
sudo udevadm control --reload-rules
```

Debian 包会安装这条规则，签名安装器会放好文件并打印上述提权安装步骤。macOS 不需要规则。鸿蒙的 HDC 接口由一个控制方独占，需先关闭浏览器路线、hdc、DevEco 的连接；安卓共用 ADB server，可与 adb 工具共存。

## 运行

以普通用户运行，不要加 sudo。iPhone/iPad 用数据线接上，然后：

```bash
phone-use
```

第一次运行是设置引导，和安装包装的一样，见[快速开始](../guide/getting-started#first-run)。其中「后台服务」一步会装好 systemd 用户服务（`~/.config/systemd/user/phone-use.service`，读取 `~/.config/phone-use/env`），之后登录就自动启动守护进程。以后也可以单独装：

```bash
phone-use service install
sudo loginctl enable-linger "$USER"   # 不登录也随开机启动
```

开发时也可以不装服务，在一个终端里前台运行守护进程，日志直接打印在这里：

```bash
phone-use daemon
```

安卓/鸿蒙请跳过 iPhone/iPad 的设备设置引导，直接运行 `phone-use service install` 或前台 `phone-use daemon`，再用 `phone-use devices`、`phone-use select android:<serial>`（鸿蒙用 `harmony:<serial>`）选择设备，`phone-use mcp-config` 打印 MCP 注册命令。详见[快速开始](../guide/getting-started)。

每个命令启动时都会读 `~/.config/phone-use/env`，环境里已经有的变量优先，见[配置](../guide/configuration#settings-file)。

::: warning
- 守护进程、命令行和 MCP 要用同一个用户运行。
- 一部手机只接一份：不要同时运行两份 phone-use（比如装了服务又前台运行一个），或其他基于 usbmuxd 的工具（go-ios、pymobiledevice3 等）。
:::

## 升级

升级前先看[更新日志](https://github.com/Derrors/iphone-control/blob/main/CHANGELOG.zh-CN.md)里的升级注意事项。

```bash
git pull && cargo install --path apps/phone-use --locked
phone-use service restart
```

## 卸载

```bash
phone-use service uninstall    # 停止并移除后台服务
cargo uninstall phone-use
```

数据目录 `~/.local/share/phone-use` 和设置 `~/.config/phone-use` 会保留，见[数据与备份](./backup)。
