//! The first-run guide: `phone-use` with no arguments.
//!
//! Until setup has been completed once it walks the user through everything, one step at a time, in a terminal:
//! language, proxy, the background service, the phone (pairing, Developer Mode, Apple ID, WebDriverAgent), the
//! optional auto-unlock passcode and notifications, and registering the MCP server with Claude Code and Codex.
//! Steps that are already done say so and move on, so it is safe to run again. Settings go to
//! `~/.config/phone-use/env` ([`crate::envfile`]); the daemon is restarted when they change.
//!
//! When it is done it leaves a marker ([`marker`]); from then on `phone-use` only makes sure the daemon runs
//! and shows the status. `phone-use setup --reconfigure` redoes all of it or one part.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::bail;
use phone_use_l10n::Lang;

use crate::envfile::{self, EnvFile};
use crate::{Cli, service};

mod terminal;
use terminal::{ask_yes, choose};

/// Esc dismisses the guide. Ctrl+C also tells the calling shell it was interrupted.
fn finish(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error) if error.is::<terminal::Cancelled>() => {
            println!(
                "\n{}",
                phone_use_l10n::tr!(
                    "已取消当前向导。已保存的设置和已完成的步骤会保留；当前未保存的输入会丢弃。重新运行可继续设置。",
                    "Setup cancelled. Saved settings and completed steps are kept; unsaved input is discarded. Run setup again to continue."
                )
            );
            if error.downcast_ref::<terminal::Cancelled>() == Some(&terminal::Cancelled::Interrupt) {
                std::process::exit(128 + libc::SIGINT);
            }
            Ok(())
        }
        other => other,
    }
}

fn marker() -> PathBuf {
    envfile::config_dir().join("setup-done")
}

pub fn done() -> bool {
    marker().is_file()
}

fn mark_done() -> anyhow::Result<()> {
    std::fs::create_dir_all(envfile::config_dir())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    std::fs::write(marker(), format!("version={}\ncompleted_at={now}\n", env!("CARGO_PKG_VERSION")))?;
    Ok(())
}

fn heading(zh: &str, en: &str) {
    println!("\n━━ {} ━━", if phone_use_l10n::is_en() { en } else { zh });
}

fn need_terminal() -> anyhow::Result<()> {
    // Keep setup's existing safety boundary: piped answers must not start
    // services or change a device. TERM=dumb still works with line prompts.
    if !std::io::stdin().is_terminal() {
        bail!(
            "{}",
            phone_use_l10n::tr!(
                "设置要在终端里交互完成：直接在终端里运行 phone-use",
                "Setup is interactive: run phone-use in a terminal"
            )
        );
    }
    Ok(())
}

/// `phone-use` with no arguments
pub async fn first_run(cli: &Cli) -> anyhow::Result<()> {
    finish(first_run_inner(cli).await)
}

async fn first_run_inner(cli: &Cli) -> anyhow::Result<()> {
    if done() {
        return already_set_up(cli).await;
    }
    need_terminal()?;
    println!(
        "{}",
        phone_use_l10n::tr!(
            "欢迎使用 phone-use。接下来一步步完成设置，已经做好的步骤会自动跳过，中途退出后再运行 phone-use 会接着做。设备引导仅限 iPhone/iPad；安卓/鸿蒙请用 phone-use service install（或 phone-use daemon）启动、phone-use devices 查看、phone-use mcp-config 注册 MCP。",
            "Welcome to phone-use. Setup goes step by step; steps already done are skipped, and if you stop halfway, running phone-use again picks up where you left. The device wizard is iPhone/iPad only; for Android/HarmonyOS use phone-use service install (or phone-use daemon), phone-use devices, then phone-use mcp-config to register MCP."
        )
    );
    full(cli).await
}

/// `phone-use setup [--reconfigure]`
pub async fn setup(cli: &Cli, reconfigure: bool) -> anyhow::Result<()> {
    finish(setup_inner(cli, reconfigure).await)
}

