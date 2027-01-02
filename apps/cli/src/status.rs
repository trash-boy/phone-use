//! `phone-use status` and `phone-use notify-test`.

use std::path::Path;
use std::time::Duration;

use anyhow::bail;

use crate::client::snapshot;

pub(crate) async fn status(socket: &Path) -> anyhow::Result<()> {
    let s = snapshot(socket).await?;
    println!("{}", phone_use_l10n::trf!("状态      {}", "State     {}", s.state.describe()));
    if let Some(d) = &s.device {
        println!("{}", phone_use_l10n::trf!("手机      {}", "Phone     {}", phone_use_daemon::core::device_label(d)));
        if let Some(transport) = s.transport {
            println!("{}", phone_use_l10n::trf!("连接方式  {transport}", "Transport {transport}"));
        }
    }
    if let Some(hint) = s.control.as_ref().and_then(reconciliation_hint) {
        println!("{hint}");
    }
    let current = s.device.as_ref().map(|d| d.udid.as_str());
    let others: Vec<String> = s
        .devices
        .iter()
        .filter(|d| Some(d.udid.as_str()) != current)
        .map(|d| {
            let transport = s.peer_devices.iter().find(|p| p.id == d.udid).and_then(|p| p.transport).unwrap_or_default();
            let label = format!("{} [{transport}]", phone_use_daemon::core::device_label(d));
            match s.elsewhere.get(&d.udid) {
                Some(e) => phone_use_l10n::trf!("{label}（{}）", "{label} ({})", e.describe()),
                None => label,
            }
        })
        .collect();
    if !others.is_empty() {
        let others = others.join(phone_use_l10n::tr!("、", ", "));
        // pinned by IPHONE_UDID (a named instance always is), or every other device another instance's (or registered
        // to one): select can't switch to any of them
        // nor when the registry can't be read (select refuses every device then)
        let free = !s.no_switch
            && s.devices.iter().any(|d| Some(d.udid.as_str()) != current && !s.elsewhere.contains_key(&d.udid));
        let line = if s.pinned_by_env || !free {
            phone_use_l10n::trf!(
                "另外接着  {others}（phone-use devices 查看）",
                "Also on   {others} (see phone-use devices)"
            )
        } else {
            phone_use_l10n::trf!(
                "另外接着  {others}（phone-use select 切换）",
                "Also on   {others} (switch with phone-use select)"
            )
        };
        println!("{line}");
    }
    match (&s.pinned, s.pinned_by_env) {
        (Some(p), true) => println!(
            "{}",
            phone_use_l10n::trf!("选设备    IPHONE_UDID 固定为 {p}", "Device    pinned by IPHONE_UDID to {p}")
        ),
        (Some(p), false) if s.no_switch => println!(
            "{}",
            phone_use_l10n::trf!(
                "选设备    选定了 {p}（读不了实例登记，现在不能换设备）",
                "Device    {p} selected (the instance registry can't be read: no switching now)"
            )
        ),
        // beside named instances the default one can't go back to automatic: select auto isn't offered
        (Some(p), false) if s.no_auto => println!(
            "{}",
            phone_use_l10n::trf!(
                "选设备    选定了 {p}（有命名实例时，默认实例只控制选定的这台）",
                "Device    {p} selected (beside named instances the default instance controls only the one selected)"
            )
        ),
        (Some(p), false) => println!(
            "{}",
            phone_use_l10n::trf!(
                "选设备    选定了 {p}（phone-use select auto 改回自动选）",
                "Device    {p} selected (phone-use select auto for automatic)"
            )
        ),
        // beside named instances the default one doesn't choose by itself
        (None, _) if s.no_auto && s.no_switch => println!(
            "{}",
            phone_use_l10n::tr!(
                "选设备    没选定（读不了实例登记，现在不能选设备）",
                "Device    none selected (the instance registry can't be read: no selecting now)"
            )
        ),
        (None, _) if s.no_auto => println!(
            "{}",
            phone_use_l10n::tr!(
                "选设备    没选定（有命名实例时默认实例不自动选：phone-use select <UDID> 选定一台）",
                "Device    none selected (beside named instances the default instance doesn't choose one: select one with phone-use select <UDID>)"
            )
        ),
        (None, _) if !others.is_empty() => println!(
            "{}",
            phone_use_l10n::tr!(
                "选设备    自动（正在控制的那台断开才换）",
                "Device    automatic (switches only when the controlled one disconnects)"
            )
        ),
        (None, _) => {}
    }
    let p = &s.persisted;
    let foreign = s.device.as_ref().is_some_and(|d| d.udid.contains(':'));
    if !s.adb_available {
        println!("{}", phone_use_daemon::platform::adb_hint());
    }
    for d in &s.peer_devices {
        let hint = d.hint();
        if !hint.is_empty() {
            println!("{}: {hint}", d.id);
        }
    }
    if foreign {
        let harmony = s.device.as_ref().is_some_and(|d| d.udid.starts_with("harmony:"));
        println!(
            "{}",
            if harmony {
                phone_use_l10n::tr!("控制方式  原生 USB HDC", "Control   native USB HDC")
            } else {
                phone_use_l10n::tr!("控制方式  本地 ADB server", "Control   local ADB server")
            }
        );
    } else if s.native {
        // 原生控制用不到 WDA 和签名：不提示装 WDA（签名详情见 doctor）
        println!(
            "{}",
            phone_use_l10n::tr!(
                "控制方式  原生（iOS 27 起不用 WDA；要改回 WDA，在 ~/.config/phone-use/env 里设 PHONE_USE_IOS_BACKEND=wda）",
                "Control   native (no WDA from iOS 27; to go back to WDA, set PHONE_USE_IOS_BACKEND=wda in ~/.config/phone-use/env)"
            )
        );
    } else {
        println!("WDA       {}", p.wda_bundle.as_deref().unwrap_or(phone_use_l10n::tr!("未签名", "not signed")));
        match &s.device_profile {
            phone_use_daemon::core::DeviceProfile::Missing => {
                println!(
                    "{}",
                    phone_use_l10n::tr!(
                        "描述文件  这台手机上没有装当前 Apple ID 签的 WDA（phone-use setup）",
                        "Profile   no WDA signed by the current Apple ID on this phone (phone-use setup)"
                    )
                )
            }
            dp => {
                if let Some(left) = dp.left(p) {
                    let whose = if matches!(dp, phone_use_daemon::core::DeviceProfile::Expires(_)) {
                        phone_use_l10n::tr!("手机上的", "on the phone, ")
                    } else {
                        phone_use_l10n::tr!("上次签的", "last signed, ")
                    };
                    println!(
                        "{}",
                        phone_use_l10n::trf!(
                            "描述文件  {whose}还剩 {} 小时",
                            "Profile   {whose}{} hours left",
                            left.as_secs() / 3600
                        )
                    );
                }
            }
        }
        if let Some(r) = p.last_resign_text() {
            println!("{}", phone_use_l10n::trf!("上次重签  {r}", "Re-signed {r}"));
        }
    }
    let unlock = match (s.auto_unlock, s.unlock_disabled) {
        (_, true) => phone_use_l10n::tr!(
            "已停用（之前输错过，phone-use unlock-reset）",
            "disabled (a wrong passcode earlier; phone-use unlock-reset)"
        ),
        (true, false) => phone_use_l10n::tr!("已启用", "enabled"),
        (false, false) => phone_use_l10n::tr!("未启用", "off"),
    };
    if !foreign {
        println!("{}", phone_use_l10n::trf!("自动解锁  {unlock}", "Unlock    {unlock}"));
    }
    println!(
        "{}",
        phone_use_l10n::trf!(
            "通知      {}",
            "Notify    {}",
            if s.notify_configured {
                phone_use_l10n::tr!("已配置", "configured")
            } else {
                phone_use_l10n::tr!("未配置", "not configured")
            }
        )
    );
    println!("{}", phone_use_l10n::tr!("\n最近日志：", "\nRecent log:"));
    for l in s.log_tail {
        println!("  {l}");
    }
    Ok(())
}

