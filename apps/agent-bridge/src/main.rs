//! Local, bounded HTTP-to-planner bridge over an explicit Unix socket.
mod bridge;
mod claude;
mod codex;
mod http;
mod plan;
mod work;

use anyhow::{Context, ensure};
use clap::{Parser, ValueEnum};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    task::{JoinSet, LocalSet},
    time::{interval, timeout},
};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Error(u16, &'static str);
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum CodexMode {
    AppServer,
    Exec,
}

fn seconds(s: &str) -> std::result::Result<Duration, &'static str> {
    s.parse::<f64>()
        .ok()
        .and_then(|v| Duration::try_from_secs_f64(v).ok())
        .filter(|d| !d.is_zero() && tokio::time::Instant::now().checked_add(*d).is_some())
        .ok_or("expected positive seconds")
}
fn count(s: &str) -> std::result::Result<usize, &'static str> {
    s.parse().ok().filter(|&n| n > 0 && n <= tokio::sync::Semaphore::MAX_PERMITS).ok_or("expected a positive integer")
}
fn model_option(s: &str) -> std::result::Result<String, &'static str> {
    if s.is_empty() || phone_use_protocol::planner::valid_bridge_model(s) {
        Ok(s.into())
    } else {
        Err("Invalid --codex-model")
    }
}
fn effort_option(s: &str) -> std::result::Result<String, &'static str> {
    if s.is_empty()
        || (s.len() <= 100
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b)))
    {
        Ok(s.into())
    } else {
        Err("Invalid --reasoning-effort")
    }
}

#[derive(Parser)]
#[command(about = "Local, bounded HTTP-to-planner bridge over an explicitly selected Unix socket")]
struct Args {
    /// Absolute Unix socket in an existing runtime directory.
    #[arg(long)]
    socket: PathBuf,
    /// Dedicated absolute working directory, initially empty, used exclusively by this bridge.
    #[arg(long, required_unless_present = "check")]
    work_dir: Option<PathBuf>,
    #[arg(skip)]
    work_lock: Option<Rc<fs::File>>,
    /// Check the running bridge and exit.
    #[arg(long)]
    check: bool,
    #[arg(long, default_value = "claude")]
    claude_bin: PathBuf,
    /// Use this Codex CLI instead of Claude Code.
    #[arg(long)]
    codex_bin: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "app-server")]
    codex_mode: CodexMode,
    /// Codex model used when the gateway requests `default`.
    #[arg(long,value_parser=model_option)]
    codex_model: Option<String>,
    /// Planning effort, or empty to keep the CLI's own.
    #[arg(long,default_value="low",value_parser=effort_option)]
    reasoning_effort: String,
    /// Per-attempt timeout in seconds.
    #[arg(long,default_value="90",value_parser=seconds)]
    timeout: Duration,
    /// Expire idle Claude sessions after this many seconds.
    #[arg(long,default_value="300",value_parser=seconds)]
    session_idle: Duration,
    #[arg(long,default_value="64",value_parser=count)]
    max_threads: usize,
    #[arg(long,default_value="40",value_parser=count)]
    max_session_steps: usize,
    #[arg(long,default_value="30",value_parser=count)]
    thread_max_turns: usize,
    #[arg(long,default_value="200",value_parser=count)]
    app_server_max_threads: usize,
    #[arg(long,default_value="1800",value_parser=seconds)]
    app_server_idle: Duration,
    #[arg(long,default_value="3",value_parser=seconds)]
    interrupt_grace: Duration,
}

impl Args {
    fn work(&self) -> &Path {
        self.work_dir.as_deref().expect("required in server mode")
    }
}

/// Never unlink a replacement socket or an unrelated file on shutdown.
struct SocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}
impl SocketPath {
    fn inspect(path: &Path) -> std::io::Result<Self> {
        let stat = path.symlink_metadata()?;
        if !stat.file_type().is_socket() {
            return Err(std::io::Error::other("not a socket"));
        }
        Ok(Self { path: path.into(), dev: stat.dev(), ino: stat.ino() })
    }
    fn remove(&self) -> anyhow::Result<()> {
        let stat = self.path.symlink_metadata()?;
        ensure!(
            stat.file_type().is_socket() && (self.dev, self.ino) == (stat.dev(), stat.ino()),
            "Socket path changed"
        );
        fs::remove_file(&self.path)?;
        Ok(())
    }
}
struct BoundSocket(SocketPath);
impl Drop for BoundSocket {
    fn drop(&mut self) {
        let _ = self.0.remove();
    }
}

async fn bind(path: &Path) -> anyhow::Result<(UnixListener, BoundSocket)> {
    ensure!(path.is_absolute() && path.parent().is_some_and(Path::is_dir), "Invalid socket path");
    match SocketPath::inspect(path) {
        Ok(original) => match timeout(Duration::from_secs(1), UnixStream::connect(path)).await {
            Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => original.remove()?,
            _ => anyhow::bail!("Socket may be in use"),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    // SAFETY: the current-thread runtime has no workers or other tasks here;
    // restore the process-wide mask synchronously before spawning any work.
    let result = unsafe {
        let old = libc::umask(0o177);
        let result = UnixListener::bind(path);
        libc::umask(old);
        result
    };
    let listener = result?;
    let guard = BoundSocket(SocketPath::inspect(path)?);
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, guard))
}

async fn run(mut args: Args) -> anyhow::Result<()> {
    if args.check {
        http::check(&args.socket).await?;
        println!("{{\"ok\":true}}");
        return Ok(());
    }
    args.work_lock = Some(Rc::new(work::prepare(args.work())?));
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (listener, _guard) = bind(&args.socket).await?;
    let bridge = Rc::new(bridge::Bridge::new(args));
    let mut handlers = JoinSet::new();
    let mut expiry = interval(bridge.expiry_interval());
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = interrupt.recv() => break,
            _ = expiry.tick() => bridge.expire(),
            _ = handlers.join_next(), if !handlers.is_empty() => (),
            accepted = listener.accept(), if handlers.len() < 64 => {
                let (socket,_) = accepted.context("accept")?;
                let bridge = bridge.clone();
                handlers.spawn_local(async move { http::handle(&bridge,socket).await });
            }
        }
    }
    drop(listener);
    handlers.shutdown().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if LocalSet::new().run_until(run(Args::parse())).await.is_err() {
        eprintln!("Bridge operation failed; check socket, executable and exclusive, dedicated work directory");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
