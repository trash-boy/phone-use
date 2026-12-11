//! Console interface labels. Device text and backend results keep their original language.
pub(super) fn english(s: &str) -> &str {
    match s {
        "Android ADB 可用" => "Android ADB available",
        "App 范围由守护进程执行。记录仅在此浏览器清除。" => {
            "The daemon enforces app scope. Records are cleared only in this browser."
        }
        "Apple ID 邮箱" => "Apple ID email",
        "Apple ID（iOS 26 及以下需要）" => "Apple ID (required on iOS 26 and earlier)",
        "Claude Code、Codex 等通过 MCP 操作手机时，每次调用会出现在这里，屏幕上会用红点标出触点。" => {
            "Calls from Claude Code, Codex and other MCP clients appear here, with touch points marked on the screen."
        }
        "HarmonyOS HDC 可用" => "HarmonyOS HDC available",
        "MCP 活动" => "MCP activity",
        "USB 数据只经过此浏览器。关闭页面会断开设备。" => {
            "USB data passes through this browser. Closing the page disconnects the device."
        }
        "USB 数据只经过此浏览器；关闭或刷新页面会断开设备。" => {
            "USB data passes through this browser. Closing or refreshing disconnects the device."
        }
        "USB 连接" => "USB connection",
        "WDA / 描述文件" => "WDA / profile",
        "WDA 就绪" => "WDA ready",
        "WDA 已签名安装" => "WDA signed and installed",
        "WDA 未就绪" => "WDA not ready",
        "WDA 运行中" => "WDA running",
        "WDA 需要人工处理。完成手机上的提示后重试；就绪后请重新观察屏幕。" => {
            "WDA needs attention. Complete phone prompts, retry, then observe a fresh screen."
        }
        "、" => ", ",
        "上次检查成功" => "Last successful check",
        "不限 App" => "All apps",
        "与手机对话" => "Chat with your phone",
        "主屏幕" => "Home Screen",
        "交还 AI" => "Hand back",
        "仅手动检查" => "Manual checks",
        "令牌只保存在本页内存中；勾选「记住」后才会存入此浏览器。" => {
            "The token stays in page memory unless you choose to remember it in this browser."
        }
        "令牌默认只保存在本页内存中；勾选「记住令牌」后最多保留 30 天。" => {
            "Tokens stay in page memory unless you choose Remember token, for up to 30 days."
        }
        "任务" => "Tasks",
        "任务最近一次观察" => "Latest task observation",
        "任务模型" => "Task model",
        "任务步骤和外部 MCP 调用会显示在这里。" => "Task steps and external MCP calls appear here.",
        "你在接管" => "You have control",
        "信任与开发者模式：在手机上完成提示。需要登录 Apple ID 时，在主机运行 phone-use setup --reconfigure。" => {
            "Complete trust and Developer Mode prompts on the phone. For Apple ID setup, run phone-use setup --reconfigure on the host."
        }
        "信任这台电脑" => "Trust this computer",
        "停止" => "Stop",
        "停止任务" => "Stop task",
        "停止实时" => "Stop live view",
        "停止本机任务" => "Stop local task",
        "允许" => "Allow",
        "允许操作的 App：" => "Allowed apps:",
        "元素" => "Elements",
        "全部停止" => "Stop all",
        "公开稳定版" => "Stable release",
        "关闭" => "Quit",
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
        "原生控制，无需 WDA" => "Native control, no WDA needed",
        "发布者" => "Publisher",
        "发行说明" => "Release notes",
        "发送" => "Send",
        "发送本机任务" => "Send local task",
        "发送消息" => "Send message",
        "取消" => "Cancel",
        "取消接管" => "Cancel takeover",
        "取消连接" => "Cancel connection",
        "受管脚本安装" => "Managed installer",
        "只读登录：可以查看任务和进度。" => "Read-only login: view tasks and progress.",
        "可以控制" => "Ready to control",
        "可重试时间" => "Retry after",
        "同时查看所有已连接的手机，一句话下达给多台。" => {
            "View all connected phones and give instructions to several at once."
        }
        "名称" => "Name",
        "名称或 bundle ID" => "Name or bundle ID",
        "后台检查，不自动安装" => "Check only",
        "否" => "No",
        "启动" => "Start",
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
        "外部 AI 实时调用" => "External AI activity",
        "外部 AI 请求人工接管" => "External AI requests human takeover",
        "大" => "Large",
        "失败" => "Failed",
        "安装成功" => "Installed",
        "安装方式" => "Installation",
        "完成" => "Done",
        "实时画面" => "Live screen",
        "实时画面连接中" => "Connecting live screen",
        "实际大小" => "Actual size",
        "密码" => "Password",
        "尚未检查" => "Not checked yet",
        "就绪" => "Ready",
        "屏幕尺寸" => "Screen size",
        "屏幕锁定" => "Screen locked",
        "已中断" => "Interrupted",
        "已停止" => "Stopped",
        "已复制" => "Copied",
        "已安装" => "Installed",
        "已完成" => "Done",
        "已完成，交回给 AI" => "Done, hand back to AI",
        "已拒绝" => "Rejected",
        "已暂停" => "Paused",
        "已核对新画面" => "Fresh screen reviewed",
        "已核对，刷新画面" => "Reviewed, refresh screen",
        "已登录" => "Signed in",
        "已过期" => "Expired",
        "应用" => "Apps",
        "开发者模式" => "Developer Mode",
        "开发者镜像、无障碍服务" => "Developer disk image, accessibility service",
        "弱网模式" => "Low-bandwidth mode",
        "当前页面使用 HttpOnly 登录 Cookie。外部 MCP 客户端请用 phone-use viewer token 获取登录令牌；全局端点：" => {
            "This page uses an HttpOnly login cookie. External MCP clients can obtain a token with phone-use viewer token. Global endpoint:"
        }
        "待确认" => "Confirm",
        "总控台" => "Fleet console",
        "想让设备做什么？" => "What should the device do?",
        "所有 App" => "All apps",
        "手动脚本安装" => "Manual installer",
        "手势模式" => "Gesture mode",
        "手机实时画面" => "Live phone screen",
        "手机当前屏幕" => "Current phone screen",
        "打开设备" => "Open device",
        "打开链接" => "Open links",
        "执行中" => "Running",
        "批准并执行" => "Approve and execute",
        "把想做的事交给手机" => "Give your phone a task",
        "拒绝" => "Reject",
        "拒绝并停止" => "Reject and stop",
        "拖动（映射为滑动）" => "Drag (mapped to swipe)",
        "拖动（系统默认长按）" => "Drag (system long press)",
        "按名称点击" => "Tap by name",
        "按名称点击 / 等待文字" => "Tap by name / wait for text",
        "按需截图" => "Screenshot on demand",
        "接管" => "Take over",
        "控制状态需要人工核对，请确认设备后恢复控制。" => {
            "Control needs review. Check the device before restoring control."
        }
        "控制设备" => "Controlled device",
        "描述文件到期" => "Profile expiry",
        "搜索 App" => "Search apps",
        "搜索范围 App" => "Search scope apps",
        "操作通道" => "Control channel",
        "文字大小" => "Text size",
        "无需 WDA" => "No WDA needed",
        "明暗" => "Theme",
        "是" => "Yes",
        "暂停" => "Pause",
        "暂无画面" => "No frame yet",
        "更新失败" => "Update failed",
        "更新策略" => "Update policy",
        "最近一次截图（非实时）" => "Latest screenshot (not live)",
        "服务器地址" => "Server address",
        "服务器用它给 WebDriverAgent 签名。密码只用于这次登录，不会保存。" => {
            "The server uses it to sign WebDriverAgent. The password is used only for this login and is not saved."
        }
        "未安装" => "Not installed",
        "未就绪" => "Not ready",
        "未知" => "Unknown",
        "未连接设备" => "No device connected",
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
        "模型需要支持图片输入" => "The model must support image input",
        "正在签名并安装 WebDriverAgent，大约 1–2 分钟，保持手机解锁…" => {
            "Signing and installing WebDriverAgent, about 1–2 minutes; keep the phone unlocked…"
        }
        "正在读取 App…" => "Reading apps…",
        "正在配对与准备" => "Pairing and preparing",
        "没有完成" => "Not done",
        "活动" => "Activity",
        "浅色" => "Light",
        "消息" => "Message",
        "深色" => "Dark",
        "添加图片" => "Add image",
        "清空本机记录" => "Clear browser history",
        "源码构建" => "Source build",
        "滑动" => "Swipe",
        "滑动屏幕" => "Swipe the screen",
        "点击" => "Tap",
        "点它" => "Tap",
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
        "画面可用，界面元素暂时不可用。" => {
            "Screen available; interface elements temporarily unavailable."
        }
        "画面延迟" => "Delayed screen",
        "画面缩放" => "Zoom",
        "界面语言" => "Language",
        "确认删除" => "Delete",
        "确认清空" => "Confirm clear",
        "确认这一步" => "Confirm this step",
        "离散模式 " => "Gesture mode ",
        "空闲时自动安装补丁版" => "Install patches when idle",
        "等待" => "Wait for",
        "等待 5 秒" => "Wait 5 s",
        "等待 USB 授权" => "Waiting for USB permission",
        "等待 USB 释放" => "Waiting for USB release",
        "等待人工" => "Waiting for human",
        "等待确认" => "Waiting for confirmation",
        "等待空闲" => "Waiting for idle",
        "筛选元素" => "Filter elements",
        "签名并安装 WDA" => "Sign and install WDA",
        "系统" => "System",
        "系统弹窗" => "System alert",
        "结束" => "Quit",
        "给 AI 的附言" => "Note for AI",
        "给本机 Agent 一条指令，或在这里查看从其他程序启动的任务。" => {
            "Give the local agent an instruction, or view tasks started by other programs."
        }
        "继续" => "Resume",
        "继续任务" => "Continue task",
        "缩放" => "Zoom",
        "自动确认敏感操作" => "Automatically confirm sensitive actions",
        "自动解锁已配置" => "Auto-unlock configured",
        "自动选择" => "Automatic",
        "自动（需已校准设备点）" => "Automatic (requires calibrated device points)",
        "记住令牌" => "Remember token",
        "设备" => "Device",
        "设备工作台" => "Device workbench",
        "设备已由主机配置固定，不能切换。" => {
            "The host configuration fixes the device; selection is disabled."
        }
        "设备截图" => "Device screenshot",
        "设备按键" => "Device buttons",
        "设备点单位未校准，请显式选择手势" => "Device points are not calibrated; select a gesture",
        "设备离线" => "Device offline",
        "设置" => "Settings",
        "访问令牌" => "Access token",
        "请保持手机解锁，关闭占用设备的其他标签页或 adb / hdc，然后重新连接。" => {
            "Keep the phone unlocked, close other tabs or adb / hdc using it, then reconnect."
        }
        "请保持手机解锁，关闭占用设备的其他浏览器标签页，然后重新连接。USB 接口访问成功后，请按对应系统完成手机授权。" => {
            "Keep the phone unlocked, close other browser tabs using it, then reconnect. After USB access succeeds, complete the phone's authorization prompts."
        }
        "请先点选手机上的输入框。中文通过粘贴输入，会覆盖手机剪贴板。" => {
            "Select a phone text field first. Chinese is pasted and replaces the phone clipboard."
        }
        "请求人工接管" => "Request human takeover",
        "请选中命令并手动复制。" => "Select the command and copy it manually.",
        "读取 App" => "Read apps",
        "读取元素" => "Read elements",
        "读取失败，使用签名记录" => "Read failed; using signing record",
        "读取范围 App" => "Read scope apps",
        "跟随系统" => "System",
        "跳到工作台" => "Skip to workbench",
        "输入" => "Type",
        "输入受信任设备上显示的 6 位验证码。" => "Enter the six-digit code shown on a trusted device.",
        "输入并回车" => "Type and press Return",
        "输入文字" => "Type text",
        "输入文字到手机" => "Type text on phone",
        "输入文字到手机…" => "Type text on phone…",
        "输入状态反馈" => "Input feedback",
        "过期 · 旧画面不可操作，请刷新" => "Stale · refresh before controlling",
        "过期 · 缓存画面" => "Stale · cached frame",
        "还没有外部调用" => "No external calls yet",
        "还没有手机连接。在设备工作台用 USB 连上手机后，它会出现在这里。" => {
            "No phones connected. Connect a phone by USB in the device workbench."
        }
        "这一步需要你的确认" => "This step needs your confirmation",
        "进行中" => "in progress",
        "连接 / 就绪" => "Connection / readiness",
        "连接外部 AI" => "Connect external AI",
        "连接设备" => "Connect device",
        "退出" => "Log out",
        "退出 Apple ID" => "Sign out of Apple ID",
        "退出登录" => "Log out",
        "适应" => "Fit",
        "选择守护进程控制的 USB 设备。切换后画面和本机会话会跟随新设备。" => {
            "Select the daemon's USB device. The screen and local session follow the new device."
        }
        "选择已连接设备" => "Select a connected device",
        "重新执行" => "Run again",
        "重试 WDA" => "Retry WDA",
        "锁屏" => "Lock",
        "键盘归浏览器；手机文字仅通过输入框显式发送，未启用键盘转发。" => {
            "The keyboard belongs to the browser. Send phone text explicitly through the text field."
        }
        "长按" => "Long press",
        "长按后拖动" => "Long press then drag",
        "需手动运行 phone-use update" => "Run phone-use update manually",
        "需要处理" => "needs attention",
        "需要手动恢复" => "Recovery needs attention",
        "音量减" => "Volume down",
        "音量加" => "Volume up",
        "验证码" => "Verification code",
        "（未安装）" => " (not installed)",
        _ => s,
    }
}