async fn setup_inner(cli: &Cli, reconfigure: bool) -> anyhow::Result<()> {
    need_terminal()?;
    if !reconfigure {
        return full(cli).await;
    }
    let items = [
        phone_use_l10n::tr!("全部重新走一遍", "All of it"),
        phone_use_l10n::tr!("语言", "Language"),
        phone_use_l10n::tr!("代理", "Proxy"),
        phone_use_l10n::tr!("后台服务", "Background service"),
        phone_use_l10n::tr!("Apple ID（重新登录并重签 WDA）", "Apple ID (sign in again and re-sign WDA)"),
        phone_use_l10n::tr!(
            "手机（仅 iPhone/iPad：配对、开发者模式、安装 WDA）",
            "Phone (iPhone/iPad only: pairing, Developer Mode, WDA)"
        ),
        phone_use_l10n::tr!("自动解锁密码（仅 iPhone/iPad）", "Auto-unlock passcode (iPhone/iPad only)"),
        phone_use_l10n::tr!("通知", "Notifications"),
        phone_use_l10n::tr!("注册 MCP（Claude Code、Codex）", "MCP registration (Claude Code, Codex)"),
    ];
    let pick = choose(phone_use_l10n::tr!("要重新设置哪一项？", "What do you want to set up again?"), &items, 0)?;
    let mut env = EnvFile::open(&envfile::path())?;
    match pick {
        0 => return full_with(cli, true).await,
        1 => {
            if language(&mut env, true)? {
                env.save()?;
                daemon(cli, true).await?;
            }
        }
        2 => {
            if proxy(&mut env, true)? {
                env.save()?;
                daemon(cli, true).await?;
            }
        }
        3 => reinstall_service(cli).await?,
        4 => {
            daemon(cli, false).await?;
            crate::login(&cli.data_dir, None).await?;
            println!("{}", phone_use_l10n::tr!("用新的账号重签 WDA…", "Re-signing WDA with the account…"));
            crate::client::print_text(&cli.socket, phone_use_daemon::protocol::Request::Resign { force: true }).await?;
        }
        5 => {
            daemon(cli, false).await?;
            crate::device_setup(cli).await?;
        }
        6 => {
            daemon(cli, false).await?;
            passcode(cli, true).await?;
        }
        7 => {
            notify_step(cli, &mut env, true).await?;
        }
        _ => register_mcp(cli, true)?,
    }
    println!("\n{}", phone_use_l10n::tr!("完成。", "Done."));
    Ok(())
}

async fn full(cli: &Cli) -> anyhow::Result<()> {
    full_with(cli, false).await
}

/// Every step; `force` asks again about the optional ones that are already set
async fn full_with(cli: &Cli, force: bool) -> anyhow::Result<()> {
    let mut env = EnvFile::open(&envfile::path())?;

    heading("语言 / Language", "Language / 语言");
    // Save these together immediately before applying them to the daemon.
    // Cancelling at the proxy menu leaves the previous settings intact.
    let mut changed = language(&mut env, force)?;
    heading("代理", "Proxy");
    changed |= proxy(&mut env, force)?;
    if changed {
        env.save()?;
    }

    heading("后台服务", "Background service");
    daemon(cli, changed).await?;

    heading("iPhone/iPad 设置", "iPhone/iPad setup");
    crate::device_setup(cli).await?;

    heading("自动解锁（可选，仅 iPhone/iPad）", "Auto-unlock (optional, iPhone/iPad only)");
    passcode(cli, force).await?;

    heading("通知（可选）", "Notifications (optional)");
    notify_step(cli, &mut env, force).await?;

    heading("注册 MCP", "MCP registration");
    register_mcp(cli, force)?;

    mark_done()?;
    heading("完成", "All set");
    println!(
        "{}",
        phone_use_l10n::trf!(
            "设置保存在 {}，以后直接运行 phone-use 就能查看状态，不用再设置。\n\
             - 在 AI 客户端里使用：开一个新的 Claude Code 或 Codex 会话，试着说「打开时钟，切到秒表并启动」\n\
             - 在浏览器里看画面、操作手机、交给本机的 AI 执行任务：phone-use viewer\n\
             - 改设置：phone-use setup --reconfigure",
            "Settings are in {}. From now on, running phone-use just shows the status; no more setup.\n\
             - In an AI client: open a new Claude Code or Codex session and ask, for example, “Open Clock, switch to the stopwatch and start it”\n\
             - In a browser, to watch and control the phone and hand tasks to a local AI: phone-use viewer\n\
             - To change settings: phone-use setup --reconfigure",
            envfile::path().display()
        )
    );
    Ok(())
}

