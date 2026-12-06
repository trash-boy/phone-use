# 从源码编译

从本仓库编译本机命令 `phone-use`。本仓库目前不发布 Release。Mac 用户另见 [macOS](./macos)。

## 准备

- Rust 1.89 以上（[rustup](https://rustup.rs)）和 C 编译器
- Linux 上要系统的 usbmuxd（它由 udev 在插上手机时拉起）。守护进程不会自己启动 usbmuxd

## 编译安装

```bash
sudo apt install build-essential git usbmuxd     # 其他发行版用对应的包管理器
git clone https://github.com/trash-boy/phone-use && cd phone-use
cargo install --path apps/phone-use --locked   # 装到 ~/.cargo/bin/phone-use
```

## 运行

以普通用户运行，不要加 sudo。用数据线接上手机，然后：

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
