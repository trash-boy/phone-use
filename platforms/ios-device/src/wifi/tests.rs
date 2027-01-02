use super::*;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// Exercise the lockdown wire protocol on a local socket after the session boundary.
async fn exchange(stream: &mut TcpStream, key: &str, enabled: bool, error: Option<&str>) {
    let size = stream.read_u32().await.unwrap();
    let mut bytes = vec![0; size as usize];
    stream.read_exact(&mut bytes).await.unwrap();
    let request: plist::Dictionary = plist::from_bytes(&bytes).unwrap();
    assert_eq!(request["Request"].as_string(), Some("SetValue"));
    assert_eq!(request["Domain"].as_string(), Some("com.apple.mobile.wireless_lockdown"));
    assert_eq!(request["Key"].as_string(), Some(key));
    assert_eq!(request["Value"].as_boolean(), Some(enabled));
    let mut response = plist::Dictionary::new();
    response.insert("Request".into(), "SetValue".into());
    if let Some(e) = error {
        response.insert("Error".into(), e.into());
    }
    let mut xml = Vec::new();
    plist::to_writer_xml(&mut xml, &response).unwrap();
    stream.write_u32(xml.len() as u32).await.unwrap();
    stream.write_all(&xml).await.unwrap();
}

#[tokio::test]
async fn wifi_lockdown_sets_boolean_and_uses_legacy_key_only_for_unsupported_settings() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let mut lockdown = LockdownClient::new(Idevice::new(Box::new(stream), crate::LABEL));
    let (mut peer, _) = listener.accept().await.unwrap();
    let server = async {
        exchange(&mut peer, "EnableWifiConnections", true, None).await;
        exchange(&mut peer, "EnableWifiConnections", false, Some("InvalidKey")).await;
        exchange(&mut peer, "EnableWifiDebugging", false, None).await;
        exchange(&mut peer, "EnableWifiConnections", true, Some("UnknownKey")).await;
        exchange(&mut peer, "EnableWifiDebugging", true, Some("SetProhibited")).await;
        exchange(&mut peer, "EnableWifiConnections", true, Some("PasswordProtected")).await;
    };
    let client = async {
        set_wireless_value(&mut lockdown, true).await.unwrap();
        set_wireless_value(&mut lockdown, false).await.unwrap();
        assert!(set_wireless_value(&mut lockdown, true).await.is_err());
        assert!(matches!(set_wireless_value(&mut lockdown, true).await, Err(DeviceError::PasswordProtected)));
    };
    tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(client, server) }).await.unwrap();
}

#[test]
fn wifi_id_reuse_and_ipv6_interface_changes_invalidate_the_handle() {
    let addr = "fe80::1".parse().unwrap();
    let mut endpoint = UsbDevice { transport: MuxTransport::Network { addr, scope_id: Some(1) }, ..UsbDevice::usb("A", 1) };
    let device = Device::from_usb(&endpoint);
    assert!(device.is_connection(&endpoint));
    assert!(!device.is_connection(&UsbDevice::usb("A", 1)));
    endpoint.transport = MuxTransport::Network { addr, scope_id: Some(2) };
    assert!(!device.is_connection(&endpoint));
    endpoint.transport = MuxTransport::Network { addr: "fe80::2".parse().unwrap(), scope_id: Some(1) };
    assert!(!device.is_connection(&endpoint));
}
