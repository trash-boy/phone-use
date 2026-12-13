# Phone Use 浏览器路线：网关与网页控制台

手机（iPhone / iPad、安卓、鸿蒙 NEXT）插在任何装了 Chrome 或 Edge 的电脑上，在网页里授权 USB，就能手动操作、看实时画面、下达自然语言任务，或让远程 AI 经 MCP 控制。设备协议栈（usbmux / lockdown / WebDriverAgent、ADB + scrcpy、HDC）由 Rust 编译成 WebAssembly 在页面里运行；服务器只运行 Rust 网关（可执行文件 `phone-use-gateway`，crate `phone-use-gateway`），负责会话、鉴权、MCP、AI 任务、OCR、模型调用和 WDA 签名。生产环境由同一 HTTPS origin 提供网页、REST API 和 WebSocket。

```mermaid
flowchart LR
  P[手机 / USB] <--> B[Chrome 标签页\nRust→WASM 设备协议栈]
  B <-->|HTTPS / WSS\n只传高层请求与压缩结果| G[服务器\nRust 网关与网页]
  G <--> O[按需启动 Rust OCR]
  G --> M[MCP 客户端 / AI 模型]
  G --> S[签名服务\nApple 账号、WDA]
```

网页必须保持打开：手机拔出或页面关闭时，对应会话随之结束。电脑上不需要安装任何原生程序。设计与线协议见 [docs/v2-browser-stack.md](../docs/v2-browser-stack.md)。下文部分小节记录的是早期（v1，服务器端运行原生引擎）的实测与说明，以 v2 文档为准。

## Android（浏览器 WebADB）

连接面板选择 **Android**，使用 Android 8+、支持 WebUSB 的 Chrome 及可传数据的 USB 线。先在手机「开发者选项」开启 USB 调试，再在手机上允许当前浏览器的 RSA 授权。退出本地 `adb`、Android Studio、scrcpy 和占用同一设备的其他标签页，释放 USB 接口。Android 不使用 Apple ID、Apple 配对记录、开发者签名或 WDA；iPhone 连接流程保持独立。Windows 还可能需要设备厂商提供的 USB 调试驱动，未做 Windows 真机认证。

浏览器使用固定版本的 Tango WebADB SDK，与设备直接认证。每个浏览器独立生成并保存调试私钥，私钥不会上传服务器；撤销授权可在手机的 USB 调试设置中完成。临时推送并启动官方 scrcpy 3.3.3 server（约 90 KB、Apache-2.0、SHA-256 校验），建立输入和画面通道，不安装 APK、不传音频、不自动同步手机剪贴板。中文输入使用「设置剪贴板并粘贴」，会覆盖手机剪贴板，部分安全输入框或厂商系统可能拒绝粘贴。官方来源和许可证位于 `web/android/vendor/NOTICE`，构建产物的 `licenses/` 也包含许可证。

手动与 AI 操作共用同一会话队列：截图、点按、长按、滑动、中文输入、主屏幕/返回/锁屏/音量、列出/启动/结束应用、打开 URL、查询和等待界面元素。兼容 API 仍使用 `phone_*` 工具名；Android 应用参数必须是 `list_apps` 返回的 Android package ID。时钟等厂商可变包名不走 iOS 快捷指令。旋转或显示尺寸无法核实时，坐标动作会报错，要求刷新截图。多显示器暂不支持。受保护的画面可能无法截图。

`/device/ws` 沿用现有 origin 校验、短期会话令牌、1 MiB 帧上限与单连接所有权。Android 设备 ID 使用区分大小写的 `android:` 命名空间，同一设备不能被多个服务端会话同时占用。动作不自动重试，取消会丢弃尚未派发的动作。支持 WebCodecs 时优先由设备编码 H.264（最长边 1280 像素、上限 10 fps / 2 Mbps），浏览器解码后取新画面转为 JPEG 上传；通道不可用时退回系统 PNG 截图并在浏览器缩放。连续视频只在设备和浏览器之间传输。采图核对原生显示方向，方向或尺寸变化后等待新的编码配置和画面；坐标与元素边框统一换算。手动界面观察并行采图和限时查询元素树，AI 任务观察跳过元素树查询。截图与元素查询耗时分别记录；手动界面查询保留可聚焦输入控件，AI 规划使用截图的 OCR 结果。

适配器、取消/去重和真实 Rust 网关 WebSocket 集成测试使用明确标注的 ADB/截图 fixture；它们与下述 Xiaomi 平板实测分开记录，不代表所有机型的 USB 兼容性或任务成功率。Windows、多显示器和其他 Android 版本仍待验证。

### 已完成的平板实测（2026-11-10）