/// Already set up: make sure the daemon runs, then show where things stand
async fn already_set_up(cli: &Cli) -> anyhow::Result<()> {
    if crate::client::snapshot(&cli.socket).await.is_err()
        && let Some(s) = service::find()
    {
        println!("{}", phone_use_l10n::tr!("守护进程没在运行，正在启动…", "The daemon isn't running, starting it…"));
        service::start(&s)?;
        wait_daemon(&cli.socket, Duration::from_secs(60)).await;
    }
    crate::status(&cli.socket).await?;
    println!(
        "\n{}",
        phone_use_l10n::tr!(
            "浏览器控制台：phone-use viewer · 排查问题：phone-use doctor · 改设置：phone-use setup --reconfigure",
            "Control page: phone-use viewer · Troubleshoot: phone-use doctor · Change settings: phone-use setup --reconfigure"
        )
    );
    Ok(())
}

/// Asks for the language and switches this run to it. Returns whether the file changed
fn language(env: &mut EnvFile, force: bool) -> anyhow::Result<bool> {
    let current = env.get(phone_use_l10n::ENV).and_then(|v| phone_use_l10n::parse(&v));
    if let (Some(l), false) = (current, force) {
        phone_use_l10n::set(l);
        println!("{}", phone_use_l10n::tr!("  中文（已设置）", "  English (already set)"));
        return Ok(false);
    }
    let default = usize::from(current.unwrap_or_else(phone_use_l10n::own_lang) == Lang::En);
    let l = if choose("界面语言 / Language", &["中文", "English"], default)? == 1 { Lang::En } else { Lang::Zh };
    phone_use_l10n::set(l);
    env.set(phone_use_l10n::ENV, Some(l.code()))
}

fn proxy(env: &mut EnvFile, force: bool) -> anyhow::Result<bool> {
    let current = env.get("HTTPS_PROXY").or_else(|| env.get("HTTP_PROXY"));
    if !force && let Some(p) = &current {
        println!("{}", phone_use_l10n::trf!("  已设置：{p}", "  Already set: {p}"));
        return Ok(false);
    }
    println!(
        "{}",
        phone_use_l10n::tr!(
            "下载开发者镜像和 WebDriverAgent、登录 Apple ID、发通知都要访问外网；直连访问 GitHub 慢的话可以设代理。",
            "Downloading the developer disk image and WebDriverAgent, signing in to the Apple ID and sending notifications go out to the internet; set a proxy if GitHub is slow to reach directly."
        )
    );
    if !ask_yes(phone_use_l10n::tr!("要用代理吗？", "Use a proxy?"), current.is_some())? {
        let a = env.set("HTTP_PROXY", None)?;
        return Ok(env.set("HTTPS_PROXY", None)? | a);
    }
    let prompt = match &current {
        Some(p) => phone_use_l10n::trf!("代理地址（回车保留 {p}）: ", "Proxy URL (Enter keeps {p}): "),
        None => {
            phone_use_l10n::tr!("代理地址，例如 http://127.0.0.1:7890 : ", "Proxy URL, e.g. http://127.0.0.1:7890 : ")
                .into()
        }
    };
    let mut url = crate::read_line(&prompt)?;
    if url.is_empty() {
        url = current.unwrap_or_default();
    }
    if !url.is_empty() && !url.contains("://") {
        url = format!("http://{url}");
    }
    let a = env.set("HTTP_PROXY", Some(&url))?;
    Ok(env.set("HTTPS_PROXY", Some(&url))? | a)
}

