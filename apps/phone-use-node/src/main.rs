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

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let node = Node::new(&args.gateway, &args.token, args.origin.as_deref())?;
    let adb = AdbServer::at("127.0.0.1", args.adb_port);
    let mut running: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut said = String::new();
    eprintln!("phone-use-node: serving the adb devices on {}", args.gateway);
    loop {
        running.retain(|_, task| !task.is_finished());
        match adb.devices().await {
            Ok(devices) => {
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
                    running.insert(
                        d.serial.clone(),
                        tokio::spawn(async move {
                            match node.serve(&mut device, std::future::pending()).await {
                                Ok(()) => {}
                                Err(e) => eprintln!("phone-use-node: {serial}: {e:#}"),
                            }
                            // before the next session: a gateway that refuses or restarts isn't hammered
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }),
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
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    for (_, task) in running {
        task.abort();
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
