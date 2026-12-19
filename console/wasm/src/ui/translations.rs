//! Console interface labels. Device text and backend results keep their original language.
pub(super) fn english(s: &str) -> &str {
    match s {
        " · 当前" => " · current",
        " · 连续执行" => " · sequential execution",
        " · 采图 {} ms" => " · capture {} ms",
        "1 个 App" => "1 app",
        "1 个元素" => "1 element",
        "1 个元素 · 列表不完整" => "1 element · incomplete list",
        "1 步" => "1 step",
        "AI 尚未配置" => "AI is not configured",
        "Android 8+：打开开发者选项和 USB 调试，在手机上允许 RSA 授权。请先退出本地 adb / scrcpy。" => {
            "Android 8+: enable Developer options and USB debugging, then allow RSA authorization on the phone. Quit local adb / scrcpy first."
        }
        "Android ADB 可用" => "Android ADB available",
        "Android 已就绪" => "Android ready",
        "Android 控制准备中" => "Preparing Android control",
        "App 范围由守护进程执行。记录仅在此浏览器清除。" => {
            "The daemon enforces app scope. Records are cleared only in this browser."
        }
        "Apple ID 已登录" => "Signed in to Apple ID",
        "Apple ID 邮箱" => "Apple ID email",
        "Apple ID（iOS 26 及以下需要）" => "Apple ID (required on iOS 26 and earlier)",
        "Claude Code、Codex 等通过 MCP 操作手机时，每次调用会出现在这里，屏幕上会用红点标出触点。" => {
            "Calls from Claude Code, Codex and other MCP clients appear here, with touch points marked on the screen."
        }
        "文字识别正在启动，请稍候。" => "OCR is starting. Please wait.",
        "文字识别不可用，请检查网关的 OCR 程序和模型文件。" => {
            "OCR is unavailable. Check the gateway's OCR worker and model files."
        }
        "文字识别暂不可用，混合模式将继续使用图片。" => {
            "OCR is unavailable. Hybrid mode will continue with images."
        }
        "Claude 暂不可用，请检查 CC 桥接服务" => "Claude unavailable; check the CC bridge service",
        "Codex 暂不可用，请检查 Codex 桥接服务" => "Codex unavailable; check the Codex bridge service",
        "Firefox 不支持 WebUSB。请改用 Chrome 或 Edge 打开此页面。" => {
            "Firefox does not support WebUSB. Open this page in Chrome or Edge."
        }
        "HarmonyOS 5+：打开开发者选项和 USB 调试并允许授权，无需安装 hdc。鸿蒙 2/3/4 请选 Android。" => {
            "HarmonyOS 5+: enable Developer options and USB debugging, then allow authorization. No hdc installation needed. For HarmonyOS 2/3/4, choose Android."
        }
        "HarmonyOS HDC 可用" => "HarmonyOS HDC available",
        "HarmonyOS HDC 握手与授权中" => "HarmonyOS HDC handshake and authorization",
        "MCP 活动" => "MCP activity",
        "Pending · 离散模式" => "Pending · gesture mode",
        "Safari 不支持 WebUSB。请改用 Chrome 或 Edge 打开此页面。" => {
            "Safari does not support WebUSB. Open this page in Chrome or Edge."
        }
        "USB 接口已授权" => "USB interface authorized",
        "USB 数据只经过此浏览器。关闭页面会断开设备。" => {
            "USB data passes through this browser. Closing the page disconnects the device."
        }
        "USB 数据只经过此浏览器；关闭或刷新页面会断开设备。" => {
            "USB data passes through this browser. Closing or refreshing disconnects the device."
        }
        "USB 数据通道已建立" => "USB data channel established",
        "USB 连接" => "USB connection",
        "USB 连接需要安全页面：请通过 HTTPS 或 localhost 打开此页面。" => {
            "USB requires a secure page. Open this page through HTTPS or localhost."
        }
        "Unknown · 先核对" => "Unknown · review first",
        "Viewer {} · 已安装 {} · daemon {}" => "Viewer {} · installed {} · daemon {}",
        "WDA / 描述文件" => "WDA / profile",
        "WDA 准备中" => "Preparing WDA",
        "WDA 就绪" => "WDA ready",
        "WDA 已签名安装" => "WDA signed and installed",
        "WDA 恢复中" => "Recovering WDA",
        "WDA 恢复失败，需要人工重试" => "WDA recovery failed; retry manually",
        "WDA 未就绪" => "WDA not ready",
        "WDA 等待人工处理" => "WDA needs attention",
        "WDA 运行中" => "WDA running",
        "WDA 需要人工处理。完成手机上的提示后重试；就绪后请重新观察屏幕。" => {
            "WDA needs attention. Complete phone prompts, retry, then observe a fresh screen."
        }
        "iOS 17 及以上。保持手机解锁、信任此电脑，并在「设置 › 隐私与安全性」打开开发者模式。iOS 26 及以下会自动签名安装 WebDriverAgent，需先在「设备」页登录 Apple ID。" => {
            "iOS 17+. Keep the phone unlocked, trust this computer, and enable Developer Mode in Settings › Privacy & Security. On iOS 26 and earlier, sign in to Apple ID on the Device tab to sign and install WebDriverAgent automatically."
        }
        "iPhone / iPad 上的浏览器都不支持 WebUSB，无法在这里连接手机。请在电脑或 Android 手机上用 Chrome / Edge 打开。" => {
            "Browsers on iPhone / iPad do not support WebUSB. Open this page in Chrome / Edge on a computer or Android phone."
        }
        "{} {} 秒" => "{} {} s",
        "{} · 外部任务" => "{} · external task",
        "{} 个 App" => "{} apps",
        "{} 个元素" => "{} elements",
        "{} 个元素 · 列表不完整" => "{} elements · incomplete list",
        "{} 台在线 · {} 个任务进行中" => "{} online · {} tasks running",
        "{} 帧/秒{}" => "{} fps{}",
        "{} 步" => "{} steps",
        "{}：{}" => "{}: {}",
        "、" => ", ",
        "一句话描述任务，下达给选中的手机，例如：打开设置，查看系统版本" => {
            "Describe a task for the selected phones, e.g. open Settings and check the system version"
        }
        "上次检查成功" => "Last successful check",
        "上次结束原因：{}\n" => "Previous stop reason: {}\n",
        "下达给 {} 台" => "Send to {} devices",
        "不支持的面板读取" => "Unsupported panel read",
        "不限 App" => "All apps",
        "与手机对话" => "Chat with your phone",
        "主屏幕" => "Home Screen",
        "交还 AI" => "Hand back",
        "仅当前设备" => "Current device only",
        "仅手动检查" => "Manual checks",
        "仅支持 JPEG、PNG 图片" => "Only JPEG and PNG images are supported",
        "仅限 App：{}" => "Apps only: {}",
        "令牌只保存在本页内存中；勾选「记住」后才会存入此浏览器。" => {
            "The token stays in page memory unless you choose to remember it in this browser."
        }
        "令牌默认只保存在本页内存中；勾选「记住令牌」后最多保留 30 天。" => {
            "Tokens stay in page memory unless you choose Remember token, for up to 30 days."
        }
        "任务" => "Tasks",
        "任务事件流不可用，正在重试" => "Task event stream unavailable; retrying",
        "任务事件流断开，正在重试。" => "Task event stream disconnected; retrying.",
        "任务失败" => "Task failed",
        "任务已停止" => "Task stopped",
        "任务已完成" => "Task completed",
        "任务已结束，但回执尚未保存。请检查网关存储。" => {
            "The task ended, but its receipt has not been saved. Check gateway storage."
        }
        "任务最近一次观察" => "Latest task observation",
        "任务模型" => "Task model",
        "任务步骤和外部 MCP 调用会显示在这里。" => "Task steps and external MCP calls appear here.",
        "任务选项" => "Task options",
        "会话" => "Session",
        "你在接管" => "You have control",
        "使用服务器访问令牌，手机重连后无需修改；多台设备时用 phone_select_device 切换。" => {
            "Uses the server access token; no changes needed after reconnecting. Use phone_select_device to switch devices."
        }
        "信任与开发者模式：在手机上完成提示。需要登录 Apple ID 时，在主机运行 phone-use setup --reconfigure。" => {
            "Complete trust and Developer Mode prompts on the phone. For Apple ID setup, run phone-use setup --reconfigure on the host."
        }
        "信任这台电脑" => "Trust this computer",
        "停止" => "Stop",
        "框选局部" => "Crop snapshot",
        "取消框选" => "Cancel crop",
        "请框选更大的区域" => "Select a larger area",
        "拖动框选，松开后预览要发送的部分。" => {
            "Drag to select, then release to preview what will be sent."
        }
        "仅发送预览范围" => "Only the area shown will be sent",
        "查看操作位置" => "Preview target",
        "收起位置预览" => "Hide target preview",
        "加载位置预览…" => "Loading target preview…",
        "位置预览不可用或已过期" => "Target preview unavailable or expired",
        "待确认的操作位置" => "Target of the proposed gesture",
        "操作依据 · 静态截图，非实时画面" => "Planning snapshot · Not a live view",
        "本地导航" => "Local navigation",
        "本地双重定位" => "Local UI + OCR match",
        "本地计算器核验" => "Local calculator check",
        "在设置页可试：在设置中点击「通用」。本地定位后仍需确认。" => {
            "In Settings, try: In Settings, tap \"General\". Local matches still need confirmation."
        }
        "在设置页可试：在设置中点击「关于手机」。本地定位后仍需确认。" => {
            "In Settings, try: In Settings, tap \"About phone\". Local matches still need confirmation."
        }
        "本地前台核验" => "Foreground verified locally",
        "OCR 复用 {} 行" => "OCR rows reused: {}",
        "并行 {} 毫秒" => "Overlap: {} ms",
        "指导方式" => "Guidance mode",
        "AI 指导" => "Ask AI",
        "查找文字" => "Find text",
        "仅将预览图发送给网关 OCR，不调用大模型。关键词留在浏览器，识别后可随时换词。" => {
            "Only the preview is sent to gateway OCR, not to an AI planner. Search terms stay in your browser. Change them anytime after recognition."
        }
        "文字识别不可用，请检查网关 OCR。未调用 AI。" => {
            "Check the gateway OCR service. No AI planner was called."
        }
        "输入关键词继续查找" => "Enter another search term",
        "未找到匹配的文字行" => "No matching text lines",
        "匹配行 {} / {}" => "Matching line {} of {}",
        "部分结果被截断或置信度较低，请核对截图。" => {
            "Some results were truncated or uncertain. Check the snapshot."
        }
        "查找关键词" => "Search term",
        "输入截图中的文字" => "Enter text from the snapshot",
        "识别并查找" => "Scan and find",
        "下一处" => "Next match",
        "已识别" => "Scanned",
        "只指导" => "Guide",
        "只指导，不操作手机" => "Guide only · No phone actions",
        "请先刷新手机画面" => "Refresh the device screen first",
        "本次指导截图" => "Snapshot for this question",
        "这是静态截图。点击获取指导后，截图和问题会发送到网关，模型按当前识别设置接收图像或文字。请先检查隐私内容。" => {
            "This is a still image. Get guidance sends it and your question to the gateway. Your model receives an image or text according to your settings. Check for private content first."
        }
        "未能获取指导，请重试。没有执行手机操作。" => {
            "Guidance unavailable. Try again. No phone action was taken."
        }
        "指导问题" => "Question about the snapshot",
        "例如：在哪里切换排序？" => "Where can I change the sort order?",
        "获取指导" => "Get guidance",
        "分析中…" => "Analyzing…",
        "点击标记处" => "Tap the marker",
        "长按标记处" => "Press and hold the marker",
        "沿箭头滑动" => "Swipe along the arrow",
        "停止任务" => "Stop task",
        "停止任务（1 秒内按两次 Esc）" => "Stop task (press Esc twice within one second)",
        "实验模式下，检测到发送、删除或授权等操作仍会询问。" => {
            "Experimental mode still asks when it detects sending, deletion or permission grants."
        }
        "停止实时" => "Stop live view",
        "停止本机任务" => "Stop local task",
        "允许" => "Allow",
        "允许操作的 App：" => "Allowed apps:",
        "元素" => "Elements",
        "全局入口（推荐）" => "Global endpoint (recommended)",
        "全选可用设备（已选 {}）" => "Select all available devices ({} selected)",
        "全部停止" => "Stop all",
        "正在停止…" => "Stopping…",
        " · {} 台暂不可用" => " · {} unavailable",
        "已请求停止 {} 个任务，已发送的操作无法撤回" => {
            "Stop requested for {} tasks. Actions already sent cannot be undone."
        }
        "公开稳定版" => "Stable release",
        "关闭" => "Quit",
        "关闭应用" => "Quit app",
        "关闭提示" => "Dismiss notification",
        "减少画面流量；原生 HEVC 会影响此设备的所有观看者，切换时短暂重连。" => {
            "Reduce screen traffic. Native HEVC affects all viewers of this device; switching briefly reconnects."
        }
        "删除记录" => "Delete record",
        "刷新列表" => "Refresh list",
        "刷新屏幕" => "Refresh screen",
        "刷新页面" => "Refresh page",
        "前台 App" => "Foreground app",
        "包含系统 App" => "Include system apps",
        "升级失败，已恢复旧版本" => "Previous version restored",
        "单张图片不能超过 5 MiB" => "Each image must be at most 5 MiB",
        "原生控制，无需 WDA" => "Native control, no WDA needed",
        "原生服务启动中" => "Starting native service",
        "反馈缓冲达到上限，操作未发送" => "Feedback buffer full; action not sent",
        "发布者" => "Publisher",
        "发行说明" => "Release notes",
        "发送" => "Send",
        "发送本机任务" => "Send local task",
        "发送消息" => "Send message",
        "发送（Enter）" => "Send (Enter)",
        "取消" => "Cancel",
        "取消接管" => "Cancel takeover",
        "取消连接" => "Cancel connection",
        "受管脚本安装" => "Managed installer",
        "只授权当前会话的这台设备，页面断开后立即失效。" => {
            "Authorizes only this session's device; expires when the page disconnects."
        }
        "只读登录：可以查看任务和进度。" => "Read-only login: view tasks and progress.",
        "可以控制" => "Ready to control",
        "可更新到 {}" => "Update available: {}",
        "可选附言（如：已输完短信验证码）" => "Optional note (e.g. SMS code entered)",
        "可重试时间" => "Retry after",
        "同时查看所有已连接的手机，一句话下达给多台。" => {
            "View all connected phones and give instructions to several at once."
        }
        "名称" => "Name",
        "名称或 bundle ID" => "Name or bundle ID",
        "后台检查，不自动安装" => "Check only",
        "否" => "No",
        "启动" => "Start",
        "启动控制服务" => "Start control service",
        "告诉 {}，你想做什么…" => "Tell {} what you want to do…",
        "回到主屏幕" => "Back to the Home Screen",
        "回车" => "Enter",
        "固定版本" => "Pinned version",
        "图片上传中…" => "Uploading image…",
        "在 Claude Code、Codex 等支持 MCP 的工具中运行下面的命令，即可让它们远程操作此页面连接的手机。命令中的令牌已隐藏，复制时会带上完整令牌。" => {
            "Run the command below in an MCP client such as Claude Code or Codex to control this phone remotely. The token is hidden here and included when copied."
        }
        "在此浏览器记住令牌" => "Remember token in this browser",
        "坐标随指针显示" => "Pointer coordinates",
        "复制升级命令" => "Copy upgrade command",
        "复制命令" => "Copy command",
        "复制失败，请检查浏览器剪贴板权限" => "Copy failed. Check browser clipboard permissions",
        "外部 AI 实时调用" => "External AI activity",
        "外部 AI 请求人工接管" => "External AI requests human takeover",
        "外部 MCP 调用 {} 条" => "{} external MCP calls",
        "大" => "Large",
        "失败" => "Failed",
        "安装成功" => "Installed",
        "安装方式" => "Installation",
        "完成" => "Done",
        "实时画面" => "Live screen",
        "实时画面 · {}" => "Live screen · {}",
        "实时画面不可用：{}" => "Live view unavailable: {}",
        "实时画面中断，已改回截图" => "Live view interrupted; switched to screenshots",
        "实时画面暂停（链路拥塞或无新帧），已改回截图" => {
            "Live view paused (congestion or no new frames); switched to screenshots"
        }
        "实时画面连接中" => "Connecting live screen",
        "实时画面需要手机直接连在这个浏览器上" => {
            "Live view requires the phone to connect directly to this browser"
        }
        "实际大小" => "Actual size",
        "密码" => "Password",
        "尚未检查" => "Not checked yet",
        "就绪" => "Ready",
        "屏幕尺寸" => "Screen size",
        "屏幕锁定" => "Screen locked",
        "展开面板" => "Expand panel",
        "已下达给 {} 台设备" => "Sent to {} devices",
        "已下达给 {} 台；{} 台未开始 —— {}" => "Sent to {} devices; {} did not start — {}",
        "已中断" => "Interrupted",
        "已停止" => "Stopped",
        "已发出 · 未核验效果" => "Sent · effect unverified",
        "已取消" => "Cancelled",
        "已复制" => "Copied",
        "已安装" => "Installed",
        "已完成" => "Done",
        "已完成，交回给 AI" => "Done, hand back to AI",
        "已恢复，请先核对；任务不会自动续跑" => {
            "Restored; review first. Tasks do not resume automatically"
        }
        "已执行" => "Executed",
        "已拒绝" => "Rejected",
        "已暂停" => "Paused",
        "已核对新画面" => "Fresh screen reviewed",
        "已核对，刷新画面" => "Reviewed, refresh screen",
        "已登录" => "Signed in",
        "已过期" => "Expired",
        "已连接服务器" => "Connected to server",
        "已选择设备" => "Device selected",
        "序列号" => "Serial number",
        "应用" => "Apps",
        "开发者模式" => "Developer Mode",
        "开发者镜像、无障碍服务" => "Developer disk image, accessibility service",
        "弱网模式" => "Low-bandwidth mode",
        "当前浏览器不支持 WebUSB。请改用最新版 Chrome 或 Edge。" => {
            "This browser does not support WebUSB. Use the latest Chrome or Edge."
        }
        "当前页面使用 HttpOnly 登录 Cookie。外部 MCP 客户端请用 phone-use viewer token 获取登录令牌；全局端点：" => {
            "This page uses an HttpOnly login cookie. External MCP clients can obtain a token with phone-use viewer token. Global endpoint:"
        }
        "待完成" => "Pending",
        "待核对（无时限）" => "Awaiting review (no time limit)",
        "待确认" => "Confirm",
        "思考中" => "Thinking",
        "总控台" => "Fleet console",
        "恢复中" => "Recovering",
        "想让设备做什么？" => "What should the device do?",
        "所有 App" => "All apps",
        "手动脚本安装" => "Manual installer",
        "手势模式" => "Gesture mode",
        "手势模式改变" => "Gesture mode changed",
        "手机实时画面" => "Live phone screen",
        "手机当前屏幕" => "Current phone screen",
        "手机画面" => "Phone screen",
        "打开应用" => "Launch app",
        "打开时钟，查看已有闹钟" => "Open Clock and check existing alarms",
        "打开设备" => "Open device",
        "打开设置，查看系统版本" => "Open Settings and check the system version",
        "打开链接" => "Open links",
        "执行中" => "Running",
        "执行了 1 步" => "Executed 1 step",
        "执行了 {} 步" => "Executed {} steps",
        "执行步骤（1）" => "Execution step (1)",
        "执行步骤（{}）" => "Execution steps ({})",
        "批准并执行" => "Approve and execute",
        "批量下达任务" => "Send tasks to devices",
        "把想做的事交给手机" => "Give your phone a task",
        "拒绝" => "Reject",
        "拒绝并停止" => "Reject and stop",
        "拖动（映射为滑动）" => "Drag (mapped to swipe)",
        "拖动（系统默认长按）" => "Drag (system long press)",
        "指针捕获取消" => "Pointer capture cancelled",
        "按下设备按键" => "Press device button",
        "按名称点击" => "Tap by name",
        "按名称点击 / 等待文字" => "Tap by name / wait for text",
        "按需截图" => "Screenshot on demand",
        "授权与配对" => "Authorize and pair",
        "排队中" => "Queued",
        "排队超过250ms，未发送的操作已丢弃" => "Queued over 250 ms; unsent actions discarded",
        "接管" => "Take over",
        "控制权被收回" => "Control revoked",
        "控制状态已变化，请重新核对。" => "Control state changed. Review it again.",
        "控制状态需要人工核对，请确认设备后恢复控制。" => {
            "Control needs review. Check the device before restoring control."
        }
        "控制设备" => "Controlled device",
        "控制面板" => "Control panel",
        "描述一个目标，{} 会查看屏幕并一步步完成。" => {
            "Describe a goal. {} will observe the screen and work through it step by step."
        }
        "描述文件到期" => "Profile expiry",
        "搜索 App" => "Search apps",
        "搜索范围 App" => "Search scope apps",
        "操作" => "Action",
        "操作中" => "Acting",
        "操作未发送" => "Action not sent",
        "刷新屏幕失败（{}）" => "Screen refresh failed ({})",
        "操作结果未知，先核对并刷新画面后再输入" => {
            "Result unknown; review and refresh the screen before typing"
        }
        "操作结果未知，先核对；不会自动重试" => "Result unknown; review first. No automatic retry",
        "操作通道" => "Control channel",
        "收起面板" => "Collapse panel",
        "敏感操作（付款、删除、发送）不再逐个等待确认" => {
            "Sensitive actions (payments, deletion, sending) will no longer ask for confirmation individually"
        }
        "文字大小" => "Text size",
        "断开连接" => "Disconnect",
        "新观察已核对；可操作性仍受控制权约束" => {
            "Fresh observation reviewed; control still depends on authorization"
        }
        "无法捕获指针" => "Cannot capture pointer",
        "无法读取服务器配置，请检查地址和服务状态。" => {
            "Cannot read server configuration. Check the address and service status."
        }
        "无需 WDA" => "No WDA needed",
        "明暗" => "Theme",
        "是" => "Yes",
        "显示几何改变" => "Display geometry changed",
        "暂停" => "Pause",
        "暂无画面" => "No frame yet",
        "更新失败" => "Update failed",
        "更新策略" => "Update policy",
        "最多添加 6 张图片，总计不能超过 20 MiB" => "Add at most 6 images, totaling at most 20 MiB",
        "最近一次截图（非实时）" => "Latest screenshot (not live)",
        "服务器" => "Server",
        "服务器地址" => "Server address",
        "服务器用它给 WebDriverAgent 签名。密码只用于这次登录，不会保存。" => {
            "The server uses it to sign WebDriverAgent. The password is used only for this login and is not saved."
        }
        "服务器返回 {}" => "Server returned {}",
        "未发送" => "Not sent",
        "未命中" => "Missed",
        "未安装" => "Not installed",
        "未就绪" => "Not ready",
        "状态暂不可用" => "Status temporarily unavailable",
        "未知" => "Unknown",
        "未连接设备" => "No device connected",
        "本地画面卸载" => "Local screen unmounted",
        "本机 Agent 任务" => "Local agent tasks",
        "本机任务指令" => "Local task instruction",
        "本机后端" => "Host backend",
        "本机后端 · 守护进程任务" => "Host backends · daemon tasks",
        "本机设备设置" => "Local device setup",
        "本次任务自动确认（付款、购买仍会询问）" => {
            "Auto-confirm this task (payments and purchases still ask)"
        }
        "查看准备向导" => "View setup guide",
        "标准" => "Standard",
        "核对并恢复本机控制" => "Review and restore local control",
        "检查中…" => "Checking…",
        "检查更新" => "Check for updates",
        "模型" => "Model",
        "本次任务操作前复核（实验）" => "Recheck before coordinate input (experimental)",
        "在浏览器重新截图比对后再按坐标操作。复核截图不上传。" => {
            "Check a fresh screenshot in this browser before acting on coordinates. Verification images stay local."
        }
        "本次任务持续观察（实验）" => "Watch the screen for this task (experimental)",
        "在浏览器比对实时画面，拦截过期坐标。仅按原设置发送任务截图。" => {
            "Compare live frames in this browser to block stale coordinates. Task screenshots follow your existing settings."
        }
        "模型需要支持图片输入" => "The model must support image input",
        "正在下达…" => "Sending…",
        "正在准备 Android 控制通道" => "Preparing Android control channel",
        "正在切换设备，等待本机会话更新…" => "Switching devices; waiting for the local session…",
        "正在操作" => "Acting",
        "正在查看屏幕" => "Observing screen",
        "正在申请 USB 接口访问" => "Requesting USB interface access",
        "正在登录…" => "Signing in…",
        "正在等待设备恢复" => "Waiting for device recovery",
        "正在签名并安装 WebDriverAgent，大约 1–2 分钟，保持手机解锁…" => {
            "Signing and installing WebDriverAgent, about 1–2 minutes; keep the phone unlocked…"
        }
        "正在规划下一步" => "Planning next step",
        "正在请求 WDA 恢复…" => "Requesting WDA recovery…",
        "正在读取 App…" => "Reading apps…",
        "正在读取元素…" => "Reading elements…",
        "正在连接" => "Connecting",
        "正在配对与准备" => "Pairing and preparing",
        "正在重新观察…旧画面不可操作" => "Observing again… old frames cannot be controlled",
        "正在重连…等待 hello 身份" => "Reconnecting… waiting for hello identity",
        "正在重连…等待能力快照" => "Reconnecting… waiting for capabilities",
        "正在重连…请连接设备；仅恢复阅读上下文" => {
            "Reconnecting… connect the device; restoring reading context only"
        }
        "正在验证…" => "Verifying…",
        "此接口暂不可用，SDK 正在尝试其他接口" => {
            "Interface unavailable; the SDK is trying other interfaces"
        }
        "没有完成" => "Not done",
        "活动" => "Activity",
        "浅色" => "Light",
        "消息" => "Message",
        "深色" => "Dark",
        "添加任务图片" => "Add task image",
        "添加图片" => "Add image",
        "添加图片（也可粘贴或拖入）" => "Add image (or paste or drag)",
        "清空本机记录" => "Clear browser history",
        "源码构建" => "Source build",
        "滑动" => "Swipe",
        "滑动屏幕" => "Swipe the screen",
        "点击" => "Tap",
        "点击刷新获取当前屏幕。" => "Refresh to see the current screen.",
        "点它" => "Tap",
        "点按屏幕" => "Tap screen",
        "点按界面元素" => "Tap interface element",
        "版本不一致。重新打开 Viewer，重连 MCP 客户端，并按安装渠道重启 daemon。" => {
            "Versions differ. Reopen Viewer, reconnect MCP clients, and restart the daemon through its installation channel."
        }
        "版本更新" => "Version updates",
        "特大" => "Extra large",
        "现在可以直接点按、滑动或输入手机屏幕；完成后点「已完成，交回给 AI」。" => {
            "You can now tap, swipe or type on the phone. Choose Done, hand back to AI when finished."
        }
        "用 USB 数据线把手机接到这台设备，选择系统后在浏览器弹窗中选中它。" => {
            "Connect the phone by USB, choose its system, then select it in the browser prompt."
        }
        "用浏览器连接 USB 上的手机，交给 AI 或亲自操作。" => {
            "Connect a phone over USB in the browser, then use AI or control it yourself."
        }
        "由服务器管理员提供" => "Provided by the server administrator",
        "画布卸载" => "Canvas unmounted",
        "画面几何改变" => "Screen geometry changed",
        "画面可用，界面元素暂时不可用。" => {
            "Screen available; interface elements temporarily unavailable."
        }
        "画面尺寸不可用" => "Screen dimensions unavailable",
        "画面延迟" => "Delayed screen",
        "画面来源改变" => "Screen source changed",
        "画面缩放" => "Zoom",
        "画面缩放改变" => "Screen zoom changed",
        "界面可能已变化，请重新读取。" => "The screen may have changed. Read elements again.",
        "界面语言" => "Language",
        "留空使用当前网站" => "Leave blank to use this website",
        "登录 Apple ID" => "Sign in to Apple ID",
        "确认删除" => "Delete",
        "确认执行 {}？{}" => "Confirm {}? {}",
        "确认清空" => "Confirm clear",
        "确认这一步" => "Confirm this step",
        "离散模式 " => "Gesture mode ",
        "移除图片" => "Remove image",
        "空闲时自动安装补丁版" => "Install patches when idle",
        "等待" => "Wait for",
        "等待 5 秒" => "Wait 5 s",
        "等待 USB 授权" => "Waiting for USB permission",
        "等待 USB 释放" => "Waiting for USB release",
        "等待人工" => "Waiting for human",
        "等待你的回复" => "Waiting for your reply",
        "等待你的确认" => "Waiting for your confirmation",
        "等待回复" => "Waiting for reply",
        "等待界面" => "Wait for interface",
        "等待确认" => "Waiting for confirmation",
        "等待空闲" => "Waiting for idle",
        "等待设备信任与配对" => "Waiting for device trust and pairing",
        "筛选元素" => "Filter elements",
        "签名并安装 WDA" => "Sign and install WDA",
        "系统" => "System",
        "系统弹窗" => "System alert",
        "组件卸载" => "Component unmounted",
        "结束" => "Quit",
        "结果不确定" => "Uncertain result",
        "给 AI 的附言" => "Note for AI",
        "给本机 Agent 一条指令，或在这里查看从其他程序启动的任务。" => {
            "Give the local agent an instruction, or view tasks started by other programs."
        }
        "继续" => "Resume",
        "继续任务" => "Continue task",
        "继续完成上一个任务：{}\n" => "Continue the previous task: {}\n",
        "缩放" => "Zoom",
        "缺少有效的控制 generation，请刷新状态。" => "No valid control generation. Refresh the status.",
        "网络错误：{}" => "Network error: {}",
        "设备列表响应无效，已暂停下达任务。" => "Invalid fleet response. New tasks are paused.",
        "设备状态已过期，正在重新获取。" => "Device status is out of date. Refreshing…",
        "请求超时，请检查网络连接。" => "Request timed out. Check your connection.",
        "停止请求超时，结果未知。请核对任务状态，必要时再次停止。" => {
            "Stop timed out. The outcome is unknown. Check the tasks and try stopping again if needed."
        }
        "未收到有效的停止回执，请核对设备状态。" => "No valid stop receipt. Check the devices.",
        "旧版网关只能停止已知任务。已确认停止 {} 个，{} 个未确认。请核对未列出或仍在下达的任务。" => {
            "This older gateway can stop only known tasks. {} confirmed stopped, {} unconfirmed. Check for unlisted tasks and pending submissions."
        }
        "群控结果未知，请先核对设备状态。不会自动重试。" => {
            "Fleet submission outcome unknown. Check the devices first. No automatic retry."
        }
        "聊天记录" => "Chat history",
        "自动确认敏感操作" => "Automatically confirm sensitive actions",
        "自动解锁已配置" => "Auto-unlock configured",
        "自动选择" => "Automatic",
        "自动（需已校准设备点）" => "Automatic (requires calibrated device points)",
        "观察" => "Observe",
        "观察屏幕" => "Observing screen",
        "记住令牌" => "Remember token",
        "设备" => "Device",
        "设备准备好后即可查看和操作屏幕。" => "View and control the screen once the device is ready.",
        "设备工作台" => "Device workbench",
        "设备已切换，请重新读取" => "Device changed; read again",
        "设备已变化，正在等待本机会话…" => "Device changed; waiting for the local session…",
        "设备已变化，请刷新状态。" => "Device changed. Refresh the status.",
        "设备已由主机配置固定，不能切换。" => {
            "The host configuration fixes the device; selection is disabled."
        }
        "设备当前不可操作" => "Device cannot be controlled right now",
        "设备截图" => "Device screenshot",
        "设备按键" => "Device buttons",
        "设备操作失败。已经发出的操作不会自动重试。" => {
            "Device action failed. Dispatched actions are never retried automatically."
        }
        "设备正忙或离线，请稍后再试" => "Device busy or offline; try again later",
        "设备正忙，请稍后再试" => "Device busy; try again later",
        "设备没有返回结构化列表，请检查 daemon 版本。" => {
            "No structured list returned. Check the daemon version."
        }
        "设备点单位未校准，请显式选择手势" => "Device points are not calibrated; select a gesture",
        "设备点单位未校准，请选择显式手势模式" => {
            "Device points are not calibrated; select an explicit gesture mode"
        }
        "设备离线" => "Device offline",
        "设备配对记录已保存" => "Device pairing record saved",
        "设置" => "Settings",
        "访问令牌" => "Access token",
        "访问令牌无效" => "Invalid access token",
        "访问令牌无效，请向服务器管理员确认。" => {
            "Invalid access token. Check with the server administrator."
        }
        "请保持手机解锁，关闭占用设备的其他标签页或 adb / hdc，然后重新连接。" => {
            "Keep the phone unlocked, close other tabs or adb / hdc using it, then reconnect."
        }
        "请保持手机解锁，关闭占用设备的其他浏览器标签页，然后重新连接。USB 接口访问成功后，请按对应系统完成手机授权。" => {
            "Keep the phone unlocked, close other browser tabs using it, then reconnect. After USB access succeeds, complete the phone's authorization prompts."
        }
        "请先查看当前屏幕，从中断的地方接着做，不要重复已经完成的步骤。" => {
            "Observe the current screen first, continue where interrupted, and do not repeat completed steps."
        }
        "请先点选手机上的输入框。中文通过粘贴输入，会覆盖手机剪贴板。" => {
            "Select a phone text field first. Chinese is pasted and replaces the phone clipboard."
        }
        "请先连接设备" => "Connect a device first",
        "请在手机上允许 USB 调试（RSA 指纹授权）" => {
            "Allow USB debugging on the phone (RSA authorization)"
        }
        "请求人工接管" => "Request human takeover",
        "请求失败，请稍后重试。" => "Request failed. Try again later.",
        "请求失败：{}" => "Request failed: {}",
        "请求已完成；请核对设备状态。" => "Request completed. Review the device status.",
        "请连接手机后添加图片" => "Connect a phone before adding images",
        "请选中命令并手动复制。" => "Select the command and copy it manually.",
        "请重新读取 App。" => "Read apps again.",
        "读取 App" => "Read apps",
        "读取元素" => "Read elements",
        "读取失败，使用签名记录" => "Read failed; using signing record",
        "读取已安装的 App。" => "Read installed apps.",
        "读取当前界面的元素。" => "Read elements on the current screen.",
        "读取范围 App" => "Read scope apps",
        "跟随系统" => "System",
        "跳到工作台" => "Skip to workbench",
        "输入" => "Type",
        "输入受信任设备上显示的 6 位验证码。" => "Enter the six-digit code shown on a trusted device.",
        "输入已取消并清空缓冲（{}）；已发出的当前手势待结束，未知结果请先核对" => {
            "Input cancelled and buffer cleared ({}); a dispatched gesture may still finish. Review unknown results first"
        }
        "输入并回车" => "Type and press Return",
        "输入文字" => "Type text",
        "输入文字到手机" => "Type text on phone",
        "输入文字到手机…" => "Type text on phone…",
        "输入状态反馈" => "Input feedback",
        "输入缓冲达到4项上限，操作未发送" => "Input buffer full (4 actions); action not sent",
        "过期 · 旧画面不可操作，请刷新" => "Stale · refresh before controlling",
        "过期 · 缓存画面" => "Stale · cached frame",
        "返回" => "Back",
        "还没有外部调用" => "No external calls yet",
        "还没有手机连接。在设备工作台用 USB 连上手机后，它会出现在这里。" => {
            "No phones connected. Connect a phone by USB in the device workbench."
        }
        "这一步需要你的确认" => "This step needs your confirmation",
        "进入" => "Enter",
        "进行中" => "in progress",
        "连接 / 就绪" => "Connection / readiness",
        "连接 Android" => "Connect Android",
        "连接 HarmonyOS" => "Connect HarmonyOS",
        "连接 iPhone" => "Connect iPhone",
        "连接外部 AI" => "Connect external AI",
        "连接或控制权改变" => "Connection or control changed",
        "连接或画面已清除" => "Connection or screen cleared",
        "连接设备" => "Connect device",
        "连接设备后可用" => "Available after connecting a device",
        "连续画面会持续占用 USB 链路；拥塞时自动暂停并改回截图" => {
            "Live view continuously uses the USB link; congestion pauses it and switches to screenshots"
        }
        "退出" => "Log out",
        "退出 Apple ID" => "Sign out of Apple ID",
        "退出登录" => "Log out",
        "适应" => "Fit",
        "选择 USB 设备" => "Select USB device",
        "选择守护进程控制的 USB 设备。切换后画面和本机会话会跟随新设备。" => {
            "Select the daemon's USB device. The screen and local session follow the new device."
        }
        "选择已连接设备" => "Select a connected device",
        "采集设备画面的耗时，不含模型推理" => {
            "Time to capture the device screen, excluding model inference"
        }
        "重新执行" => "Run again",
        "重试 WDA" => "Retry WDA",
        "重连 {} → hello {} → 能力 {} → 新观察 {} → 可操作 {}；核对/授权等待 {}（不计技术预算）" => {
            "Reconnect {} → hello {} → capabilities {} → fresh observation {} → control {} · review/authorization wait {} (outside technical budget)"
        }
        "链路" => "Transport",
        "锁屏" => "Lock",
        "键盘归浏览器；手机文字仅通过输入框显式发送，未启用键盘转发。" => {
            "The keyboard belongs to the browser. Send phone text explicitly through the text field."
        }
        "长按" => "Long press",
        "长按后拖动" => "Long press then drag",
        "需手动运行 phone-use update" => "Run phone-use update manually",
        "需要处理" => "needs attention",
        "需要手动恢复" => "Recovery needs attention",
        "面板" => "Panels",
        "音量减" => "Volume down",
        "音量加" => "Volume up",
        "页面是旧版本（{}），服务器已更新到 {}。请刷新页面后重新连接手机，否则手机仍按旧代码运行。" => {
            "This page is outdated ({}); the server is now {}. Refresh the page and reconnect the phone to use the new code."
        }
        "页面版本 {}" => "Page version {}",
        "页面版本 {}，服务器版本 {}" => "Page version {}, server version {}",
        "验证" => "Verify",
        "验证码" => "Verification code",
        "（未安装）" => " (not installed)",
        "（逐张截图）" => " (screenshots)",
        "；" => "; ",
        _ => s,
    }
}

