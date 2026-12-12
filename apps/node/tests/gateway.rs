//! The real gateway, in process, and a node serving a simulated Android phone: the gateway's command API reaches
//! the phone's shell through the relay, as it does for the browser's sessions

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use phone_use_gateway::gateway::{Config, Gateway};
use phone_use_gateway::model::Model;
use phone_use_node::{AndroidDevice, Node};
use serde_json::{Value, json};

const XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.android.settings" content-desc="" clickable="false" enabled="true" bounds="[0,0][1080,2400]"><node index="0" text="Network &amp; internet" resource-id="android:id/title" class="android.widget.TextView" content-desc="" clickable="true" enabled="true" bounds="[100,400][980,520]" /></node></hierarchy>"#;

/// The phone: a screen, a hierarchy, and every command it ran
#[derive(Clone, Default)]
struct Phone(Arc<Mutex<Vec<String>>>);

impl phone_use_android::Shell for Phone {
    async fn exec(&self, command: &str, _timeout: Duration) -> Result<Vec<u8>> {
        self.0.lock().unwrap().push(command.to_owned());
        Ok(if command.starts_with("screencap") {
            let img = image::RgbImage::from_pixel(1080, 2400, image::Rgb([20, 40, 60]));
            let mut png = Vec::new();
            image::DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;
            png
        } else if command.starts_with("uiautomator") {
            XML.as_bytes().to_vec()
        } else {
            Vec::new()
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_gateway_drives_an_android_phone_through_the_node() {
    tokio::task::LocalSet::new().run_until(gateway_drives_android()).await;
}

async fn gateway_drives_android() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let gateway = Gateway::new(
        Config {
            tokens_file: None,
            cookie_secure: false,
            port: listener.local_addr().unwrap().port(),
            token: "secret".into(),
            origins: HashSet::from([base.clone()]),
            public_url: None,
            runtime: dir.path().join("runtime"),
            web_dist: dir.path().into(),
            ddi_url: None,
            apple: Default::default(),
        },
        Model::new(&HashMap::new()).unwrap(),
    )
    .await
    .unwrap();
    tokio::spawn(phone_use_gateway::server::serve(listener, gateway.clone()));

    let phone = Phone::default();
    let mut device = AndroidDevice::new("emulator-5554", "Pixel 9", phone.clone(), phone_use_android::NativeImages);
    let node = Node::new(&base, "secret", None).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::task::spawn_local(async move {
        node.serve(&mut device, async {
            let _ = stopped.await;
        })
        .await
    });

    let http = reqwest::Client::new();
    let get = |path: &str| http.get(format!("{base}{path}")).bearer_auth("secret").header("origin", &base).send();
    let mut session = Value::Null;
    for _ in 0..100 {
        let list: Value = get("/api/sessions").await.unwrap().json().await.unwrap();
        if let Some(s) = list["sessions"].as_array().and_then(|s| s.first()).filter(|s| s["ready"] == true) {
            session = s.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(session["deviceId"], "android:emulator-5554", "{session}");
    assert_eq!(session["platform"], "android");
    // an MCP client of the gateway (as Claude is): initialize, then tool calls
    let post = |body: Value, sid: Option<&str>| {
        let mut r = http
            .post(format!("{base}/mcp"))
            .bearer_auth("secret")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .json(&body);
        if let Some(sid) = sid {
            r = r.header("mcp-session-id", sid);
        }
        r.send()
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}});
    let reply = post(init, None).await.unwrap();
    assert_eq!(reply.status(), 200);
    let sid = reply.headers()["mcp-session-id"].to_str().unwrap().to_owned();
    post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), Some(&sid)).await.unwrap();
    let mut n = 1;
    let mut call = async |tool: &str, args: Value| -> Value {
        n += 1;
        let body =
            json!({"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": tool, "arguments": args}});
        let text = post(body, Some(&sid)).await.unwrap().text().await.unwrap();
        let json = text
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(str::trim))
            .find(|d| !d.is_empty())
            .unwrap_or(&text)
            .to_owned();
        let short: String = text.chars().take(600).collect();
        let reply: Value = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {short}"));
        assert!(reply["result"]["isError"] != true, "{tool}: {short}");
        reply["result"].clone()
    };
    let texts = |result: &Value| -> String {
        result["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n")
    };

    let shot = call("phone_screenshot", json!({})).await;
    assert!(shot["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));
    assert!(texts(&shot).contains("576x1280"), "{}", texts(&shot));

    call("phone_tap", json!({"x": 288, "y": 640})).await;
    assert!(phone.0.lock().unwrap().iter().any(|c| c.starts_with("input tap 540 1200")));

    let elements = call("phone_list_elements", json!({})).await;
    assert!(texts(&elements).contains("Network & internet"), "{elements}");

    let by_name = call("phone_tap_element", json!({"text": "network"})).await;
    assert!(texts(&by_name).contains("Network"), "{by_name}");
    assert!(phone.0.lock().unwrap().iter().any(|c| c.starts_with("input tap 540 460")));

    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
}