async fn wait_daemon(socket: &Path, timeout: Duration) -> bool {
    crate::wait_until(timeout, Duration::from_secs(1), || async { crate::client::snapshot(socket).await.is_ok() }).await
}

/// Makes sure the daemon runs (as a service if the user agrees); `restart` reloads changed settings
async fn daemon(cli: &Cli, restart: bool) -> anyhow::Result<()> {
    let running = crate::client::snapshot(&cli.socket).await.is_ok();
    match (running, service::find()) {
        (true, Some(s)) if restart => {
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "  重启守护进程，让新设置生效…",
                    "  Restarting the daemon so the new settings apply…"
                )
            );
            service::restart(&s)?;
            // stopping takes up to half a minute (it ends the phone's sessions first)
            tokio::time::sleep(Duration::from_secs(2)).await;
            if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                bail!(
                    "{}",
                    phone_use_l10n::tr!(
                        "守护进程 1 分钟内没起来，运行 phone-use service status 看看",
                        "The daemon didn't come up within a minute; see phone-use service status"
                    )
                );
            }
        }
        (true, Some(s)) => println!("{}", phone_use_l10n::trf!("  在运行：{}", "  Running: {}", s.describe())),
        (true, None) => {
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "  守护进程是手动启动的（不是后台服务）。要改成登录后自动启动、崩溃后自动重启的后台服务，先把它停掉（在它的终端里按 Ctrl-C），再运行 phone-use service install。",
                    "  The daemon was started by hand (not as a service). To run it as a service that starts at login and restarts after a crash, stop it (Ctrl-C in its terminal), then run phone-use service install."
                )
            );
            if restart {
                println!(
                    "{}",
                    phone_use_l10n::tr!(
                        "  改过的设置要重启它才生效。",
                        "  Restart it for the changed settings to apply."
                    )
                );
            }
        }
        (false, Some(s)) => {
            println!("{}", phone_use_l10n::trf!("  启动 {}…", "  Starting {}…", s.describe()));
            service::start(&s)?;
            if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                bail!(
                    "{}",
                    phone_use_l10n::tr!(
                        "守护进程 1 分钟内没起来，运行 phone-use service status 看看",
                        "The daemon didn't come up within a minute; see phone-use service status"
                    )
                );
            }
            println!("{}", phone_use_l10n::tr!("  已启动", "  Started"));
        }
        (false, None) => {
            println!(
                "{}",
                phone_use_l10n::tr!(
                    "  守护进程负责和手机保持连接；iPhone/iPad 用 WDA 时还会在签名过期前自动重签。建议装成后台服务：登录后自动启动，崩溃后自动重启。",
                    "  The daemon keeps the connection to the phone; for iPhone/iPad on WDA it also re-signs before the signature expires. A background service is recommended: it starts at login and restarts after a crash."
                )
            );
            if ask_yes(phone_use_l10n::tr!("  装成后台服务？", "  Set it up as a service?"), true)? {
                let s = service::install()?;
                println!("{}", phone_use_l10n::trf!("  已安装并启动：{}", "  Installed and started: {}", s.describe()));
                if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                    bail!(
                        "{}",
                        phone_use_l10n::tr!(
                            "守护进程 1 分钟内没起来，运行 phone-use service status 看看",
                            "The daemon didn't come up within a minute; see phone-use service status"
                        )
                    );
                }
            } else {
                println!(
                    "{}",
                    phone_use_l10n::tr!(
                        "  在另一个终端运行 phone-use daemon，这里会等它起来…",
                        "  Run phone-use daemon in another terminal; waiting for it…"
                    )
                );
                if !wait_daemon(&cli.socket, Duration::from_secs(600)).await {
                    bail!(
                        "{}",
                        phone_use_l10n::tr!("10 分钟内没等到守护进程", "The daemon didn't start within 10 minutes")
                    );
                }
            }
        }
    }
    Ok(())
}

