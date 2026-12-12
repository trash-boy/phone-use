//! Interactive Apple ID sign-in, device passcode management, and TTY input helpers.

use std::io::Write;
use std::path::Path;

use anyhow::bail;

use crate::PasscodeAction;
use crate::client::target_device;

pub(crate) fn read_line(prompt: &str) -> anyhow::Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    // Do not use Stdin's global BufReader here: it can read ahead into the
    // next menu's pasted answer, which the raw terminal reader cannot see.
    use std::io::Read;
    use std::os::fd::AsFd;
    let mut input = std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let mut bytes = Vec::new();
    let mut byte = [0];
    let mut overflow = false;
    loop {
        match input.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                if bytes.len() < 4096 {
                    bytes.push(byte[0]);
                } else {
                    overflow = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::ensure!(!overflow, "{}", phone_use_l10n::tr!("输入超过 4096 字节", "Input exceeds 4096 bytes"));
    if byte[0] != b'\n' {
        bail!(
            "{}",
            phone_use_l10n::tr!(
                "读不到输入（标准输入已关闭）：在终端里运行",
                "Can't read input (stdin is closed): run it in a terminal"
            )
        );
    }
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

/// 不回显地读一行（用 stty 关回显，不引入额外依赖）
pub(crate) fn read_secret(prompt: &str) -> anyhow::Result<String> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return read_line(prompt);
    }
    let stty = |arg: &str| {
        std::process::Command::new("stty")
            .arg(arg)
            .stdin(
                std::fs::File::open("/dev/tty").map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()),
            )
            .status()
    };
    let echo_off = stty("-echo").map(|s| s.success()).unwrap_or(false);
    let r = read_line(prompt);
    if echo_off {
        let _ = stty("echo");
        println!();
    }
    r
}

#[cfg(feature = "ios-signing")]
#[path = "account/signing.rs"]
mod signing;
#[cfg(not(feature = "ios-signing"))]
#[path = "account/signing_stub.rs"]
mod signing;
pub(crate) use signing::{confirm_anisette_origin, login, reprovision_anisette, signed_in};

pub(crate) async fn passcode(data_dir: &Path, socket: &Path, action: PasscodeAction) -> anyhow::Result<()> {
    let cfg = phone_use_daemon::Config::from_env(data_dir);
    match action {
        PasscodeAction::Clear { all: true, .. } => {
            cfg.clear_all_passcodes()?;
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "已删除所有设备的锁屏密码，自动解锁关闭。",
                    "Deleted the passcodes of all devices, auto-unlock is off."
                )
            );
        }
        PasscodeAction::Clear { device, .. } => {
            let d = target_device(socket, device.as_deref()).await?;
            cfg.clear_passcode(&d.udid)?;
            println!(
                "{}",
                phone_use_l10n::trf!(
                    "已删除 {} 的锁屏密码，这台的自动解锁关闭。",
                    "Deleted the passcode of {}, auto-unlock is off for it.",
                    phone_use_daemon::core::device_label(&d)
                )
            );
        }
        PasscodeAction::Set { device } => {
            let d = target_device(socket, device.as_deref()).await?;
            println!("{}", phone_use_l10n::trf!("设备：{}", "Device: {}", phone_use_daemon::core::device_label(&d)));
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "自动解锁：锁屏后，MCP 操作前会用这个密码解锁手机。",
                    "Auto-unlock: when the phone is locked, MCP actions use this passcode to unlock it first."
                )
            );
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "风险：能登录这台机器、或能调用这个 MCP 的人，都能解锁你的手机。",
                    "Risk: anyone who can log in to this machine or call this MCP server can unlock your phone."
                )
            );
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "保护：每按一位都核对；整串输完仍锁着就停用自动解锁并推送通知，不会累计输错。只支持纯数字。",
                    "Safeguards: every digit is checked; if the phone is still locked after the whole passcode, auto-unlock is disabled and a notification is sent, so wrong attempts don't pile up. Numeric passcodes only."
                )
            );
            let p = read_secret(phone_use_l10n::tr!("锁屏密码(输入不显示): ", "Passcode (hidden): "))?;
            if p.len() < 4 || !p.bytes().all(|b| b.is_ascii_digit()) {
                bail!(
                    "{}",
                    phone_use_l10n::tr!(
                        "只支持 4 位以上的纯数字密码",
                        "Only numeric passcodes with 4 or more digits are supported"
                    )
                );
            }
            cfg.write_passcode(&d.udid, &p)?;
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "已保存（只用于这台设备）。别忘了在手机上把「自动锁定」从「永不」改回较短时间。",
                    "Saved (for this device only). Remember to set Auto-Lock on the phone back from “Never” to a shorter time."
                )
            );
        }
    }
    Ok(())
}