Xiaomi Pad 6S Pro 12.4 / Android 14，通过 Mac Chrome 的 WebUSB 连接本地 Rust 网关，已验证真实截图、桌面双向滑动、截图坐标打开设置、长按设置图标菜单、主屏幕和返回键、包名启动设置，以及在设置搜索框中粘贴中文。横屏和竖屏均验证了画面及坐标操作；竖屏视频截图为 856×1280，稳定采图为 115–116 ms。旋转过渡期间曾出现约 3.3 秒排队，稳定采图时延不包含这段过渡。纯控制模式显式关闭设备名称头，并为关闭剪贴板自动同步的 SDK 注册独立 ACK 协议处理，避免粘贴失败及控制流提前关闭。

Chrome Network 中 5 次空闲设置页面 `/preview` 请求为 494、501、470、482、512 ms，中位数 494 ms；每次传输约 73–74 kB（含 base64/JSON）。这是本机 USB 采图、压缩及网关往返测量，不含视觉模型推理，也不代表所有安卓设备、画面或网络环境的表现。iPhone 真机测速由用户安排后续进行。

随后在同一平板桌面发现系统 PNG 原图约 4.9 MB，采图约 2920 ms。改用 H.264 后，5 次真实 `/screen` 请求的 `timings.screenshotMs` 为 112、119、120、134、110 ms，中位数 119 ms，较这次 PNG 基线缩短约 96%。截图已验证为实际桌面，坐标点击能打开设置。该比较是单次 PNG 基线与 5 次视频采图样本，不能视为跨设备统计。`/screen` 总耗时仍约 1 秒，因为元素树查询达到 1 秒预算；这些数字均不含模型推理，`sourceBytes` 在视频模式下表示两次采图间接收的编码字节数。

## HarmonyOS NEXT（浏览器 WebUSB HDC，纯 Rust 协议栈，实验性）

连接面板选择 **HarmonyOS NEXT（鸿蒙）**。仅适用于纯血鸿蒙 HarmonyOS 5+ / OpenHarmony；HarmonyOS 2/3/4 请直接选择 **Android**。手机开启「开发者选项 → USB 调试」，退出本地 `hdc` / DevEco Studio 释放 USB 接口，用支持 WebUSB 的 Chrome 或 Edge 插线连接，在手机上允许调试授权。**电脑上不需要安装 DevEco Studio 或 `hdc`**。

- **协议栈在页面里**：HDC 由 `platforms/harmony` 用纯 Rust 实现，编译成 WebAssembly 在页面里运行（`console/wasm/src/harmony`）。页面打开设备的 HDC USB 接口（`class=0xff, subclass=0x50, protocol=0x01`），完成 USB 封包、RSA-3072 握手（`RSA-PSS + SHA-512`，兼容旧版 `RSA_ENCRYPT`）与密钥保存、通道复用；只按会话（USBHead 里的 session ID）读取自己的数据包。网关只收发高层请求和结果，与安卓、iPhone 共用同一套帧协议。
- **能做什么**：`snapshot_display` JPEG 截图（可放大区域）、`uitest dumpLayout` 元素树、`uitest uiInput` 点击、长按、滑动、中文输入和按键（Home、返回、音量、电源），`bm dump` 解析入口 Ability、`aa start` 启动应用、结束应用、打开链接。截图和元素坐标都是截图像素，执行时换算成设备原生像素。
- **全功能复用**：接入后自动支持 `/mcp`、`/api/sessions/{id}/mcp`、`GET /api/sessions`、网页观战、`phone_request_human_takeover` 人工接管、手动触控以及网页聊天任务。支付、密码等受系统保护的画面无法截图时，网关会提示外部 Agent 调用 `phone_request_human_takeover`。
- **限制**：暂无实时视频，页面显示截图；长按和滑动暂不区分时长；屏幕旋转在下一次读取元素树时才会发现。这些都还需要真机验证。

## Rust/WASM 浏览器客户端

任务最多执行 100 步，默认总时限为 30 分钟（`PHONE_USE_TASK_TIMEOUT_SECS`）。任务输入框支持选择、粘贴和拖入 JPEG/PNG 图片，可预览和移除。每个会话最多 6 张，单张 5 MiB，总计 20 MiB。`ocr` 模式只将参考图的文字、置信度和参考图像素坐标发给模型。`image` 和 `hybrid` 模式会提供原图和参考图链接。发帖配图需要先通过手机系统界面保存到照片，再从目标 App 选图，导入结果以真机界面为准。

iPhone 预览优先使用 WDA 的独立 MJPEG 通道，在 AI 思考和操作期间持续更新。连接不可用时使用截图后备，过旧的流画面会暂停手动点击。预览链接只能读取对应会话的画面，会话结束后失效。

浏览器页面由 `console/wasm/src/ui` 的 Leptos CSR 组件生成。会话、HTTP、轮询、手势、Android 命令和视频帧管理位于同一个 Rust crate。`web/main.mjs` 加载 WASM 并挂载页面，`web/android` 和 `web/client.mjs` 保留第三方 SDK 的构造和互操作桥。