async fn reinstall_service(cli: &Cli) -> anyhow::Result<()> {
    match service::find() {
        Some(s) => {
            println!("{}", phone_use_l10n::trf!("后台服务：{}", "Service: {}", s.describe()));
            service::restart(&s)?;
            wait_daemon(&cli.socket, Duration::from_secs(60)).await;
            println!("{}", phone_use_l10n::tr!("已重启", "Restarted"));
            Ok(())
        }
        None => daemon(cli, false).await,
    }
}

async fn passcode(cli: &Cli, force: bool) -> anyhow::Result<()> {
    let cfg = phone_use_daemon::Config::from_env(&cli.data_dir);
    let device = crate::client::target_device(&cli.socket, None).await?;
    let set = cfg.passcode_file_for(&device.udid).is_file();
    println!(
        "{}",
        phone_use_l10n::tr!(
            "  iPhone/iPad 锁屏时，操作前用锁屏密码自动解锁（安卓/鸿蒙不支持）。不设的话，锁屏后要有人手动解锁。",
            "  On iPhone/iPad, actions unlock the phone with its passcode first (not supported on Android/HarmonyOS). Without it, someone has to unlock it by hand."
        )
    );
    if set && !force {
        println!("{}", phone_use_l10n::tr!("  这台设备已设置", "  Already set for this device"));
        return Ok(());
    }
    let what = if set {
        choose(
            phone_use_l10n::tr!("  这台设备已设置自动解锁密码：", "  This device has an auto-unlock passcode:"),
            &[
                phone_use_l10n::tr!("保留", "Keep it"),
                phone_use_l10n::tr!("重新输入", "Enter it again"),
                phone_use_l10n::tr!("删除（关闭自动解锁）", "Delete it (auto-unlock off)"),
            ],
            0,
        )?
    } else if ask_yes(phone_use_l10n::tr!("  设置自动解锁？", "  Set up auto-unlock?"), false)? {
        1
    } else {
        0
    };
    match what {
        1 => crate::passcode(&cli.data_dir, &cli.socket, crate::PasscodeAction::Set { device: None }).await,
        2 => {
            crate::passcode(&cli.data_dir, &cli.socket, crate::PasscodeAction::Clear { device: None, all: false }).await
        }
        _ => Ok(()),
    }
}

