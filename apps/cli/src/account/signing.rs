//! Interactive Apple ID operations (only compiled with iOS signing).
use super::{read_line, read_secret};
use crate::client::account_dir;
use anyhow::bail;
use std::path::Path;

pub(crate) async fn signed_in(data_dir: &Path) -> bool {
    account_dir(data_dir).selected_email().await.is_ok()
}

/// `login --reprovision-anisette`
pub(crate) async fn reprovision_anisette(data_dir: &Path) -> anyhow::Result<()> {
    let acct = account_dir(data_dir);
    acct.reprovision_anisette().await?;
    println!(
        "{}",
        phone_use_l10n::trf!(
            "已用 {} 重新生成 anisette 状态；Apple ID 会话不受影响",
            "Made a new anisette state with {}; the Apple ID session is unaffected",
            acct.anisette_address()
        )
    );
    Ok(())
}

/// `login --confirm-anisette-origin`
pub(crate) async fn confirm_anisette_origin(data_dir: &Path) -> anyhow::Result<()> {
    let acct = account_dir(data_dir);
    if acct.confirm_anisette_origin().await? {
        println!(
            "{}",
            phone_use_l10n::trf!(
                "已记下：anisette 状态是用 {} 生成的",
                "Recorded: the anisette state was made with {}",
                acct.anisette_address()
            )
        );
    } else {
        println!(
            "{}",
            phone_use_l10n::tr!(
                "还没有 anisette 状态，不用确认：下次登录或签名时会用现在配置的地址生成",
                "There is no anisette state yet, nothing to confirm: the next sign-in or signing makes one with the address configured now"
            )
        );
    }
    Ok(())
}

pub(crate) async fn login(data_dir: &Path, email: Option<String>) -> anyhow::Result<()> {
    println!(
        "{}",
        phone_use_l10n::tr!(
            "建议用一个专门的免费 Apple ID，不要用主账号。",
            "Use a dedicated free Apple ID, not your main account."
        )
    );
    println!(
        "{}",
        phone_use_l10n::tr!(
            "密码和验证码由本程序直接发给苹果；登录时会请求 anisette 服务生成设备标识（默认第三方，可用 PHONE_USE_ANISETTE_URL 改成自建）。",
            "The password and verification code go straight from this program to Apple; signing in asks an anisette service for device identifiers (a third-party one by default, set PHONE_USE_ANISETTE_URL to use your own)."
        )
    );
    let email = match email {
        Some(e) => e,
        None => read_line(phone_use_l10n::tr!("Apple ID 邮箱: ", "Apple ID email: "))?,
    };
    if email.is_empty() {
        bail!("{}", phone_use_l10n::tr!("没有输入 Apple ID 邮箱", "No Apple ID email entered"));
    }
    let password = read_secret(phone_use_l10n::tr!("密码(输入不显示): ", "Password (hidden): "))?;
    if password.is_empty() {
        bail!("{}", phone_use_l10n::tr!("没有输入密码", "No password entered"));
    }
    let two_factor =
        |req: phone_use_ios_sign::TwoFactorRequest| -> Result<phone_use_ios_sign::TwoFactorAction, String> {
            let sms = !req.trusted_phone_numbers.is_empty();
            let prompt = match req.method {
                phone_use_ios_sign::TwoFactorMethod::Sms => phone_use_l10n::tr!("短信验证码: ", "SMS code: "),
                phone_use_ios_sign::TwoFactorMethod::Device if sms => phone_use_l10n::tr!(
                    "设备上收到的验证码(输入 sms 改为短信接收): ",
                    "Code shown on your device (enter sms to get it by text message): "
                ),
                phone_use_ios_sign::TwoFactorMethod::Device => {
                    phone_use_l10n::tr!("设备上收到的验证码: ", "Code shown on your device: ")
                }
            };
            let code = read_line(prompt).map_err(|e| e.to_string())?;
            if sms && code.eq_ignore_ascii_case("sms") {
                return Ok(phone_use_ios_sign::TwoFactorAction::SendSms(req.trusted_phone_numbers[0].id));
            }
            Ok(phone_use_ios_sign::TwoFactorAction::SubmitCode(code))
        };
    account_dir(data_dir).login(&email, &password, two_factor).await?;
    println!(
        "{}",
        phone_use_l10n::trf!(
            "登录成功，会话已保存到 {}",
            "Signed in, session saved to {}",
            account_dir(data_dir).dir.display()
        )
    );
    Ok(())
}
