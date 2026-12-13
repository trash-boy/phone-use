use phone_use_gateway::{
    gateway::{Config, Gateway},
    model::Model,
};
use std::{collections::HashMap, path::PathBuf};

fn main() {
    let result = start();
    if let Err(error) = &result {
        eprintln!("Gateway startup failed: {error}");
    }
    phone_use_gateway::event_log::finish();
    if result.is_err() {
        std::process::exit(1);
    }
}
fn start() -> anyhow::Result<()> {
    // SAFETY: startup is single-threaded. Inherited aliases must win over canonical `.env` entries.
    unsafe { phone_use_protocol::env::normalize_process() };
    if let Err(error) = dotenvy::from_path(".env")
        && !matches!(&error, dotenvy::Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        anyhow::bail!("Invalid .env configuration");
    }
    // SAFETY: still before Tokio or any worker threads. Promote aliases from the file too.
    unsafe { phone_use_protocol::env::normalize_process() };
    let cli = <Cli as clap::Parser>::parse();
    if let Some(Command::Token { action }) = cli.command {
        return manage_token(action);
    }
    // A copy of stderr in daily files, started before any other thread writes to it
    if let Some(dir) = std::env::var_os(phone_use_protocol::env::EVENT_LOG_DIR).filter(|d| !d.is_empty()) {
        phone_use_gateway::event_log::tee_stderr(PathBuf::from(dir))?;
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run())
}
async fn run() -> anyhow::Result<()> {
    let env: HashMap<String, String> = std::env::vars().collect();
    let value = |key: &str, default: &str| env.get(key).cloned().unwrap_or_else(|| default.to_owned());
    let setting = |key: &str| env.get(key).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let host = value("HOST", "127.0.0.1");
    let port = value("PORT", "8787").parse::<u16>()?;
    let origins = value("ALLOWED_ORIGINS", &format!("http://127.0.0.1:{port},http://localhost:{port}"))
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let public_url =
        env.get("PUBLIC_BASE_URL").filter(|s| !s.trim().is_empty()).map(|s| reqwest::Url::parse(s)).transpose()?;
    if let Some(url) = &public_url {
        anyhow::ensure!(
            ["http", "https"].contains(&url.scheme()) && url.username().is_empty() && url.password().is_none(),
            "HTTP(S) PUBLIC_BASE_URL required"
        );
    }
    let default_dist = if std::path::Path::new("console/dist").is_dir() { "console/dist" } else { "dist" };
    let config = Config {
        token: value("CONTROL_ACCESS_TOKEN", ""),
        tokens_file: setting("GATEWAY_TOKENS_FILE").map(PathBuf::from),
        cookie_secure: cookie_secure(&host, public_url.as_ref(), setting("GATEWAY_COOKIE_SECURE").as_deref())?,
        port,
        origins,
        public_url,
        runtime: PathBuf::from(value("RUNTIME_DIR", ".runtime")),
        web_dist: PathBuf::from(value("WEB_DIST_DIR", default_dist)),
        ddi_url: env
            .get(phone_use_protocol::env::DDI_URL)
            .filter(|s| !s.trim().is_empty())
            .map(|s| reqwest::Url::parse(s.trim()))
            .transpose()?,
        apple: phone_use_gateway::apple::AppleConfig {
            account_dir: setting(phone_use_protocol::env::APPLE_ACCOUNT_DIR).map(PathBuf::from),
            anisette_url: setting(phone_use_protocol::env::ANISETTE_URL),
            wda_unsigned: setting(phone_use_protocol::env::WDA_UNSIGNED)
                .map_or_else(|| PathBuf::from(phone_use_gateway::apple::DEFAULT_WDA_UNSIGNED), PathBuf::from),
            fixture: setting(phone_use_protocol::env::FIXTURE_WDA_SIGN).as_deref() == Some("1"),
        },
    };
    let model = Model::new(&env)?;
    model.warm_ocr();
    let gateway = Gateway::new(config, model).await?;
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    println!("Gateway listening http://{}", listener.local_addr()?);
    // `serve` drains the gateway on SIGTERM before `main` finishes the log file.
    phone_use_gateway::server::serve(listener, gateway).await
}