fn reconciliation_hint(control: &serde_json::Value) -> Option<String> {
    if control["phase"] != "NeedsReconciliation" {
        return None;
    }
    let generation = control["generation"].as_u64()?;
    Some(phone_use_l10n::trf!(
        "控制核对  generation {generation}；确认执行已停止、触点已释放后运行 phone-use reconcile --generation {generation} --executor-stopped --contact-released，再截图或读元素",
        "Reconcile generation {generation}; confirm executor stopped and contacts released, then run phone-use reconcile --generation {generation} --executor-stopped --contact-released and observe"
    ))
}

pub(crate) async fn notify_test(socket: &Path, data_dir: &Path, only: Option<&str>) -> anyhow::Result<()> {
    use phone_use_daemon::notify::{Event, Target, send};
    let cfg = phone_use_daemon::Config::from_env(data_dir).notify;
    let channels =
        usize::from(cfg.bark_key.is_some()) + usize::from(cfg.tg_bot_token.is_some() && cfg.tg_chat_id.is_some());
    if channels == 0 {
        bail!(
            "{}",
            phone_use_l10n::tr!(
                "没有配置通知渠道：运行 phone-use setup --reconfigure 选「通知」，\
             或在 ~/.config/phone-use/env 里填 BARK_KEY、或 TG_BOT_TOKEN + TG_CHAT_ID，再重启守护进程",
                "No notification channel configured: run phone-use setup --reconfigure and pick notifications, or set BARK_KEY, or TG_BOT_TOKEN + TG_CHAT_ID, in ~/.config/phone-use/env and restart the daemon"
            )
        );
    }
    let events: Vec<Event> =
        Event::samples().into_iter().filter(|e| only.is_none_or(|n| e.sample_name() == n)).collect();
    if events.is_empty() {
        let names: Vec<&str> = Event::samples().iter().map(|e| e.sample_name()).collect();
        bail!(
            "{}",
            phone_use_l10n::trf!("没有这类事件，可选：{}", "No such event; choose from: {}", names.join(" / "))
        );
    }
    // the device the daemon controls, as a real notification names it; without the daemon, a sample
    let target = match tokio::time::timeout(Duration::from_secs(2), snapshot(socket)).await {
        Ok(Ok(s)) if s.device.is_some() => Target::of(s.device.as_ref()),
        _ => Target::sample(),
    };
    let mut failed = 0;
    for e in &events {
        let (title, body) = e.title_body(&target);
        let ok = send(&cfg, &phone_use_l10n::trf!("[测试] {title}", "[test] {title}"), &body).await;
        println!(
            "{}",
            phone_use_l10n::trf!(
                "{} {:<14} {title}（{ok}/{channels} 个渠道成功）",
                "{} {:<14} {title} ({ok}/{channels} channels succeeded)",
                if ok == channels { "✅" } else { "❌" },
                e.sample_name()
            )
        );
        failed += usize::from(ok < channels);
        // Bark 同组消息太密会被手机合并，隔一下
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    if failed > 0 {
        bail!(
            "{}",
            phone_use_l10n::trf!(
                "{failed} 条没有全部发出去，详见上面的 WARN 日志",
                "{failed} notification(s) were not sent to every channel, see the WARN log above"
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_reconciliation_hint_includes_the_actual_generation() {
        for lang in [phone_use_l10n::Lang::Zh, phone_use_l10n::Lang::En] {
            let hint = phone_use_l10n::with_lang(lang, || {
                reconciliation_hint(&serde_json::json!({"phase":"NeedsReconciliation", "generation":37}))
            })
            .unwrap();
            assert!(
                hint.contains("phone-use reconcile --generation 37 --executor-stopped --contact-released"),
                "{hint}"
            );
        }
        assert!(reconciliation_hint(&serde_json::json!({"phase":"Reobserving", "generation":38})).is_none());
        assert!(reconciliation_hint(&serde_json::Value::Null).is_none());
    }
}
