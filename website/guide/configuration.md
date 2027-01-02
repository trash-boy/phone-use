# 配置

全部通过环境变量配置，都可以不填。

## 设置文件 {#settings-file}

设置写在 `~/.config/phone-use/env`，一行一个 `KEY=value`，权限 0600（里面有通知密钥，不要提交、不要分享）。首次运行 `phone-use` 的引导和 `phone-use setup --reconfigure` 会替你写好；也可以照模板手改。模板是仓库的 `packaging/env.example`，安装时也放了一份：

- 一行命令安装：`~/.config/phone-use/env.example`
- Homebrew：`$(brew --prefix)/opt/phone-use/share/phone-use/env.example`
- deb 包：`/usr/share/doc/phone-use/env.example`

守护进程启动时读这个文件，其他命令（`login`、`notify-test`、`mcp-config`，以及 AI 客户端拉起的 `mcp`）启动时也读，不用先在 shell 里加载。环境里已经有的变量优先，所以命令行上临时设的值会盖过文件里的。

手改后重启守护进程才生效：

```bash
phone-use service restart
```

## 常用

### 基础与 MCP

| 变量 | 默认 | 含义 |
|---|---|---|
| `HTTP_PROXY` / `HTTPS_PROXY` | 直连 | 访问苹果、anisette、开发者镜像、推送通知用的代理 |
| `PHONE_USE_LANG` | `zh` | 界面语言：`zh` 或 `en`。工具说明和结果、命令行输出、日志、通知都按它。MCP 和命令行各自按自己的设置请求，守护进程按请求的语言回答；日志和通知按守护进程自己的设置。见下方说明 |
| `PHONE_USE_DEV_TOOLS` | 关 | 设为 `1` 时 MCP 服务多出仅限 iPhone/iPad 的[开发者工具](./tools#开发者工具-显式开启)：日志、崩溃报告、安装和卸载 App、Web Inspector（在网页和 WebView 里执行 JavaScript）。风险见[安全与隐私](./security)。见下方说明 |
| `PHONE_USE_LEGACY_TOOL_NAMES` | 关 | `1` 让本地及网关 MCP 优先列出已有的旧工具名；默认列出 `phone_*`。两种名称始终可作为输入，见[迁移说明](./mcp-clients#工具名迁移) |
| `PHONE_USE_INSTANCE` | 空 | 同 `--instance`：命令行和 MCP 服务用哪个命名实例（`instance add` 登记的，一台设备一个守护进程）；不设就是默认实例。`daemon`、`viewer` 不看它，只认命令行上的 `--instance`（默认实例的服务也会读到共用设置里的这一项） |

### 控制台与远程访问

| 变量 | 默认 | 含义 |
|---|---|---|
| `PHONE_USE_VIEWER_PORT` | `8200` | 控制台的端口，同 `viewer --port`（控制台服务也读它） |
| `PHONE_USE_CONSOLE_DIR` | 自动 | Viewer 控制台资源覆盖目录，同 `--console-dir`；发行版内嵌资源。未指定且没有内嵌资源时查找可执行文件旁的 `console/`，再查 `/usr/share/phone-use/console` |
| `PHONE_USE_VIEWER_LAN` | 关 | 设为 `1` 时控制台也对局域网开放，同 `viewer --lan`，局域网里用 HTTPS。和本机一样要令牌登录（`phone-use viewer token`） |
| `PHONE_USE_VIEWER_LAN_HOSTS` | 空 | `--lan` 时还认可的主机名，逗号分隔，同 `--lan-host` |
| `PHONE_USE_VIEWER_TLS` | `auto` | 控制台的 HTTPS，同 `--tls`：`auto` 在对局域网开放或给了证书时开启，`on`、`off`。本机的 `http://127.0.0.1` 一直能用 |
| `PHONE_USE_VIEWER_TLS_CERT`、`PHONE_USE_VIEWER_TLS_KEY` | 空 | 控制台用自己的证书和私钥（PEM），同 `--tls-cert`、`--tls-key`；不设就用本机生成的自签证书 |
| `PHONE_USE_VIEWER_MCP` | `on` | 控制台同一个端口上的 MCP over HTTP（`/mcp`），同 `--mcp`；`off` 关掉 |
| `PHONE_USE_VIEWER_CODEC` | `auto` | 控制台画面的编码：`auto` 在 iOS 27 及以上用手机自己的视频（HEVC），其余用 H.264（macOS 上直接用 VideoToolbox；Linux 上要装 ffmpeg），先试显卡编码；`device` 只用手机自己的视频，用不了时是 MJPEG；`mjpeg` 只用 MJPEG；也可以指定 `nvenc`、`vaapi`、`qsv`、`v4l2m2m`、`videotoolbox`、`x264`。`phone-use viewer` 启动时会显示用的是哪个，见[命令行](./cli#viewer-picture) |
| `PHONE_USE_VIEWER_QP` | `20` | H.264 的画质，1～51，越小越清晰、流量越大。`20` 正常使用看不出和原画的差别；`24` 约省三分之一流量，快速滚动时小字略糊 |
| `PHONE_USE_VIEWER_TOKEN` | 空 | 只在另一台机器上用：`mcp --url` 和 `task … --url`（`run`、`list`、`pause` 等所有子命令）登录那台机器的控制台用的令牌（那台机器上 `phone-use viewer token` 显示的）。不会传给 `task run` 启动的命令 |
| `PHONE_USE_URL` | 空 | 同 `--url`：另一台机器的控制台地址（`mcp`、`task`）。`task run --url` 给它启动的命令设好这一项；指向另一台机器时只接受 `https://` |
| `PHONE_USE_CA` | 空 | 同 `--ca`：信任这张证书（另一台机器 `viewer-tls/cert.pem` 的自签证书） |

### 设备与维护

| 变量 | 默认 | 含义 |
|---|---|---|
| `IPHONE_UDID` | 自动选 | 固定控制哪台设备：iOS 用 UDID，安卓用 `android:<serial>`，HarmonyOS NEXT 用 `harmony:<serial>`（命名实例也使用此 ID）。不设时自动选：正在控制的那台一直用到它断开；运行中可以用 `select` 命令或 `phone_select_device` 工具切换。设了就不能切换 |
| `RESIGN_MIN_DAYS` | `2` | 描述文件剩余不到几天时重签（仅 WDA 设备） |
| `RESIGN_CHECK_HOURS` | `6` | 每隔几小时检查一次；手机重新连上或切换设备后 1 分钟内也查一次（仅 WDA 设备） |
| `OFFLINE_ALERT_MIN` | `10` | 手机离线超过几分钟推送提醒，`0` 不提醒 |

MCP 服务由 AI 客户端拉起，注册时写进去的环境变量优先于设置文件。引导和 `phone-use mcp-config` 会把当时的 `PHONE_USE_LANG=en`、`PHONE_USE_DEV_TOOLS=1`、`PHONE_USE_LEGACY_TOOL_NAMES=1` 写进注册命令，所以改了这些项以后要重新注册：运行 `phone-use setup --reconfigure` 选「注册 MCP」，再开一个新的会话。

用 JSON 配置的客户端见[接入 AI 客户端](./mcp-clients#claude-desktop、cursor-等)。

通知相关的变量见[通知](./notifications)。

## 高级

| 变量 | 含义 |
|---|---|
| `PHONE_USE_ANISETTE_URL` | 自建 anisette 服务地址（默认用公共的第三方服务，见[安全与隐私](./security)） |
| `PHONE_USE_DDI_URL` | 开发者镜像的下载地址，默认社区维护的镜像仓库。iOS 17–18 的经典个性化镜像从同级的 `Xcode_iOS_DDI_Personalized` 下载 |
| `PHONE_USE_DDI_DIR` | 自己从 Xcode 提取的开发者镜像目录。设了就不下载，也不会删里面的文件；缺文件时报错说明缺哪个。iOS 17–18 要经典个性化镜像（`BuildManifest.plist`、`Image.dmg`、`Image.dmg.trustcache`）。不设时用数据目录下的 `ddi/` 缓存（iOS 17–18 是 `ddi/personalized/`），连续 3 次挂载失败后清掉重新下载 |
| `PHONE_USE_IOS_BACKEND` | iOS 27 及以上的手机怎么控制。`auto`（默认）和 `native`：原生，不用 WDA，经 HID 点按、无障碍服务读界面、剪贴板输入；`wda`：仍用 WDA。iOS 26 及以下总是用 WDA |
| `PHONE_USE_WDA_UNSIGNED` | 未签名 WDA 的路径。默认是数据目录的 `wda/WDA-unsigned.ipa`，第一次签名前下载。自己指定的路径不会下载 |
| `PHONE_USE_APPLE_ACCOUNT_DIR` | 仅浏览器网关：用一个已登录的账号目录（例如 v1 的 `<数据目录>/account`）为所有访问账号签 WDA，不用在网页上再登录 Apple ID |
| `SCREEN_W` / `SCREEN_H` | HID 后备路线换算坐标用的屏幕尺寸（点）：WDA 不可用、又没有这台设备的尺寸记录时才用，比如 WDA 从没连上过，或切到记录里没有尺寸的设备。不分设备，接多台时要小心 |
| `PHONE_USE_LOG` | 日志级别，例如 `info,phone_use_ios_wda::http=debug` 记录每个 WDA 请求的耗时 |
| `PHONE_USE_FFMPEG` | ffmpeg 的路径（控制台的 H.264 画面；macOS 上只是 VideoToolbox 的备用）。默认在 `PATH` 里找，macOS 上还会找 Homebrew 的位置 |

## 目录和控制接口

一般不用改。要改时写进[设置文件](#settings-file)，不能写成空值：守护进程、命令行和 MCP 都要用同样的值。MCP 的注册命令里带着 `--socket`，改了 `PHONE_USE_SOCKET` 要重新注册（`setup --reconfigure` 选「注册 MCP」）。

| 变量 | 默认 | 含义 |
|---|---|---|
| `PHONE_USE_DATA_DIR` | root：`/var/lib/phone-use`<br>普通用户：`$XDG_DATA_HOME/phone-use`，没设时 `~/.local/share/phone-use` | 数据目录，同命令行的 `--data-dir` |
| `PHONE_USE_SOCKET` | root：`/run/phone-use/ctl.sock`<br>普通用户：`$XDG_RUNTIME_DIR/phone-use/ctl.sock`，没有这个变量时（macOS）放在数据目录里 | 守护进程的控制接口，同命令行的 `--socket` |
| `XDG_DATA_HOME` / `XDG_RUNTIME_DIR` | 系统设置 | 不是本项目的变量，只影响普通用户时上面两项的默认位置 |

### 本机 Docker 配置

设置 `PHONE_USE_WIFI_ONLY=1` 后，守护进程只发现局域网设备，跳过 USB 和 usbmuxd（包括旧版 Network 设备）。该设置优先于 `PHONE_USE_MANAGE_USBMUXD`。Linux/NAS 部署请同时使用[无线 Compose 配置](https://github.com/trash-boy/phone-use/blob/main/deploy/compose.wifi.yaml)移除 USB 挂载。

本机 Docker 镜像设置 `PHONE_USE_MANAGE_USBMUXD=1`，由守护进程管理容器内的 usbmuxd。`PHONE_USE_USBMUXD_BIN` 指定其可执行文件（默认 `usbmuxd`）。宿主机安装使用系统的 usbmuxd 服务。浏览器网关的配置见 [网关 README](https://github.com/trash-boy/phone-use/blob/main/console/README.md)。

已有设置仍兼容旧的 `ICTL_` 前缀。优先顺序为命令行参数、进程环境、命名实例文件、共用设置文件。同一来源中新名优先，显式空值也不会回退到旧名。旧网关的本机程序路径设置已不再使用。

Android: `adb start-server`；本地 ADB server 地址为 `127.0.0.1:5037`，端口可用 `ANDROID_ADB_SERVER_PORT` 修改。

## 本机平台设置

`phone-use devices` / `phone_list_devices` 列出全部平台。可在本设置文件中设 `IPHONE_UDID=android:<serial>` 或 `IPHONE_UDID=harmony:<serial>` 后重启服务，固定控制一台。安卓需安装 Android platform-tools、运行 `adb start-server`、打开 USB 调试并接受 RSA 提示；本地 ADB server 与其他 adb 工具共用。

HarmonyOS NEXT 不用安装 `hdc` 或 DevEco；打开 USB 调试并在首次连接时点「允许 USB 调试」。本机密钥在数据目录的 `hdc/` 中，与浏览器的密钥分开。Linux 需 `70-phone-use-hdc.rules`（Debian 包安装，签名安装器打印手动安装命令；源码安装方法见[快速开始](./getting-started)）。本机守护进程占用 HDC 接口期间，浏览器路线、hdc 和 DevEco 不能用同一台手机。

签名/WDA、自动解锁、Web Inspector、App 日志、崩溃报告、安装/卸载 App 仅支持 iPhone/iPad。

## 网关容量与超时

独立网关和嵌入控制台在启动时读取以下环境变量。数值必须为正整数。

| 变量 | 默认 | 最大 | 用途 |
|---|---:|---:|---|
| `PHONE_USE_MAX_SESSIONS` | 32 | 1024 | 同时在线的网关会话数 |
| `PHONE_USE_QUEUE_DEPTH` | 256 | 4096 | 每个会话的队列长度 |
| `PHONE_USE_REPLY_CACHE` | 256 | 4096 | 每个会话可缓存的命令结果数 |
| `PHONE_USE_COMMAND_ID_LIMIT` | 1000000 | 10000000 | 每个会话保留的命令 ID 数量上限，达到时需重新连接 |
| `PHONE_USE_DEVICE_TIMEOUT_SECS` | 45 | 600 | 设备回执等待时间（秒），不延长动作有效期 |
| `PHONE_USE_TASK_TIMEOUT_SECS` | 1800 | 86400 | 单次网关模型任务时限（秒） |
