//! `phone-use-node --gateway https://host --token …`: every Android phone the local adb server sees becomes a
//! session on the gateway, and comes back as a new one when its connection ends (unplugged and plugged in again,
//! the gateway restarted)

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use ictl_adb::server::AdbServer;
use phone_use_node::{AndroidDevice, Node};
use tokio::task::JoinHandle;

#[derive(Parser)]
#[command(version, about = "Connects the Android phones on this computer (adb) to a phone-use gateway")]
struct Args {
    /// The gateway's URL, such as https://phone.example.com
    #[arg(long, env = "PHONE_USE_GATEWAY")]
    gateway: String,
    /// The gateway's access token (its CONTROL_ACCESS_TOKEN)
    #[arg(long, env = "PHONE_USE_TOKEN", hide_env_values = true)]
    token: String,
    /// One of the gateway's ALLOWED_ORIGINS, when it isn't the gateway's own URL
    #[arg(long)]
    origin: Option<String>,
    /// Only these devices (adb serials); all of them when not given
    #[arg(long = "serial")]
    serials: Vec<String>,
    /// The adb server's port
    #[arg(long, default_value_t = ictl_adb::server::DEFAULT_PORT, env = "ANDROID_ADB_SERVER_PORT")]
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
    core: bool,
}
impl DeviceTask {
    fn stop(&mut self) {
        if self.core {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
        } else {
            self.handle.abort();
        }
    }
}

async fn run() -> Result<()> {
    let args = Args::parse();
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
                running.retain(|serial, task| {
                    let here = devices.iter().any(|d| &d.serial == serial && d.ready());
                    if !here {
                        task.stop();
                    }
                    // Keep the serial reserved until core cleanup (including unknown release) finishes.
                    here || task.core
                });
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
                    let (node, mut device, serial) = (node.clone(), AndroidDevice::adb(&adb, d), d.serial.clone());
                    let core = device.execution_core_enabled();
                    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
                    running.insert(
                        d.serial.clone(),
                        DeviceTask {
                            core,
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
                    note = "no Android device: connect one with USB debugging on\n".into();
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
        if task.core {
            let _ = task.handle.await;
        }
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
            core: true,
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
    #[tokio::test]
    async fn legacy_device_stop_keeps_abort_behavior() {
        let (stop_tx, _) = tokio::sync::oneshot::channel();
        let mut task = DeviceTask { core: false, stop: Some(stop_tx), handle: tokio::spawn(std::future::pending()) };
        task.stop();
        assert!(task.handle.await.unwrap_err().is_cancelled());
    }
}