工作区支持 Rust 1.89+。本地构建需要 rustup、与锁定依赖匹配的 wasm-bindgen CLI 0.2.130，以及 Node 22.13+。仓库根目录的 `rust-toolchain.toml` 固定 Rust 1.99.1（与 CI、Docker 构建镜像一致），并自动安装 `wasm32-unknown-unknown` 编译目标、clippy 和 rustfmt。

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

也可用 `WASM_BINDGEN_BIN` 指定已校验的 CLI 路径，用 `WASM_CARGO_ARGS` 给 Cargo 追加参数（例如 `--config`）。`npm run build` 用 `wasm-release` 配置（`opt-level = "s"`、`panic = "abort"`、完整 LTO）编译 release WASM，去掉函数名调试段；装有 Binaryen 时再执行 `wasm-opt -Oz`（可用 `WASM_OPT_BIN` 指定路径，`WASM_OPT=0` 跳过；未安装只打印警告），然后生成 Vite 资产。2026-11-17 实测 release WASM 由 2,635,086 字节（gzip 818,398）降到 974,862 字节（gzip 297,517）；`wasm-opt -Oz` 再降到 841,204 字节，但 gzip 后约 316 KB，反而略大。`npm test` 编译调试 WASM 和根路径页面后运行测试。生成的 `pkg/`、`pkg-node/` 和 `dist/` 已加入 Git 忽略规则。`npm run typecheck` 检查 Rust/WASM 编译，`npm run test:browser` 用 Playwright 启动 Chrome/Chromium 验证页面。Mac 默认使用已安装的 Google Chrome，其他平台先执行 `npx playwright install chromium`，也可通过 `CHROME_BIN` 指定浏览器。

## 本地开发

需要 Rust（由 `rust-toolchain.toml` 选定）、Node 22.13+、Mac Chrome。WebUSB 模式由浏览器执行设备操作（设备协议栈在浏览器里，见 `docs/v2-browser-stack.md`）。Node 用于 SDK 打包和浏览器测试，运行中的网关为 Rust 可执行文件。在仓库根目录执行 `cargo build --release --locked -p phone-use-gateway`。然后从仓库根目录执行：

```bash
cd console
npm ci
cp .env.example .env
# 编辑 .env：替换 CONTROL_ACCESS_TOKEN
npm run build
GATEWAY_BIN="$(cd ../target/release && pwd)/phone-use-gateway" npm start
```

**可选的 Rust OCR**

默认 `AI_OBSERVATION=image`，无需准备 OCR。选择 `ocr` 或 `hybrid` 时，网关直接启动 `phone-use-ocr`。Rust 工作进程用 RTen 执行 PP-OCRv5 移动版检测和识别模型，支持中英文。请在仓库根目录准备模型。构建工具调用 `curl` 下载固定版本的两个 ONNX 文件、字典和许可证，逐个核对 SHA-256。已存在的文件必须匹配，工具不会覆盖它们。

```bash
export OCR_MODEL_DIR="$PWD/target/pp-ocrv5"
export OCR_WORKER="$PWD/target/release/phone-use-ocr"
cargo build --locked --release -p phone-use-ocr --bin phone-use-ocr --example fetch_models
target/release/examples/fetch_models "$OCR_MODEL_DIR"
"$OCR_WORKER" --prepare
cargo test --locked -p phone-use-gateway --test ocr_inference -- --ignored
```

将上述两个绝对路径以及选定的 `AI_OBSERVATION` 写入 `console/.env`，或在同一个 shell 启动网关。省略 `OCR_WORKER` 时先查找网关旁边的同名程序，再查 `PATH`。从旧配置升级时移除 `OCR_PYTHON`，将原有的脚本路径改成可执行文件路径。容器构建时已打包模型和程序，无需额外挂载。`--prepare` 只在本地验证和加载模型，推理时也不下载文件。工作进程通过 JSONL 顺序处理图片，按输入图片像素返回文字多边形。网关再将整屏和裁剪图映射到手机坐标。

