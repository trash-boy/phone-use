//! `phone-use-node --gateway https://host --token …`: every Android phone the local adb server sees becomes a
//! session on the gateway, and comes back as a new one when its connection ends (unplugged and plugged in again,
//! the gateway restarted)

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use phone_use_android::server::AdbServer;
use phone_use_node::{AndroidDevice, Node};
use tokio::task::JoinHandle;

#[derive(Parser)]
#[command(version, about = "Connects the Android phones on this computer (adb) to a phone-use gateway")]
struct Args {
    /// The gateway's URL, such as https://phone.example.com
    #[arg(long, env = "PHONE_USE_GATEWAY")]
    gateway: String,
    /// The gateway's access token (its CONTROL_ACCESS_TOKEN)
    #[arg(long, env = "CONTROL_ACCESS_TOKEN", hide_env_values = true, default_value = "")]
    token: String,
    /// One of the gateway's ALLOWED_ORIGINS, when it isn't the gateway's own URL
    #[arg(long)]
    origin: Option<String>,
    /// Only these devices (adb serials); all of them when not given
    #[arg(long = "serial")]
    serials: Vec<String>,
    /// The adb server's port
    #[arg(long, default_value_t = phone_use_android::server::DEFAULT_PORT, env = "ANDROID_ADB_SERVER_PORT")]
    adb_port: u16,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    // The same local backend futures run here, in daemon actors, and on the browser thread.
    tokio::task::LocalSet::new().run_until(run()).await
}

struct DeviceTask {
    handle: JoinHandle<()>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}
impl DeviceTask {
    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn run() -> Result<()> {
    // Keep the original environment name as a compatibility fallback.
    let mut args = Args::parse();
    if args.token.is_empty() {
        args.token = std::env::var("PHONE_USE_TOKEN").unwrap_or_default();
    }
    anyhow::ensure!(!args.token.is_empty(), "Set CONTROL_ACCESS_TOKEN (or --token)");
    let node = Node::new(&args.gateway, &args.token, args.origin.as_deref())?;
    let adb = AdbServer::at("127.0.0.1", args.adb_port);
    let mut running: HashMap<String, DeviceTask> = HashMap::new();
    let mut said = String::new();
    eprintln!("phone-use-node: serving the adb devices on {}", args.gateway);
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        running.retain(|_, task| !task.handle.is_finished());
        let listed = tokio::time::timeout(Duration::from_secs(10), adb.devices())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the adb server doesn't answer")));
        match listed {
            Ok(devices) => {
                // an unplugged (or no longer authorized) phone's session ends with it
                // Keep each serial reserved until cancellation cleanup finishes.
                for (serial, task) in &mut running {
                    let here = devices.iter().any(|d| &d.serial == serial && d.ready());
                    if !here {
                        task.stop();
                    }
                }
                let mut note = String::new();
                for d in &devices {
                    if !args.serials.is_empty() && !args.serials.contains(&d.serial) {
                        continue;
                    }
                    if !d.ready() {
                        note += &format!("{} is {}{}\n", d.serial, d.state, hint(&d.state));
                        continue;
                    }
                    if running.contains_key(&d.serial) {
                        continue;
                    }
                    eprintln!("phone-use-node: bridging Android {}", d.transport().describe(None));
                    let (node, mut device, serial) = (node.clone(), AndroidDevice::adb(&adb, d), d.serial.clone());
                    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
                    running.insert(
                        d.serial.clone(),
                        DeviceTask {
                            stop: Some(stop_tx),
                            handle: tokio::task::spawn_local(async move {
                                let mut stop_rx = stop_rx;
                                loop {
                                    match node
                                        .serve(&mut device, async {
                                            let _ = (&mut stop_rx).await;
                                        })
                                        .await
                                    {
                                        Ok(()) => break,
                                        Err(e) => eprintln!("phone-use-node: {serial}: {e:#}"),
                                    }
                                    // Reconnect the relay with the same executor and its unresolved input state.
                                    tokio::select! {
                                        _= &mut stop_rx=>break,
                                        _=tokio::time::sleep(Duration::from_secs(5))=>{},
                                    }
                                }
                            }),
                        },
                    );
                }
                if devices.is_empty() {
                    note = "no Android device: authorize USB debugging or connect with Wireless debugging\n".into();
                }
                if note != said {
                    eprint!("{note}");
                    said = note;
                }
            }
            Err(e) => {
                let note = format!("{e:#}\n");
                if note != said {
                    eprint!("phone-use-node: {note}");
                    said = note;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = &mut stop => break,
        }
    }
    for task in running.values_mut() {
        task.stop();
    }
    for (_, task) in running {
        let _ = task.handle.await;
    }
    Ok(())
}

fn hint(state: &str) -> &'static str {
    match state {
        "unauthorized" => " (allow USB debugging for this computer on the phone)",
        "offline" => " (reconnect the cable or restart adb)",
        _ => "",
    }
}

#[cfg(test)]
mod gesture_tests {
    use super::*;
    #[tokio::test]
    async fn core_device_stop_retains_task_until_release_finishes() {
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let mut task = DeviceTask {
            stop: Some(stop_tx),
            handle: tokio::spawn(async {
                let _ = stop_rx.await;
                let _ = start_tx.send(());
                let _ = release_rx.await;
            }),
        };
        task.stop();
        let _ = start_rx.await;
        assert!(!task.handle.is_finished());
        release_tx.send(()).unwrap();
        task.handle.await.unwrap();
    }
}
