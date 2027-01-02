//! Exercise the daemon after the mux trust check, with in-memory lockdown and WDA peers.
use super::*;
use crate::machine::DeviceState;
use phone_use_execution::wda_supervisor::{MAX_RESTARTS, Phase};
use phone_use_ios_device::{Device, MuxTransport, UsbDevice};
use phone_use_protocol::TransportKind;
use tokio::time::Instant;

fn wireless() -> UsbDevice {
    UsbDevice {
        transport: MuxTransport::Network { addr: std::net::Ipv4Addr::LOCALHOST.into(), scope_id: None },
        ..UsbDevice::usb("M4", 2)
    }
}

#[derive(Debug)]
struct Metadata;

impl IdeviceProvider for Metadata {
    fn label(&self) -> &str {
        "metadata"
    }

    fn connect(&self, port: u16) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        assert_eq!(port, 62078);
        let (client, mut peer) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            for (key, value) in [("DeviceName", "Tablet"), ("ProductType", "iPad11,1"), ("ProductVersion", "27.1")] {
                let mut bytes = vec![0; peer.read_u32().await.unwrap() as usize];
                peer.read_exact(&mut bytes).await.unwrap();
                assert!(String::from_utf8(bytes).unwrap().contains(key));
                let reply = format!("<plist version=\"1.0\"><dict><key>Value</key><string>{value}</string></dict></plist>");
                peer.write_u32(reply.len() as u32).await.unwrap();
                peer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        Box::pin(async { Ok(Idevice::new(Box::new(client), "metadata")) })
    }

    fn get_pairing_file(&self) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn wifi_enable_releases_daemon_lock_while_waiting_for_pair_record() {
    let (d, dir) = test_daemon("wifi-enable-lock");
    d.inner.lock().await.ios.device = Some(Device::with_provider("M4", Arc::new(Metadata)));
    {
        let enable = d.wifi.manage(&d, Request::WifiEnable { port: 5555, platform: None });
        tokio::pin!(enable);
        tokio::select! {
            biased;
            result = &mut enable => panic!("pair record still pending: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        let mut g = d.inner.try_lock().expect("supervision must be able to run");
        g.ios.device = None;
    }
    assert!(d.inner.try_lock().unwrap().ios.device.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn wifi_paired_reads_version_before_native_routing_despite_pending_background_probe() {
    let (d, dir) = test_daemon("wifi-paired-info");
    let mut g = d.inner.lock().await;
    let seen = wireless();
    // Hold back the background read so it cannot use the system mux.
    let _permits = d.probes.acquire_many(crate::devices::PROBES_AT_ONCE as u32).await.unwrap();
    tokio::task::LocalSet::new().run_until(d.note_connected(&mut g, vec![seen.clone()])).await;
    assert!(g.infos["M4"].value.is_none());
    g.ios.device = Some(Device::with_provider("M4", Arc::new(Metadata)));
    g.ios.preparing = Some(tokio::spawn(std::future::pending()));
    d.online_paired(&mut g, &seen).await;
    let info = g.info.as_ref().unwrap();
    assert_eq!((&*info.name, &*info.product_type, &*info.product_version), ("Tablet", "iPad11,1", "27.1"));
    assert!(d.native(&g));
    assert!(g.ios.wda.is_none());
    assert_eq!(g.infos["M4"].value.as_ref().unwrap().major_version(), 27);
    g.ios.preparing.take().unwrap().abort();
    g.ios.device = Some(Device::from_usb(&seen));
    g.state = DeviceState::Preparing { last_error: None };
    let (_, status) = d.status(&mut g).await;
    assert!(status.native);
    assert_eq!(status.transport, Some(TransportKind::Wifi));
    // No real device access while reading the ready native status, even on service failure.
    g.ios.device = Some(Device::with_provider("M4", Arc::new(Provider(Phone::Scene(scripted(), false)))));
    g.state = DeviceState::Ready;
    let (_, status) = d.status(&mut g).await;
    assert!(status.native);
    assert_eq!(status.transport, Some(TransportKind::Usb));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn wifi_external_wda_recovers_exhausted_supervisor_even_when_metadata_fails() {
    let (d, dir) = test_daemon("wifi-wda-recovery");
    let mut g = d.inner.lock().await;
    let seen = wireless();
    let s = &mut g.ios.wda_supervisor;
    for _ in 0..=MAX_RESTARTS {
        let now = s.due().unwrap_or_else(Instant::now);
        assert!(s.begin_launch(now));
        s.lost(now, "fixture");
    }
    assert_eq!(s.phase(), Phase::Failed);
    let generation = s.generation();
    // The scripted HTTP provider rejects lockdown. A failed /status must not install a runner.
    g.ios.device = Some(Device::with_provider("M4", Arc::new(Provider(Phone::Scene(ScriptedWda::new(), false)))));
    d.online_paired(&mut g, &seen).await;
    assert!(g.ios.runner.is_none() && g.ios.wda.is_none());
    assert_eq!(g.ios.wda_supervisor.generation(), generation);
    let wda = scripted();
    g.ios.device = Some(Device::with_provider("M4", Arc::new(Provider(Phone::Scene(wda.clone(), false)))));
    for n in 1..=MAX_RESTARTS + 2 {
        d.online_paired(&mut g, &seen).await;
        assert!(g.info.is_none());
        assert_eq!(g.state, DeviceState::Ready);
        assert_eq!(g.ios.wda_supervisor.phase(), Phase::Ready);
        assert_eq!(g.ios.wda_supervisor.generation(), generation + u64::from(n));
        assert_eq!(g.ios.wda_supervisor.attempts(), 0);
        assert!(g.ios.starting.is_none());
        assert!(wda.count("GET", "/wda/activeAppInfo") >= n as usize);
        d.health_loss(&mut g, true);
        assert_eq!(g.ios.wda_supervisor.phase(), Phase::Recovering);
        d.drop_session(&mut g).await;
    }
    std::fs::remove_dir_all(dir).unwrap();
}