打开 [http://127.0.0.1:8787](http://127.0.0.1:8787)，在页面粘贴服务器访问令牌并点击「连接 iPhone」。令牌仅在本页内存中使用。首次连接需要解锁手机、信任电脑，并根据原生向导完成开发者模式、Apple 账号与 WDA 签名。

前端热更新可另开终端运行 `npm run web:dev`，访问 [http://127.0.0.1:5173](http://127.0.0.1:5173)。Vite 将 `/api`、`/device` 与 `/ios` 代理至 `127.0.0.1:8787`；页面服务器地址留空即可。`.env.example` 包含这两个开发 origin。`npm start` 和 `npm run dev` 通过脚本启动 Rust 网关，默认由 Cargo 构建运行，也可在 shell 中设置 `GATEWAY_BIN` 指向预编译网关。Rust 启动时读取当前目录的 `.env`，shell 环境变量优先，原生子进程继承这些配置。需要临时换用其他工具链时可设置 `RUSTUP_TOOLCHAIN`。更改前端后，生产入口需要重新 `npm run build`。

```bash
cargo test --locked --manifest-path ../Cargo.toml -p phone-use-gateway
npm test
npm run test:rust
npm run typecheck
npm run build
```

Rust 入口测试通过独立服务进程验证 HTTP/WebSocket/TCP/Unix Socket 和原生 CLI fixture。`npm run test:rust` 自动构建网关，也可使用 `RUST_GATEWAY_BIN` 指定已构建的绝对路径。契约测试按领域分在 `tests/rust-gateway-*.test.mjs`，共用 `tests/helpers/rust-gateway.mjs`；没有设置 `RUST_GATEWAY_BIN` 时这些测试直接失败，只有设了 `SKIP_RUST_GATEWAY=1` 才跳过。迁移前的 Node 参照实现及其测试已删除，仍有价值的断言已移到这些契约测试里。中继帧只在 Rust 网关和 WASM 客户端中实现；`tests/support/relay-protocol.mjs` 是仅供测试使用的独立 Node 编码器。测试也包含发布版 SDK 的 `requestUSBAccess → pairDevice` 集成：一个明确标注的假 USB peer 回应 usbmux 版本握手，用假原生控制器与真实网关验证接口回退、恢复配对、关闭和删除会话。它没有模拟物理 iPhone、Apple 登录、Lockdown 授权或 WDA 控制成功。

## 页面行为（iPhone 流程）

空白设备框表示尚无真实截图。Chrome 点击事件会立即调用 SDK 的 USB chooser，再读取 localStorage 配对记录、创建服务端会话并配对。原始现代 USB serial 统一转成 8-16 UDID，命令使用创建接口返回的 `deviceId`。发布版 SDK 负责候选配置遍历、接口申请、usbmux 通信和配对。接入层增加两处传输适配，服务器按 USB 单包发送上限拆分 StreamData，浏览器按长度头组装完整接收包并保留后续包。原生 WebUSB getter 和方法绑定回真实 USBDevice，USB 断开监听保留原始设备引用。

`GET /api/sessions/:id` 的 `ready` 只表示原生 JSON 控制通道就绪。页面检查 `daemon.state.state === 'ready'` 后才启用 WDA 手动控制和 AI 任务。AI 未配置时仍可手动控制。手机截图的 JPEG 像素已由原生引擎换算为点击点，页面按图片实际尺寸与留白换算点按、滑动和长按，最长 10 秒。

配对期间会继续读取设备准备输出。只在原生向导提示时提交单行账号、密码或验证码；输入提交前立即清空。账号和签名由所配置服务器处理，浏览器不发送模型 API key。配对记录由 SDK 存入 localStorage；原生账号与签名资料保留在服务器隔离的运行目录中，重连可恢复。

取消连接会立即显示离线并禁用设备控制。若 SDK 配对或 USB 释放尚未结束，页面显示「等待 USB 释放」并暂时禁用重连，避免旧配对清理关闭新连接的同一 USB 设备。请等待处理结束；长时间未结束时，可刷新页面后重试。服务端 DELETE 等待最多 5 秒，但这个时限不会解除仍在进行的 SDK 配对或 USB 释放。

AI 任务执行期间暂停手动操作。确认框显示具体操作、参数和原因；拒绝即停止任务。停止会阻止后续步骤，停止前已送出的操作可能仍已执行。动作、任务创建、确认和准备输入都不自动重试，超时后应查看手机再决定下一次操作。

### 总控台断线与恢复

设备工作台的 `/api/config` 请求从发起到读完正文最多等待 8 秒。连接失败后按 2、4、8、10 秒间隔重试，后续间隔保持 10 秒。切换服务器或手动刷新会取消旧请求，迟到的响应不能覆盖新配置。相同服务器恢复后保留原有草稿和仍然可选的模型。

总控台每次读取 `/api/fleet` 后等待 2 秒再轮询。读取设备列表和停止任务的请求各有独立的 5 秒时限，包含响应正文。列表读取失败、结构不完整或最近一次有效快照超过 8 秒时，页面保留卡片和已选设备，暂停下达任务与确认操作。恢复后自动刷新。已知任务仍可停止。停止超时表示结果未知，请核对设备后再决定是否重试。批量下达任务最多等待 45 秒，未收到明确回执时不会自动重发。

每台设备同时最多下载一张缓存画面，时限 8 秒。会话、画面版本变化或退出登录时取消旧下载。支持 `frameETag` 的网关通过 `If-Match` 只返回对应的 `/frame.jpg`，版本不符时返回 412，页面在后续轮询时取新画面。读取缓存不会触发手机截图。旧网关不能校验版本时，画面按缓存标记显示。

### 画面与识别性能

网页通过 `/api/sessions/:id/preview` 获取纯图片，预览不会读取元素树。AI 运行期间该接口直接返回任务最近采集的真实画面；首张观察尚未完成时返回 `null`，页面保留现有画面。图片本身从 `/api/sessions/:id/screen.jpg` 以 Blob 读取并显示为 object URL（旧 URL 随即释放），base64 不再复制进 WASM；网关没有该路由时退回 JSON 里的 base64。任务状态每秒独立刷新，不再等待截图完成；请求失败时按 1、2、4…最长 30 秒退避，成功后恢复；标签页隐藏时暂停轮询，重新可见时立即刷新。设备空闲时短时间内的并发预览合并，设备命令执行后会使预览缓存失效。

AI 任务通过原生 `observe` 请求采图。`AI_OBSERVATION` 决定模型看到什么：

- `ocr`：只发 OCR 文字、置信度和手机点坐标，不发截图、元素树和参考图链接，任务观察跳过元素树查询。模型无法识别无文字图标、开关状态和键盘，也不能完成“保存参考图到照片再配图”的流程。
- `hybrid`：发截图、元素树和参考图（含手机可打开的链接），并附带 OCR 文字与手机点坐标。OCR 失败时这一步保留截图和可用元素。
- `image`（默认）：发截图、元素树和参考图，不启动 OCR。

`GET /api/config` 返回当前的 `observationMode`。`modelReady` 表示本地模型配置完整，不验证外部账号权限或余额。`bridgeRequired` 和 `bridgeReady` 分别表示是否依赖宿主机桥接、桥接健康检查是否成功。直接连接模型 API 时 `bridgeReady` 为 `null`。`ocrRequired` 只在纯 OCR 模式下为真，`ocrReady` 在不使用 OCR 或未配置模型时为 `null`。`aiReady` 汇总当前模式必需的条件。

`cc` 与 `codex` 的新任务会主动查询本机桥接服务，不依赖页面的缓存状态。桥接离线时，单机和群控在登记前返回 503，回执包含 `CAPABILITY_UNAVAILABLE`、`preflight` 和 `not_sent`。桥接在登记后才失效时，以各任务实际状态为准。不要根据普通网络超时判断操作是否已执行。

`ocrStatus` 取值为 `disabled`、`notConfigured`、`checking`、`unavailable` 或 `ready`。网关用合成图片做本地识别探测。探测最长 15 秒，配置查询最多等它 500 毫秒，纯 OCR 任务准入最多等待 3 秒。探测成功最多缓存 30 秒并检查子进程是否存活，失败后 2 秒可重试。纯 OCR 尚未就绪时，单设备和群控新任务均在登记前返回 503，回执标明 `preflight` 和 `not_sent`。恢复后可重新提交。已有任务仍可停止，混合模式下识别不可用时保留图片和可用元素。

网关仅在配置了模型且启用 `ocr` 或 `hybrid` 时预热 OCR 工作进程。任务取消时，正在识别的子进程会完成当前图片并丢弃结果，不会被终止重启。整屏和裁剪图使用原生引擎提供的精确坐标映射。手动 `/screen` 仍提供截图与限时 1 秒的元素树查询，MCP 快照超时沿用原配置。升级需要同时构建网关和原生引擎。

浏览器会话默认启用 `PHONE_USE_LOW_LATENCY=1`：创建 WDA 会话时请求源端高质量 JPEG，并复用低延迟等待设置。设置未被 WDA 明确确认时恢复普通手势路径。确认成功的会话中，点击保留 200 毫秒绘制窗口，滑动仍保留原有稳定检测。图片点尺寸、横竖屏及区域坐标换算保持一致；`PHONE_USE_LOW_LATENCY=0` 可关闭设备端 JPEG/等待配置，重新连接后生效。

WDA HTTP 连接按完整响应边界复用。超时、取消、不完整响应会丢弃连接；空闲连接失效时仅 GET 最多重连一次，发出的 POST/动作不重放。`Connection: close` 或无明确消息边界的响应不入连接池。

查询工具的有界文字结果直接作为下一轮只读证据，区域截图复用到下一轮 OCR，避免重新采集整屏。缺少当前屏幕 OCR 的查询结果需要重新观察后再规划坐标动作。完全匹配“回到主屏幕 / go home”、“打开设置 / open settings”、“打开时钟 / open clock”的单步请求省略首次模型规划，动作后仍观察并调用模型验证；复合或否定指令走普通流程。查询内容不写入轮询的任务快照。

任务面板显示最近一轮的观察、模型和操作耗时；API 的 `timings.capture` 进一步区分队列、截图和元素耗时，并提供 `sourceFormat` 和 `sourceBytes`（源图像二进制大小，不含 base64/HTTP 开销）。自动化覆盖模拟 WDA/USB/模型，实际公网耗时、手机文字清晰度及任务成功率仍需真机测量。

## 环境变量

| 变量 | 用途 |
|---|---|
| `CONTROL_ACCESS_TOKEN` | 必填，创建会话的服务器访问令牌；使用长随机值 |
| `ALLOWED_ORIGINS` | 逗号分隔的完整允许 origin，包含协议和端口；部署时只填写实际 HTTPS 网站 |
| `HOST` | Rust HTTP 监听地址，默认 `127.0.0.1`；容器内为 `0.0.0.0` |
| `PORT` | HTTP 与 WebSocket 共用端口，默认 `8787` |
| `RUNTIME_DIR` | 运行目录（按账号保存的 iOS 配对记录 `pair-records/`、任务回执、模型桥接 socket），默认 `.runtime`；须可写、持久化且由单个网关独占 |
| `PHONE_USE_MAX_SESSIONS` | 同时在线的会话数，默认 32 |
| `PHONE_USE_QUEUE_DEPTH` / `PHONE_USE_REPLY_CACHE` | 每个会话的队列深度和可重用命令结果数，默认各 256 |
| `PHONE_USE_COMMAND_ID_LIMIT` | 每个会话的命令 ID 上限，默认 1,000,000；结果淘汰后仍保留摘要，不重复执行，达到配额后需重连 |
| `PHONE_USE_DEVICE_TIMEOUT_SECS` / `PHONE_USE_TASK_TIMEOUT_SECS` | 等待执行器回复和单次模型任务的最长秒数，默认 45 和 1800；不延长点击的发送有效期 |
| `PUBLIC_BASE_URL` | 反向代理外部 HTTP(S) origin，决定返回的 ws/wss relay 地址 |
| `PHONE_USE_DDI_URL` | 可选：开发者磁盘镜像镜像站（与上游目录结构相同）；浏览器的 `fetch` 服务调用只允许访问 TSS（`gs.apple.com`）、上游 DDI 仓库和这里配置的目录 |
| `PHONE_USE_APPLE_ACCOUNT_DIR` | 可选：已登录的 v1 账号目录（`<数据目录>/account`），所有访问账号都用它的 Apple ID 给 WDA 签名；不设时在网页「设备」页登录，存在 `RUNTIME_DIR/apple/` |
| `PHONE_USE_WDA_UNSIGNED` | 可选：未签名 WDA 的路径，默认镜像里的 `/usr/share/phone-use/WDA-unsigned.ipa` |
| `WEB_DIST_DIR` | 前端构建目录，默认 `dist`，从仓库根目录运行时自动识别 `console/dist` |
| `LLM_BACKEND` | 默认 `cc`；只有显式 `openai` 才启用 Magpie/兼容 API；`codex` 保持可选 |
| `CC_MODEL` / `CC_MODELS` | CC 默认模型及允许选择的逗号分隔列表，默认 `sonnet` / `opus,sonnet,haiku` |
| `CODEX_MODEL` / `CODEX_MODELS` | Codex 默认模型及允许选择的列表，默认 `default`，由宿主机 CLI 决定实际模型 |
| `CODEX_SOCKET` | 宿主机 Codex 桥接的容器内绝对路径，默认 `RUNTIME_DIR/codex/bridge.sock` |
| `CC_SOCKET` | 可选宿主机 CC 桥接 Unix socket 的容器内绝对路径，默认 `RUNTIME_DIR/cc/bridge.sock` |
| `LLM_BASE_URL` | 可选模型兼容 API 根地址，如 `https://provider.example/v1`，不含账号、query 或 fragment |
| `LLM_MODEL` | 默认模型名称，页面可从服务商模型列表中另选 |
| `LLM_API_KEY` | 可选模型 key，仅配置于服务器环境 |

`cc` 与 `codex` 的模型 ID 最多 200 个 ASCII 字符，以字母或数字开头，可包含字母、数字和 `._:/-`，可选结尾 `[1m]`。无效名称会在加载配置时被拒绝。具体名称和上下文窗口是否可用仍由外部 CLI 和服务商决定。OpenAI 兼容 API 保留原有的模型目录规则。

CC 后端通过宿主机已登录的 Claude Code CLI 处理截图、任务和近期记录，每次返回操作、计划、提问或完成消息；每个连接保留 Claude 会话，空闲 5 分钟、40 步或模型变更后重建，最多 64 个会话。网关继续负责会话独占、参数校验、敏感操作确认及手机操作。CC 不获得内置工具或原生手机 socket；取消任务会终止当前规划进程。桥接服务安装方式见 [部署说明](../deploy/README.md#claude-code-on-the-vps)。CC 模式不需要配置上述三个 `LLM_*` 模型变量，也不会在 CC 故障时回退 Magpie。

聊天框的「发送」会开始任务、追加消息或回答提问；提问保留原任务目标，等待回复期间仍受停止和任务时限控制。会话聊天记录最多保留 200 条。

参考图片保存在会话持有的匿名临时文件中，仍会占用临时存储和文件描述符。文件在最后一次读取结束且会话释放引用后回收。旧版本异常退出留下的文件不会被新版自动删除。

`persisted: false` 表示回执尚未确认落盘。修复存储故障后，即使没有新任务，网关也会在下一次重试时补写。短期重试后每 15 秒尝试一次。关闭时另有一次限时 3 秒的同步机会。存储持续不可写时，正常关闭也无法保证保存未落盘的结果。

重启后，全局所有者可通过 `GET /api/tasks/history` 查看活动任务及最近 128 条终态回执。中断的任务标为 `stopped`，执行中但未收到结果的步骤标为 `uncertain`，需先查看设备实际状态。此处不保存聊天内容、截图或授权信息，也不会在重连时自动重试操作。

以下为显式 `LLM_BACKEND=openai` 后端行为：模型三个变量缺一即为未配置。客户端向 `/chat/completions` 按所选观察模式发送 Chat Completions 请求，使用 `temperature: 0`、`max_tokens: 1024`，要求模型返回校验后的纯 JSON 操作或完成消息。它不使用 function tools。服务商需要兼容这些请求参数与响应格式；已配置只表示配置完整，不能证明服务商健康。o-series 等需要不同 token/temperature 参数的模型仍需后续适配，当前没有宣称通用模型兼容性或真实模型评测。

任务模型下拉框来自同一 `LLM_BASE_URL` 的 `/models`，API key 仅由服务器发送。列表成功缓存 60 秒，失败缓存 15 秒，失败时提示并保留默认模型或上次列表。可点「刷新列表」重新读取服务器当前列表。所有返回的合法模型 ID 均可选择，账号权限、结构化输出支持和模型可用性取决于服务商。任务创建可携带 `model`，服务器校验它属于模型列表或默认模型；省略则使用 `LLM_MODEL`。每个任务固定自己的模型，运行期间下拉框禁用，执行记录展示本次模型。切换不会修改其他设备或任务的默认模型。

群控下达按钮只统计当前可用的已选设备。“全部停止”向网关请求取消正在运行和等待启动的模型任务，包括卡片未及时刷新的设备。已发送的操作无法撤回，请核对手机上的实际结果。该按钮不会结束独立 MCP 客户端和其他本机任务。

## 外部 AI / Remote MCP 接入

网关直接提供 Streamable-HTTP MCP 端点，供 Claude Code、Codex、Cursor、飞书机器人或自动化脚本远程驱动当前通过浏览器接入的 iPhone / Android 真机（复用网关的控制准入锁、队列与网页画面同步；不包含读服务器本地文件的开发者工具，并限制 `phone_open_url` 仅允许 `http/https/tel/sms/mailto`）：

1. **全局设备池入口 `/mcp`**（重连无需改地址，但需重新选择设备）
   - 鉴权：`Authorization: Bearer <CONTROL_ACCESS_TOKEN>`
   - 首次仅有一台手机在线时自动绑定该会话。手机断开或重连后不会静默改选；请重新选择并观察画面。多台在线时使用 `phone_list_devices` 查看并调用 `phone_select_device`（按 `deviceId` / session ID / `auto`）切换，或在请求头传 `X-Phone-Session: <session_id>` 指定设备。
   ```bash
   claude mcp add --transport http phone https://phone.example.com/mcp \
     --header "Authorization: Bearer <CONTROL_ACCESS_TOKEN>"
   ```
2. **单会话最小权限入口 `/api/sessions/<session_id>/mcp`**
   - 鉴权：`Authorization: Bearer <session_token>`（可在网页「连接设备」弹窗中一键复制 `claude mcp add` 命令）。
   - 权限严格限定到该会话的单一设备，浏览器断开或删除会话后立即失效。
3. **设备发现 API `GET /api/sessions`**
   - 鉴权：`Authorization: Bearer <CONTROL_ACCESS_TOKEN>`，返回活跃设备元数据（`id`、`deviceId`、`platform`、`state`、`ready`、`busy`），不返回任何会话令牌。
4. **实时观战与人工接管（`phone_request_human_takeover`）**
   - 外部 MCP 的每次工具调用会实时写入 `GET /api/sessions/<id>` 的 `mcpActivity`，网页端同步展示最近调用流、并在手机截图上叠加点击/滑动红点。
   - 当外部 Agent 遇到登录、短信/图形验证码、Face ID 或支付等步骤时，可调用 `phone_request_human_takeover(reason=...)` 挂起等待；网页端顶部弹出接管横幅并保持手动控屏可用，人操作完后点「已完成，交回给 AI」（或由外部回调 `POST /api/sessions/<id>/takeover/<takeover_id>/resume`），即可带着用户附言和最新截图恢复外部 Agent 执行。

## Linux 部署

Dockerfile 使用仓库根目录作为构建上下文，从当前源码构建 `phone-use-gateway`。Rust/WASM 阶段编译 Leptos 页面与浏览器控制逻辑，Node 阶段打包 WASM、CSS 和静态资源。构建时下载与本机 Docker 镜像相同的 Appium 官方 WDA 真机包，核对固定的 SHA-256 后打成未签名 IPA，随 Appium 的 BSD 许可证一起放入镜像。网关在 `/usr/share/phone-use/WDA-unsigned.ipa` 读取该文件用于签名。网关和浏览器的依赖声明见 [第三方声明](THIRD_PARTY.md)。

运行镜像包含网关、网页资源、Rust OCR 工作进程及已校验的 OCR 模型。服务端无需挂载 USB 设备、开启 privileged 或安装系统 usbmuxd。浏览器处理 USB 连接，并通过 WSS 与网关交换会话数据。服务器需要能访问 Apple、签名相关服务、设备支持资源以及模型服务商。

在 `console/.env` 中填写部署值，例如网站 origin `https://phone.example.com`；将 `ALLOWED_ORIGINS` 与 `PUBLIC_BASE_URL` 都设置成这个 origin。不要把真实凭证写入 Dockerfile 或镜像。然后：

```bash
cd console
docker compose up -d --build
```

Compose 只在服务器回环地址公开 `8787`，让 HTTPS 代理转发。一个 Caddy 配置示例：

```caddyfile
phone.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

把示例域名换成实际域名并配置 DNS；Caddy 自动处理 HTTPS 与 WebSocket upgrade。此示例不启用访问日志。若使用其他代理或启用日志，必须移除 `/ios/device/ws` 和 `/device/ws` 的 query：SDK 按协议在 URL 中携带短期会话 token。不要将 Authorization、准备输入或带 token 的 URL 写入代理/请求日志。单独的前端 origin 需要配置 CORS 与 WebSocket origin，首版部署建议同 origin。

`signing-state` 卷保留原生账号和签名材料，应按敏感数据管理访问和备份；运行目录与索引使用 owner-only 权限。关闭会话会终止其拥有的原生进程组并释放临时 socket，保留签名恢复资料。一个运行目录由一个网关进程独占；多实例共享卷前需要额外分布式租约。删除卷会丢失恢复资料，轮换控制令牌也会改变恢复索引键。

Dockerfile 默认使用两个 Cargo 构建任务，兼顾小内存 VPS，可通过 `--build-arg CARGO_BUILD_JOBS=1` 等调整；CI 传入 `$(nproc)`。基础镜像按 digest 固定，升级时同时更新 Dockerfile 顶部的标签和 digest。WASM 阶段使用独立的 Cargo 缓存和 `CARGO_TARGET_DIR`，不会复用原生构建的产物。许可证生成复用 cargo-about 0.9.3 官方 Linux 发布包，下载后校验官方 SHA256。`--build-arg WEB_BASE=/iphone/` 可指定 Docker 静态资源前缀，Docker 默认 `/`。本地 Vite 构建默认 `./`（也可用 `WEB_BASE` 或 `--base` 覆盖），因此同一份默认资源可由 `phone-use viewer --console-dir console/dist` 在 `/console/` 提供；该入口共用 Viewer 的 Cookie 登录并使用 `/console/api/*`，见 [Viewer 控制台](../docs/viewer-console.md)。子路径部署时，代理需去除网页路径前缀，并将同 origin 的 `/api/`、`/device/` 与 `/ios/` 转发给网关，`PUBLIC_BASE_URL` 仍填写 origin。

旧版验证过程已归档至[历史验收记录](../docs/dev/archive/console-verification.md)，不代表当前版本或线上环境的状态。当前依赖与许可见[控制台第三方声明](THIRD_PARTY.md)和[项目第三方声明](../THIRD_PARTY.md)。

## 真机验收与已知证据

支持目标是用户 Mac 的 Chrome。WebUSB 需要 HTTPS 或可信 localhost，Safari/Firefox 不支持。浏览器保留设备授权不等于取得 usbmux 接口访问权；SDK 接口失败应在页面显示原始失败原因并清理会话。

当前已观察到真实连接设备为 `iPhone18,3`、iOS `26.5.2`，Chrome chooser 能选到设备。一次当前 USB 配置的手动首候选探测返回 `Unable to claim interface`，进一步只读兼容诊断验证另一组已有 usbmux 配置能成功 claim，没有停止 Mac 系统服务。这只证明配置选择与接口访问；完整的配对、云端原生 WDA 和真实 AI 操作仍须分别验收。开发时 localhost 服务不算部署后的云端服务，测试假 peer 不算真实手机证据。

- [ ] 真实 Mac Chrome 由点击打开 chooser，允许/取消都正确处理。
- [ ] 成功独占 USB 并通过发布版 SDK 建立 WebSocket；设备拔出后 UI 离线，原生进程与 session token 被撤销。
- [ ] 在真实手机完成 Trust、开发者模式、Apple 签名与 WDA 启动；页面明确显示 WDA 就绪。
- [ ] 截图对应真实手机，竖屏/横屏的点按、滑动、长按位置正确；Home、Lock、音量和文字输入结果可见。
- [ ] 刷新和重连能恢复 localStorage 配对记录与服务器签名状态，跨设备和并发会话保持隔离。
- [ ] 配置真实文字模型后任务观察、操作和完成正确；敏感操作确认、拒绝和停止都经过真机验收。
- [x] 既有 Rust 镜像的 Linux 构建运行、HTTPS、REST/WebSocket 鉴权与代理日志配置已核验。
- [ ] Rust OCR 迁移后的 Linux 镜像构建与跨公网真机性能验收。