/// Asks for a notification channel. Returns whether the file changed, and the settings to test if there are any
fn notifications(
    env: &mut EnvFile,
    force: bool,
) -> anyhow::Result<(bool, Option<phone_use_daemon::config::NotifyConfig>)> {
    let bark = env.get(phone_use_daemon::protocol::env::BARK_KEY);
    let tg = env
        .get(phone_use_daemon::protocol::env::TG_BOT_TOKEN)
        .zip(env.get(phone_use_daemon::protocol::env::TG_CHAT_ID));
    println!(
        "{}",
        phone_use_l10n::tr!(
            "  重签失败、Apple ID 会话过期、手机离线、重启后要输密码时推送提醒。",
            "  Alerts when re-signing fails, the Apple ID session expires, the phone goes offline or needs its passcode after a restart."
        )
    );
    if !force && (bark.is_some() || tg.is_some()) {
        println!("{}", phone_use_l10n::tr!("  已配置", "  Already configured"));
        return Ok((false, None));
    }
    let pick = choose(
        phone_use_l10n::tr!("  用哪种方式推送？", "  How should alerts reach you?"),
        &[
            phone_use_l10n::tr!("不需要", "None"),
            phone_use_l10n::tr!("Bark（iPhone 上的 App）", "Bark (an iPhone app)"),
            "Telegram",
        ],
        if bark.is_some() {
            1
        } else if tg.is_some() {
            2
        } else {
            0
        },
    )?;
    let mut changed = false;
    match pick {
        1 => {
            let key = crate::read_secret(phone_use_l10n::tr!(
                "  Bark 的 key（App 里复制的地址里那一段，输入不显示）: ",
                "  Bark key (the part in the URL the app shows, hidden): "
            ))?;
            if key.is_empty() {
                bail!("{}", phone_use_l10n::tr!("没有输入 key", "No key entered"));
            }
            let server = crate::read_line(phone_use_l10n::tr!(
                "  Bark 服务器（回车用 https://api.day.app）: ",
                "  Bark server (Enter for https://api.day.app): "
            ))?;
            changed |= env.set(phone_use_daemon::protocol::env::BARK_KEY, Some(&key))?;
            changed |= env.set(
                phone_use_daemon::protocol::env::BARK_SERVER,
                Some(if server.is_empty() { "https://api.day.app" } else { &server }),
            )?;
            changed |= env.set(phone_use_daemon::protocol::env::TG_BOT_TOKEN, None)?
                | env.set(phone_use_daemon::protocol::env::TG_CHAT_ID, None)?;
        }
        2 => {
            let token = crate::read_secret(phone_use_l10n::tr!(
                "  机器人 token（@BotFather 给的，输入不显示）: ",
                "  Bot token (from @BotFather, hidden): "
            ))?;
            let chat = crate::read_line(phone_use_l10n::tr!(
                "  chat id（给机器人发条消息后，用 @userinfobot 查）: ",
                "  Chat id (message the bot first, then ask @userinfobot): "
            ))?;
            if token.is_empty() || chat.is_empty() {
                bail!(
                    "{}",
                    phone_use_l10n::tr!("token 和 chat id 都要填", "Both the token and the chat id are needed")
                );
            }
            changed |= env.set(phone_use_daemon::protocol::env::TG_BOT_TOKEN, Some(&token))?
                | env.set(phone_use_daemon::protocol::env::TG_CHAT_ID, Some(&chat))?;
            changed |= env.set(phone_use_daemon::protocol::env::BARK_KEY, None)?;
        }
        _ => {
            changed |= env.set(phone_use_daemon::protocol::env::BARK_KEY, None)?
                | env.set(phone_use_daemon::protocol::env::TG_BOT_TOKEN, None)?
                | env.set(phone_use_daemon::protocol::env::TG_CHAT_ID, None)?;
            return Ok((changed, None));
        }
    }
    if !changed {
        return Ok((false, None));
    }
    Ok((
        true,
        Some(phone_use_daemon::config::NotifyConfig {
            tg_bot_token: env.get(phone_use_daemon::protocol::env::TG_BOT_TOKEN),
            tg_chat_id: env.get(phone_use_daemon::protocol::env::TG_CHAT_ID),
            bark_server: env
                .get(phone_use_daemon::protocol::env::BARK_SERVER)
                .unwrap_or_else(|| "https://api.day.app".into()),
            bark_key: env.get(phone_use_daemon::protocol::env::BARK_KEY),
        }),
    ))
}

async fn notify_step(cli: &Cli, env: &mut EnvFile, force: bool) -> anyhow::Result<()> {
    let (changed, test) = notifications(env, force)?;
    if changed {
        env.save()?;
        daemon(cli, true).await?;
    }
    if let Some(t) = test {
        send_test(&t).await;
    }
    Ok(())
}

async fn send_test(cfg: &phone_use_daemon::config::NotifyConfig) {
    let ok = phone_use_daemon::notify::send(
        cfg,
        phone_use_l10n::tr!("[测试] phone-use 通知已配置", "[test] phone-use notifications are set up"),
        phone_use_l10n::tr!("收到这条说明通知能用。", "If this arrived, notifications work."),
    )
    .await;
    println!(
        "{}",
        if ok > 0 {
            phone_use_l10n::tr!(
                "  已发一条测试通知，看看手机收到没有",
                "  Sent a test notification; check that it arrived"
            )
        } else {
            phone_use_l10n::tr!(
                "  测试通知没发出去：检查 key 或 token、代理，之后可以用 phone-use notify-test 再试",
                "  The test notification wasn't sent: check the key or token and the proxy, then try phone-use notify-test"
            )
        }
    );
}