fn cookie_secure(host: &str, public_url: Option<&reqwest::Url>, setting: Option<&str>) -> anyhow::Result<bool> {
    Ok(match setting {
        Some("true" | "1") => true,
        Some("false" | "0") => false,
        Some(_) => anyhow::bail!("GATEWAY_COOKIE_SECURE must be true or false"),
        None => {
            public_url.is_some_and(|u| u.scheme() == "https")
                || !(host.eq_ignore_ascii_case("localhost")
                    || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
        }
    })
}

#[derive(clap::Parser)]
#[command(name = "phone-use-gateway")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(clap::Subcommand)]
enum Command {
    /// Manage named gateway login tokens (GATEWAY_TOKENS_FILE).
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
}
#[derive(clap::Subcommand)]
enum TokenAction {
    /// Make a named token; defaults to owner.
    Add {
        name: String,
        #[arg(long, conflicts_with = "operate")]
        read_only: bool,
        #[arg(long)]
        operate: bool,
    },
    /// List names, roles and creation times without revealing tokens.
    List,
    /// Show a token; --new replaces it and ends its browser sessions.
    Show {
        name: String,
        #[arg(long)]
        new: bool,
    },
    /// Remove a token and end its browser sessions.
    Remove { name: String },
}
fn manage_token(action: TokenAction) -> anyhow::Result<()> {
    use phone_use_auth::{Role, TokenStore};
    let path = std::env::var_os("GATEWAY_TOKENS_FILE")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| anyhow::anyhow!("GATEWAY_TOKENS_FILE required for token commands"))?;
    let store = TokenStore::new(PathBuf::from(path));
    let entry = match action {
        TokenAction::Add { name, read_only, operate } => store.add(
            &name,
            if read_only {
                Role::View
            } else if operate {
                Role::Operate
            } else {
                Role::Owner
            },
        )?,
        TokenAction::List => {
            for e in store.load()? {
                println!("{} {} {}", e.name, e.role.name(), e.created);
            }
            println!("(kept in {})", store.path().display());
            return Ok(());
        }
        TokenAction::Show { name, new } => {
            if new {
                store.renew(&name)?
            } else {
                store.get(&name)?
            }
        }
        TokenAction::Remove { name } => {
            store.remove(&name)?;
            println!("Removed {name}: browsers and programs logged in with it are out now.");
            return Ok(());
        }
    };
    // Explicit token CLI output only; the gateway event-log tee has not been started.
    println!("Token   {} ({})\n        {}", entry.name, entry.role.name(), entry.token);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn tls_proxy_cookie_policy_defaults_secure_except_loopback_http() {
        for host in ["localhost", "LOCALHOST", "127.0.0.1", "127.0.0.2", "::1", "[::1]"] {
            assert!(!cookie_secure(host, None, None).unwrap());
            assert!(cookie_secure(host, Some(&reqwest::Url::parse("https://console.example").unwrap()), None).unwrap());
            assert!(cookie_secure(host, None, Some("true")).unwrap());
        }
        for host in ["0.0.0.0", "::", "192.168.1.2", "console.example"] {
            assert!(cookie_secure(host, None, None).unwrap());
            assert!(!cookie_secure(host, None, Some("false")).unwrap());
        }
        assert!(cookie_secure("localhost", None, Some("yes")).is_err());
    }

    #[test]
    fn token_cli_selects_roles_and_rotation_without_changing_server_invocation() {
        assert!(Cli::try_parse_from(["phone-use-gateway"]).unwrap().command.is_none());
        for flags in [vec![], vec!["--operate"], vec!["--read-only"]] {
            let args: Vec<_> = ["phone-use-gateway", "token", "add", "desk"].into_iter().chain(flags).collect();
            assert!(matches!(
                Cli::try_parse_from(args).unwrap().command,
                Some(Command::Token { action: TokenAction::Add { .. } })
            ));
        }
        assert!(
            Cli::try_parse_from(["phone-use-gateway", "token", "add", "desk", "--operate", "--read-only"]).is_err()
        );
        assert!(matches!(
            Cli::try_parse_from(["phone-use-gateway", "token", "show", "desk", "--new"]).unwrap().command,
            Some(Command::Token { action: TokenAction::Show { new: true, .. } })
        ));
    }
}
