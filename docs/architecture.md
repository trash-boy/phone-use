# 架构

## 1. 总览

Phone Use 通过同一个网页控制台和 MCP 工具契约控制 iPhone/iPad、安卓及 HarmonyOS NEXT 真机。连接手机的守护进程或浏览器运行设备协议栈。网关协调会话、鉴权、API、MCP 工具目录和可选的模型任务，经中继转发高层请求和结果。

![Phone Use 的四条请求路径及共享模块。下表提供文字说明。](images/phone-use-topology.zh-CN.svg)

| 入口 | 请求路径 | 执行位置 |
|---|---|---|
| 本机 CLI / stdio MCP | `phone-use` → Unix socket → 守护进程 | 手机旁的守护进程 |
| 本机 Viewer | 浏览器 → `/console/` 下的嵌入网关 → 进程内转发 → Unix socket → 守护进程 | 同一个本机守护进程 |
| 独立网关 + node | 控制台或 HTTP MCP → 网关 → WebSocket → `phone-use node` → Unix socket → 守护进程 | node 所在主机的守护进程 |
| 独立网关 + WebUSB | 控制台或 HTTP MCP → 网关 → WebSocket → 浏览器设备栈 → WebUSB → 手机 | 连接手机的浏览器 |

两种网页控制台共用 `phone-use-console`。本机和网关的 MCP 使用 `phone-use-mcp` 的工具契约和 `phone-use-protocol` 的请求响应类型。Viewer 宿主和网关复用 `phone-use-auth`。见[模块划分](#4-模块划分)。

## 2. 进程模型

| 进程或运行环境 | 生命周期与职责 |
|---|---|
| `phone-use daemon` | 在设备旁运行，本机每个实例维护一台选中的设备及其连接、就绪状态和设备协议。可前台运行，或用 `phone-use service install` 安装 launchd / systemd 用户服务。 |
| `phone-use mcp` / CLI | 本机 stdio MCP 进程和 CLI 调用各自通过 Unix socket 请求守护进程。`mcp --url` 可将 stdio 桥接到另一台机器的 Viewer 宿主 `/mcp`。 |
| `phone-use viewer` | 显式启动或由 `service viewer install` 常驻。提供宿主 HTTP/MCP、媒体和本机 Agent API，并在 `/console/` 挂载网关。同进程中继用内存通道接入嵌入会话，再经 socket 调用守护进程。 |
| 宿主机模型桥接 `phone-use-agent-bridge` | Rust 进程通过独立的 Unix socket 接收规划请求，按配置启动 Claude Code、Codex exec 或 Codex app-server。与本地 Viewer、`task run` 共用 `phone-use-agent-runtime` 的进程组管理。 |
| 文字识别 `phone-use-ocr` | Rust 子进程按需启动，通过 JSONL 处理图片。RTen 在本地执行校验过的 PP-OCRv5 模型，网关负责坐标换算、缓存、超时和取消。 |
| 独立网关 `phone-use-gateway` | 运行在同机或远端，托管网页和会话 API，提供 HTTP MCP、WebSocket 中继及可选的模型循环。另提供 iOS WDA 签名服务。 |
| `phone-use node` | 与守护进程同机，向独立网关注册其当前设备，收到 WebSocket 请求后经 Unix socket 转发。切换或断开设备时更新会话。 |
| Chrome / Edge 的 WebUSB 标签页 | 除显示控制台外，也可运行浏览器设备栈。Rust/WASM 和浏览器传输适配器执行设备请求，直接通过 WebUSB 连接手机。USB 断开或标签页关闭时，会话随之结束。 |
| `phone-use task run` / Viewer 本机 Agent | 每个任务在独立进程组运行 Agent 命令，由守护进程管理租约、事件和控制权。网关模型循环使用独立的会话状态。 |
| 主机传输服务 | 本机 iOS 使用系统 `usbmuxd`（macOS 内置、Linux 由发行版提供），安卓使用本机 ADB server。HarmonyOS NEXT 的 USB HDC 由守护进程直接处理。 |

**HTTP 入口。** 只有 Viewer 在 `/` 重定向到 `/console/`。Viewer 的宿主 `/mcp` 使用 Viewer 令牌，嵌入网关的 `/console/mcp` 与 `/console/api/*` 沿用 Viewer 登录和网关会话权限。独立网关使用根路径 `/mcp` 和 `/api/*`，其中 `/api/sessions/{id}/mcp` 仅授权指定会话。见 [Viewer 控制台](viewer-console.md)和[浏览器与 node 的中继协议](v2-browser-stack.md#executor-protocol-all-platforms)。

### 多实例

一台设备一个守护进程（[D19](decisions.md#d19一台主机同时控制多台设备每台设备一个守护进程多实例2026-11-29)、[multi-instance-plan.md](dev/multi-instance-plan.md)）。命令行、服务、MCP 在读设置之前按 `--instance`/`PHONE_USE_INSTANCE` 找到实例（`apps/daemon/src/instance.rs` 的 `resolve`），命名实例的 socket、数据目录、设备、端口、ID 只取自登记。共用的东西在数据根（默认实例的数据目录）：账号目录（账号锁、凭据代次，`platforms/ios-sign/src/account.rs`）、密码和停用记录、设备租约（`lease.rs`）、后台 WDA 的接管记录（`adopt.rs`）、控制台令牌和证书包。设备的租约由巡检拿（`claim.rs`）；不持设备锁做事的拿准入凭据（`admission.rs`），`select` 换台按 `switch.rs` 的 8 步走；每日会话检查由领导实例做（`supervise/session.rs`）；有命名实例时升级经 `update/fleet.rs` 一起处理所有实例。

### 本地控制接口与网络边界

控制接口使用权限 `0600` 的 Unix socket（普通用户默认 `$XDG_RUNTIME_DIR/phone-use/ctl.sock`，macOS 等无该变量时在数据目录下；root 为 `/run/phone-use/ctl.sock`），采用 JSON 行协议（流式画面与任务事件在同一连接上转为二进制帧或行流）。请求/响应类型与客户端在 `phone-use-protocol`，供 MCP、CLI 与控制台共用：

- **默认零监听端口**：不对外开放 TCP 端口。WDA 经 `idevice` provider 直连手机端口，且启动时强制带 `USE_IP=127.0.0.1`（`phone_use_ios_wda::runner::WDA_BIND_IP`），8100/9100 仅监听手机回环地址，防止手机连 Wi-Fi 时被局域网直接访问。
- **可选端口均显式开启并加固**：
  - `wda-bridge`：显式开启，仅绑 `127.0.0.1`，校验回环 `Host` 防 DNS rebinding（无认证，本机任意用户可连，用完即停）。
  - `viewer`：默认仅绑 `127.0.0.1`，所有 HTTP 访问（含本机，防反向代理伪装本地）均须登录令牌；校验 `Host`、`Origin`、JSON `Content-Type` 与 `Sec-Fetch-Site`，且动作附带页面所跟设备的 UDID；`--lan` 仅放行回环与私网/链路本地/Tailscale（`100.64/10`）来源并启用 HTTPS（详情见 [task-control.md](task-control.md#7-远程控制面与局域网访问) 与 [D3](decisions.md#d3wda-不在本机监听端口)）。

### 实时画面管线与流控

以下图表记录本机 Viewer 宿主的 iOS 媒体管线及早期前端的流控实现。嵌入控制台可使用 Viewer 媒体路由，独立网关的 WebUSB 画面则由浏览器设备栈取得。守护进程接入独立网关时可按请求取截图。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="images/arch-video-pipeline-dark.svg">
    <img src="images/arch-video-pipeline-light.svg" alt="控制台实时视频管线与自适应流控原理图：iOS 27+ 手机硬件 HEVC 直通或转码 H.264，iOS 17–26 WDA 单路 MJPEG 共享去重后由 VideoToolbox 或 ffmpeg 编为 H.264，辅以 100ms 端到端 ACK 流控" width="100%">
  </picture>
</p>

| 路线 | 适用场景 | 传输与编码细节 | 流控与弱网模式 |
|---|---|---|---|
| **手机硬件 HEVC 直通**（`/video?src=device`） | iOS 27+ 且浏览器支持 WebCodecs HEVC（macOS Chrome / Safari） | `platforms/ios-device/src/media.rs` 用 `HevcDepacketizer` 还原 Annex-B、补全参数集（VPS/SPS/PPS）并回传 RTCP（帧确认 / 50ms RCTL / 1s RR / 按需 PLI+FIR）；`screen.rs` 通过 `ScreenStream` 广播给多页并共享每秒一次方向采样；页面裁掉 16px 对齐边并按方向转正 | 落后时丢非关键帧并请求新关键帧；弱网模式与手机重协商上限（6 → 2 Mbit/s，同机共享） |
| **手机 HEVC → H.264 转码**（`/video`） | iOS 27+ 但浏览器不支持 HEVC（Firefox / 多数 Linux Chrome） | `video/transcode.rs` 为每页起一个 ffmpeg 将 HEVC 转为 H.264，同时上限 4 路（超限回 503，页面自动重试） | 落后时暂停送帧，追上后请求关键帧重新对齐；弱网模式单页提高 QP 至 26 |
| **WDA MJPEG → 本机 H.264**（`/video`） | iOS 17–26，或显式指定 WDA / H.264 编码器 | 守护进程 `mjpeg.rs` 不持设备锁透传 WDA 9100；`video/hub.rs` 每机单路共享并丢弃静止重复帧（防 WDA 多路截图超 80% CPU 被 iOS 杀掉）。macOS 直调原生 VideoToolbox（`video/vt.rs`，硬件解 JPEG→NV12→avcC，免 ffmpeg）；Linux 经 ffmpeg 按序探测 NVENC → VAAPI → QSV → V4L2 → x264（FLV 即时出帧 + 探测期测出 K 帧补刷 + `sps.rs` 改写零重排避免 Chrome 扣帧） | 浏览器每 100ms 发 `POST /api/video/ack` 上报已读字节；落后超 `RTT + 300ms + P90抖动` 或在途超带宽预算时停送新帧、追上只送最新帧（保帧链完整免重发关键帧）；弱网单页 QP 20 → 26 |
| **MJPEG 兜底**（`/stream`） | Linux 未装 ffmpeg、无可用编码器或旧浏览器不支持 WebCodecs | 复用 `MjpegHub` 去掉静止重复帧，只发最新一帧，帧尾补下一段分隔符与头（满足 Chrome 即时显示） | 链路慢时自动跳帧只发最新图 |

自动回退顺序：**手机 HEVC → 本机编码 H.264 → MJPEG**（服务端 404 或 `isConfigSupported` 为假则不再试该路；出画面前断开按 30 / 60 / 120 秒退避重试，出画面后重置计数）。

### AI 任务执行模型

网关模型循环在独立网关或嵌入网关的会话内运行，调用已配置的模型后端，再将步骤发给设备执行端。手动操作和外部 MCP 可以直接使用空闲会话。

[连续观察与按需决策](design/continuous-observation.md)在开发版提供单设备实验。iOS、Android 或 HarmonyOS NEXT 设备通过 WebUSB 连接并显示本地实时画面时，可为本次任务开启持续观察。浏览器采样已有画面，大范围变化可通知网关放弃过时的 OCR 或规划请求；坐标点击、长按和滑动发出前仍需独立复核。iOS 和鸿蒙还支持在未开启实时画面时按需复核截图。实验默认关闭，普通任务、手动控制、MCP 和群控沿用原流程。

- **规划服务准入**：单机新任务、从消息启动的任务和群控任务在登记前核验模型配置、所需 OCR 及宿主机桥接。需要桥接时发起有 2 秒时限的本地 `/health` 查询，并发请求可共享正在进行的探测。页面配置缓存不能用于批准新任务。排队后在取得设备租约之前再次检查，跳过首次模型调用的直接指令还会在进入执行阶段前检查。拒绝新任务不影响已有任务的停止和交还。健康检查不能验证外部服务的计费、模型权限或保证后续操作一定成功。
- **临时附件**：参考图与命令摘要溢出文件由会话持有匿名文件描述符。网关在写入前确认文件的硬链接数为零。删除、过期或关闭时释放相应引用，已开始的读取用独立偏移量完成。进程被强制终止时无需依赖下一次启动清理旧路径。
- **回执补写**：终态落盘失败时，唯一的重试任务依次等待 250 毫秒、1 秒和 4 秒，此后每 15 秒重试一次。每次都在写锁内取最新状态，成功后取消休眠中的重试。所有会话关闭后，网关最多等待 3 秒处理已登记的终态写入和未保存的回执。若存储仍不可用，日志会标记 `task_history_shutdown_flush_failed`，未持久化的结果仍可能在退出时丢失。补写不触发任务重放。
- **规划请求**：`core/protocol/src/planner.rs` 统一了网关、控制台与宿主机桥接的参考图限制，并定义桥接模型名和完整 JSON 请求大小上限。桥接在读取请求正文前取得并发许可，健康查询与关闭会话不占用规划名额。
- **规划中断**：Codex 的启动响应在调用方离开后仍能用于定位和中断原轮次。不能确认轮次已结束时停止复用对应的服务进程，其他已经在运行的请求保留自己的执行机会。新一代进程不能复用旧线程。
- **[截图指导](design/continuous-observation.md#只指导不代操作)**：浏览器可在本地裁剪静态预览，用户明确提交后只发送所选图片及问题。网关 `guide` 模块只接收规划器和输入，没有执行器或设备控制租约。它将建议投影为文字和静态坐标标记，不执行模型给出的动作，也不写入对话历史。与自动任务共用并发限制及总停机制。
- **[截图找字](design/continuous-observation.md#在截图中查找文字)**：`ocr` 和 `hybrid` 网关即使没有配置大模型，也可为用户选定的静态图识别一次文字。`/guide-text` 只接受图片，查找词和匹配过程留在浏览器；不创建动作、规划会话或任务历史。
- **[确认位置预览](design/continuous-observation.md#查看待确认的操作位置)**：坐标手势需要人工审批时，工作台可按需显示该动作原始观察上的目标。预览与审批分别请求，原图只通过临时引用提供，不进入任务快照；重新定位、换任务或过期时不以新图代替。
- **[本地导航](design/continuous-observation.md#明确导航指令的本地决策实验)**：单设备实验任务中，精确匹配的设置、iOS 时钟和 Home 指令可以跳过第一次模型决策，不能跳过设备观察。已在前台的目标应用无需再次启动。新回执确认目标应用前台身份后可在网关内结束；验证阶段不能重新下发操作。
- **分段观察**：开启实验且需要界面树时，浏览器可先发同一观察的截图，网关在等待树时计算图像指纹和混合模式 OCR。最终回执通过身份、坐标和引用校验后才交给模型；旧端仍返回一份完整观察。
- **增量识别**：单设备 `frameGuard` 实验任务在 `ocr` 和 `hybrid` 模式下，只有解码后宽高和全部像素完全一致且同一工作进程核验通过时才能复用上次的检测框。画面有变化就重新全图检测，仅复用识别网络输入完全一致的文字行。每次按当前坐标映射生成证据。复用记录由任务持有，不进入模型请求、跨任务缓存或持久化数据。详见[增量文字识别](design/continuous-observation.md#增量文字识别实验)。
- **识别就绪**：配置查询和新任务准入共享有时限的合成图片探测。纯 OCR 模式在取得设备租约前检查结果，失败明确标记未发送。直接图片模式不启动识别进程。混合模式在识别不可用时仍可规划。
- **观察模式**：默认 `image` 直接提供图片和可用元素，不启动文字识别。`hybrid` 增加截图识别，失败时保留图片。`ocr` 只提供识别结果与坐标，截图或参考图识别失败时中止该步，禁止回退到发送原图。只有文字查询结果的步骤可以不读屏。
- **跨进程租约**：对已协商 `taskLease` 的 Node，网关在开始模型任务之前还要拿到设备侧守护进程的独占租约。Node 在本地开任务、核对设备并保管任务口令，释放得到确认后网关才重新开放控制。旧版 Node 只有会话级互斥，应与网关一同升级。
- **消息归属**：会话快照同时返回 `messageContext`，控制台在点击发送时固定会话、批次代次、任务 ID、已接受消息数和消息用途。目标过期返回 409，不把旧回复当成新任务。旧客户端未传上下文时，服务端在读取请求体之前固定目标。每个任务达到 20 条后续消息时，为模型追问预留一次回答机会。完成、失败和停止都会释放尚未被模型读取的附件内容。
- **WDA 空闲重连**：本机守护进程记录断开时的设备和控制代次。同一设备恢复就绪后，首次主动读屏先以只读模式取得新的 SpringBoard 元素树；仅确认锁屏界面后才按原流程使用已配置的自动解锁。状态查询、缓存读取、只读中继、人工交还和执行结果未知均不能触发这条恢复路径。验不出锁屏时需要人工解锁。
- **交还后的观察**：外部接管与网关任务共用调度锁，设备正被任务占用、正在等待或释放租约时不能发起外部接管。每次人工交还都会建立新的观察要求。控制台预览和手动读屏不能代替 AI；各 MCP 对话需要在每台设备上各自获取一份有效的新截图或元素列表。接管被拒绝或请求方离开后，人工读屏可以恢复本机操作与任务准入。读请求在交还前开始、已经取消或没有返回有效画面时不算。
- **目标切换**：任务消息只追加，规划时见到的消息数就是本轮目标版本。登记动作、开始执行和决定完成时均在任务锁下核对版本。用户修改先被接受时，旧目标的完成结果会被丢弃。任务改目标和提交中继帧使用同一把短锁，先撤销则不发送，先发送则保留回执。人工确认不能沿用到新目标。
- **画面与群控**：完整 MCP 截图由设备串行工作队列写入预览缓存，调用方只读取结果。群控并发读取各会话的卡片，单卡超时则标记 `stale: true`，不展示可用的旧确认。下一次读到实时状态后恢复。`frameFresh` 标明画面是否仍有效，`taskRegistered` 覆盖尚未启动的任务。
- **总控台失联**：设备快照先校验再替换，格式错误和超时都保留上一次的设备、选择、任务代次与停止目标。超过 8 秒的快照不可用于提交或确认。列表读取和停止请求各自限时 5 秒，涵盖响应正文。请求中止只结束等待，不代表后端已撤回操作。每台设备按会话、帧版本和 `frameETag` 合并画面下载，旧请求取消后不能覆盖新画面。`frame.jpg` 在同一把缓存锁内校验 `If-Match` 和读取内容，版本变化返回 412，不请求新截图。
- **群控停止**：网关在调度前为每台目标设备登记任务，登记随启动请求或后台执行循环结束而释放。`POST /api/fleet/stop-all` 推进提交代次，直接通知所有已登记的网关模型任务，不依赖页面卡片、任务状态锁或磁盘。返回 202 只表示已发出停止请求，不表示已撤销发往设备的输入。旧网关未返回 `taskEpoch` 时，控制台仅能按快照中的任务 ID 逐个停止。
- **帧绑定**：单设备精简预览返回 `frameETag`，浏览器用 `If-Match` 获取对应画面。帧变更则丢弃旧元数据并改取一次完整预览，避免旋转前的坐标关联旋转后的图片。
- 手动命令在读取请求体前、MCP 调用在选定设备后记录当前控制权和任务序号。设备一旦被模型任务接手，旧请求就不能在该任务结束后恢复输入。只读查询和已存回执仍可按原规则读取。
- **操作回执**：网关在入队、设备就绪、获得发送槽后检查动作有效期，执行端还会扣除排队时间。未发出的动作不会锁死控制权；已发出但没有设备回执的操作不能视为已撤销。设备忙或队列满时，拒绝新命令不会淘汰已缓存的回执。中继接收端校验设备和请求编号后，在唤醒调度队列前记录步骤结果。合并的读请求共享一份只写一次的结果，各等待方独立取消。必要输入未发出时中止依赖它的操作。人工接管期间若执行状态未知，需要核对设备，不自动重试。
- **恢复记录**：网关在运行目录原子写入 `task-history-v1.json`，保存活动任务和最近 128 条终态，不写指令、图片、模型输出和口令。重启后未完成任务标为 `stopped`，执行中的步骤标为 `uncertain`。先将本次中断的任务排到旧终态之前，再应用历史条数上限。全局所有者可通过 `GET /api/tasks/history` 查阅（嵌入网关加 `/console` 前缀）；不会自动恢复授权或重放输入。每个网关应独占自己的持久化运行目录。
- **模块边界**：`apps/gateway/src/gateway.rs` 管理设备和会话；`gateway/routes.rs` 处理 HTTP；`gateway/transport.rs` 维护中继；`gateway/scheduler.rs` 负责排队与回执；`gateway/ledger.rs` 在结果缓存淘汰后仍保留命令 ID 摘要以阻止重复执行。

Viewer 本机 Agent 面板和 `phone-use task run` 使用宿主机 Agent 进程。本机任务由守护进程集中管理（`tasks/`，完整设计见 [task-control.md](task-control.md)、[D17](decisions.md#d17任务和租约放进守护进程2026-11-12)）：

- **租约与准入**：`task_open` 的连接即租约，断连立即转 `abandoned`；`Daemon::handle` 在排队拿锁前先过 `Tasks::admit`，拿锁后再由 `Tasks::still` 二次核对。任务绑定创建时的设备 UDID；非 `Running` 时任务动作挂起等待，其余客户端只读（人接管期间可操作，交还后要求 Agent 重新观察）；限定 App（`apps`）越界时与 `phone_confirm` 复用同一套人工确认机制。
- **内建 Runner 与落盘**：控制台 `agent.rs` 在独立进程组中拉起本地 Claude Code（`--tools ""`、`--strict-mcp-config`）或 Codex（只读沙箱，`default_tools_approval_mode="approve"`，由 `phone_confirm` 把关）并注入 `PHONE_USE_TASK_TOKEN`。事件追加落盘到 `tasks/<id>.jsonl`（最多 50 个任务，单任务上限 16,384 条或 16 MiB，满额后仍保底写首条 `task` 与终态 `done`）；重放采用「持锁拍快照 + 放锁 `spawn_blocking` 读精确前缀」，不阻塞主循环。

### 并发模型与锁隔离

主循环全部运行在单线程 `tokio::task::LocalSet` 中（详见 `apps/daemon/src/core.rs` 顶注；`plume_core` 签名等阻塞操作已放进 `spawn_blocking`）。2026-11 评估过迁移多线程 runtime，但 rustc 对跨 `await` 泛型高阶生命周期的 `Send` 推断存在局限，会连带波及 `phone-use-ios-ax` / `phone-use-ios-device`，且实测单线程并未拖慢实时视频转发，因此保持单线程 `LocalSet` 并通过精细车道隔离保证低延迟：

| 请求 / 任务类型（`core/dispatch.rs`） | 锁策略 | 保护与兜底机制 |
|---|---|---|
| `status`、`devices` 快照读取 | **无锁**（读取 `watch` 通道快照） | 长操作期间秒级响应 |
| 屏幕视频流（`ScreenStream` / `MjpegStream`）、任务事件流 | **不持设备锁** | 画面转发与事件回放不受慢操作阻塞 |
| `phone_web_targets`、`phone_web_eval` | **独立 Web Inspector 锁** | 慢网页 JS 不挡点击与截图 |
| `phone_install_app`、卸载、崩溃报告（`Lane::Apart`） | **不持设备锁**（安装间在 `Device::install` 互斥） | 耗时的 lockdown/AFC 传输不挡界面读写 |
| `doctor`（`Lane::Doctor`） | **先无锁查本机，再持设备锁查手机** | usbmuxd / Apple ID / ffmpeg 检查不占设备锁 |
| WDA 启动/原生准备、7 天重签、Apple ID 会话检查 | **后台异步 / 三段式**（持锁取参 → 无锁耗时 → 持锁回写） | 启动与重签期间 HID 后备与只读查询仍可用 |
| 10 秒定期巡检 | **`try_lock`** | 设备正忙直接跳过本轮，不排队抢锁 |
| 点击、滑动、输入、读树、截图等手机操作 | **串行设备锁** | 改变状态的请求排队超 30 秒直接放弃；调用方断连立即取消；停止信号 `biased` 优先回收 |
| 极端卡死兜底（`watchdog.rs`） | **独立 OS 线程（每 30 秒巡检）** | 约 600 秒无任何巡检或请求完成则主动退出交由服务管理器重启，并经 `run-state.json` 在下次启动自感知推送告警 |
- 全部跑在一个 `LocalSet` 里（单线程协作）；设备相关状态（隧道、HID 会话、runner、WDA 客户端）在一把锁后面。
- 每个连接一个任务，请求在任务里等锁；主循环本身从不阻塞。
- 10 秒巡检用 `try_lock`：有请求在用设备就跳过这一轮，不排队。巡检持锁只做改状态的部分：列设备、WDA `/status` 探测（走单独的连接）在锁外做，回来时 WDA 客户端换过（代数变了）就不用这次结果；从不持锁睡眠。就绪后不再每轮查配对记录；HID 用的 WDA 旋转角快过期时才重读。
- 请求里碰到 WDA 连不上（`Unavailable`），之后 5 秒内同一请求和紧接着的请求不再碰 WDA，直接走 HID 后备（每次连不上最长要等 10 秒建连接）；HID 触摸前核对横竖时，2 秒内截过的 HID 图的宽高直接用。超时、中途断开照旧不退到 HID。
- 耗时的事不持锁：
  - 启动 WDA（单独开一条隧道查/挂开发者镜像，再启动 runner，最长约 2 分钟）是后台任务，巡检收结果；期间工具调用照常走 HID 后备路线。
  - 重签分三段：持锁取参数 → 不持锁签名、安装 → 持锁写结果。
  - Apple ID 会话检查在后台跑。
- `status`（`Daemon` 请求）读 watch 通道发布的快照，不碰锁。
- 改变手机状态的请求排队超过 30 秒就放弃，免得点击落到已经变了的屏幕上。
- 停止信号优先处理（`biased` select）：取消排队和执行中的请求、巡检，再停 HID 媒体流、runner、usbmuxd。

## 3. 守护进程状态机

以下是本机守护进程的 iOS 就绪流程。状态定义在 `apps/daemon/src/machine.rs`（`DeviceState`），推进在 `supervise.rs`。同一时间只控制一台设备（[D11](decisions.md#d11接多台设备时同一时间只控制一台)），优先级为 `IPHONE_UDID` > `select` 持久化选择 > 自动选；选定的设备离线时停在 `Absent`，绝不静默切换。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="images/arch-state-machine-dark.svg">
    <img src="images/arch-state-machine-light.svg" alt="守护进程设备状态机与双后端就绪流程图：usbmuxd Listen 即时唤醒与 10 秒巡检驱动连接、配对、开发者模式检查，按 iOS 版本分叉至原生准备流程或 WDA 后台启动流程" width="100%">
  </picture>
</p>

### WDA 路线就绪流程（iOS 17–26）

下图记载早期本机 WDA 巡检流程。当前的重启预算与代次规则见[执行内核设计](design/execution-core.md)。

```
  usbmuxd 看得到手机？ ──────── 否 ─▶ Absent（离线超过 10 分钟推送通知）
        │ 是
  有配对记录？ ──────────────── 否 ─▶ NeedsTrust（phone-use setup，手机上点「信任」）
        │ 是
  开发者模式已开？ ──────────── 否 ─▶ DeveloperModeOff（只在未就绪时检查）
        │ 是
  WDA 签名安装过？ ──────────── 否 ─▶ NeedsSigning（phone-use sign）
        │ 是
  本进程 runner 存活且 /status ready？ ── 是 ─▶ Ready
        │ 否（runner 还活着时：连得上但答得不对要连续 3 次、跨 60 秒；连不上持续 150 秒）→ 丢掉 runner、WDA 客户端、隧道
        ▼
  WdaStarting：后台任务 开隧道 → 查/挂开发者镜像 → 关隧道 → 启动 runner（最长 120 秒）
        │ 结果由下一轮巡检收
        ├─ 成功 ──────────────────────────────▶ 健康检查通过后 Ready
        ├─ 隧道报 PasswordProtected（锁屏/BFU）─▶ NeedsUnlock（BFU 必须人工，定期重试，状态不来回变）
        ├─「Enable UI Automation」超时 ─────────▶ NeedsAutomationPin（推送通知，60 秒重试，不指数退避）
        └─ 镜像或 WDA 其它失败 ─────────────────▶ WdaStarting { last_error }，按退避重试
```

### 原生控制（iOS 27+）运行时细节

iOS 27 及以上默认走 `tools/native/`（详见 [ios27-native.md](dev/ios27-native.md)），不签名、不启动 WDA：

- **读界面**：每次向 `remoteAXService` 按层流水线走一遍前台 App 元素树（类型 4 取前台 → 按层批量并发类型 5 属性请求并按返回对象配对，上限 400 元素 / 4 秒），WebKit WebContent 元素原样保留屏幕坐标，再叠加读取 SpringBoard 弹窗层（上限 80 元素 / 2 秒），直接构造 `phone_use_ui::Source`（零 XML 转换）交给 `phone_use_ui::Tree::of`，与 WDA 共享查找、遮挡、弹窗与密码栏判定逻辑。手机仅在前台 App 切换时推送树，因此不依赖推送。
- **操作与稳定**：等稳定与 WDA 同样轮询（连续两次树一致且无加载指示器），操作后首次读取前等待 **0.3 秒**（`tools/native/ax.rs` 的 `REACT`）。触控/按键走 HID，输入一律走剪贴板粘贴并自动点「允许粘贴」后还原剪贴板；App 启停与 URL 走 CoreDevice AppService；锁屏状态问 lockdown（`PasswordProtected`，须先建会话）；自动解锁经 `phone_use_ios_unlock::Screen` 复用同一套规则，读锁屏前先关 HID 会话（媒体流开着时锁屏对无障碍是空的）。无障碍会话归 `Tunnel`，空闲 60 秒关闭；遇到手机端 `axauditd` 卡死自动重启该进程后重试（#152）。

### 关键恢复与防坑机制

以下每条均来自真实设备长期运行经验：

- **毫秒级热插拔与容错**：守护进程后台维护一条 `usbmuxd` `Listen` 长连接（`platforms/ios-device/src/watch.rs` + `apps/daemon/src/watch.rs`），收到 USB 接入/断开事件立即唤醒巡检（`Daemon::wake`），发现延迟从最多 10 秒降至毫秒级；用上限 1024 的有界集合滤除 Wi-Fi 等非 USB 噪音，断连按 1s → 30s 指数退避（稳定存活满 10 秒重置）静默重连，停机时立即取消并释放 socket。同时保留 10 秒定时巡检兜底；列设备连续 3 轮失败才判离线。`doctor` 另核对 sysfs（Linux）或 IORegistry（macOS）的 Apple USB 设备（`05ac`），区分「线没接好」与「usbmuxd 异常」。
- **用户态隧道（无 root）**：基于 CoreDeviceProxy + `jktcp` 用户态 TCP 栈，不创建 TUN 网卡。重启后首次解锁（BFU）前建隧道报 `PasswordProtected` → `NeedsUnlock`（每 20 秒重试）。WDA 掉线或 usbmuxd 重启时一并丢弃旧隧道，避免复用失效句柄白白退避。
- **HID 会话与残留清理**：HID 会话归 `Tunnel` 所有，重开约 0.5 秒。没有实时画面订阅者且手指已抬起时，守护进程在最后一次输入或最后一位订阅者离开 2 秒后关闭会话，独立于 10 秒巡检。列出、启动、终止 App 或打开链接时，在相同条件下提前释放媒体流，避免与 iOS 27 相机冲突。自动解锁后会再次检查，仅等到距最后一次触摸满 350 毫秒。关闭时必须先停媒体流再断隧道，否则手机灵动岛常驻「正在被查看」且不自动锁屏。若上次守护进程异常退出遗留 `hid-open/<UDID>` 标记，新进程就绪后自动开关一次 HID 清理手机状态（`hidmark.rs`）。
- **开发者镜像（DDI）**：每次就绪前先 `installed_ddi()`（已挂载约 1 秒），未挂载再执行个性化 + TSS 挂载；iOS 17–18 经 lockdown `mobile_image_mounter` 挂经典个性化镜像（`ddi/personalized/`）。默认缓存连续 3 次**挂载**失败才清缓存重下（隧道失败不计入）；设了 `PHONE_USE_DDI_DIR` 则不下载也不删除用户目录。
- **后台 WDA 接管与卡死恢复（[D18](decisions.md#d18守护进程总在后台启动-wda去掉-ictl_wda_detached2026-11-15)）**：守护进程总在后台启动 WDA（DVT processcontrol，`USE_IP=127.0.0.1`），不持有 XCTest 会话，并在 `state.json` 记录各设备的后台 WDA PID（`detached_wdas` / `loopback_wdas`）。守护进程重启或切换设备切回时优先 15 秒内接管原进程（秒级恢复）；`service stop` / `uninstall` 时主动结束它。运行时除检查 `/status`（连续 3 次失败算掉线）外，还会通过 `xctest_stalled` 探测 XCTest 卡死并自动重启。
- **UI 自动化密码框识别**：重启后首次启用 UI 自动化若弹出「为 XCTest 输入 iPhone 密码」，通过手机系统日志流（`os_trace_relay`）识别 `testmanagerd` 关键字进入 `NeedsAutomationPin` 并推送一次通知；之后每 5 秒重试一次（每次等 25 秒），恢复后推送 `WdaRecovered`。

## 4. 模块划分

[Cargo workspace](../Cargo.toml) 是成员清单。包名采用 `phone-use-*`，CLI 仍为 `phone-use`。功能边界由 `python3 -I tests/check_architecture.py` 和 CI 检查（含可选依赖、按目标启用的依赖；不限制仅用于测试的依赖）。

- `core/` 只依赖其他核心库。平台驱动在 `platforms/`，传输与调用契约在 `interfaces/`，二者之间不直接依赖。
- `apps/` 和 `console/` 组合上述库。CLI 可以承载守护进程及嵌入网关；独立网关不链接设备驱动，只可选引入签名库。浏览器的设备适配器不依赖任何原生应用。
- 任务启动在写回执前注册取消清理，拿到所有发布锁后才公开任务与第一条消息，直至启动执行循环之间不再挂起。未发布的任务不会操作设备。
- 每个设备的队列只合并同一组共享读；不可合并的请求成功入队后即隔断旧读组。群控单次可提交到会话配置上限，每次提交最多并发启动 16 个任务，结果按输入顺序返回；重复会话在下发前整批拒绝。

| 职责 | 源码 |
|---|---|
| 本机入口与原生中继 | [`apps/cli`](../apps/cli) 提供 CLI、服务管理、stdio MCP、Viewer、本机 Agent 启动及 `phone-use node`。[`apps/node`](../apps/node) 只负责独立的 Android ADB 直连进程及适配器。守护进程适配在 `apps/cli/src/node.rs`。 |
| 接口适配 | [`interfaces/relay`](../interfaces/relay) 只负责连接、请求转发、取消及回执。[`interfaces/http`](../interfaces/http) 定义 HTTP 角色和路由策略；应用层负责鉴别身份并调用策略。 |
| 能力和调度 | [`core/capabilities`](../core/capabilities) 定义能力、健康快照和新鲜度；[`core/scheduler`](../core/scheduler) 管理准入、任务租约和异步释放，网关负责将拒绝原因转换为 HTTP 错误。 |
| 任务与存储 | [`core/tasks`](../core/tasks) 定义任务阶段、步骤、快照和持久化回执。[`core/storage`](../core/storage) 仅接收脱敏回执，负责原子写入、保留和重启恢复，不持有设备、模型客户端或会话。 |
| 本机与网关运行时 | [`phone-use-daemon`](../apps/daemon) 持有原生设备会话、Unix socket、巡检与本机任务状态。[`phone-use-gateway`](../apps/gateway) 提供独立服务和嵌入接口，负责会话、HTTP MCP、中继与模型循环。 |
| 网页界面与浏览器设备栈 | [`phone-use-console`](../console/wasm) 提供共用的 Leptos 控制台、挂载路径与浏览器设备适配。[`console`](../console) 打包 WASM、样式和浏览器 SDK，并提供独立网关的构建与容器入口。 |
| 共用契约和鉴权 | [`phone-use-mcp`](../interfaces/mcp) 定义工具目录、参数和结果，供 stdio、HTTP 和浏览器 relay 复用。[`phone-use-protocol`](../core/protocol) 定义请求、响应、执行元数据、Unix socket 客户端和环境变量。[`phone-use-auth`](../core/auth) 提供 Viewer 与网关的令牌、Cookie、角色与限流。 |
| 执行策略与观测 | [`phone-use-execution`](../core/execution) 提供选择器、等待、回读、滚动、输入交接和 WDA 监控策略。[`phone-use-ui`](../core/ui) 规范化元素树，[`phone-use-perception`](../core/perception) 提供画面几何与图像观测工具。 |
| 平台适配 | [`phone-use-ios`](../platforms/ios) 处理原生与 WDA 执行，[`phone-use-ios-device`](../platforms/ios-device)、[`phone-use-ios-ax`](../platforms/ios-ax) 和 [`phone-use-ios-wda`](../platforms/ios-wda) 分别处理 Apple 设备服务、原生无障碍与 WDA。[`phone-use-android`](../platforms/android) 与 [`phone-use-harmony`](../platforms/harmony) 提供原生及浏览器使用的安卓和鸿蒙协议适配。 |
| iOS 专项与共用基础 | [`phone-use-ios-sign`](../platforms/ios-sign)、[`phone-use-ios-unlock`](../platforms/ios-unlock)、[`phone-use-ios-inspector`](../platforms/ios-inspector) 提供签名、按需启用的自动解锁和 Web Inspector。[`phone-use-runtime`](../core/runtime) 适配计时与任务调度，[`phone-use-l10n`](../core/l10n) 提供双语消息。 |

## 5. 截图与坐标

- **点坐标（pt）**：全链路统一使用逻辑点坐标（随屏幕方向变化），与整屏截图的像素一一对应。点尺寸在 WDA 路线取自 `/wda/screen`，原生路线取自读界面时前台 App 的元素框，并在就绪时按 UDID 持久化到 `state.json`。均不可得时依次回退到本机该设备记录 → 环境变量 `SCREEN_W`/`SCREEN_H` → 报错（绝不硬编码 430×932）。
- **HID 归一化换算**：先按当前方向转回竖放坐标（`Rotation::to_portrait`），再映射至 `0..65535`。每次 HID 触摸前核对方向：原生路线直接问 SpringBoard（精准区分四向，免截图）；WDA 不可用时的 HID 后备则截图校验横竖并要求 30 秒内方向一致，否则拒绝盲点。
- **截图与局部放大**：WDA 路线优先 `/screenshot`（约 0.4s），原生与 HID 后备走 CoreDevice `screencaptureservice`（约 0.5s）。局部放大直接从原分辨率截图裁切，长边 `< 600` 放大至 600、`> 1200` 缩至 1200，并返回缩放倍数与坐标换算式（三位有效数字）。

## 6. 数据与秘密目录

全部数据存放在同一根目录（普通用户默认 `$XDG_DATA_HOME/phone-use` 或 `~/.local/share/phone-use`，Linux 与 macOS 一致；root 为 `/var/lib/phone-use`），根目录权限 `0700`：

| 路径 | 内容 | 权限 | 进 git / 发布包 |
|---|---|---|---|
| `account/` | Apple ID 会话令牌、开发签名私钥与证书（仅 WDA 路线） | 0700（私钥 0600） | 否 |
| `ddi/` | 开发者镜像缓存（iOS 17–18 为 `ddi/personalized/`）；设了 `PHONE_USE_DDI_DIR` 时不用此处 | 默认 | **否，不得分发** |
| `wda/` | 签好名的 `WDA-signed.ipa` 与未签名包 `WDA-unsigned.ipa`（首次签名前从 Appium 官方 Release 下载并校验 sha256） | 默认 | 否 |
| `secrets/passcodes/<UDID>` | 各设备独立存放的锁屏密码（仅开启自动解锁时，原子写入；旧版单文件 `secrets/passcode` 在仅连一台设备时认领：先改名为只属于这台的 `.legacy-for-<UDID>`，再硬链接发布，中断后只由这台做完；`secrets/passcodes.lock` 让认领和 `passcode clear --all` 串行） | 0600 | 否 |
| `logs/` | 事件日志 `daemon.log`（超 5 MB 轮转 `.1`）；`UNLOCK-DISABLED`：给 0.3.2 及更早版本看的影子，有任何停用记录时都在 | 默认 | 否 |
| `secrets/unlock-disabled/` | 按设备的自动解锁停用记录 `<UDID>`；`LEGACY` 是旧版本留下、不知道是哪台的停用（每台都停用，`<UDID>.legacy-released` 表示这台已解除；存了锁屏密码的设备都解除、也没有归属不明的旧密码时自动撤掉） | 0700（在 `secrets/` 里） | 否 |
| `state.json` | 最近签名信息（Team ID / Bundle ID / 到期时间）、选定设备、每台设备竖放屏幕尺寸、上次重签结果、后台 WDA 进程记录（`detached_wdas` / `loopback_wdas`）、按键策略缓存（`button_ways`） | 默认 | 否 |
| `run-state.json` | 守护进程运行标记（正常退出时清除）、看门狗退出记录及异常重启告警持久化冷却状态（`watchdog.rs`），独立于 `state.json` 与设备锁 | 默认 | 否 |
| `viewer-tokens.json` | 控制台命名登录令牌（名称、权限 `operate`/`view`、令牌） | 0600 | 否 |
| `viewer-tls/` | 控制台局域网 HTTPS 自签证书、私钥与覆盖主机名记录 | 0700（私钥 0600） | 否 |
| `tasks/` | 最近 50 个 AI 任务的 JSONL 事件记录（`<id>.jsonl`） | 默认 | 否 |
| `hid-open/<UDID>` | HID 会话开启标记空文件：异常退出遗留时，下次启动自动开关一次 HID 清除「正在被查看」状态 | 默认 | 否 |

配对记录由系统 `usbmuxd` 保管（Linux 在 `/var/lib/lockdown`，macOS 在 `/var/db/lockdown` 与 Finder 共用），不在数据目录内（旧版容器遗留的 `lockdown/` 不再使用）。

**环境变量治理**：守护进程配置全部来自环境变量（`apps/daemon/src/config.rs`）。全项目所有环境变量集中登记在 `core/protocol/src/env.rs`（含已移除配置项 `REMOVED` 表），单测自动对账代码、`website/guide/configuration.md` 与 `packaging/env.example` 三者一致。设置文件 `~/.config/phone-use/env`（`0600`）由向导与 `setup --reconfigure` 维护，后台服务和命令行启动时均加载（已有进程环境变量优先）。残留的非空已移除项在守护进程启动日志与 `doctor` 中给出温和提示而不报错。

## 7. 重签、瞬断容错与通知

- **定时维护（仅 WDA 设备，`supervise::wda_upkeep`）**：每 `RESIGN_CHECK_HOURS`（默认 6 小时）检查一次当前控制设备的描述文件，剩余 `< RESIGN_MIN_DAYS`（默认 2 天）才重签；手机重连或切设备后 1 分钟内补查一次。另每 24 小时校验一次 Apple ID 会话。正在控制的设备走原生控制时两项均跳过；未连设备但装过 WDA 时照常校验会话。
- **Anisette / 苹果服务端瞬断容错（#224）**：`vendor/omnisette` 增加 15s 连接 / 30s 请求超时并消除服务端异常导致的 `panic!` 与 WebSocket 死循环；`phone-use-ios-sign` 以 `SignError::Transient` 区分网络/Anisette/408/429/5xx 瞬断与真实会话失效，对 `session()` 与 `login()` 初始拉取 Anisette 做最多 3 次退避重试（`2s → 5s`，单次上限 45s，不重放密码与 2FA）；例行 `check_session` 遇瞬断或总超时仅记日志并将复查缩短为 1 小时，**不误发 `Event::SessionExpired`**。
- **签名证书自愈**：免费团队最多 2 张开发证书，他处新建证书导致旧证书被吊销时，描述文件看似仍有效但 WDA 拒绝启动（`unexpected response`）。守护进程结合离线检查设备 WDA 公钥（`wda_signed_elsewhere`）与联网检查本机证书在列情况（`own_cert`），任一异常即自动重签该设备（每台 6 小时最多一次）；新建或吊销证书均推送 `cert` 通知并在 `doctor` 展示。
- **通知与去重**：支持 Bark 与 Telegram。设备相关通知标题均带设备名（无名时回退为设备类型，离线取离线前记录）：
  - `resign` / `session`：20 小时内不重复；
  - `pin` / `offline`：触发一次直至恢复（且仅这两类有恢复通知 `WdaRecovered` / `DeviceOnline`）；
  - `unlock`：每台设备停用时推一次（停用后这台不再尝试，直到 `unlock-reset`）；
  - `cert`：每次证书变更均推；
  - `daemon`（异常退出 / 看门狗重启）：去重状态持久化于 `run-state.json`，30 分钟冷却防崩溃循环刷屏，冷却结束后汇总合并次数与近 1 小时总重启次数。若守护进程异常退出后未被服务管理器拉起或宿主机宕机，仍需宿主机侧外部监控。

### 分叉的远程链路配置

下列变量作用于本机守护进程。WebUSB 路线在浏览器内运行设备协议栈，独立网关经会话 WebSocket 转发请求和结果。node 路线由用户单独运行守护进程，网关经 node 间接调用。帧格式见[中继协议](v2-browser-stack.md#executor-protocol-all-platforms)。

这几个实验开关仍对本机运行的原生守护进程（命令行 `phone-use daemon`）有效：`PHONE_USE_CAPTURE_POLICY=bounded-remote` 只取 WDA 的 MJPEG 单帧、失败不回退（iOS 27 原生驱动的手机不受限）；`PHONE_USE_LOW_LATENCY=1` 启用低流量 MJPEG 配置；`PHONE_USE_AX_REQUEST_TIMEOUT_MS` 放宽 remoteAXService 单个请求的超时（默认 2 秒，范围 0.5–30 秒）；`PHONE_USE_XCTEST_REPORT_ACTIVITIES=0` 关闭持有 XCTest 会话时的 activity 报告。

本机守护进程默认先启动 DisplayService 音频流，再启动视频流。设置 `PHONE_USE_IOS_EXPERIMENTAL_VIDEO_ONLY=1` 可在 iOS 27 上单独测试视频流，跳过音频端口绑定和音频协商。WebUSB 路线不读取此开关。验证时分别在默认和实验配置下重启守护进程，关闭实时画面，确认原生点击和滑动确实改变界面，再检查解锁后立即启动相机和空闲 2 秒后手动打开相机的预览。仅视频协商成功无法证明 `dtuhidd` 接受了触摸。取消该变量并重启即可恢复默认行为。

Android 14 及以上版本可通过 `PHONE_USE_ANDROID_UI_DEX` 指定可信的[窗口读取适配器](../platforms/android/ui/README.md)绝对路径。此实验功能默认关闭。启用后，本机守护进程在读取元素时会通过 ADB 临时运行适配器，失败时在剩余时间内回退到系统命令。浏览器 WebUSB 路线不读取该环境变量。`android-reader` 构建在本机校验并打包指定版本的 DEX，每次连接还需浏览器操作者同意。两条路线均只复用进程，逐次获取新的主显示屏窗口和控件。适配器将 XML 序列化到有大小上限的内存缓冲区，经 ADB 返回，不生成界面文件。默认浏览器构建不包含 DEX。

<a id="m1-tool-contract-rollout"></a>

### M1 唯一工具契约路径

`phone-use-mcp::contract` owns tool conversion, including host tools, batch and then fields. Native MCP uses Compatible types; remote model commands use Strict types. URL trust is selected independently by the authenticated host: Compatible never grants remote app/file URL schemes. Both modes reject unknown tool fields and treat optional tool arguments set to null as omitted; required null arguments return `Invalid <field>`. Compatible additionally reads string numbers/booleans and empty `then`. Native v1 Request payloads still ignore unknown optional metadata.

Native MCP, model commands, daemon payloads and the WASM relay use `phone-use-mcp::contract` exclusively. `PHONE_USE_LEGACY_TOOL_PARSER` and the previous parsers have been removed with no rollback. Compatible input remains part of the current contract. The WASM relay disables `phone-use-mcp` default features; `server` isolates rmcp, HTTP and native client code.

### Android 唯一执行内核路径

`phone-use-execution` 只依赖协议、运行时和本地异步工具，不依赖设备驱动或网关。
`DeviceBackend::snapshot` 和 `LocalFuture` 无 Send/Sync 要求，core 不 spawn、不读环境变量、不建立 socket。
daemon 使用既有 foreign Actor 的 LocalSet；`phone-use-node` 也使用 current-thread + LocalSet；浏览器在页面线程执行同一个 `phone-use-android` 适配器。
cx 只保存总截止时间与取消；binding、permit 和 trace 独立，delivery 在栈内累计并通过 WaitReport 返回。
M2a 阶段先接入读取和 selector 排序。当时 permit 为后续输入预留接口，发送 fence 在后续阶段接入。

Android native daemon/node 与 WASM 浏览器的 selector/wait、文本、有限手势、scroll search/collect 和 settle 统一使用共享执行内核，已删除旧实现、环境变量与 localStorage／构造开关，不提供回退。
精确组内应用 index，不越界回退包含组；EditText 不作为文本等待证据，显式结构等待可等待输入框。
新路径零预算不发 I/O，消失必须完整、原始非空且可排除覆盖；多窗口尚不能排除全屏覆盖时保持 InsufficientEvidence。
维护者接受 Android／鸿蒙完整真机基线未完成的风险，执行内核为唯一路径；测试和历史未验证矩阵见 [M2a 验收记录](design/m2a-validation.md)。

Android 文本使用唯一内核路径：focused/password/完整性与唯一字段绑定进入共享 append/replace 策略；可读字段核验成功才提交，密码／未知提交在输入前拒绝。普通不提交 append 只做一份焦点树，报告未核验；核验 append/replace 通常 2R/3R，窗口守卫成本另计。取消等待浏览器按键 Up，未知投递禁写且不重发。同一路径执行有限原子 tap/swipe/long_press、scroll search/collect 和证据 settle：自动 400ms／零 dump、新视频帧像素哈希、共享视口指纹／终点滞回、独立 UP 及 Unknown 禁写。daemon/node 取消时持有执行 future 等待收尾，未启用实时 shell Move 流；可变 hold 无精确机制时拒绝。真机成本与物理释放仍未验证，不宣布完整 v2；验收及剩余范围见 [M2b 文本验收](design/m2b-validation.md)。

### iOS 唯一执行内核路径

iOS daemon 与浏览器的 native/WDA 后端统一使用 `phone-use-ios::execution` 和共享文本策略，覆盖 selector/tap_element、wait/消失等待、证据 settle、scroll search/collect 与 type/replace。`PHONE_USE_IOS_EXECUTION_CORE`、同名 localStorage 和会话 setter 已删除，不提供旧策略或回退开关。手势机制保留各宿主的 HID/WDA 适配，搜索触摸通过共享内核等待抬手；Unknown 不重放，控制栅栏禁写，settle 只报告证据支持的范围。iPhone 13 / iOS 26.3.1 真机基线见 [2026-12-10 记录](design/m0-baseline.md)；历史验收记录保持原样。

文本路由保留传输后备：只有 WDA 在任何清空/按键前返回 Unavailable 才允许改走可用的原生控制，追加输入还可改走 HID；清空已发送、部分输入、Unknown 或读回失败均不重做。HID ASCII 按键和非 ASCII 剪贴板粘贴的结果始终为 readback unverified，HID 连接失败为 NotSent；没有可读字段时不盲目替换。粘贴提示交给用户截图确认，45 秒后按事务令牌还原未被其他复制操作改动的剪贴板，粘贴时不另发 Return。WDA 的多行/Tab 原样输入，空白变换导致无法核验时不补发控制字符，也不据此另发 submit。

M1 preserves v1 wire compatibility. The parsed plan retains Auto versus Explicit then-settle intent, which the platform execution cores apply; this does not claim full execution semantics v2. Health/capability snapshots default to Unknown, carry per-capability TTL and epoch/revision, and are consumed as complete `health_updated` snapshots. Legacy ready/state events remain readable without inventing streaming-touch support. Initial probe/TTL constants are 2/10 seconds; browser background performance is not validated yet.

MCP responses append `operationId`, `trace`, `delivery` and optional `error` to structured content, preserving existing geometry, elements, delivery/readback/stage and collection fields. Native traced daemon responses use the same optional facts on the existing flat Response wire format. Every MCP call receives a new server ID; these IDs provide correlation only, not cross-call or restart idempotency. No client `_meta` or query-operation tool is required. Legacy errors retain their user-facing message but receive a content-free conservative `OPERATION_NEEDS_RECONCILIATION` envelope; no message substring grants a retry. Runtime relay logs record lengths, durations, IDs and fixed error codes, never SDK error/timing strings or argument contents.

Known parser differences for this migration:

| Previous paths | M1 decision |
|---|---|
| Native MCP allowed some values beyond the remote parser's global bounds | Both tool modes use the same global bounds; local app URL schemes remain explicitly permitted. Empty app names are rejected before dispatch. |
| Remote model parsing lacked selector/scroll/wait-disappeared fields advertised by MCP | Read the shared catalog fields; keep existing selector and wait execution behavior, including P0 fixes. |
| Protocol Compatible ignored all extra tool keys | Tool keys now follow the catalog in both modes; legacy native Request wire metadata remains additive/ignored. |
| Type policy also selected URL trust | Host-selected Local/Remote trust now controls URL schemes and developer-tool scope independently. |
| Bare native `/command` and relay Requests have no MCP composition executor | The converter parses batch/then for MCP; native-only projections explicitly reject requested then readback instead of silently dropping it. No REST batch/then execution is added in M1. |

M1 validation limits: parser/catalog and native error wire tests, real in-process HTTP MCP → Job → fake relay concurrency, shared-read links, revision/TTL rejection and content-free relay log formatting are covered. Daemon actor → device raw-span ancestry, exhaustive Apple/model failure log capture, background-browser probe timing and device performance still need follow-up validation; these are not claimed as passed. No M2+ execution strategy or REST composition executor is introduced here.


M1 review corrections: a native `op` always takes precedence over `tool/args` (notably `task_step`); those fields describe host metadata, not a second device dispatch. Relay wire validation remains at the execution host, inside its serialized queue: malformed requests return a NotSent/Preflight error under their request ID, leave later work runnable, and still consume their ID. Device error messages retain useful diagnostics up to 1600 characters, after redacting the requested type/replace text and credential/pair-record values; this does not permit SDK payloads in runtime logs. Known schema fields and batch step numbers appear in argument errors; arbitrary unknown names and values do not.

`device_requests/device_ms` in MCP runtime logs count owned I/O (`io_accounting=owned`), not every I/O a waiter benefits from. Ordinary MCP device calls bypass shared reads. For native shared captures, `traceLinks` preserves each trace and adds `shared`, `role` (owner/waiter) and `ioTraceId`; an explicit shared-waiter log explains zero owned I/O. The clipboard restore failure log still excludes its opaque SDK string: XPC HTTP/2 GOAWAY errors carry peer-provided raw debug data, which cannot be certified free of clipboard content.


Remote trust audit (shared by MCP, `/command` and native relay validation):

| Legacy boundary | Contract enforcement |
|---|---|
| `tool_to_request` button allowlist | Remote permits only `home`, `back`, `volume_up`, `volume_down`, `lock`; `power`, `enter`, `app_switch` remain local. Remote tool schemas show the same enum. Platform checks still reject `back` on iOS. |
| Strict parser URL schemes | Remote permits only `http/https/tel/sms/mailto` in either argument mode; Local keeps valid app schemes. |
| Gateway blocked/local tools | Remote rejects app logs, crash reports, install/uninstall, Web Inspector and local task confirmation, including native request payloads. Other local host operations (signing, unlock reset, task metadata/control, WDA forwarding) cannot enter via remote native payloads. Safe discovery/cached daemon diagnostics remain readable; human takeover remains the explicit remote MCP host workflow. |
| Device endpoint selection guard | `RemoteScope::Device` is the default and cannot select another device. Only authenticated pool MCP supplies `RemoteScope::Pool`; tool arguments cannot grant it. |

The frozen `interfaces/mcp/tests/fixtures/remote-denied.json` table verifies the sole contract parser in Strict and Compatible modes and the gateway scope guard, then drives both gateway entry points without sockets. Optional-null handling is independent of argument coercion: `phone_swipe.seconds: null` keeps the 0.3-second contract default under Strict too, while required coordinates/text and batch wait seconds set to null remain errors. Unknown keys are still rejected even when null.

HDC native/WASM 共享执行内核现为唯一路径：selector/wait、文本、有限手势、scroll search/collect 和 settle 不再保留旧实现或开关，无回退。完整真机基线仍未完成，维护者接受此风险；能力与历史未验证项见 [M5 验收](design/m5-validation.md)。