/// Interpolate once, preserving device/backend values even when they contain braces or Chinese.
pub(super) fn interpolate(template: &str, values: &[String]) -> String {
    let mut parts = template.split("{}");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for (part, value) in parts.zip(values) {
        text.push_str(value);
        text.push_str(part);
    }
    text
}

/// Store keys until rendering; backend/device strings are always kept verbatim.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum UiText {
    #[default]
    Empty,
    Key(&'static str),
    Format(&'static str, Vec<UiText>),
    Raw(String),
    Join(&'static str, Vec<UiText>),
}
impl UiText {
    pub fn count(count: u64, one: &'static str, many: &'static str) -> Self {
        if count == 1 { Self::Key(one) } else { Self::Format(many, vec![count.to_string().into()]) }
    }

    /// Compare the normalized source text so changing language does not affect deduplication.
    pub fn toast_key(&self) -> Option<String> {
        let source = self.resolve(|s| s);
        let source = source.trim();
        (!source.is_empty()).then(|| source.to_owned())
    }

    pub fn resolve(&self, translate: fn(&str) -> &str) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Key(key) => translate(key).to_owned(),
            Self::Format(key, values) => {
                interpolate(translate(key), &values.iter().map(|v| v.resolve(translate)).collect::<Vec<_>>())
            }
            Self::Raw(text) => text.clone(),
            Self::Join(separator, values) => {
                values.iter().map(|v| v.resolve(translate)).collect::<Vec<_>>().join(translate(separator))
            }
        }
    }
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty) || matches!(self, Self::Raw(s) if s.is_empty())
    }
}
impl From<&'static str> for UiText {
    fn from(key: &'static str) -> Self {
        Self::Key(key)
    }
}
impl From<String> for UiText {
    fn from(text: String) -> Self {
        Self::Raw(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_counts_preserve_chinese_and_use_singular_english_for_one() {
        for (one, many, en_one, en_two) in [
            ("1 个 App", "{} 个 App", "1 app", "2 apps"),
            ("1 个元素", "{} 个元素", "1 element", "2 elements"),
            (
                "1 个元素 · 列表不完整",
                "{} 个元素 · 列表不完整",
                "1 element · incomplete list",
                "2 elements · incomplete list",
            ),
            ("执行步骤（1）", "执行步骤（{}）", "Execution step (1)", "Execution steps (2)"),
            ("执行了 1 步", "执行了 {} 步", "Executed 1 step", "Executed 2 steps"),
            ("1 步", "{} 步", "1 step", "2 steps"),
        ] {
            assert_eq!(UiText::count(1, one, many).resolve(english), en_one);
            assert_eq!(UiText::count(2, one, many).resolve(english), en_two);
            assert_eq!(UiText::count(1, one, many).resolve(|s| s), one);
            assert_eq!(UiText::count(0, one, many).resolve(|s| s), many.replace("{}", "0"));
        }
    }

    #[test]
    fn toast_keys_filter_blank_and_deduplicate_without_resolving_the_translation() {
        assert_eq!(UiText::default().toast_key(), None);
        assert_eq!(UiText::from(" \t\n".to_owned()).toast_key(), None);
        let translated = UiText::from("Apple ID 已登录");
        let raw = UiText::from("  Apple ID 已登录\n".to_owned());
        assert_eq!(translated.toast_key(), raw.toast_key());
        assert_eq!(translated.resolve(english), "Signed in to Apple ID");
        assert_eq!(raw.resolve(english), "  Apple ID 已登录\n");
    }

    #[test]
    fn console_templates_translate_without_touching_inserted_data() {
        for (key, expected) in [
            ("执行步骤（{}）", "Execution steps (3)"),
            ("{} 个 App", "3 apps"),
            ("{} 个元素 · 列表不完整", "3 elements · incomplete list"),
            ("可更新到 {}", "Update available: 3"),
        ] {
            let text = UiText::Format(key, vec!["3".to_owned().into()]);
            assert_eq!(text.resolve(english), expected);
            assert_eq!(text.resolve(|s| s), interpolate(key, &["3".into()]));
            assert_eq!(text.resolve(english), expected, "the stored key survives language changes");
        }
        let text = UiText::Format("仅限 App：{}", vec!["设置 {} 中文".to_owned().into()]);
        assert_eq!(text.resolve(english), "Apps only: 设置 {} 中文");
        let raw = UiText::from("设备返回：读取元素".to_owned());
        assert_eq!(raw.resolve(english), "设备返回：读取元素");
        // Even an exact match with a UI key remains backend text.
        assert_eq!(UiText::from("读取元素".to_owned()).resolve(english), "读取元素");
        let failures = UiText::Join("；", vec!["失败".into(), "失败".to_owned().into()]);
        assert_eq!(failures.resolve(english), "Failed; 失败");
        assert_eq!(failures.resolve(|s| s), "失败；失败");
        assert!(UiText::default().is_empty());
        assert!(!UiText::from("序列号").is_empty());
        assert_eq!(UiText::from("序列号").resolve(english), "Serial number");
    }

    #[test]
    fn device_and_viewer_chrome_has_english_labels() {
        for key in [
            "系统",
            "名称",
            "序列号",
            "会话",
            "链路",
            "服务器",
            "断开连接",
            "读取已安装的 App。",
            "读取当前界面的元素。",
            "正在读取 App…",
            "正在读取元素…",
            "请重新读取 App。",
            "界面可能已变化，请重新读取。",
            "正在登录…",
            "登录 Apple ID",
            "正在验证…",
            "验证",
            "已复制",
            "请选中命令并手动复制。",
            " · 当前",
        ] {
            assert_ne!(english(key), key, "{key}");
            assert!(!english(key).chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{key}");
        }
        assert_eq!(english("中文"), "中文");
        assert_eq!(english("Device data"), "Device data");
    }
    #[test]
    fn all_literal_console_translation_keys_have_english_entries() {
        for source in [
            include_str!("local_tasks.rs"),
            include_str!("local_panels.rs"),
            include_str!("local_setup.rs"),
            include_str!("device.rs"),
            include_str!("apple.rs"),
            include_str!("chat.rs"),
            include_str!("fleet.rs"),
            include_str!("fleet/network.rs"),
            include_str!("login.rs"),
            include_str!("mcp.rs"),
            include_str!("mod.rs"),
            include_str!("progress.rs"),
            include_str!("screen.rs"),
            include_str!("session.rs"),
            include_str!("stage.rs"),
            include_str!("attachments.rs"),
            include_str!("connect.rs"),
            include_str!("console.rs"),
            include_str!("preferences.rs"),
        ] {
            let source = source.split("#[cfg(test)]").next().unwrap();
            for marker in ["tr(", "trf(", "UiText::Key(", "UiText::Format("] {
                for call in source.split(marker).skip(1) {
                    let Some(literal) = call.trim_start().strip_prefix('"') else { continue };
                    let key = literal.split('"').next().unwrap();
                    if key.contains('\\') {
                        continue;
                    } // Escaped templates are covered above.
                    if key.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
                        assert_ne!(english(key), key, "missing console translation: {key}");
                        assert_eq!(key.matches("{}").count(), english(key).matches("{}").count(), "{key}");
                    }
                }
            }
        }
    }
}
