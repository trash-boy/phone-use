//! Local-only enrollment. No credential in the command line, protocol or environment.
use super::android_target;
use anyhow::{Result, bail, ensure};
use phone_use_daemon::{
    platform::android_pattern::{self as vault, Pattern, Status},
    protocol,
};
use phone_use_l10n::{tr, trf};
use std::{
    io::{Read, Write},
    path::Path,
};
use termion::raw::IntoRawMode;
use zeroize::Zeroizing;

#[derive(clap::Subcommand)]
pub enum PatternAction {
    #[command(about=tr!("隐藏输入两次，保存并启用九宫格解锁", "Confirm the pattern twice with hidden input and enable it"))]
    Set,
    #[command(about=tr!("查看当前设备是否已配置或停用", "Show enrollment or suspension for the selected device"))]
    Status,
    #[command(about=tr!("删除当前设备的图案和停用记录", "Remove the selected device's pattern and suspension"))]
    Clear,
}

fn prompt(label: &str) -> Result<Pattern> {
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let mut tty = tty.into_raw_mode()?;
    write!(tty, "{label}")?;
    tty.flush()?;
    let mut digits = Zeroizing::new([0u8; 9]);
    let mut byte = Zeroizing::new([0u8; 1]);
    let mut len = 0;
    let mut invalid = false;
    loop {
        tty.read_exact(&mut *byte)?;
        match byte[0] {
            b'\r' | b'\n' => break,
            3 | 4 | 27 => bail!("{}", tr!("已取消配置", "Enrollment cancelled")),
            8 | 127 if len > 0 => {
                len -= 1;
                digits[len] = 0;
            }
            b'1'..=b'9' if len < 9 => {
                digits[len] = byte[0];
                len += 1;
            }
            // Keep echo disabled until the end of an invalid line, too.
            _ => invalid = true,
        }
    }
    write!(tty, "\r\n")?;
    ensure!(!invalid, "{}", tr!("只接受 1 至 9 的点位，最多九个", "Enter at most nine nodes, numbered 1 through 9"));
    Pattern::new(&digits[..len])
}

pub async fn configure_pattern(socket: &Path, action: PatternAction) -> Result<()> {
    ensure!(
        std::env::var_os(protocol::TASK_TOKEN_ENV).is_none() && !protocol::in_task(),
        "{}",
        tr!("任务中不能管理解锁凭据", "Cannot manage unlock credentials inside a task")
    );
    let device = android_target(socket).await?;
    match action {
        PatternAction::Status => println!(
            "{}",
            match vault::status(&device)? {
                Status::Enabled => tr!("九宫格自动解锁已启用", "Pattern unlock enabled"),
                Status::Suspended => tr!(
                    "九宫格自动解锁已停用。请先在设备上解锁，再重新配置",
                    "Pattern unlock suspended. Unlock manually before re-enrolling."
                ),
                Status::Missing => tr!("未配置九宫格", "No pattern enrolled"),
            }
        ),
        PatternAction::Clear => {
            vault::clear(&device)?;
            println!("{}", tr!("已清除九宫格配置", "Pattern removed"));
        }
        PatternAction::Set => {
            ensure!(
                std::io::IsTerminal::is_terminal(&std::io::stdin()),
                "{}",
                tr!("请在本机交互终端配置", "Use an interactive local terminal")
            );
            eprintln!(
                "{}",
                trf!(
                    "为 {device} 配置九宫格。按下图顺序编号输入现有图案，仅保存在本机钥匙串。",
                    "Enroll the current pattern for {device} using these node numbers. Stored only in the local keychain."
                )
            );
            eprintln!("  1 2 3\n  4 5 6\n  7 8 9");
            let pattern = prompt(tr!("输入图案（不回显） ", "Pattern (hidden) "))?;
            let confirmation = prompt(tr!("确认图案（不回显） ", "Confirm pattern (hidden) "))?;
            ensure!(
                confirmation == pattern,
                "{}",
                tr!("两次图案不一致，未保存", "Patterns do not match. Nothing saved.")
            );
            ensure!(
                android_target(socket).await? == device,
                "{}",
                tr!("设备已更改，未保存", "Device changed. Nothing saved.")
            );
            vault::save(&device, &pattern)?;
            println!(
                "{}",
                tr!(
                    "已保存。使用 phone-use android-unlock 验证，失败后会停用",
                    "Saved. Test with phone-use android-unlock. An unsuccessful attempt suspends automatic unlock."
                )
            );
        }
    }
    Ok(())
}
