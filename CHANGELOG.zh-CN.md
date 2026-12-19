# 更新日志

[English](CHANGELOG.md) | **简体中文**

每个版本改了什么，一行一条。版本号遵循[语义化版本](https://semver.org/lang/zh-CN/)；0.x 期间次版本号也可能有不兼容的变化，升级前先看「升级注意事项」。和 [CHANGELOG.md](CHANGELOG.md) 一一对应，发布说明从这两个文件里取。

## [Unreleased]

## [0.9.0] - 2026-12-19

### 升级注意事项

- 连续观察（`frameGuard`）、本地确定性快捷路径以及 macOS 本机 Android 九宫格解锁均为实验性/可选功能且默认关闭，不开启时现有 MCP、CLI、本机 Agent 和群控行为保持不变。
- 请同步升级网关、浏览器控制台和 `phone-use-ocr`，以使用「只指导」模式、分段传图及增量/局部 OCR；旧版浏览器端和旧版 OCR 进程会自动回退到原协议。
- Android scrcpy 帧守卫与可选 `WindowReader` 加速已覆盖 Chrome 合成帧与 Android 15 模拟器回归，物理设备目前仅完成小样本对照，全面真机验证前保持实验默认关闭。

### 改进

- **连续观察与操作前复核（实验）**：单设备 WebUSB 任务在 iOS/iPadOS（WDA MJPEG 与 iOS 27+ 原生 HEVC）、Android（scrcpy 实时流）和 HarmonyOS NEXT（HDC 取帧）上将坐标操作（点击、长按、滑动）绑定到单次观察引用与控制代次；执行前复核画面、前台和几何，界面大幅变化时中断在途规划，仅在确认未发出（`not_sent`）的预检拒绝后重规划。
- **Android scrcpy 实时流融合与读树提速**：区分 H.264 压缩波动与真实画面/64×64 触点区域变化，支持按键短高亮动画等待、scrcpy 控制流直发受保护点击与视频启动失败重试一次；同时结合可选 `WindowReader` 进程预热、计算器中间步提前读树（`P`/`F`）与单次观察内 XML 解析复用。
- **只指导不代操作 & 截图查找文字**：单设备 WebUSB 工作台新增只读「只指导」入口（支持上传前本地框选裁剪），不持有设备控制权或租约，仅在静态预览上展示建议；内置 OCR 关键词查找，支持内存行索引与原图高亮定位。
- **待确认操作位置预览与快捷急停**：受保护坐标步骤在等待人工审批时可点击「查看操作位置」，在模型规划时的静态截图上预览计划的点击或滑动落点；单设备工作台 1 秒内连按两次 Esc 可快速停止当前任务。
- **分段传图、增量/局部 OCR 与并行前台核验**：受保护的 WebUSB 观察提前传图以并行缩略与 OCR；`phone-use-ocr` 支持相邻观察复用未变化的全图检测框与文字行推理，并支持计算器结果区顶部局部 OCR；iOS（WDA/AX）与鸿蒙并行读取独立的前台、旋转与锁屏状态，同时降低 XML/AX 界面树解析分配开销。
- **本地快捷路径（实验）**：在 `frameGuard` + `hybrid` 模式下，对白名单首轮导航（打开设置、打开时钟、回到主屏幕及需人工确认的设置项行定位）和计算器逐键核验任务提供网关本地执行路径，同时保留完整输入前复核与原生+OCR 双重校验。
- **本机 Android 九宫格解锁（macOS，可选）**：新增 `phone-use android-pattern`（存入 macOS 登录钥匙串）及 `phone-use android-unlock` / `phone-use task run --android-unlock`，每次划动前先挂起自动解锁，失败或中断绝不自动重试。

## [0.8.0] - 2026-12-13

### 升级注意事项

- 可选的 Android 窗口读取通道已在 Android 15 模拟器上验证，iOS WDA 切换逻辑已通过模拟测试。这两项改动的真机性能仍待验证。
- 网关的宿主机模型桥接和 OCR 已迁移到 Rust。更新服务命令以运行 `phone-use-agent-bridge`。本地启用 OCR 时移除 `OCR_PYTHON`，将 `OCR_WORKER` 指向 `phone-use-ocr` 可执行文件，`OCR_MODEL_DIR` 指向已校验的 PP-OCRv5 模型目录。默认 `image` 模式无需配置 OCR。
- 新配置和构建参数使用 `PHONE_USE_*`。仍可读取受支持的 `ICTL_*` 旧设置。同一来源下新名称优先，显式空值也不会回退。请先升级程序，再按需调整已有配置文件。
- macOS 运行 `phone-use service migrate-launchd` 可预览服务名称迁移。只有加 `--apply` 才会修改服务，请在没有活动任务的维护窗口执行。

### 改进

- iOS WDA 确认应用界面稳定后可提前开始读取，下一次输入仍会等待启动保护期结束。本机 USB 和 WebUSB 统一通过前台窗口确认 Home 操作，无法确认时不会再次按键。
- Android 14 及以上版本可在本机守护进程中[启用短时窗口读取进程](https://github.com/trash-boy/phone-use/blob/v0.8.0/platforms/android/ui/README.md)，加速元素列表和任务观察，无需安装 APK。加速读取与系统命令回退共用一次观察的超时额度。
- Android 会复用设备型号和系统版本。屏幕坐标映射建立后，每次点击前会并行检查前台窗口和屏幕几何信息。原生截图减少了一次整帧复制。
- 本地 OCR 最多使用 4 个 CPU 线程，减少图像预处理和文字解码的计算量。模型和检测分辨率保持不变。
- Debian 软件包同时标注 Phone Use 贡献者和继承代码的 MIT 版权。新增[模块来源审计](https://github.com/trash-boy/phone-use/blob/main/docs/provenance.md)。
- MCP 默认使用 `phone_*`。已发布的输入别名保留相同的操作和回执语义，包括出错时的送达状态。新增 [NAS 命名迁移工具](https://github.com/trash-boy/phone-use/blob/main/deploy/nas-migration.md)，可在不升级运行版本的情况下预览变更。

### 修复

- 单机和群控任务在登记及申请设备控制权前检查宿主机桥接。直接指令在执行前再次核验，桥接离线时明确拒绝启动。
- 任务回执写入失败后，网关空闲时继续重试，关闭时也会限时补写。
- 网关参考图和命令 ID 临时文件在写入前移除目录项，进程异常退出后由系统回收，不扫描或删除旧目录。
- 页面读取配置和响应正文合计限时 8 秒。同一服务器的请求失败后自动重试，保留草稿和模型选择。
- 网关与宿主机桥接共用模型名校验和请求容量规则，支持 20 MiB 参考图以及完整请求和续谈内容中的手机截图。使用更大请求前请先升级桥接程序。
- Codex 启动回执迟到时，桥接会中断对应轮次。无法确认结束的进程不再接收新请求，其他在途请求完成后退出。
- 桥接独占自己的工作目录，异常重启时只清理可核验归属的临时输入，保留旧版遗留文件。
- 纯 OCR 模式在任务登记前验证本地推理能力。控制台显示 OCR 启动、失败和恢复状态，混合模式仍可使用图片。
- 总控台读取响应正文卡住时也能超时恢复。设备列表异常或过期时保留最近的有效卡片和停止入口，暂停新任务和确认操作。停止请求超时后可手动重试，不自动重发任务。
- 总控台每台设备只保留一个进行中的画面下载。网关按版本校验缓存图片，切换会话或版本时取消旧下载。
- NAS 回退前核对原始容器身份和部署配置，请保留私有迁移记录至回退完成。
- macOS 服务标签迁移在启动和回滚后验证守护进程套接字与 Viewer 的 HTTP 身份，也能正确区分名为 `viewer` 的实例和它的控制台。
- 远程事件流只扫描新增字节和可能跨块的分隔符，避免长事件分块传输时反复扫描造成超时。
- 修复总控台更新画面时效时可能中断轮询的问题。设备重连后，会话和活动日志会继续刷新。
- 修复 iPhone 在空闲时断开并重连 WDA 后首次读屏无法自动解锁的问题。守护进程先以只读方式获取同一设备的新元素树，确认锁屏界面后才使用已配置的自动解锁。

## [0.7.1] - 2026-12-12

### 升级注意事项

建议将网关、Node 和控制台一起升级到 0.7.1，确保群控停止能覆盖排队任务。配合旧网关使用时，控制台只能逐个停止当前已知的任务。

### 修复

- 修改任务目标会取消旧目标下尚未发送的操作和确认请求；已发送的操作仍等待实际回执。
- 迟到的 MCP 截图不再把操作前的画面重新标为最新预览。
- 各平台的任务历史均区分结果不确定与明确失败。终态回执未保存时控制台会提示，恢复落盘后自动清除。
- 单台设备响应慢不再拖住整个群控台，只有对应卡片暂时标为过期。
- MCP 自动选机不再把旧操作静默转给新设备。重连后请重新选择会话。只改设备名称不再导致 Node 断线。
- 群控“全部停止”现在会取消等待启动的网关任务，不依赖卡片是否及时刷新。下达按钮按实际可用设备计数。
- 画面与坐标信息按同一次采集绑定，旋转屏幕时也不会错配。明确不确定的输入或副作用不再当作成功，旧设备的只读等待超时可以重新规划。
- 尚未成功保存的回执不会被普通历史保留上限提前淘汰。
- 延迟到达的消息不会再修改下一任务或误开新任务。人工交还控制权后，各 MCP 对话必须自行重新观察，网页刷新不再代替 AI 确认画面。
- 中继写入阻塞时仍可响应停止请求。过期参考图片会释放上传配额和磁盘空间。
- 上一条消息的回执不会清掉新草稿的图片。群控明确整批拒绝时恢复原草稿，不覆盖后续编辑。
- 中继回执阻塞时仍能取消排队中的操作。停止任务会保留已确认的结果。旧版执行器的元素未命中回执可正确识别，必要操作未发送时会中止后续输入。
- 任务完成前会核对最新目标，迟到的旧指令不能覆盖新消息。停止后可直接发送新任务。重复引用同一图片不会重复排队保存图片内容。
- MCP 对话分别记录各设备的观察结果。人工拒绝交还或请求方离开后，重新读屏可恢复人工操作和新任务启动。
- 同一会话内迟到的预览不会覆盖新画面。群控会标记已失效的帧，排除已有任务的设备。停止回执无效时会提示核对结果。
- 控制权交还后，迟到的手动操作会被拒绝。重连前的点按回执不会再改变新会话的输入状态。手动输入按实际送达情况保留草稿，截图刷新失败不会回填已发送的文字。
- 外部 MCP 接管与网关模型任务互斥。损坏的截图和空白元素回复不能恢复输入。交还后取消读屏时，人工可重新观察并恢复操作。
- 网关收到有效设备回执时立即记录步骤结果，包括共享读屏。修复鸿蒙滚动结果和旧版守护进程只读超时的误判。
- 任务达到消息上限时仍可回答最后一个问题，结束后释放未处理的图片。重启后优先显示刚被中断的任务。
- 群控跳过忙碌或处于人工接管状态的设备。停止警告不会被下达成功提示覆盖，旧版网关逐个停止已知任务并提示范围。只读状态查询不再使画面过期。
- 设备被模型任务接手后，即使任务已经结束，之前发起的手动请求或 MCP 调用也不能继续发送旧输入。因设备忙或队列满而被拒绝的命令会标明未发送，并保留之前的回执。

## [0.7.0] - 2026-12-12

### 升级注意事项

- 独立网关更名为 `phone-use-gateway`，请更新自定义启动命令和 WDA 路径。本机 Docker 镜像及容器默认名改为 `phone-use:local` 和 `phone-use`。已有部署参见[迁移说明](https://github.com/trash-boy/phone-use/blob/v0.7.0/deploy/README.md#upgrading-the-gateway-from-060)。
- 从源码安装时，在仓库根目录执行 `cargo install --path apps/cli --locked`。网页构建和网关 Dockerfile 已移到 `console/`。升级时保留原有 Compose 项目名、配置和持久化卷。
- 请同步升级网关和 Node，启用设备侧独占租约和取消回执。每个网关需独占一个可写运行目录。已安装的 macOS 服务保留原注册名称。

### 改进

- 管理员可在重启后查看任务回执。中断的任务会停止，不自动重放输入，结果不确定的步骤会标出供核对。
- 群控按配置的会话上限接收设备，分批启动任务，按选择顺序逐台返回结果。长会话淘汰缓存结果后仍会拦截重复命令。

### 修复

- 取消正在启动的任务不再导致设备一直被占用。输入操作排队后请求的截图不再复用操作前的画面。
- 发送前拦截过期操作。未发出的操作不再要求人工核对，Node 取消操作后及时回报结果，不必等到设备超时。

## [0.6.0] - 2026-12-12

- 补齐控制台英文界面并支持即时切换；保留浏览器直连 USB 时仅向管理员开放的 Apple ID 设置；后台服务在受限 PATH 下也能找到本机的两种 AI CLI。

- Phone Use 在 [trash-boy/phone-use](https://github.com/trash-boy/phone-use) 独立维护。两个 Docker 构建均从同一 Appium 官方版本获取 WDA，核对固定的 SHA-256 后打成未签名 IPA，并随镜像附上相关许可证声明。

- **迁移说明：** `phone-use viewer` 现在提供统一控制台（`/` → `/console/`），旧界面已移除。发行二进制和本机 Docker 镜像内嵌完整控制台/WASM 资源；`--console-dir` 仅用于未内嵌资源的开发构建。旧 `/?token=` 书签、登录、MCP、画面与本机 API 保持可用；独立网关行为与本机 AI 后端选择不变。

- 在 `phone-use viewer` 的同一端口 `/console/` 内嵌网关舰队控制台，共用登录。通过原 relay 编解码及内存通道接入守护进程当前设备，跟随切换，保留旧 Viewer 和独立网关/node。新增 `--console-dir` / `PHONE_USE_CONSOLE_DIR` 与资源构建说明，启动无需 Python/OCR。 补全工作台与 WebUSB 的挂载路径，以及本地接入会话按 view/operate/owner 角色使用 Cookie 的权限；远程会话仍保持能力令牌隔离。

- 新增原生共享认证库 `ictl-auth`，统一 viewer 与网关认证：网关命名角色令牌（operate 使用全局 MCP/舰队任务，view 读取舰队/缓存画面，owner 保留原全局管理与审批权限；会话专属路由仍需会话凭据）及 CLI、兼容原控制令牌的 owner、限速 Cookie 登录与 256 位随机会话口令。保留 viewer 文件/迁移及控制台原令牌登录，新签发 Cookie 收紧为 `SameSite=Strict`。

- Viewer 操作现在使用与 MCP 相同的契约校验；无效值会在到达设备前被拒绝。

- 新增 `phone-use node --gateway URL`，把本地守护进程当前控制的 iOS、Android 或 HarmonyOS 设备接入网关。跟随设备切换、固定请求目标设备、关闭 socket 取消调用，并通过共用的 `phone-use-node::RelayBackend` 接口退避重连。令牌使用 `CONTROL_ACCESS_TOKEN`，远程网关必须使用 HTTPS。用穷尽匹配限定允许的请求，丢弃网关传入的任务/鉴权元数据；开发工具需显式开启 `--allow-dev-tools`，守护进程不可达时拒绝启动。

- 新增默认开启的 `ios-signing` Cargo feature；`--no-default-features` 可移除 iOS WDA 的 Apple 签名依赖，保留安卓、鸿蒙、已安装 WDA 和 iOS 27 原生控制。签名请求会明确提示缺少功能，已有账号和状态数据保持兼容。
- MCP 工具统一从 `iphone_*` 改名为跨平台的 `phone_*`。旧名称永久作为输入别名保留，批量步骤也兼容。`tools/list` 默认只列出新名称；在 MCP 服务端环境中设置 `PHONE_USE_LEGACY_TOOL_NAMES=1` 可只列出旧名称。Claude Code 权限白名单请将 `mcp__phone__iphone_tap` 迁移到 `mcp__phone__phone_tap`（迁移期间可同时保留两者）；中间的 `phone` 是注册的服务名。也可用该环境变量继续配合原白名单使用旧名称。

## [0.5.0] - 2026-12-11

- 修复 iOS 26.3.1 真机回归（#56）：`scroll_collect` 过滤无文本行，以内容锚点判断重叠，避免重复结构子节点提前终止扫描；滚动后回读失败仍保留 `CONTACT_RELEASED`。`then=elements` 仅等待树落定，像素锚点允许 `VISUAL_STILL` 容差；按阶段本地化控制栅栏提示，并在错误及 `phone-use status` 中显示协调代次。
- 修复 Android 14 / MIUI 与 HDC 真机回归（#57）：新增可配置的 `ScrollBackend::landing_budget()`（Android 为 10 秒），让 `UiNode.window_key` 不受 Android 14 递增 `<window id>` 影响，瞬时错误后继续使用 `--windows`。Android/HDC 共用 `ictl_execution_core::collection` 重叠处理并过滤分屏静止窗格；Android 文本预算增至 20 秒，归一化 `*EditText` 子类身份（`ClearableEditText` ↔ `EditText`）。ADBKeyBoard 预检失败保留 `NotSent` 并给出可操作提示，Android Tree/Pixels 落定限定作用范围。
- 重写中英文 README，让安装、能力与用法更清晰易读（#55、#59）。

- **BREAKING:** iOS daemon 与浏览器 native/WDA 统一使用唯一执行内核；移除 `PHONE_USE_IOS_EXECUTION_CORE`、同名 localStorage 与会话 setter，以及 `PHONE_USE_LEGACY_TOOL_PARSER` 和旧工具解析器。M1 契约为唯一解析路径，保留 Compatible 输入；旧执行策略和解析器均无回退。

- **BREAKING：** Android／鸿蒙执行内核成为唯一路径，移除 `PHONE_USE_ANDROID_EXECUTION_CORE`、`PHONE_USE_HDC_EXECUTION_CORE`、同名 localStorage 项及 `executionCore` 构造选项；删除旧实现，无回退。维护者接受完整真机基线未完成的风险；iOS 不变。

- 修复 iOS 新内核 settle 文案，区分元素树与像素证据；复用本次 source 的前台及覆盖证据，移除 wait 冗余请求。自动与显式 settle 在单次请求内复用一条 MJPEG 流并保留帧到达序号，遵守取消、剩余预算及 250 ms 证据窗口，无廉价流时显式等待回退 PNG。

- 修复 macOS/iOS 26 开发者镜像检查：CoreDevice 确认可用且兼容时跳过 cryptexd 查询。DDI 准备失败按 5–60 秒退避持续重试，不消耗 WDA 崩溃重启额度、不影响已有 Ready runner；保留连续三次挂载失败清缓存及真实崩溃最多三次自动重启。

- 修复 P2 日志、错误与 URL 脱敏：Apple/服务日志仅记录稳定分类码，前端错误与 node 会话解析不再泄露上游秘密，relay 拨号前剥离查询令牌。Apple 登录 HTTP 超时撤销提交资格，WDA 缓存发布同步核对磁盘凭据代次。
- 收紧 native/tool/legacy 契约：统一坐标、截图与回读区域、文字长度/NUL 边界和脱敏诊断，远程批量按键 schema 与设备/WDA/回读能力校验一致，拒绝非字符串设备选择。
- Fleet 与工作台默认仅在内存保存令牌，显式记住才持久化且最长 30 天；失效令牌及时清除，切换主体清理恢复、输入与通知状态，首次连接不再误报恢复。Fleet 按稳定设备身份保留选择与缩略图，快捷键保护 IME 和未发送草稿；局域网 HTTP 通过安全随机盐与纯 JavaScript SHA-256 回退维持阅读连续性。

- 保留 ADB 发送前失败的原始诊断，避免将含可见节点的 Android 高层窗口误判为未决遮盖；恢复 WDA 锁屏报错后的只读状态复核，不补按电源键。

- 修复 P1-B 三端执行器隔离：发送前失败保留 NotSent，WDA 文本不再伪报触点释放未知，HDC 完整参数拒绝解除内部禁写；人工核对同步复位执行器。node 复用同设备执行器跨 relay 重连、透传 trace，取消期间持续应答心跳且不回已取消结果，建连/关闭有界，正常停止不再多等 5 秒。
- 修复 Android 新内核真实多窗口覆盖证据、无 ID 焦点字段和 hint 读回；单次 tap 只读一遍窗口/几何，兼容 HyperOS 焦点字段和截图已建立坐标系的受限设备。
- 收敛 iOS 新内核 I/O：自动 settle 仅用 MJPEG/已有视频流，无廉价源立即返回未核验；保留截图服务缓存，复用打字尺寸/焦点读取并等待键盘就绪。daemon 在文本预算前解锁并还原剪贴板，明确报告不可还原的富媒体剪贴板；ReplaceText 接入共享核验/脱敏，结构选择器保留无标签节点，AX 故障不阻断独立操作，Home/Lock Unknown 不换路线补按，复用停止树并保留弹窗提示。
- 完善鸿蒙完整树消失证据、重复标签下的有序视口指纹、非提交替换/多行核验及边界慢滑；控制台显式手势按平台映射滑动/默认长按。实验开关仍默认关闭；回归与验证见 [P1-B 记录](docs/design/p1b-validation.md)。

- 修复 P1-A 执行策略：为滚动查找预留有界返程，命中落定后仅独立刷新一次，跨快照身份只校验目标，剥离固定栏后归并唯一匿名重叠行；显式落定保留调用方预算，断裂证据清空稳定锚点，保留截止边界成功回执；核验重复字符与字面掩码文本，区分清空键副作用和主文本投递，首帧未发送拒绝不再污染触点释放状态。清理许可绑定原控制作用域和确切 Up，并补充核心及平台回归测试。

- 修复 P0-B UI 审查回归：图片待解码不再冒充断线退役新帧，相同图片源刷新元数据保留已解码状态；Android 无本地实时能力时隐藏切换按钮，恢复 WDA 帧方向与设备点不符时回退正立截图；daemon 已明确确认无在途与无触点时可解除 viewer 丢回包造成的本地释放未知。

- 修复首批 P0-B 网页控制台和本机 viewer 输入死锁：稳定提示栏与坐标几何，保留 WASM 取消回执，补齐 WDA 实时坐标，健康静止视频与当前按需截图保持可操作；限制 WDA 冷启动探测与健康心跳，主舞台提供重试并可重挂开发者镜像，按键/文字遵守 Unknown 核对门控。viewer 不再补发孤立抬手，支持人工核对复位，WDA 重试/核对全程透传调用方 PID。新增 Rust、Node/WASM relay、viewer VM 和 Chrome DOM 回归。

- 修复 P0-A 后续回归：共享读取由各等待者持有自己的手工/任务准入直到等待结束，命中已有读取前也校验准入；隐式解锁可能已部分输入的错误保留 Unknown/Send 分类，追加通知文案和经过共享内核宿主适配时也不丢失。

- 修复 P0-A 控制权屏障：MCP 等待取消/超时保留人工控制，任务撤销与核对保留人工接管上下文。网关只读错误不再创建输入预留，共享读取不再占用已停止任务的控制租约；有限动作返回后仅可信新观察可核对，旧输入授权不会复活。
- 修复 daemon WDA 恢复：保留临时探针失败的抑制窗口，连续健康 60 秒后重置崩溃额度，计划内重签安装不扣额度并可从人工/失败状态恢复，解锁/自动化密码框保持有界周期重试。恢复 iOS 27 HID 后备、优先抬手，HID 准备完成后再启动触点计时，并发送抬手终点坐标。
- 外接设备由执行线程持有在途预留至真实结束，仅 GET/HEAD 的 WDA 转发不再误报输入。新增限人工使用的 `wda-retry --generation N` 和 `reconcile --generation N --executor-stopped --contact-released` 命令。修正只读、App/按键、连点、滚动收集和批量 MCP 的 delivery/前置错误事实；同 revision 健康心跳可续期，业务未变不增号。

- 新增 X1 跨平台交互安全：逐格审计 36 项要求/路线，将显式 await 的触点清理绑定旧手势，释放超时后新观察仍不能解除 fence，跨快照身份/行归并歧义即拒绝。native、WDA、daemon、Android/WASM、HDC 与浏览器共用取消、迟到回执和生命周期 fixture；实验开关默认保持关闭。见[验收与剩余真机检查](docs/design/x1-validation.md)。

- 修复 U1 消息、步骤、数字 MCP 日志及 fleet/feed 的实体 key：统一作用域与编码，首步改变时保留操作卡片，补充重排/追加、跨列表及跨会话 ID 复用的 DOM 恒常性回归。

- 新增 U1 A 面状态连续性：fleet/步骤/日志按稳定身份复用 DOM，锚定阅读位置并按主体恢复非秘密会话偏好，展示重连/观察/核对的阶段计时，modal 陷阱焦点并关闭回焦。恢复控制须新观察与人工核对；不存储或重放输入、令牌、图片和批准。浏览器及真机验证待完成，见 [U1 验收记录](docs/design/u1-validation.md)。

- 新增 U1 A 面离散交互安全：按设备点判定容差与滞回，补齐指针取消生命周期、有界输入队列、按传输回执更新且去重的 overlay，以及旧帧标记与禁写。Unknown 不重放，缺可信 density 时要求显式手势模式；假 TCP 服务器可忽略本机端口扫描。验证与尚待完成的真机检查见 [U1 验收记录](docs/design/u1-validation.md)。

- 新增 M6a 浏览器 iOS/daemon 宿主 WDA supervisor：最多三次自动重启、1/2/4 秒退避、启动/探测有界，耗尽进入 Failed，须人工重试。旧会话/元素引用失效，保留 Unknown 写屏障且不重放动作；UI/MCP 接入带 revision 的 M1 健康/能力快照，网关任务恢复只等待 supervisor 和新观察。保留浏览器首次明确 Ready 门槛，之前不发送 iOS status，supervisor 健康不能提前建立就绪。见[验收及边界](docs/design/m6a-validation.md)。

- 修复 M6a 浏览器 Android 任务首次只读 observe 被 JPEG 编码路径误判为无输入授权：分离图片读取的取消检查与原始输入的 fence 检查，保留只读禁写及取消语义。新增真实 relay/WASM 无 socket 回归，覆盖两个执行策略开关和有/无元素观察。

- 修复 WDA 恢复的新观察核对：同一任务持有者不换控制代次，已返回的 Unknown 可由新观察解除写屏障，旧步骤仍 uncertain、旧输入授权永不复活；status/daemon 只读请求不借输入授权。任务 stop 后若仍 Unknown，直接输入改为 409 并提示先观察，成功截图后才允许新输入；未确认静止或 contact 释放仍须明确核对。Android AI 测试 fixture 区分既有的无 body 模型目录 GET 与 completion POST，保留 Unicode 提交前确认。

- 修复任务在同代次 WDA/readiness/焦点恢复中被误判为租约失效：持有者身份与写权限分离，任务观察走只读准入，明确未输入的旧版无键盘错误保留 NotSent，显式 Unknown 不降级。新增无需 socket 的 task/control 回归测试及 Node 用例对应表；未涉及 WDA supervisor。

- 新增 M6a 控制 fence：MCP、command、fleet/任务、浏览器 relay 与 daemon 共用代次/持有者校验，接管等待执行器静止与 contact 释放；未知结果须新观察核对，静止/contact 未确认时须人工核对，禁止重放。授权传到 native/WASM 原始输入边界，relay/node 取消等待真实收尾。保留 Session 断线关闭和现有 TaskPhase；WDA supervisor 延后。验证及真机/环境边界见 [M6a](docs/design/m6a-validation.md)。

- 恢复 HarmonyOS 开关开启时的默认长按和兼容拖动，通过系统固定 longClick/drag 执行，附本地化说明与 system_fixed_hold 结果；不兼容自定义时长才拒绝并给出替代。

- 新增默认关闭的 HarmonyOS 共享内核适配（`PHONE_USE_HDC_EXECUTION_CORE`）：native/WASM 复用 selector/wait、证据 settle、文本门控和有限点击，取消等待原子回执，未知投递跨回切仍禁写。补齐可表达的 M5 成功路径：速度换算有限慢滑、共享滚动查找/收集、视口落定指纹、终点探测与有界回滚；不可表达时长/可变 hold 在输入前拒绝。上游 dump 缺经验证的密码来源，自动提交继续门控；真机基线、实时流与原生元素 API 仍未验证。

- 在 `PHONE_USE_ANDROID_EXECUTION_CORE` 下完成 Android gesture/scroll/settle 切片：native/WASM 共用有限原子手势、落定视口指纹及终点滞回；自动落定在 400ms 内比较新视频像素哈希、不读 UI 树，并复用证据供 then 回读。取消时等待当前有限 OS 手势和独立 500ms UP 清理，Unknown 不重发且禁写；native daemon/node 取消或断连时保留执行 future 至收尾。搜索使用一秒低惯性轨迹，回滚／小探测计入总上限，不可精确实现的可变 hold 明确拒绝。关闭开关保留旧路径；真机基线及完整 v2 尚未验证。

- 新增默认关闭的 M2b Android 文本切片：解析 focused/password/值完整性，native 与 WASM 共用 append/replace 核验策略。开启 `PHONE_USE_ANDROID_EXECUTION_CORE=1` 后仅可读且核验成功的字段能提交；密码／未知字段的提交请求在输入前拒绝，replace 确认清空，Unknown 禁止后续写入且不重发。普通不提交 append 只读一次焦点树并报告未核验；核验 append/replace 通常读 2/3 次树，另计窗口守卫。浏览器取消后仍等待按键 Up，独立清理期限 500ms。手势／滚动／settle 迁移及真机性能验收留待后续。

- daemon iOS native/WDA 的 `type_text` 在 `PHONE_USE_IOS_EXECUTION_CORE=1` 下复用 M3 同一文本策略和 backend，保留本机自动解锁、scope 与租约。仅核验成功才提交；密码／不可读字段的 `submit=true` 在输入前拒绝。显式等待按键释放及剪贴板清理，Unknown 不重打，文字／SDK 错误脱敏。真机基线前默认关闭，旧文本实现保留。

- daemon 的 iOS native/WDA wait、settle 与滚动查找/收集在 `PHONE_USE_IOS_EXECUTION_CORE=1` 下复用 M3 backend 和策略，保留本机租约、自动解锁、scope、fallback 与 MCP 事实；text 和旧路径保留，继续遵守受限截图、显式抬手清理及截图复用。真机验收前默认关闭。

- 浏览器 iOS native/WDA 的 `type_text` 在 `PHONE_USE_IOS_EXECUTION_CORE` 下迁入共享焦点／回读／提交策略；密码／不可读字段的 `submit=true` 在输入前拒绝，仅核验成功才提交。取消时等待释放按键及还原剪贴板，Unknown 文字投递不重试，输入／回读／SDK 错误脱敏。真机成本基线未验证前默认关闭，关开关保留旧行为。

- 新增默认关闭的浏览器 iOS native/WDA 共享内核切片，迁移 wait、证据预算 settle 与滚动查找/收集；保留命中保护，搜索触摸取消时显式等待抬手，Unknown 投递不重发。本机设 `PHONE_USE_IOS_EXECUTION_CORE=1`，浏览器将同名 localStorage 项设为 `1` 后重连；真机基线尚未验证，因此默认不开启；settle 接入预算内截图哈希和结构化证据，滚动保留停止列表回退及缓存复用。daemon 去重留待后续 PR。

- 新增 native/WASM 共用的 !Send 执行内核 Android selector/wait 切片，保留精确优先，支持结构选择器、预算取消及保守的消失证据；真机基线未通过前默认关闭：本机设 `PHONE_USE_ANDROID_EXECUTION_CORE=1`，浏览器将同名 localStorage 项设为 `1` 后重连；不代表启用完整 v2 语义。

- 恢复 MCP 与 command 共享解析中的远程按键、工具和 URL scheme 限制，保留仅 pool 可切换设备的范围；Strict 模式下可选参数 null 恢复为缺省值。

- 修复 M1 原生任务步骤被误当作设备工具的问题；Android relay 参数错误按请求回复并保持队列可用，恢复字段诊断及定向脱敏后的设备错误，明确共享读取的 I/O 归属。

- M1 将工具转换统一到 `ictl-mcp::contract`，分离参数兼容与 URL 信任，追加保守的能力／错误和 operation／trace 事实，追踪跨越网关 Job 与 relay 队列，移除 relay 运行日志里的 SDK 内容；本机短期回切开关为 `PHONE_USE_LEGACY_TOOL_PARSER=1`。

- 本机控制页失焦或隐藏时抬起实时手指，触摸来源失联时由守护进程尝试清理。

- MCP 人工接管期间阻止 AI 动作并隔离网页批准凭据；远程保留投递与回读结果，取消 iOS 组合动作的后续输入，如实上报浏览器降级健康状态，Android/鸿蒙滚动查找优先精确项。

- 修复网关静态托管下的 MCP 鉴权、优雅关闭、Apple 登录取消与签名缓存发布；Fleet 补取漏掉的新截图，Android/鸿蒙优先精确匹配元素，鸿蒙转屏后持续拒绝旧坐标直到重新截图；浏览器不再上传配对记录，发布镜像注入源码版本。

### 不兼容变更与手动升级

- **BREAKING：** 本机命令由 `iphone-control` 硬改名为 `phone-use`，没有旧命令别名，也不自动迁移。默认配置/数据目录改为 `~/.config/phone-use`、`~/.local/share/phone-use`（root：`/var/lib/phone-use`；运行目录：`/run/phone-use` 或 `$XDG_RUNTIME_DIR/phone-use`）。软件包、shell 补全、skill 也改为 `phone-use`；MCP 工具名保留 `iphone_*`。
- 服务改名：systemd 的 `iphone-control.service` / `iphone-control-viewer.service` → `phone-use.service` / `phone-use-viewer.service`（命名实例：`iphone-control@<name>` / `iphone-control-viewer@<name>` → `phone-use@<name>` / `phone-use-viewer@<name>`）；launchd 的 `io.github.derrors.iphone-control[.viewer]` → `io.github.derrors.phone-use[.viewer]`（实例标签也更换相同前缀）。
- `IPHONE_CONTROL_` 前缀的环境变量改为 `PHONE_USE_`，包括 `LANG`、`DEV_TOOLS`、`INSTANCE`、`VIEWER_*`、`URL`、`CA`、任务变量；不再读取旧名。已有 `ICTL_*` 和 `IPHONE_UDID` 等无此前缀的变量名保留，其中的路径值需手动更新。

替换旧二进制前，先停止并禁用旧服务：装过控制台服务的先运行 `iphone-control service viewer uninstall`，再运行 `iphone-control service uninstall`。systemd 软件包安装用 `systemctl --user disable --now iphone-control-viewer.service iphone-control.service`（省略没装过的单元）；Homebrew 用 `brew services stop iphone-control`。macOS 的旧 CLI 会移除自己的 launchd agent；手动处理时需 bootout 旧标签并移除 `~/Library/LaunchAgents` 里的旧 plist，避免下次登录又启动。命名实例先记录设备/端口设置，再用 `iphone-control instance remove <name>` 移除。旧版更新任务也应禁用。新命令不会替你停掉旧服务。

先备份旧配置和数据。普通用户使用默认路径，且**新路径尚无配置/数据**时，手动移动：

```bash
mkdir -p ~/.config/phone-use ~/.local/share
mv ~/.config/iphone-control/env ~/.config/phone-use/env
mv ~/.local/share/iphone-control ~/.local/share/phone-use
chmod 600 ~/.config/phone-use/env
```

将移动后的 env 文件中的 `IPHONE_CONTROL_` 键改成 `PHONE_USE_`，并更新旧路径。使用 XDG 覆盖、root 安装或自定义数据目录时，移动对应的实际目录。命名实例用新 CLI 重建，不要复用含旧路径的注册文件。然后 `phone-use service install` 安装并启动新服务，用 `phone-use mcp-config` 重新注册 MCP，更新脚本和补全中的命令名。

### 新功能

- 本机路线支持 **安卓**，通过本地 ADB server 控制：安装 Android platform-tools、运行 `adb start-server`、打开 USB 调试并接受 RSA 提示；其他 adb 工具共用同一 server。
- 本机路线支持 **HarmonyOS NEXT**，原生 USB HDC，无需 hdc 或 DevEco。打开 USB 调试，为本机路线独立于浏览器的密钥点「允许 USB 调试」。Linux 需 `70-phone-use-hdc.rules`，软件包和源码安装方法见[快速开始](website/guide/getting-started.md)。守护进程独占 HDC 接口，同一台电脑上的浏览器路线、hdc、DevEco 不能同时使用这台手机。
- `phone-use devices` / `iphone_list_devices` 列出全部平台；用 `select`、`iphone_select_device` 或 `IPHONE_UDID` 选择或固定 `android:<serial>` / `harmony:<serial>`。共享的设备操作、租约和任务控制跨平台生效；签名/WDA、自动解锁、Web Inspector、App 日志、崩溃报告、安装/卸载 App 仍仅限 iPhone/iPad。设备设置引导仍仅限 iPhone/iPad；安卓/鸿蒙可用 `phone-use service install` 或 `phone-use daemon` 启动。

## [0.3.3] - 2026-11-29

同时控制多台设备：每台设备一个实例，两个 agent 可以各控制一台手机，互不影响。

### 升级注意事项

- 有命名实例时不要降级到 0.3.2 或更早的版本：先用 `iphone-control instance remove <名字>` 移除所有命名实例（#232）。
- iOS 17–26 的设备上，0.3.2 在后台留下的 WebDriverAgent 会在 0.3.3 第一次控制它时重新启动，设备可能会要你输一次锁屏密码（「Enable UI Automation」）；之后重启时，手机能确认是记录里的那个进程才直接接上，否则重新启动（#232）。
- 旧版本停用过自动解锁的，升级后每台设备都保持停用，用 `iphone-control unlock-reset --device <UDID>` 逐台恢复（#231）。

### 新功能

- `iphone-control instance add <名字> --device <UDID>` 给另一台设备一个自己的守护进程、控制接口、控制台端口和服务；`instance list`（或 `status --all`）列出所有实例，`instance remove` 移除一个。设备相关的命令（`status`、`devices`、`doctor`、`mcp` 等）加 `--instance <名字>`（或设 `IPHONE_CONTROL_INSTANCE`）就作用于那个实例；`update` 一次处理所有实例，命名实例的服务由 `instance add`、`instance remove` 管，不用 `service`；`--instance <名字> mcp-config` 打印注册 MCP 服务的命令，注册后只控制那台设备（#232）。
- 实例之间共用 Apple ID、签名证书、锁屏密码和控制台登录；一台设备同一时间只归一个实例，别的实例会标出它由哪个实例控制。有命名实例时，默认实例固定在给它选定的那台（#232、#233）。
- `iphone-control update` 一起升级所有实例：任何一个实例有任务在进行时拒绝，升级后各实例按原来的状态启动；升级中途被打断时用 `iphone-control update recover` 收尾（#232）。
- `iphone-control login --reprovision-anisette`（或 `--confirm-anisette-origin`）记下 Anisette 状态的来源；旧版本登录过的，第一次 `instance add` 会提示先做这一步（#232）。

### 改进

- 一台设备自动解锁失败时只停用这一台，其他设备照常自动解锁；`iphone-control unlock-reset` 恢复正在控制的那台，`--device <UDID>` 指定别的设备（#231）。

## [0.3.2] - 2026-11-28

### 新功能

- `iphone_tap_element` 和 `iphone_wait_for`（以及 `iphone_batch` 步骤和控制台）现在支持可选的 `kind`、`id` 和 `match`（`auto`、`exact`、`contains`）复合选择器，可以精准区分同名控件；提供了 `kind` 或 `id` 时允许留空或省略 `text`（#229）。
- `iphone_screenshot` 以及带 `then: "screenshot"` 的操作现在会随截图返回结构化几何信息（`width`、`height`、`point_width`、`point_height`、`region`、`coordinate_scale`），MCP 客户端无需解析文字即可把放大截图中的像素换算回屏幕坐标（#229）。
- 新增官方分层 Agent Skill（`skills/iphone-control/`），提供核心操作闭环、选择器指南、输入与视觉技巧以及排错参考（#229）。

### 改进

- iOS 27 起：无障碍界面树因元素上限、超时、深度上限或系统浮层未读全而提前截断时，列元素和找元素工具现在会明确标出界面未读全及原因，不再静默漏掉元素（#229）。
- `iphone_tap_element` 在真正点击前会复核目标仍在屏幕范围内、屏幕方向未变化，且（iOS 27 起）前台 App 未切换；界面刚变时会中止点击，避免误点到新页面（#229）。
- 控制台打开多个标签页时现在共用一路按需推送的状态流，连接期间暂停冗余轮询并在无人观看或切到后台时休眠，降低守护进程后台开销（#229）。
- macOS：内置 VideoToolbox H.264 编码器现已显式标注 sRGB/BT.709 色彩信息，避免浏览器按 Rec.601 解码导致实时画面偏色（#229）。

## [0.3.1] - 2026-11-28

### 改进

- `~/.config/iphone-control/env` 或守护进程环境中留有已移除的配置项（如 `ICTL_WDA_DETACHED`、`ICTL_AGENT_GATE`）时，守护进程启动日志和 `iphone-control doctor` 现在会给出非致命提示，不再静默忽略（#223）。

### 修复

- 公网 Anisette 服务或苹果开发者接口偶发抖动或超时时，不再导致崩溃或立刻误报「Apple ID 会话已失效」通知；请求会自动重试，例行会话检查也会延后复查（#224）。

## [0.3.0] - 2026-11-26

全面架构、安全、稳定性与性能升级：控制台切换 hyper、iOS 27 无障碍树直读、usbmuxd 实时 USB 热插拔、异常重启告警以及数十项可靠性与性能修复。

### 新功能

- 守护进程重启时会检测上一次是否异常退出（崩溃、`SIGKILL`、断电或看门狗重启），写入日志并通过新增的 `daemon` 通知事件（`iphone-control notify-test daemon`）告警，崩溃循环下自动合并抑制（#219）。

### 改进

- 经 usbmuxd 的 `Listen` 事件流实时感知 USB 插拔，不再最多等 10 秒才开始准备或更新离线状态，同时保留每 10 秒一次的定期巡检兜底（#221）。
- macOS 上向本机控制台 HTTP 接口发出的控制请求现在也能识别调用方进程（经 `libproc`），本机上的 agent 不能再借控制台 HTTP 接口暂停、继续或批准自己的任务（#215）。
- iOS 27 上读界面不再绕一道 WebDriverAgent 样式的 XML：无障碍树直接变成元素树，和 WDA 读到的是同一种。这类手机上自动解锁出错时，提示里不再说「WDA 不可用」（#211）。
- 不需要手机的慢操作不再挡住点击和读界面：`doctor` 先查本机（usbmuxd、Apple ID、ffmpeg）再占用手机，崩溃报告和卸载 App 完全不占用，接着的第二台设备的信息改在后台读（#207）。
- 控制台的服务端改用 hyper（程序里的 HTTP 客户端和 MCP 本来就带着它），换掉手写的 HTTP/1.1。登录、每个请求的检查、局域网走 HTTPS、画面和任务的流都和以前一样；流改成分块发送，不再靠关连接表示结束（#209）。
- 几处更快了：边滑边找（`iphone_scroll_collect`、带 `scroll` 的 `iphone_tap_element`）每滑一次不再重新读界面（每次约省 0.3 秒）；往密码框或网页输入框粘贴，点完「允许粘贴」就返回，不再等满 5 秒；控制台页面压缩后再发（约 290 KB 降到 90 KB）；一台手机的画面打开得慢，不再挡住别的手机的页面；开发者镜像边下载边写盘（#206）。
- 用 WebDriverAgent 的手机开着多个控制台页面时，共用手机上的一路画面，不再每个页面各开一路（多开时可能让 WebDriverAgent 超出 CPU 上限被 iOS 结束）（#188）。
- iOS 17–26 上控制台的画面改经守护进程取；除了 `wda-bridge`，现在只有守护进程和手机打交道（#192）。
- 手机自动解锁或码率切换时，控制台里的手机原生画面只是暂停，不再断开重连（#190）。
- 控制台没人观看时，手机的屏幕视频占用的 CPU 更少（#187）。
- 控制台页面的轮询更少，在后台标签页时不再轮询（#193）。

### 修复

- 长时间运行的 AI 任务不再无限撑大单任务事件日志（上限 16,384 条 / 16 MiB，始终保留开始和结束记录），订阅或重追历史事件也不再阻塞守护进程的其他操作（#218）。
- iOS 27 起：往网页输入框（Safari）输入文字可以用了：「允许粘贴」的提示不用读网页就能找到并点掉，网页在提示回答之前读不出来。以前在这里输入会失败，或者字进去了却报没输进去（#213）。
- iOS 27 起：系统是任何语言都会点「允许粘贴」：按钮文字认不出时，点提示框两个按钮里的前一个（#213）。
- 带 `scroll` 的 `iphone_tap_element` 不再在列表还在慢慢停下时就点：那样点下去只让列表停住，却照样报「已点击」。现在等找到的元素停在原处（最多 2 秒）再点（#213）。
- iOS 27 起、Mac 上没装 ffmpeg 时：浏览器解不了手机 HEVC 时用的 H.264 那一路，控制台直接回绝，不再回一个空的流让页面反复重试；`doctor` 也不再说「不需要 ffmpeg」，而是说明这种画面要装 ffmpeg（`brew install ffmpeg`）（#213）。
- 客户端和守护进程用的语言不同时，守护进程的日志不再中英混杂：什么超时了、WDA 为什么不可用或起不来，都同时存着两种语言，显示时按看的人的语言（#208）。
- `iphone-control update` 说清楚升级前到底要停掉什么（AI 任务、手动开着的 viewer 和 `wda-bridge`；后台的控制台服务和空闲的 MCP 客户端会自动处理），`notify-test --help` 列出 `cert`。README、网站和架构说明重新和代码一致：工具表补上 `iphone_scroll_collect`，通知标题是带设备名的，重启守护进程不会断开 MCP 客户端，画面的几条路径按现在的做法描述（#205）。
- iOS 27 起：原生控制就绪的手机，没人用的时候每 5 分钟检查一次。开发者镜像不在了或隧道不应答时会重新准备，不再一直显示「就绪」，等下一个操作失败才发现；重新挂上镜像后，会重启之前留下的无障碍服务，否则它读不出界面（#204）。
- iOS 27 起：手机上某个进程是什么（前台 App、网页进程），10 分钟后会重新查；SpringBoard 的进程过 1 分钟、或读不出来时也会重新找。否则守护进程连续运行几周后，可能按一个已被别的 App 占用的进程号判断，或在 SpringBoard 重启后漏掉弹窗（#204）。
- 守护进程不再把最近 50 个任务的事件都放在内存里：页面或 `task events` 回放时，从任务的日志文件读（#204）。
- 控制台的 H.264 画面在第一帧之前断开（服务重启、连接断了）时，会过一阵再试，不再永久放弃；只有明确走不通的（没有编码器、浏览器解不了这种编码）才不再试。切换设备前留下的重试，也不会再过后把画面重连一次（#204）。
- AI 任务：某一步在等你确认时，可以先接管（看看或改一下）；问题会一直留着，接管时或交还后都能回答（#201）。
- 任务的事件流被彻底关掉时，控制台不再一直停在「执行中」：任务还在就重新跟上，不在了就标成已停止。重连或刷新页面时也不会再把以前的手势标记重画一遍（#201）。
- 跟着一个忙碌任务的页面或 `task events` 跟不上时，不再错过任务结束而一直挂着；任务结束时把还在进行的步骤都停下（要越出任务范围的一步和它的提问是两步），不会再有一直转圈的步骤；结束后也不会再记任何事件（#201）。
- `task run` 退出前会等命令启动的进程都停下（不理 SIGTERM 的会被强制结束）；停进程组时不再在几秒后对可能已被复用的组号补发 SIGKILL（#201）。
- 用 WebDriverAgent 控制的手机，切换到别的设备后，原来的画面流会结束，不再一直显示旧设备（#201）。
- 手机原生视频转成 H.264 时，ffmpeg 崩溃算作失败，换下一个编码器，不再无休止地重启（#201）。
- `task run --url` 在控制台不应答时，按 Ctrl-C 后 10 秒内也能停下；事件流长时间没动静或发来没有结尾的事件时会放弃（#201）。
- 一个 socket 只会有一个守护进程在跑，两个同时启动也一样；socket 从创建那一刻起就只有自己能访问；根本拿不到锁时如实报错，不再说成已有守护进程（#201）。
- 控制台和登录页只运行它们自己的脚本（带脚本哈希的 Content-Security-Policy），也不会向外部站点发送 Referer（反向代理剥离 `Origin` 时登录表单同样可用）；客户端不读数据时不会一直占着连接（#202、#220）。
- 开着 HTTPS 时，控制台只接受以它实际提供的方式打开的页面发来的操作（HTTPS，或本机的明文 HTTP）（#202）。
- 控制台在生成证书的中途被停掉，下次启动会重新生成，不再因为私钥和证书对不上而起不来（#202）。
- 用 `viewer token remove` 删掉的令牌，即使在同一秒内也会立刻失效；同时运行的几个 `viewer token` 命令不会再互相覆盖改动（#202）。
- `~/.config/iphone-control/env` 里同一个设置写了两次时，以最后一次为准，和后台服务的读法一致（#202）。
- 程序路径里有空格也能装服务；带有 systemd 或 shell 会特殊处理的字符时拒绝安装；升级时暂停过的控制台服务恢复时，不再把它的开机自启打开；配置自动更新任务失败时，连不上服务管理器也不会留下它的文件（#202）。
- 设置文件里写了 `IPHONE_CONTROL_URL` 时，控制台上的 AI 任务也能正常工作（#202）。
- 只读登录时，在画面上按下不再把触摸发给手机（之前每次都会弹一个错误），也不显示指针（#202）。
- iOS 27 起：显示时间或分数（如「6:00」「2/4」）的普通输入框，不再被当成锁屏的密码栏（之前会因此把手机判成锁着）（#203）。
- iOS 27 起：手机列出的某个元素标记和它自己的不一致时，不再把它连同下面的所有内容一起漏掉（#203）。
- 手机发来格式异常的应答时直接拒绝，不再一直读下去或崩溃。包括：无障碍服务的消息分片没完没了或过大、Web Inspector 的拆分消息超过上限、WebDriverAgent 的应答头没有结尾或分块异常。WebDriverAgent 的应答带 trailer 时也不再等到超时（#203）。
- `iphone_web_eval`：页面已经不在时立刻报错，不用等到超时；连接错位后，下一次调用会重新打开连接（#203）。
- macOS：页面取画面慢时，内置视频编码器不再越积越多（#203）。
- 按 Home 时发现有系统弹窗挡着，守护进程的应答现在也会在结构化结果里标出（`alert_reported`），和启动 App、打开链接一样；之前只读结果字段、不看文字的程序会漏掉（#200）。
- 长按和点击一样，连不上 WebDriverAgent 时改用 HID（#200）。
- 执行不了的请求（点击次数为 0、空的点击序列、不认识的按键、坐标不是有效数字）立刻拒绝，不再先排队等手机，也不会清掉缓存的界面（#200）。
- 控制台准备触摸不再算作操作：AI 任务进行中不会被拒，你接管时也不会让 agent 之后重新看一遍（#200）。
- 新版客户端发来带额外字段的列表滚动收集请求，旧版守护进程不再拒绝（#200）。
- 自动解锁不再接受不足 4 位的已存密码，和 `passcode set` 一致；`state.json` 写不出来时不会被换成空文件；通知密钥不会出现在调试输出里（#200）。
- 界面语言不是中文或英文的 Touch ID iPad：上滑后的「触控 ID」提示也认作锁屏，自动解锁会点上面的「使用密码」；之前会把锁着的 iPad 当成已解锁，之后再也不查（#198）。
- 手机（iOS 27 起）发来格式异常的无障碍应答，不会再让守护进程一直忙下去；坐标或时长不是有效数字的触摸会被拒绝，不再崩溃或点到左上角（#198）。
- 手机日志只读从现在起产生的：之前守护进程会把旧日志当成新的（比如以前出现过的「Enable UI Automation」密码框），`iphone_app_logs` 也会把它们当成刚记下的（#198）。
- 重签时，Apple ID 会话和新的签名私钥一写出就收紧权限；超时也不留下临时目录；不会留下写了一半的安装包（#198）。
- macOS：内置视频编码器解 JPEG 时的一个内存安全问题已修复（#198）。
- iOS 27 起：控制台在后台检查手机时来了操作，检查中途让路后无障碍连接不再停在半条消息上；这类检查也不再重启手机的无障碍服务，要不要重启只由操作决定（#197）。
- 任务暂停很久时，控制台的后台检查不再一直跑不了（#197）。
- 切回一台在后台准备好的手机时，即使守护进程当时正忙也马上生效，之前可能要等 10 秒；守护进程同时最多服务 256 个客户端，更多的排队等候（#197）。
- 限定了 App 范围的 AI 任务：操作拿到手机后再查一次前台 App，以防期间换了别的 App；`iphone_web_eval` 按显示页面的 App 检查（#197）。
- `iphone_tap_element` 的边滑边找和 `iphone_wait_for` 在任务暂停、被接管或调用方离开时立刻停下，不再占着手机等到超时；守护进程也把边滑边找限制在 15 次以内（#197）。
- 控制台服务拒绝格式不对的请求，精心构造的链接不能再把浏览器从控制台跳到别的网站；也不再为没登录的人等请求体（#196）。
- 控制台上的 AI 任务：以 `--` 开头的任务描述不再被 agent 当成选项；agent 的命令行里不再有任务口令，环境里也没有通知密钥（#196）。
- 页面发来格式不对的视频回执时，画面不再卡住（#196）。
- iOS 17–18：开发者镜像按这些版本需要的方式挂载，WebDriverAgent 又能在上面启动了（#186）。
- `status`、`doctor` 和事件日志里的时间改为本地时间并标明时区，之前显示的是 UTC 却没有说明（#184）。
- `iphone-control update`、`service` 和控制台更新面板里的报错跟随界面语言，之前总是英文（#184）。
- 空闲的 `iphone-control mcp`（Claude Desktop、Cursor、Claude Code 等一直开着）不再挡住更新安装，升级后下一次调用自动连上新的守护进程（#190）。
- 原生控制的手机（iOS 27 起）不再因为别的设备用过 WebDriverAgent 而触发 WebDriverAgent 重签和每天一次的 Apple ID 会话检查（以及「会话失效」提醒）（#187）。
- 重签完成后马上启动新的 WebDriverAgent（#187）。
- 按住再拖（`iphone_swipe` 带 `hold`）中途失败或超时时会抬起手指，不再留着按下的状态（#187）。
- 手机那边的数据流出错时，程序不会再无限占用内存（#187）。
- 原生控制时截图说明写「经 CoreDevice」，不再写「经 HID」（#187）。
- 守护进程开着屏幕媒体流就退出（卡死被重启、崩溃或被结束）后，手机不再一直显示「正在被查看」、一直不自动锁屏（#193）。
- HTTP 上的 MCP（`/mcp`）接受分块（chunked）发送的请求体（有的客户端和反向代理这样发），流式的回答也明确结束，代理能分清正常结束和连接中断（#189）。
- 控制台服务能接更多连接，满了时回 503，不再悄悄断开新连接（#189）。
- 浏览器解不了 HEVC、要把手机原生视频转成 H.264 的控制台页面同时最多 4 个，再多的等有页面关掉后重试（#193）。
- 停止控制台（`systemctl stop`、升级、Ctrl-C）时一并结束从页面启动的 AI 任务的 agent，之前它们会自己继续运行（#189）。

## [0.2.14] - 2026-11-24

### 新功能

- Intel 芯片的 Mac（macOS 11 及以上）可以用一行命令或 Homebrew 安装，也能用 `iphone-control update` 升级；这些版本还没在真正的 Intel Mac 上测过，遇到问题欢迎反馈（#182）。

### 修复

- 同一 Wi-Fi 里的其他设备不能再访问手机上的 WebDriverAgent；旧版本启动的 WebDriverAgent 在升级后会重启一次（#180）。

## [0.2.13] - 2026-11-24

### 修复

- 系统语言为英语、法语、德语、西班牙语等非中文的 iPhone 也能自动解锁，之前会一位密码都没输入就放弃（#174）。

## [0.2.12] - 2026-11-24

### 新功能

- Agent 可以跨屏收集列表内容，找到目标行后停留在当前页面（#170）。
- 点击、滑动和输入文字会区分已发送、未发送和结果未知，方便 Agent 判断是否先读屏再重试（#170）。

## [0.2.11] - 2026-11-23

### 修复

- `iphone-control login` 和设置向导不再在核对密码之前就收到苹果的 HTTP 403。发给苹果的 `X-MMe-Client-Info` 头被转成了小写（`mac os x`），苹果现在会拒绝这样的请求（#171）。

## [0.2.10] - 2026-11-22

### 升级注意事项

- MCP 工具收到不认识的参数时改为报错、什么都不做，不再忽略。以前参数名拼错、或者用了新版本才有的参数，调用会按默认行为执行并报成功：`iphone_wait_for` 带 `state: "disappeared"` 时直接回答文字已出现（#158）。报错里会列出这个工具接受的参数。没有声明 `then` 的工具传 `then`、`iphone_batch` 的单个步骤里传 `then` 也会报错（批量的 `then` 写在批量本身）。

### 新功能

- `iphone_type_text` 支持 `replace: true`（文字为空时清空输入框），核对替换后的输入框全文后才按回车。原生控制下替换失败时会取消全选，原文保留；经 WDA（iOS 26 及以前，或 `ICTL_IOS_BACKEND=wda`）时先清空再输入，失败时会说明原文已删掉（#162）。
- `iphone_list_elements` 的结构化结果会说明匹配数量和是否被 `limit` 截断（#159）。
- `iphone_wait_for` 支持等待文字消失；读屏不完整时不会误报成功（#159）。

## [0.2.9] - 2026-11-18

### 修复

- 原生控制（iOS 27）下，手机上的无障碍服务不再应答时，读界面不会再一直失败到重新插线为止；会自动把它重启（#152）。
- 原生控制（iOS 27）下，自动解锁不会再在密码键盘已经出来时报「调不出锁屏密码键盘」（#154）。
- 原生控制（iOS 27）下，按 Home 后马上启动的 App 不会再被送回主屏幕，守护进程刚启动后的头几个操作以前常常这样（#155）。
- 原生控制（iOS 27）下，手机上的无障碍服务把每个 App 都读成空的时，读界面不会再一直失败；这时也会自动把它重启（#156）。

## [0.2.8] - 2026-11-18

### 新功能

- `iphone_tap` 新增 `count`：在同一点一次连点几下，双击和要短时间内连点几下的入口都能点到（#141）。
- `iphone_batch` 新增 `one_gesture`：一串坐标点击（比如键盘上的键）放进一个手势里点完，快一倍左右（#143）。
- `iphone_swipe` 新增 `hold`：先按住再移动，主屏幕图标等要先长按才拿得起来的东西也能拖动了（#144）。
- `iphone_tap_element` 新增 `scroll`（`down` / `up`）和 `max_scrolls`：屏幕上没有时边滑边找，找到就点（#147）。

### 改进

- 同一个操作原样重做、界面还是没变时，结果里说明已经连续几次，并提示换个做法（#145）。
- 操作前先自动解锁了的话，结果里会说明，并写明用了多久（#135）。

### 修复

- App 内浏览器里的元素位置不再整体偏下一个导航栏的高度，按文字点击能点中（#139）。
- 第一次启动系统 App 时，不再被隐私说明页卡住一分钟、还让 WDA 重启；马上说明被说明页挡着（#148）。
- 原生控制（iOS 27）下，设置页底部悬浮搜索栏下面的行不再隔着搜索栏去点、打开搜索（#150）。
- `iphone_tap_element` 什么都没点到时，带 `then` 不再说「操作可能没生效」，返回也更快（#149）。
- 几个慢的 WDA 请求不再累计成一次不必要的 WDA 重启（#140）。

## [0.2.7] - 2026-11-15

### 升级注意事项

- iOS 27 及以上的手机改用原生控制。想继续用 WebDriverAgent，在 `~/.config/iphone-control/env` 里设 `ICTL_IOS_BACKEND=wda`（#123）。
- 从源码编译需要 Rust 1.89（#119）。
- 去掉了 `ICTL_WDA_DETACHED`：WDA 现在总在后台启动，设置文件里留着这一项也不起作用（#125）。

### 新功能

- iOS 27 及以上不再需要 WebDriverAgent：不用 Apple ID、不用签名，几秒就绪。iOS 26 及以下不变（#123）。
- WebDriverAgent 不可用时也能输入中文等非 ASCII 文字，手机询问时点「允许粘贴」（#118）。
- 带 `then` 的操作会说明界面变没变，Agent 能看出点击没生效（#121）。

### 改进

- WDA 在锁屏时也能启动，守护进程重启、升级时它不跟着断（#125）。
- 依赖升级（#119）。

### 修复

- 机器很忙时，引导菜单里在半个按键之后按的 Ctrl+C 不再被忽略（#131）。
- 原生控制的手机上，`iphone-control status` 显示「原生」，不再提示去装 WDA（#127）。
- `service stop`、`service uninstall` 也会结束后台启动的 WDA，每台手机各用各的（#124）。
- 粘贴到手机上的文字不再经「通用剪贴板」传到 Mac（#122）。
- 弹着通知横幅时，读到的是 App 的元素，不再是横幅的（#121）。
- 机器很忙时，引导菜单里的方向键不再变成字母（#120）。
- WDA 没及时应答的点击、按键，不会过一阵又落到屏幕上（#118）。
- 元素特别多的界面读得更快，列表被截短时会说明（#118）。
- 停一会儿后的第一次点按不再等重新读屏幕尺寸（#110）。
- 控制台的 H.264 或手机视频启动慢时会再试，不再一直停在 MJPEG（#109）。
- 控制台上的滑动返回更快（#108）。
- 守护进程重启后，部分设备第一次按 Home 不再慢（#107）。

## [0.2.6] - 2026-11-14

### 新功能

- 控制台画面的弱网模式，在「设置」里打开，流量约减一半（#104、#105）。

### 改进

- 控制台复用连接，Wi-Fi 下点按和查询的响应快了好几倍（#103）。

### 修复

- 控制台上手机自己的视频在 Wi-Fi 下不再卡顿（#100）。
- 控制台的点按和 Home 不再排在页面的后台查询后面（#101）。
- 控制台上按 Home 的响应时间约减一半（#102）。
- 手机重开屏幕媒体流后，控制台会重新接上画面（#104）。

## [0.2.5] - 2026-11-14

### 升级注意事项

- `--url` 指向另一台机器时必须用 `https://`（自签证书加 `--ca`），本机的 `http://127.0.0.1` 照旧（#89）。
- 只读令牌不再让手机自动解锁（#89）。

### 改进

- 登录页和控制台风格一致，有自己的明暗和语言切换（#97）。
- 守护进程或 WDA 重启后约快 10 秒就绪（#90）。
- 等「Enable UI Automation」密码时，手机上大部分时间都有密码框可输（#90）。
- WDA 卡死后约 35 秒重启，原来要 90 秒（#90）。
- 守护进程重启时，命令、MCP 调用和控制台会等它回来，不再直接失败（#90）。
- 输错令牌太多次不再连正确的令牌也拒绝（#89）。

### 修复

- 没有 WDA 时，iOS 27 以下的设备点按、滑动会马上说明需要 WDA（#98）。
- 确认不再冲掉你的暂停或接管，同时出现两个确认时依次问（#88）。
- 你暂停、接管或交还前 Agent 刚发出的一步，不会在之后才执行（#88）。
- 交还控制后，Agent 要先看过屏幕才能操作（#88）。
- 删除或更换登录令牌后，用它打开的连接 5 秒内全部断开（#89）。
- 控制台启动的 Agent 改在私有目录里工作，不再用 `/tmp`（#89）。
- 控制台出错后照常接受连接，并断开卡住的连接（#88）。
- 断电时写了一半的任务记录会被清理（#88）。

## [0.2.4] - 2026-11-14

### 升级注意事项

- 控制台和它的 `/mcp` 要登录了。运行 `iphone-control viewer token`，打开它打印的链接；经 HTTP 接入的 MCP 客户端带 `Authorization: Bearer <令牌>`。命令行和 stdio 方式的 MCP 不受影响（#79）。
- 开了 `--lan` 时，局域网里走 HTTPS，第一次打开时核对 `service status` 显示的证书指纹（#76）。
- `ICTL_AGENT_GATE`、`ICTL_AGENT_TOKEN` 改成 `IPHONE_CONTROL_TASK_TOKEN`（#64）。

### 新功能

- 任何 Agent 都能用 AI 任务：`iphone-control task run -- <命令>`，用 `task list`、`events`、`pause`、`resume`、`takeover`、`handback`、`stop`、`approve`、`reject` 控制（#64）。
- 任务可以限定 App：`task run --app`，或控制台上的 App 按钮。到了别的 App，每一步都先等你确认（#69、#70）。
- Agent 不能暂停、批准或以其他方式控制自己的任务（#75）。
- 页面刷新后，控制台会接上正在进行的任务，包括在别处开的（#64）。
- `viewer --lan` 把控制台经 HTTPS 开放到局域网（#72、#76）。
- 控制台同一端口提供 MCP over HTTP（`/mcp`）（#77）。
- 有名字的登录令牌，可以是只读的：`viewer token add <名字> [--read-only]`（#80）。
- 操作另一台机器上的手机：`mcp --url` 转到它的 `/mcp`，`task … --url` 在那里开任务、控制任务（#80、#82）。
- `service viewer install` 把控制台装成后台服务（#74）。
- 设置菜单可以用方向键选择；`iphone-control completions <shell>` 生成补全脚本（#71）。

### 改进

- 任务由守护进程管理：任务进行中，其他客户端只能看、不能操作（#64）。
- 画面只能用上方的 − / + 缩放，不再响应捏合（#68）。

### 修复

- 部分 iPhone 锁屏从约 10 秒降到约 2 秒，iOS 27 以下的 iPad 也能锁屏了（#59、#63）。
- WDA 还应答 `/status`、其他请求都不应答时，约 30 秒内会被重启（#60、#62）。
- 锁屏失败时如实说明两种锁屏办法各自的结果，不再报「WDA 刚掉线」（#61）。
- iOS 27 上，手机视频里看不到的系统弹窗会画在画面上，可以直接点（#67）。
- 控制台上的任务总结按格式显示，不再是 Markdown 原文（#66）。
- 接着多台设备时，每台的屏幕尺寸都记住，不再只记最后一台（#86）。
- 通知标题写设备自己的名字，不再一律写「iPhone」（#85）。
- 升级不再偶尔因「Text file busy」失败（#81）。
- `task finish` 之后，`task run` 保留命令自己的退出码（#78）。
- 在设置菜单里长按方向键不再回显按键序列（#73）。

## [0.2.3] - 2026-11-13

### 升级注意事项

- 从 0.2.2 升级要手动一次：脚本安装运行 `iphone-control update apply`，Homebrew 运行 `brew upgrade iphone-control`，Debian / Ubuntu 运行 `sudo apt install ./<文件名>.deb`。之后直接用 `iphone-control update`（#51）。
- 去掉了 `update rollback`。新版本起不来时仍会自动换回旧版本（#52）。

### 新功能

- `iphone-control update` 检查并安装新稳定版，支持脚本安装的服务、Homebrew 和 `.deb`。安装前会先问，`--yes` 跳过（#51、#52）。
- Debian 软件包有签名，安装前会验证（#52）。

### 修复

- 控制台显示 H.264 或 MJPEG 时，WDA 不再每 1～2 分钟被 iOS 杀掉（#55）。
- 控制台的触控恢复灵敏（#54）。
- `iphone-control status | head -1` 这类用法不再报「Broken pipe」崩溃（#53）。

## [0.2.2] - 2026-11-12

### 升级注意事项

- 新装用签名 GitHub Release 里的 `install.sh`，需要 Python 3 和 OpenSSL 3。旧版脚本安装要先用原脚本卸载，设置和设备数据会保留（#44）。

### 新功能

- 检查更新：`iphone-control update check`，或控制台的「关于与更新」（#44）。
- 脚本安装用 `update apply` 升级，`update policy auto-patch` 可开启自动安装签名补丁（#44）。
- 控制台改版，适配宽窄窗口，显示设备名称和外框（#45）。

### 修复

- 换机、转屏或断流后，点按和触控会被拒绝，不再点到旧位置（#45）。
- 关闭或冻结的标签页会释放画面连接（#45）。

## [0.2.1] - 2026-11-12

### 新功能

- iOS 27 及以上，控制台直接显示手机自己的视频：HEVC，约 60 帧，原生分辨率（#42）。
- 其他情况用 H.264，流量约为原来的 1/15，能用硬件编码就用（#42）。
- 实验开关 `ICTL_WDA_DETACHED=1`：在后台启动 WDA，锁屏时也能启动（#41）。

### 修复

- iOS 27 及以上，开着控制台时 WDA 不再每隔几分钟被 iOS 杀掉（#42）。

## [0.2.0] - 2026-11-11

### 升级注意事项

- 不再发布 Docker 镜像。先停掉容器（`docker compose down`），改用 `install.sh`、Homebrew 或 `.deb`。
- 想保留 Apple ID 会话、签好的 WDA 和解锁密码，先把容器的 `./data` 复制到 `~/.local/share/iphone-control`（[做法](https://derrors.github.io/iphone-control/deploy/backup)）。手机可能会再问一次是否信任这台电脑。
- 设置从 `.env` 搬到 `~/.config/iphone-control/env`。
- 守护进程不再自己运行 usbmuxd。Linux 上装系统的（`sudo apt install usbmuxd`），之前为容器屏蔽过的要解除屏蔽。
- 重新注册 MCP 服务：首次引导会做，或运行 `iphone-control mcp-config` 打印的命令。

### 新功能

- 一行安装：macOS（Apple Silicon）和 Linux 用 `install.sh`，还有 Homebrew 和 Debian 12+ / Ubuntu 22.04+ 的 `.deb`，都带后台服务。
- 首次引导：装好后运行 `iphone-control`；`setup --reconfigure` 可以重做任意一部分。
- `iphone-control service install|uninstall|start|stop|restart|status`。
- 控制台上的 AI 任务：输入任务，Claude Code 或 Codex 在手机上完成。随时可以暂停、接管或停止，付款、删除、发送前会先问你。
- 签名证书被吊销时会自动发现并重新签名。
- 控制台跟着切换的设备走，说明没有画面的原因，还能签名并安装 WDA。

### 改进

- 新的控制台：AI 助手、可缩放的实时画面、带 App 和元素的设备面板，中英文都有。
- iOS 27 及以上，画面像触屏一样操作：一次点按约 20 毫秒，原来约 530 毫秒。
- 画面约每秒 50 帧。

### 修复

- iOS 27 以下，控制台的鼠标滚轮恢复可用。
- 新款 iPhone 上 `lock`、`home` 快了很多，界面有动画时点按不再要 26 秒。
- iPad 上 App 切换动画中按的 Home 会再补按一次。
- 重启后，守护进程沿用上次就绪的设备。
- 守护进程还没选好设备时，`iphone-control viewer` 也能启动。
- WDA 报 `unexpected response`、没开 Web Inspector、连不上守护进程时，提示更清楚。
- `iphone_app_logs` 不再返回 Info 级别的日志。

## [0.1.5] - 2026-11-10

### 新功能

- 英文：`IPHONE_CONTROL_LANG=en` 切换工具、命令行、日志和通知的语言。
- `iphone-control viewer`：在浏览器里看着手机操作。
- 开发者工具（`IPHONE_CONTROL_DEV_TOOLS=1`）：App 日志、崩溃报告、安装和卸载 App、Safari 的 Web Inspector。

### 修复

- 所有系统语言下，元素列表都去掉滚动条。
- `iphone_uninstall_app` 拒绝不完整或有歧义的名字。
- 安装 App 和重新签名不再同时上传。
- 守护进程卡死时自己退出，由服务重启。
- 用 HID 后备时内存不再增长，`usbmuxd.log` 会轮转。
- 修复 USB 诊断与报文重组器相互递归，导致配对后页面卡住、状态不刷新、准备向导无法启动的问题。
- 浏览器转发队列短暂满载时，关闭单条流不再立即断开整个 iPhone 会话；补充流生命周期、关闭通知、USB 窗口等待及设备底层 IO 错误诊断。

- 任何系统语言下元素列表都会去掉滚动条，不再只认中文和英文：改按百分比的值和细长的形状认，不看标签。例如德语 iPhone 上不再出现 `Other "Vertikaler Rollbalken, 1 Seite"` 这样的行。

## [0.1.4] - 2026-11-07

### 改进

- 不再往 `ICTL_DDI_DIR` 里写东西；只有默认缓存在挂载失败三次后重新下载。
- `debug` 子命令要用 `--features debug-cmds` 编译。

### 修复

- 安全：`zip` 升级到 9.4.1，修复 GHSA-m665-v7pm-7grj 等问题，实际影响很小。
- 连接断开的操作不再经 HID 重做一遍。
- 访问手机、usbmuxd 和苹果服务器都有时限，守护进程不会卡死在这些调用上。
- 重新连接或切换设备后，一分钟内检查是否要重新签名。
- 取消 MCP 调用会真的停下，包括 `iphone_batch` 剩下的步骤；设备变了，批量操作也会停。
- 超时的 HID 会话不再让手机的屏幕流一直开着。
- 旧的 WDA 不会被误判为已就绪，WDA 刚掉线时会如实报告。
- iPad：锁屏时启动 WDA 后自动解锁照常工作，侧栏的行又能按名字点了。
- `doctor` 不再把苹果键盘当成手机。

## [0.1.3] - 2026-11-07

### 升级注意事项

- 自动解锁密码改为按设备保存。升级前只接着存过密码的那台设备，或先清掉密码，再用 `passcode set --device <UDID>` 逐台设置。
- 所有客户端共用设备选择，`select` 的选择在重启后保留。
- 没有 WDA 时，横屏状态下不要把设备转到另一侧横屏。

### 新功能

- 选择要控制的设备：`iphone_list_devices`、`iphone_select_device`，或命令 `devices`、`select`。
- 自动解锁密码按设备保存。

### 修复

- 屏幕尺寸跟着转屏变：截图不再被拉伸、元素不再丢失，iPad 横屏坐标正确。
- HID 后备的点按和滑动在横屏下正确，方向不明时会拒绝。
- Touch ID 设备自动解锁时先点「使用密码」，并核对数字键盘。
- usbmuxd 列表顺序变化时，不再跳到另一台设备。
- `doctor`、`status` 和重新签名读当前设备自己的 WDA 描述文件。
- `setup` 等到设备就绪再签名，`open_url` 等 App 打开后再返回。
- 切换设备后不再沿用上一台的 App 列表和屏幕尺寸。
- `IPHONE_UDID` 指向的设备不在时，不再每 30 秒重启 usbmuxd；容器里能认出第二台设备。

## [0.1.2] - 2026-11-04

### 新功能

- 预编译的 macOS 二进制（Apple Silicon，macOS 11+）。没有公证，见 macOS 指南。

## [0.1.1] - 2026-11-04

### 新功能

- 支持 macOS（Apple Silicon），不需要 Xcode。

### 改进

- 工具说明写清楚每个工具什么时候用、返回什么。
- 发布文件改名为 `iphone-control-vX.Y.Z-linux-<arch>.tar.gz`。

### 修复

- iPhone 12 mini 等手机上 `home`、`lock` 和自动解锁时的唤醒恢复可用。
- 用系统 usbmuxd 时，短暂断开后能自己重连。
- `doctor` 在 macOS 上可用。

## [0.1.0] - 2026-11-02

首个公开版本。

### 新功能

- 守护进程管理手机：配对、开发者模式、开发者镜像、隧道和 WebDriverAgent，拔线、重启后自动恢复。
- MCP 服务，15 个工具：截图、元素、点按、滑动、输入（支持中文）、按键、App、链接、等待和批量操作。
- WDA 不可用时的 HID 后备。
- 用免费 Apple ID 签名 WDA，过期前自动重签。
- Bark、Telegram 通知，可选的自动解锁。
- `setup`、`doctor`、`status`、`mcp-config`。
- Docker 镜像和预编译的 Linux 二进制。

[Unreleased]: https://github.com/trash-boy/phone-use/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/trash-boy/phone-use/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/trash-boy/phone-use/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/trash-boy/phone-use/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/trash-boy/phone-use/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/trash-boy/phone-use/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/trash-boy/phone-use/compare/v0.3.3...v0.5.0
[0.3.3]: https://github.com/Derrors/iphone-control/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/Derrors/iphone-control/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/Derrors/iphone-control/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/Derrors/iphone-control/compare/v0.2.14...v0.3.0
[0.2.14]: https://github.com/Derrors/iphone-control/compare/v0.2.13...v0.2.14
[0.2.13]: https://github.com/Derrors/iphone-control/compare/v0.2.12...v0.2.13
[0.2.12]: https://github.com/Derrors/iphone-control/compare/v0.2.11...v0.2.12
[0.2.11]: https://github.com/Derrors/iphone-control/compare/v0.2.10...v0.2.11
[0.2.10]: https://github.com/Derrors/iphone-control/compare/v0.2.9...v0.2.10
[0.2.9]: https://github.com/Derrors/iphone-control/compare/v0.2.8...v0.2.9
[0.2.8]: https://github.com/Derrors/iphone-control/compare/v0.2.7...v0.2.8
[0.2.7]: https://github.com/Derrors/iphone-control/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/Derrors/iphone-control/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/Derrors/iphone-control/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/Derrors/iphone-control/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/Derrors/iphone-control/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/Derrors/iphone-control/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/Derrors/iphone-control/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Derrors/iphone-control/compare/v0.1.5...v0.2.0
[0.1.5]: https://github.com/Derrors/iphone-control/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/Derrors/iphone-control/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/Derrors/iphone-control/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/Derrors/iphone-control/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/Derrors/iphone-control/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Derrors/iphone-control/releases/tag/v0.1.0
