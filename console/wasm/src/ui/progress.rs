use super::*;
pub(super) fn tool_label(name: &str) -> String {
    match name {
        "phone_tap" => tr("点按屏幕"),
        "phone_swipe" => tr("滑动屏幕"),
        "phone_long_press" => tr("长按"),
        "phone_press_button" => tr("按下设备按键"),
        "phone_type_text" => tr("输入文字"),
        "phone_tap_element" => tr("点按界面元素"),
        "phone_launch_app" => tr("打开应用"),
        "phone_open_url" => tr("打开链接"),
        "phone_terminate_app" => tr("关闭应用"),
        "phone_wait_for" => tr("等待界面"),
        other => other,
    }
    .to_string()
}
pub(super) fn state_label(state: &str) -> String {
    match state {
        "observing" => tr("正在查看屏幕"),
        "thinking" => tr("正在规划下一步"),
        "awaiting_confirmation" => tr("等待你的确认"),
        "awaiting_reply" => tr("等待你的回复"),
        "executing" => tr("正在操作"),
        "recovering" => tr("正在等待设备恢复"),
        "completed" => tr("任务已完成"),
        "failed" => tr("任务失败"),
        "stopped" => tr("任务已停止"),
        other => other,
    }
    .to_string()
}
/// "观察 0.90 秒 · 模型 3.12 秒 · 操作 0.85 秒" for the stages a timing record contains.
pub(super) fn timing_text(timings: &Value) -> String {
    let mut parts = Vec::new();
    for (label, key) in [("观察", "observationMs"), ("模型", "modelMs"), ("操作", "actionMs")] {
        if key == "modelMs" {
            let local = match timings["localDecision"].as_str() {
                Some("navigation") => Some(tr("本地导航")),
                Some("foreground") => Some(tr("本地前台核验")),
                Some("target") => Some(tr("本地双重定位")),
                Some("calculator") => Some(tr("本地计算器核验")),
                _ => None,
            };
            if let Some(label) = local {
                parts.push(label.to_owned());
                continue;
            }
        }
        if let Some(ms) = timings[key].as_f64() {
            parts.push(trf("{} {} 秒", &[tr(label).to_owned(), format!("{:.2}", ms / 1000.0)]));
        }
    }
    for (key, label) in [("ocrRowsReused", "OCR 复用 {} 行"), ("imageOverlapMs", "并行 {} 毫秒")] {
        if let Some(n) = timings[key].as_u64().filter(|n| *n > 0) {
            parts.push(trf(label, &[n.to_string()]));
        }
    }
    parts.join(" · ")
}
pub(super) fn step_label(state: &str) -> String {
    match state {
        "pending" => tr("等待"),
        "awaiting_confirmation" => tr("待确认"),
        "executing" => tr("操作中"),
        "succeeded" => tr("已执行"),
        "missed" => tr("未命中"),
        "failed" => tr("失败"),
        "cancelled" => tr("已取消"),
        "uncertain" => tr("结果不确定"),
        other => other,
    }
    .to_string()
}
/// Instruction for a new task resuming a failed or stopped one. The gateway also
/// gives the model the previous task's summary as session history.
pub(super) fn continue_instruction(task: &Value) -> String {
    let goal = string(task, "instruction");
    let reason = [string(task, "error"), string(task, "message")].into_iter().find(|s| !s.is_empty());
    let mut text = trf("继续完成上一个任务：{}\n", &[goal]);
    if let Some(reason) = reason {
        text.push_str(&trf("上次结束原因：{}\n", &[reason]));
    }
    text.push_str(tr("请先查看当前屏幕，从中断的地方接着做，不要重复已经完成的步骤。"));
    text.chars().take(3900).collect()
}

/// The snapshot may contain only a bounded tail of a long task.
pub(super) fn total_steps(task: &Value) -> u64 {
    task["totalSteps"].as_u64().unwrap_or_else(|| task["steps"].as_array().map_or(0, |s| s.len() as u64))
}
