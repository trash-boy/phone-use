# Phone Use

**用 AI 通过 MCP 操作 iPhone、iPad、安卓和 HarmonyOS NEXT 真机，也可以在同一个网页控制台手动操作。** 查看界面、测试应用流程，遇到需要本人处理的步骤就接管。

[English](README.md) · **简体中文**

**[快速开始](#快速开始)** · **[下载](https://github.com/trash-boy/phone-use/releases)** · **[文档](#文档索引)** · [设备要求](#支持设备与环境要求) · [MCP 工具](#mcp-工具与命令行) · [架构](#架构与可靠性)

> **第一次试用。**「列出已连接的手机。在我选中的那台上打开设置，告诉我屏幕上显示的系统版本。」

<p align="center">
  <img src="docs/images/demo-stopwatch.webp" alt="iPhone 13 真机录制：通过 Phone Use 控制台启动秒表，画面实时计时，随后停止。" width="780"><br>
  <sub>真机实录：iPhone 13（iOS 26.3.1）通过 USB 接入 Phone Use，控制台启动并停止秒表。</sub>
</p>

## 为什么选 Phone Use？

- **多种真机共用界面和工具。** iOS、安卓和 HarmonyOS NEXT 共用网页控制台和核心 `phone_*` 工具。具体能力取决于设备和连接方式。
- **既能查元素，也能看画面。** 界面提供控件信息时，可按文字或 ID 查找。遇到画布、地图等元素信息较少的界面，可用截图、局部放大和坐标操作。
- **操作后直接看结果。** 用 `then=elements` 或 `then=screenshot` 在同一次调用中回读界面。送达状态为 `unknown` 时，先看手机再决定下一步。Phone Use 会明确返回该状态，不会盲目重发。
- **可以换客户端，也可以自己操作。** Claude Code、Codex、Cursor 等 MCP 客户端使用同一套工具。可暂停或接管本机托管任务。网关 MCP 客户端可用 `phone_request_human_takeover` 请求交接。手动操作和外部 MCP 无需配置内置模型。

## 快速开始

| 路线 | 适用场景 |
| --- | --- |
| **本机守护进程** | 在连接手机的 Mac 或 Linux 上安装 `phone-use`，接入本地 MCP，或打开 Viewer 在网页上手动操作。 |
| **守护进程 + 独立网关** | 保留本机连接，用 `phone-use node` 接入网关，供远程控制台和 HTTP MCP 使用。 |
| **WebUSB + 独立网关** | 将手机插到运行 Chrome 或 Edge 的电脑上。浏览器直接处理 USB，电脑上无需运行 Phone Use 守护进程。 |

### 1. 在 macOS 或 Linux 本机运行

到 [GitHub Releases](https://github.com/trash-boy/phone-use/releases) 下载对应平台的稳定版压缩包。解压后将 `phone-use` 放到 PATH 中。Debian 12+ 或 Ubuntu 22.04+ 也可以用 `sudo apt install ./phone-use_VERSION_ARCH.deb` 安装，替换为下载的文件名。压缩包支持 macOS 11+（Apple Silicon 或 Intel）及 Linux glibc 2.35+（x86_64 或 aarch64）。发布页提供 SHA-256 校验和；从 v0.6.0 开始，原生包内置 Viewer 控制台。

1. **用数据线连接手机。** iPhone/iPad 解锁后运行 `phone-use setup`，按提示配对、打开开发者模式。iOS 17–26 还需按提示签名 WDA。Linux 上 USB 连接需系统 `usbmuxd`。免插线配对见下方「Wi-Fi 无线控制」。
2. **安卓或 HarmonyOS NEXT** 打开 USB 调试并在手机上授权。安卓先安装 platform-tools，再运行 `adb start-server`。运行 `phone-use service install`，再用 `phone-use devices` 查看设备、用 `phone-use select <设备 ID>` 选择。
3. **打开控制台或连接 MCP。** 运行 `phone-use viewer`，再在另一个终端运行 `phone-use viewer token` 获取登录链接。接入本机 AI 客户端时，用 `phone-use mcp-config` 打印 stdio 命令或路径。连好后试试上面的「查看系统版本」。找不到设备时，运行 `phone-use status` 或 `phone-use doctor`。

<details>
<summary>本机 stdio、Viewer HTTP 与源码安装</summary>

- **本机 stdio。** 使用 `phone-use mcp-config` 打印的命令，形如 `/absolute/path/phone-use --socket /actual/ctl.sock mcp --local`。输出是 Claude Code 的注册命令，Codex、Cursor 等 stdio 客户端可用相同的程序路径与参数。引导也可以注册已安装的 Claude Code 和 Codex。见 [MCP 客户端配置示例](website/guide/mcp-clients.md)。
- **Viewer HTTP。** 本机地址为 `http://127.0.0.1:8200`，访问 `/` 会跳转到 `/console/`。Viewer 宿主的 Streamable HTTP `/mcp` 使用 `phone-use viewer token` 提供的 Viewer Bearer 令牌。嵌入网关的路由位于 `/console/` 下，包括 `/console/mcp` 和 `/console/api/*`，沿用 Viewer 登录和网关会话权限。`viewer --lan` 提供局域网 HTTPS。另一台电脑上的 stdio 客户端可设置 `PHONE_USE_VIEWER_TOKEN`，用 `phone-use mcp --url https://HOST:8200 --ca cert.pem` 连到使用自签证书的 Viewer。见 [Viewer 控制台](docs/viewer-console.md)。
- **本机服务与配置。** 可前台运行 `phone-use daemon`，或用 launchd/systemd 用户服务常驻。修改 `~/.config/phone-use/env` 后运行 `phone-use service restart`。见 [配置](website/guide/configuration.md)与[命名实例](website/guide/instances.md)。
- **源码安装。** 在仓库根目录用 C 编译器和[固定的 Rust 工具链](rust-toolchain.toml)运行 `cargo install --path apps/cli --locked`（workspace 最低 Rust 1.89）。要使用控制台，先在 `console` 运行 `npm ci && npm run build`，再回到根目录运行 `phone-use viewer --console-dir console/dist`。见[原生构建依赖](website/deploy/source.md)和 [WASM 构建要求](docs/viewer-console.md)。

</details>

### 2. 把守护进程接入独立网关

使用已有的独立网关，或按下文启动 GHCR 镜像。启动守护进程并选中手机后，把 `CONTROL_ACCESS_TOKEN` 设为网关的控制令牌，在连接手机的电脑上运行：

```bash
phone-use node --gateway https://phones.example.com
```

保持 node 运行。它跟随守护进程当前选中的设备，转发工具请求和截图等结果，控制台预览使用截图。然后打开网关控制台或连接网关的 HTTP MCP。见 [node 接入说明](docs/v2-browser-stack.md#connect-this-machines-phones-to-a-gateway)。

### 3. 用 Chrome 或 Edge 通过 WebUSB 直连

在连接手机的电脑上打开独立网关控制台。登录后选择平台，插上数据线，在浏览器和手机上授权。保持标签页打开，并按[设备要求](#支持设备与环境要求)完成准备。

<details>
<summary>启动独立网关、配置安全连接与 HTTP MCP</summary>

- **发布镜像。** 版本标签工作流发布 Linux amd64 独立网关镜像。在 `gateway.env` 中设置 `CONTROL_ACCESS_TOKEN`、`PUBLIC_BASE_URL` 和 `ALLOWED_ORIGINS`，并用发布说明里的标签替换下方的占位符。

  ```bash
  docker run --rm -p 127.0.0.1:8787:8787 --env-file gateway.env \
    -v phone-use-gateway:/app/.runtime ghcr.io/trash-boy/phone-use:RELEASE_TAG
  ```

  HTTPS 代理转发页面和资源时去掉 `/iphone/` 前缀，API、MCP 和 WebSocket 仍走来源的根路径。通过 `/iphone/` 打开控制台。见[浏览器部署](console/README.md#linux-部署)。

- **本机源码构建。** 在 `console` 中将 `.env.example` 复制为 `.env`，将 `CONTROL_ACCESS_TOKEN` 改为足够长的随机值。本机回环 HTTP 还需在 `.env` 中加上 `GATEWAY_COOKIE_SECURE=0`。运行 `docker compose up --build -d`，打开 `http://127.0.0.1:8787`。
- **WebUSB 与远程访问。** Chrome/Edge 需要 HTTPS 或 localhost。远程访问时，控制台、API 和 WebSocket 使用同一 HTTPS 来源，并设置对应的 `PUBLIC_BASE_URL` 和 `ALLOWED_ORIGINS`。手机仍插在运行浏览器的电脑上。见[网关鉴权与部署](deploy/README.md#gateway-authentication)。
- **网关 MCP。** 客户端选择 Streamable HTTP。独立网关根路径的 `/mcp` 用请求头 `Authorization: Bearer <CONTROL_ACCESS_TOKEN>` 访问设备池。只共享一台手机时，从控制台复制 `/api/sessions/{id}/mcp` 地址和会话 Bearer 令牌。会话结束后，此授权失效。
- **按需配置网关 AI。** 手动操作和外部 MCP 无需配置网关模型。要在独立网关的控制台内发起 AI 任务，可配置 [Rust 宿主机桥接](deploy/README.md#host-planning-bridge)调用 Claude Code 或 Codex，也可接入 OpenAI 兼容接口。Viewer 的本机 Agent 任务使用宿主机上已安装并登录的客户端。见[模型配置](console/README.md#环境变量)。

</details>

## 你可以让 AI 帮你做什么？

- **测试应用流程。**「在测试版里找一件商品，加入购物车，截取结算页，然后在付款前停下。」
- **反复跑冒烟测试。**「启动测试版，等首页出现，打开设置并确认能看到构建号。失败时报告具体步骤并附截图。」不同构建可复用同一组检查。也可用 `phone_batch` 预先校验并按顺序执行最多 20 步，失败即停。
- **需要时亲自操作。**「检查这个流程。登录需要验证码时请我接管，交还后先重新看一眼当前界面。」

## 支持设备与环境要求

| 设备 | 浏览器路线 | 本机路线 |
| --- | --- | --- |
| iPhone / iPad，iOS 27+ | 原生 HID/无障碍控制，无需为原生控制登录 Apple ID 或签名 WDA | Wi-Fi 可用 RemotePairing，Linux USB 连接需系统 `usbmuxd` |
| iPhone / iPad，iOS 17–26 | 信任与配对、开发者模式、Apple ID 和签名后的 WDA | RemotePairing 或 USB 均需开发者模式和签名后的 WDA，Linux USB 连接需系统 `usbmuxd` |
| Android 8+ | shell v2、USB 调试、浏览器 RSA 授权 | platform-tools、运行中的本地 ADB server、USB 或无线调试授权 |
| HarmonyOS NEXT / OpenHarmony | USB 调试和 HDC 授权 | 内置 USB 或 TCP HDC，需设备授权，无需主机 `hdc` 或 DevEco Studio |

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

**Android 本机解锁。** 选中已授权 ADB 的设备后，运行 `phone-use android-unlock`，或用 `phone-use task run --android-unlock -- <命令>` 在任务开始前自动亮屏并请求系统解锁。Android 允许直接解锁时会自动继续。macOS 用户可选用 `phone-use android-pattern set` 在本机钥匙串按设备配置九宫格。需要本人验证时默认最多等 30 秒。详见[自动解锁与停用规则](website/guide/auto-unlock.md)。

**平台能力。** 签名、保存密码自动解锁、应用安装/卸载、日志、崩溃报告和 Web Inspector 仅支持 iOS。鸿蒙预览使用截图。Android 浏览器输入走 scrcpy 剪贴板粘贴。本机非 ASCII 输入需当前启用 ADBKeyBoard 输入法。

密码框、受保护画面和不可访问的控件会限制观察能力。坐标以最近一次观察的截图几何信息为准；旋转后原坐标可能失效。

</details>

## Wi-Fi 无线控制（免 USB 数据线）

在另一个终端运行 `phone-use daemon`，或保持本机服务运行。让手机和电脑处在同一可信网段，把下文示例中的地址和端口换成手机实际显示的值。不要把调试端口暴露到公网。浏览器直接连接 WebUSB 时仍需数据线。

### Android

安装 Android platform-tools，运行 `adb start-server` 启动本地 ADB 服务。Android 11+ 打开「开发者选项 → 无线调试」，运行 `phone-use wifi pair --qr`。在手机上选择「使用二维码配对设备」，在 120 秒内扫描终端二维码即可完成配对、连接和保存。需要更多时间可加 `--timeout 180`。

连接端口随机变化后，守护进程通过 `_adb-tls-connect._tcp` 查找与已保存序列号匹配的端点，连接并核验设备身份后更新地址。序列号未知或冲突时，用 `phone-use doctor` 排查，再用当前连接端口手动重连。

也可以选择「使用配对码配对设备」。保持弹窗打开，用弹窗里的配对端口和六位配对码执行第一条命令。配对完成后返回无线调试主页面，用页面上的**连接端口**执行第二条命令。两个端口通常不同。

```bash
phone-use wifi pair 192.168.1.20:37123 123456
phone-use wifi connect 192.168.1.20:40217
```

也可以先打开 USB 调试，插线并接受 RSA 授权。用 `phone-use devices` 查看 ID，运行 `phone-use select android:SERIAL` 选中已授权的手机，再运行 `phone-use wifi enable --port 5555`。命令会重启设备上的 ADB 并自动连接 TCP 端口。成功后即可拔线，手机重启后可能需要重新启用。

### iPhone 和 iPad

**iOS 17–27 RemotePairing** 支持在广播无线配对服务的设备上免插线配对，无需 `usbmuxd`。解锁设备，开启开发者模式，在同一局域网内保持唤醒。在守护进程所在主机运行以下命令。

```bash
phone-use wifi pair --platform ios
phone-use wifi list --platform ios
phone-use devices
```

在手机上确认信任，再按终端提示输入手机显示的六位 PIN。发现多台设备时，可在配对命令末尾加服务名或 `host:port`。守护进程保存配对记录后会自动发现 `_remotepairing._tcp`，检查同一 UDID 是否显示 `transport=wifi` 和 `via=RemotePairing`。要移除配对，运行 `phone-use wifi disconnect UDID --platform ios`。

用户态 CDTunnel/RSD 隧道支持挂载开发者磁盘映像（DDI）。iOS 27 默认使用原生 HID、无障碍服务和截屏，无需 Apple ID 或 WDA。iOS 17–26 需在设备上安装并信任签名有效的 WebDriverAgent（WDA），守护进程可无线接入或启动它。配对本身不完成 WDA 签名。

**也可以用 USB 引导配对。** 插线、解锁并信任电脑，运行 `phone-use setup`，用 `phone-use select UDID` 选中设备，运行 `phone-use wifi enable` 后拔线。旧版 `via=usbmuxd` 路径要求主机服务能列出 Network 设备。两种 iOS 路径都无需运行 `wifi connect`。

### HarmonyOS NEXT

打开 USB 调试，在手机上允许本机使用 HDC。用 `phone-use devices` 查看 ID，运行 `phone-use select harmony:SERIAL` 选中 USB 设备。执行 `phone-use wifi enable --platform harmony --port 8710`，按手机提示授权，连接成功后拔线。如果设备已开启 HDC TCP 监听，可直接运行 `phone-use wifi connect 192.168.1.30:8710 --platform harmony`，端口以设备实际配置为准。两种方式都使用内置 HDC。

### Linux 或家庭 NAS 常驻无线节点

使用 Linux Docker Compose 2.24.4+ 和[无线覆盖文件](deploy/compose.wifi.yaml)。新部署时在仓库根目录把 `.env.example` 复制为 `.env`，运行 `chmod 600 .env` 限制读取权限。启用 `COMPOSE_FILE=compose.yaml:deploy/compose.wifi.yaml`、`NODE_GATEWAY=https://phones.example.com` 和 `CONTROL_ACCESS_TOKEN` 三项，填入实际 HTTPS 网关地址和[访问令牌](deploy/README.md#gateway-authentication)。将 `DATA_DIR` 放在私有持久化目录。使用安卓时，宿主机的 ADB 服务需常驻并仅监听回环地址，重启后也要保留其配对密钥。

```bash
docker compose config --quiet
docker compose up -d --build iphone
docker compose exec iphone phone-use wifi pair --platform ios  # 安卓改用 wifi pair --qr
docker compose exec iphone phone-use devices
docker compose exec iphone phone-use select '<device-id>'
docker compose up -d node
docker compose logs --tail 30 node
```

运行 `select` 前把 `<device-id>` 换成列表中的 ID。覆盖文件移除 USB 挂载和权限，设置 `PHONE_USE_WIFI_ONLY=1`，并将守护进程的控制套接字共享给节点。两项服务均会自动重启。host 网络可收发局域网组播（UDP 5353）并直连手机的动态 TCP 端口，仅在可信局域网内放行。节点主动连接网关，跟随守护进程选中的设备。

直接部署时，用同一账号分别运行 `PHONE_USE_WIFI_ONLY=1 phone-use daemon` 和 `phone-use node --gateway https://phones.example.com`。若 `phone-use` 位于 `~/.cargo/bin`，可把 [phone-use.service](deploy/phone-use.service) 和 [phone-use-node.service](deploy/phone-use-node.service) 复制到 `~/.config/systemd/user/`。在 `~/.config/phone-use/env` 中设置 `PHONE_USE_WIFI_ONLY=1`，将网关地址和令牌两项写入 `~/.config/phone-use/node.env`（权限 `0600`）。依次运行 `systemctl --user daemon-reload` 和 `systemctl --user enable --now phone-use.service phone-use-node.service`。如需开机免登录启动，再运行 `loginctl enable-linger "$USER"`。

### 验证与排查

本地 MCP 的 `phone_list_devices` 和 `phone_status` 会显示 `transport`、可用的无线端点 `endpoint` 和路径 `via`（RemotePairing、usbmuxd、ADB 或 HDC）。`phone-use wifi list` 列出三个平台已保存的设备。要停止重连，用当前地址运行 `phone-use wifi disconnect 192.168.1.20:40217` 或 `phone-use wifi disconnect 192.168.1.30:8710 --platform harmony`。使用完毕后在手机上关闭调试。

在守护进程所在主机运行 `phone-use doctor`（容器内用 `docker compose exec iphone phone-use doctor`），对照 iOS 已保存配对与本次发现结果，查看安卓序列号是否匹配。收不到组播时，检查路由器 AP 隔离、访客网络和组播过滤。若休眠后断线，唤醒手机，检查 WLAN 省电策略及无线调试开关。

## MCP 工具与命令行

三个平台共用 `phone_*` 工具名，实际可用项取决于后端和接入路线。

MCP 工具统一使用 `phone_*` 名称。已发布的 `iphone_*` 名称永久保留为输入别名，`phone_batch` 步骤也兼容。`tools/list` 默认只列出新名称。设置 `PHONE_USE_LEGACY_TOOL_NAMES=1` 后，有旧别名的工具会显示旧名称。`phone_request_human_takeover` 没有旧别名，批量步骤的 schema 始终使用规范名称。

Claude Code 权限白名单请将 `mcp__phone__iphone_tap` → `mcp__phone__phone_tap`，迁移期间也可同时保留。中间的 `phone` 要换成实际注册的服务名（已有注册可能为 `iphone`）。旧白名单和权限示例可配合旧名称开关继续使用。phone-use 不会重写用户保存的权限白名单。

- **观察与等待：** 就绪状态、截图与局部放大、元素树、等待文字、滚动收集。
- **点击与手势：** 坐标或选择器点击、自动滚动查找、长按、滑动和拖动。
- **文字与按键：** 当前输入框输入/替换、可选提交，以及平台支持的设备按键。
- **应用与链接：** 列出、启动、结束应用，打开 URL。**多设备与批量：** 发现/选择设备，一次执行最多 20 个已校验步骤。
- **iOS 开发与人工接管：** 本机日志、崩溃报告、IPA 安装/卸载和 Web Inspector；本机任务确认或网关人工接管。

<details>
<summary>完整 MCP 工具目录（26 项）</summary>

下表依据 `interfaces/mcp/src/schema.rs` 的工具名整理，并加入任务确认和人工接管条目；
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
| `android-unlock [--wait <秒数>]` | 唤醒本机安卓设备，请求系统解锁并验证结果 |
| `wda-bridge [--port 8100]` | 显式向本机回环地址开放 WDA |
| `notify-test [event]` | 测试已配置的通知 |
| `update` / `update check [--json]` | 检查或安装当前安装方式支持的更新 |
| `update apply\|unpin\|recover` / `update policy <policy>` | 管理验证后的更新、版本固定与更新策略 |
| `completions <bash\|zsh\|fish>` | 输出 shell 补全脚本 |

</details>

## 架构与可靠性

![Phone Use 的四条请求路径及共享源代码。下表逐条列出请求路径。](docs/images/phone-use-topology.zh-CN.svg)

| 入口 | 请求路径 | 设备协议运行位置 |
| --- | --- | --- |
| 本机 CLI 或 stdio MCP | `phone-use` → Unix socket → 守护进程 | 手机旁的守护进程 |
| 本机 Viewer 控制台 | 浏览器 → `/console/` 下的嵌入网关 → 进程内转发 → Unix socket → 守护进程 | 同一个本机守护进程 |
| 独立网关 + node | 控制台或 HTTP MCP → 网关 → WebSocket → `phone-use node` → Unix socket → 守护进程 | node 所在主机的守护进程 |
| 独立网关 + WebUSB | 控制台或 HTTP MCP → 网关 → WebSocket → 浏览器设备栈 → WebUSB → 手机 | 连接手机的浏览器 |

网关协调会话、鉴权、API、MCP 工具目录和可选的模型任务。WebSocket 转发设备操作请求与结果。iOS 原生 HID/无障碍或 WDA、安卓 ADB、HarmonyOS NEXT HDC 都在连接手机的守护进程或浏览器内运行。

两种控制台共用 `phone-use-console` 界面。各宿主使用 `phone-use-mcp` 工具契约和 `phone-use-protocol` 请求响应类型，Viewer 和网关共用 `phone-use-auth` 鉴权代码。设备适配器使用 `phone-use-execution` 的共享执行策略。详见[进程与模块](docs/architecture.md)和 [Viewer 挂载及转发](docs/viewer-console.md)。

**两种任务执行方式。** 网关模型循环调用已配置的后端制定步骤，再向会话发出请求。Viewer 的本机 Agent 面板与 `phone-use task run` 启动宿主机上的 Agent 进程，由守护进程管理任务租约和控制权。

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
| 构建与部署 | [源码编译](website/deploy/source.md) · [浏览器开发](console/README.md) · [部署](deploy/README.md) |
| 排错与安全 | [故障排查](docs/troubleshooting.md) · [安全说明](SECURITY.md) |
| 变更与许可 | [更新记录](CHANGELOG.zh-CN.md) · [第三方声明](THIRD_PARTY.md) · [许可细节](docs/licensing.md) |

设计与迁移记录包含历史基线；当前行为以源码和工具 schema 为准。
部分内部文档目前仅提供中文。

## 贡献

开发与验证方式见 [CONTRIBUTING.md](CONTRIBUTING.md)。
提交 [issue](https://github.com/trash-boy/phone-use/issues) 时，请附可复现步骤和设备、平台信息。

## 许可证与致谢

Phone Use 在本仓库独立维护和发布，采用 [MIT 许可证](LICENSE)。
项目使用了 [idevice](https://github.com/jkcoxson/idevice)、
[Impactor](https://github.com/claration/impactor)、
[WebDriverAgent](https://github.com/appium/WebDriverAgent)、
[Tango ADB](https://github.com/yume-chan/ya-webadb) 和
[scrcpy](https://github.com/Genymobile/scrcpy)。
项目来源、各组件许可证与声明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