/// Registers the MCP server with the installed AI clients.
fn register_mcp(cli: &Cli, force: bool) -> anyhow::Result<()> {
    let exe = service::stable_exe()?;
    let socket = cli.socket.to_string_lossy().into_owned();
    let exe = exe.to_string_lossy().into_owned();
    let mut env_args: Vec<String> = Vec::new();
    if phone_use_l10n::is_en() {
        env_args.push(format!("{}=en", phone_use_l10n::ENV));
    }
    if phone_use_mcp::dev_tools_enabled() {
        env_args.push("PHONE_USE_DEV_TOOLS=1".into());
    }
    if phone_use_mcp::legacy_tool_names_enabled() {
        env_args.push("PHONE_USE_LEGACY_TOOL_NAMES=1".into());
    }
    let server = [exe.as_str(), "--socket", socket.as_str(), "mcp", "--local"];
    let mut any = false;
    for backend in crate::agent::Backend::ALL {
        let Some(program) = backend.find() else { continue };
        any = true;
        let name = backend.name();
        let registered = registered(backend);
        let server_name = registered.unwrap_or("phone");
        if registered.is_some() && !force {
            println!("{}", phone_use_l10n::trf!("  {name}：已注册", "  {name}: already registered"));
            continue;
        }
        if !ask_yes(&phone_use_l10n::trf!("  注册到 {name}？", "  Register with {name}?"), true)? {
            continue;
        }
        let path = crate::agent::backend_child_path(&program)?;
        let command = || {
            let mut cmd = std::process::Command::new(&program);
            cmd.env("PATH", &path);
            cmd
        };
        let mut cmd = command();
        match backend {
            crate::agent::Backend::Claude => {
                let _ = command()
                    .args(["mcp", "remove", server_name, "-s", "user"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                cmd.args(["mcp", "add", server_name, "-s", "user"]);
                for e in &env_args {
                    cmd.args(["-e", e]);
                }
            }
            crate::agent::Backend::Codex => {
                let _ = command()
                    .args(["mcp", "remove", server_name])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                cmd.args(["mcp", "add", server_name]);
                for e in &env_args {
                    cmd.args(["--env", e]);
                }
            }
        }
        cmd.arg("--").args(server).stdout(std::process::Stdio::null());
        match cmd.status() {
            Ok(s) if s.success() => println!(
                "{}",
                phone_use_l10n::trf!(
                    "  已注册到 {name}，新开的会话里可以用",
                    "  Registered with {name}; available in new sessions"
                )
            ),
            _ => println!(
                "{}",
                phone_use_l10n::trf!(
                    "  注册到 {name} 失败，可以手动运行：phone-use mcp-config",
                    "  Registering with {name} failed; do it by hand: phone-use mcp-config"
                )
            ),
        }
    }
    if !any {
        println!(
            "{}",
            phone_use_l10n::trf!(
                "  这台机器上没找到 Claude Code 或 Codex。装好后运行 phone-use setup --reconfigure 选「注册 MCP」；其他 MCP 客户端用这条命令注册：\n  {}",
                "  Neither Claude Code nor Codex was found. Once one is installed, run phone-use setup --reconfigure and pick MCP registration; for other MCP clients the server command is:\n  {}",
                server.join(" ")
            )
        );
    }
    Ok(())
}

/// Preserve an existing registration's identity and permission namespace when reconfiguring.
fn registered(backend: crate::agent::Backend) -> Option<&'static str> {
    let home = envfile::home();
    match backend {
        crate::agent::Backend::Claude => {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).ok()?).ok()?;
            ["phone", "iphone"].into_iter().find(|name| value["mcpServers"][*name].is_object())
        }
        crate::agent::Backend::Codex => {
            let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
            let text = std::fs::read_to_string(dir.join("config.toml")).ok()?;
            ["phone", "iphone"]
                .into_iter()
                .find(|name| text.lines().any(|line| line.trim() == format!("[mcp_servers.{name}]")))
        }
    }
}
