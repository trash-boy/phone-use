use super::*;

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap()
}

#[tokio::test]
async fn pixel_settle_status_survives_mcp_and_unverified_does_not_block_then_screenshot() {
    let proof = protocol::SettleOutcome {
        status: protocol::SettleStatus::Unverified,
        scope: None,
        reason: Some(protocol::SettleReason::BudgetExceeded),
        samples: 0,
    };
    for then in [false, true] {
        let req = Request::Swipe { from: (1., 2.), to: (1., 100.), seconds: 1., hold: 0. };
        let response = Response::text_with("Swiped", protocol::Outcome { settle: Some(proof), ..Default::default() });
        let opts = if then {
            parse_then(&args(json!({"then":"screenshot","then_settle":0.4}))).unwrap()
        } else {
            parse_then(&Map::new()).unwrap()
        };
        let result = finish_response(&req, response, opts, false, None, |request| async move {
            match request {
                Request::Settle { .. } => Response::text_with(
                    "Could not confirm a stable picture",
                    protocol::Outcome { settle: Some(proof), ..Default::default() },
                ),
                Request::Screenshot { .. } => {
                    Response::Image { jpeg_base64: String::new(), caption: "screen".into(), geometry: None }
                }
                _ => panic!("unexpected followup"),
            }
        })
        .await;
        let data = result.structured_content.unwrap();
        assert_eq!(data["settle"]["status"], "unverified");
        if then {
            assert_eq!(data["readback"]["settle_evidence"]["reason"], "budget_exceeded");
            assert_eq!(data["readback"]["screen"], "ok");
        }
    }
}

#[tokio::test]
async fn default_and_explicit_then_settle_intent_reaches_the_device_request() {
    for automatic in [false, true] {
        let opts = parse_then(&args(if automatic {
            json!({"then":"screenshot"})
        } else {
            json!({"then":"screenshot","then_settle":10})
        }))
        .unwrap();
        let req = Request::Tap { x: 1., y: 2., count: 1 };
        let result = finish_response(&req, Response::text("Tapped"), opts, false, None, |request| async move {
            match request {
                Request::Settle { max_ms, automatic: sent, .. } => {
                    assert_eq!(max_ms, if automatic { 1500 } else { 10000 });
                    assert_eq!(sent, automatic);
                    Response::text("picture checked")
                }
                Request::Screenshot { .. } => {
                    Response::Image { jpeg_base64: String::new(), caption: "screen".into(), geometry: None }
                }
                _ => panic!("unexpected followup"),
            }
        })
        .await;
        assert_eq!(result.structured_content.unwrap()["readback"]["screen"], "ok");
    }
}

#[tokio::test]
async fn input_delivery_is_independent_of_field_and_screen_readback() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let socket = PathBuf::from(format!("/tmp/ictl-single-input-{}.sock", std::process::id()));
    let server = McpServer { socket: socket.clone(), task: false, lease: None };
    let call = |name, args: Value| {
        let req = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        let server = &server;
        async move {
            let CallToolResponse::Complete(result) = server.call_tool_inner(req).await.unwrap() else { panic!() };
            result
        }
    };
    let tap = json!({"x": 1, "y": 2});
    let unavailable = call("phone_tap", tap.clone()).await;
    let data = unavailable.structured_content.unwrap();
    assert_eq!(data["delivery"], "not_sent");
    assert_eq!(data["stage"], "connect");

    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let exchanges = [
        ("tap", None), // request reached daemon, reply lost
        ("tap", Some(Response::text("Tapped"))),
        ("settle", Some(Response::text("Settled"))),
        ("screenshot", Some(Response::error("controlled device changed to phone-B"))),
        ("tap", Some(Response::text("Tapped"))),
        ("settle", Some(Response::error("lost settle"))),
        (
            "list_elements",
            Some(Response::text_data(
                "items",
                Default::default(),
                Some(protocol::Data::Elements {
                    elements: vec![],
                    matched_count: Some(3),
                    truncated: Some(true),
                    incomplete: None,
                    incomplete_reason: None,
                }),
            )),
        ),
        (
            "type_text",
            Some(Response::text_with("Typed", protocol::Outcome { field_verified: Some(false), ..Default::default() })),
        ),
        ("alert_check", Some(Response::text(""))),
        ("type_text", Some(Response::error("field mismatch").with_failure(Delivery::Sent, FailureStage::Readback))),
        (
            "tap_element",
            Some(Response::text_with("No match", protocol::Outcome { tapped_nothing: true, ..Default::default() })),
        ),
        ("alert_check", Some(Response::text(""))),
    ];
    let daemon = async {
        let mut first_snapshot = true;
        for (op, reply) in exchanges {
            let mut peer = loop {
                let (mut peer, _) = listener.accept().await.unwrap();
                let mut line = String::new();
                BufReader::new(&mut peer).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                if request["op"] == "daemon" {
                    // Old daemon snapshot: only the controlled device's UDID is needed.
                    let snapshot = if std::mem::take(&mut first_snapshot) {
                        Response::text(r#"{"device":null}"#)
                    } else {
                        Response::text(r#"{"device":{"udid":"phone-A"}}"#)
                    };
                    peer.write_all(format!("{}\n", json!(snapshot)).as_bytes()).await.unwrap();
                    continue;
                }
                assert_eq!(request["op"], op);
                assert_eq!(request[protocol::EXPECT_UDID], "phone-A", "{request}");
                break peer;
            };
            if let Some(reply) = reply {
                peer.write_all(format!("{}\n", json!(reply)).as_bytes()).await.unwrap();
            }
        }
    };
    let actions = async {
        let missing = call("phone_tap", tap.clone()).await;
        let data = missing.structured_content.unwrap();
        assert_eq!(data["delivery"], "not_sent");
        assert_eq!(data["stage"], "preflight");

        let lost = call("phone_tap", tap).await;
        assert_eq!(lost.is_error, Some(true));
        let data = lost.structured_content.unwrap();
        assert_eq!(data["delivery"], "unknown");
        assert_eq!(data["stage"], "reply");

        let tapped = call("phone_tap", json!({"x":1,"y":2,"then":"screenshot"})).await;
        assert_ne!(tapped.is_error, Some(true));
        let data = tapped.structured_content.unwrap();
        assert_eq!(data["delivery"], "sent");
        assert_eq!(data["stage"], "readback");
        assert_eq!(data["readback"], json!({"settle":"ok", "screen":"failed"}));

        let listed = call("phone_tap", json!({"x":1,"y":2,"then":"elements"})).await;
        assert_ne!(listed.is_error, Some(true));
        let data = listed.structured_content.unwrap();
        assert_eq!(data["delivery"], "sent");
        assert_eq!(data["readback"], json!({"settle":"failed", "screen":"ok"}));
        assert_eq!(data["matched_count"], 3);
        assert_eq!(data["truncated"], true);

        let text = json!({"text":"x"});
        let typed = call("phone_type_text", text.clone()).await.structured_content.unwrap();
        assert_eq!(typed["delivery"], "sent");
        assert_eq!(typed["readback"]["field"], "unverified");
        let mismatch = call("phone_type_text", text.clone()).await;
        assert_eq!(mismatch.is_error, Some(true));
        let data = mismatch.structured_content.unwrap();
        assert_eq!(data["delivery"], "sent");
        assert_eq!(data["readback"]["field"], "failed");

        let missed = call("phone_tap_element", text).await;
        assert_ne!(missed.is_error, Some(true));
        assert_eq!(missed.structured_content.unwrap()["delivery"], "not_sent");
    };
    tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(daemon, actions) }).await.unwrap();
    std::fs::remove_file(socket).unwrap();
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{3000}'..='\u{303f}' | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}'))
}

/// With PHONE_USE_LANG=en nothing the agent reads up front is Chinese: instructions, tool
/// descriptions, titles and parameter docs (only examples of Chinese input may stay)
#[test]
fn delivery_hints_do_not_repeat_punctuation_or_existing_screen_guidance() {
    phone_use_l10n::with_lang(phone_use_l10n::Lang::En, || {
        let mut message = "Focus changed. Inspect the screen.".to_owned();
        add_delivery_hint(&mut message, Delivery::Sent);
        assert_eq!(message, "Focus changed. Inspect the screen. Input was sent.");
    });
    phone_use_l10n::with_lang(phone_use_l10n::Lang::Zh, || {
        let mut message = "请求超时，请先截图确认。".to_owned();
        add_delivery_hint(&mut message, Delivery::Unknown);
        assert_eq!(message, "请求超时，请先截图确认。输入可能已送达。");
    });
}

#[test]
fn english_tool_definitions_have_no_chinese() {
    use phone_use_l10n::{Lang, with_lang};
    with_lang(Lang::En, || {
        assert!(!has_cjk(instructions()), "{}", instructions());
        for t in tools_with(true) {
            let json = serde_json::to_string(&t).unwrap();
            assert!(!has_cjk(&json), "{}: {json}", t.name);
        }
    });
    with_lang(Lang::Zh, || assert!(has_cjk(instructions())));
}

/// scroll 是可选的：不给就和以前一样只看当前屏幕；方向只认 down / up，次数 1 到上限
#[test]
fn tap_element_scroll_search_is_optional_and_checked() {
    let req = |v: Value| to_request("phone_tap_element", &args(v));
    let plain = req(json!({"text": "隐私"})).unwrap();
    assert_eq!(
        plain,
        Request::TapElement {
            text: "隐私".into(),
            index: 0,
            max_age_ms: 0,
            scroll: None,
            selector: protocol::ElementSelector::default(),
        }
    );
    let down = req(json!({"text": "隐私", "scroll": "down"})).unwrap();
    let s = |down, max| Some(protocol::ScrollSearch { down, max });
    assert_eq!(
        down,
        Request::TapElement {
            text: "隐私".into(),
            index: 0,
            max_age_ms: 0,
            scroll: s(true, 8),
            selector: protocol::ElementSelector::default(),
        }
    );
    let up = req(json!({"text": "隐私", "scroll": "up", "max_scrolls": 3})).unwrap();
    assert_eq!(
        up,
        Request::TapElement {
            text: "隐私".into(),
            index: 0,
            max_age_ms: 0,
            scroll: s(false, 3),
            selector: protocol::ElementSelector::default(),
        }
    );
    let filtered = req(json!({"text": "搜索", "kind": "Button", "id": "search.go", "match": "exact"})).unwrap();
    assert_eq!(
        filtered,
        Request::TapElement {
            text: "搜索".into(),
            index: 0,
            max_age_ms: 0,
            scroll: None,
            selector: protocol::ElementSelector {
                kind: Some("Button".into()),
                id: Some("search.go".into()),
                mode: protocol::MatchMode::Exact,
            },
        }
    );
    assert!(req(json!({"text": "x", "match": "regex"})).is_err());
    for bad in [
        json!({"text": "x", "scroll": "left"}),
        json!({"text": "x", "scroll": "down", "max_scrolls": 0}),
        json!({"text": "x", "scroll": "down", "max_scrolls": 16}),
        json!({"text": "x", "scroll": true}),
    ] {
        assert!(req(bad).is_err());
    }
    // reused in a batch, the scroll search stays
    let steps = batch_steps(&args(
        json!({"reuse_elements": true, "steps": [{"tool": "phone_tap_element", "text": "x", "scroll": "down"}]}),
    ));
    assert!(matches!(&steps.unwrap()[0], Step::Request { req: Request::TapElement { scroll: Some(_), .. }, .. }));
}

/// hold defaults to 0 (a plain swipe, same request as before) and is passed through when given
#[test]
fn swipe_hold_defaults_to_zero() {
    let plain = to_request("phone_swipe", &args(json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4}))).unwrap();
    assert_eq!(plain, Request::Swipe { from: (1.0, 2.0), to: (3.0, 4.0), seconds: 0.3, hold: 0.0 });
    let held = json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4, "seconds": 0.7, "hold": 0.6});
    let held = to_request("phone_swipe", &args(held)).unwrap();
    assert_eq!(held, Request::Swipe { from: (1.0, 2.0), to: (3.0, 4.0), seconds: 0.7, hold: 0.6 });
    assert!(
        to_request("phone_swipe", &args(json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4, "hold": "x"}))).is_err()
    );
}

/// one_gesture 把全是坐标点击的批量并成一个 TapSequence；混了别的步骤就报错，一步都不执行
#[test]
fn one_gesture_turns_taps_into_one_sequence() {
    let steps = batch_steps(&args(json!({"one_gesture": true, "steps": [
        {"tool": "phone_tap", "x": 60, "y": 548},
        {"tool": "phone_tap", "x": 23, "y": 548.5}
    ]})));
    let req = Request::TapSequence { points: vec![(60.0, 548.0), (23.0, 548.5)] };
    assert_eq!(steps, Ok(vec![Step::Request { tool: "phone_tap".into(), req }]));
    for other in [
        json!({"tool": "phone_tap_element", "text": "1"}),
        json!({"tool": "wait", "seconds": 0.1}),
        json!({"tool": "phone_type_text", "text": "1"}),
    ] {
        let steps = json!({"one_gesture": true, "steps": [{"tool": "phone_tap", "x": 1, "y": 2}, other]});
        assert!(batch_steps(&args(steps)).is_err());
    }
    // without it a batch of taps stays step by step
    let steps = batch_steps(&args(json!({"steps": [{"tool": "phone_tap", "x": 1, "y": 2}]}))).unwrap();
    assert_eq!(steps, vec![Step::Request { tool: "phone_tap".into(), req: Request::Tap { x: 1.0, y: 2.0, count: 1 } }]);
    // a step's count can't go into one gesture: an error, not one tap
    let steps = json!({"one_gesture": true, "steps": [{"tool": "phone_tap", "x": 1, "y": 2, "count": 2}]});
    assert!(batch_steps(&args(steps)).is_err());
}

/// phone_tap 不带 count 是点一下；count 要是 1 到 MAX_TAP_COUNT 的整数，给错了报错、不点，不悄悄改成 1
#[test]
fn tap_count_defaults_to_one_and_rejects_out_of_range() {
    let tap = |v: Value| to_request("phone_tap", &args(v));
    assert_eq!(tap(json!({"x": 1, "y": 2})), Ok(Request::Tap { x: 1.0, y: 2.0, count: 1 }));
    assert_eq!(tap(json!({"x": 1, "y": 2, "count": 5})), Ok(Request::Tap { x: 1.0, y: 2.0, count: 5 }));
    for bad in [json!(0), json!(11), json!(2.5), json!(-1), json!("two")] {
        assert!(tap(json!({"x": 1, "y": 2, "count": bad})).is_err(), "{bad}");
    }
    // a batch step takes it too
    let steps = batch_steps(&args(json!({"steps": [{"tool": "phone_tap", "x": 1, "y": 2, "count": 2}]})));
    let req = Request::Tap { x: 1.0, y: 2.0, count: 2 };
    assert_eq!(steps, Ok(vec![Step::Request { tool: "phone_tap".into(), req }]));
}

#[test]
fn scroll_collection_is_bounded_and_changes_the_viewport() {
    let req = |v| {
        let args = args(v);
        check_args("phone_scroll_collect", &args, &[], true)?;
        to_request("phone_scroll_collect", &args)
    };
    let r = req(json!({"scroll": "up", "max_scrolls": 1, "filter": "Cell", "until": "General", "limit": 3})).unwrap();
    assert_eq!(
        r,
        Request::ScrollCollect(protocol::ScrollCollect {
            down: false,
            max_scrolls: 1,
            filter: "Cell".into(),
            until: "General".into(),
            limit: 3,
            x: None,
        })
    );
    // an iPad split view's sidebar
    let Request::ScrollCollect(scan) = req(json!({"x": 160})).unwrap() else { panic!() };
    assert_eq!(scan.x, Some(160.0));
    assert!(r.is_device_action());
    assert!(req(json!({})).is_ok());
    for bad in [
        json!({"scroll":"left"}),
        json!({"max_scrolls":0}),
        json!({"max_scrolls":16}),
        json!({"limit":0}),
        json!({"limit":151}),
        json!({"limit":2.5}),
        json!({"x":-1}),
        json!({"x":"sidebar"}),
        json!({"max_scroll":2}),
    ] {
        assert!(req(bad.clone()).is_err(), "{bad}");
    }
    let result = to_result(Response::text_data(
        "row limit reached",
        Default::default(),
        Some(protocol::Data::ScrollCollection {
            stop_reason: protocol::ScrollStop::Limit,
            scrolls: 2,
            rows: vec![protocol::ScrollRow {
                kind: "Cell".into(),
                label: "One".into(),
                name: "".into(),
                value: "".into(),
            }],
            matched: None,
        }),
    ));
    let data = result.structured_content.unwrap();
    assert_eq!(data["stop_reason"], "limit");
    assert_eq!(data["rows"][0]["label"], "One");
    assert!(data["matched"].is_null());
}

#[test]
fn wifi_discovery_tools_keep_empty_inputs_and_describe_transport_in_both_languages() {
    use phone_use_l10n::{Lang, with_lang};
    for lang in [Lang::Zh, Lang::En] {
        with_lang(lang, || {
            let tools = tools_with(false);
            for name in ["phone_list_devices", "phone_status"] {
                let tool = tools.iter().find(|t| t.name == name).unwrap();
                let description = tool.description.as_deref().unwrap();
                assert!(description.contains("transport") && description.contains("usb/wifi"));
                assert!(description.contains("via=RemotePairing/usbmuxd/ADB/HDC"));
                assert!(to_request(name, &Map::new()).is_ok());
                assert!(to_request(name, &args(json!({"transport":"wifi"}))).is_err());
            }
        });
    }
}

#[test]
fn wifi_status_text_and_structured_content_preserve_legacy_fields() {
    use protocol::TransportKind::{Usb, Wifi};
    for (transport, endpoint, expected) in [
        (None, None, "ready"),
        (Some(Usb), None, "ready\ntransport=usb"),
        (Some(Wifi), None, "ready\ntransport=wifi"),
        (Some(Wifi), Some("host:5555"), "ready\ntransport=wifi endpoint=host:5555"),
    ] {
        let status = protocol::StatusData {
            wda_ready: true, transport, endpoint: endpoint.map(str::to_owned), ..Default::default()
        };
        let result = to_result(Response::text_data("ready", Default::default(), Some(protocol::Data::Status(status))));
        assert_eq!(serde_json::to_value(&result.content).unwrap()[0]["text"], expected);
        let data = result.structured_content.unwrap();
        assert_eq!(data["type"], "status");
        assert_eq!(data["wda_ready"], true);
        assert_eq!(data.get("transport"), transport.map(|t| json!(t)).as_ref());
        assert_eq!(data.get("endpoint"), endpoint.map(|e| json!(e)).as_ref());
        assert!(data.get("via").is_none());
        let _: protocol::Data = serde_json::from_value(data).unwrap();
    }
}

#[test]
fn wifi_mcp_preserves_wireless_service_and_endpoint_in_both_tools() {
    for (via, endpoint) in [
        ("RemotePairing", "[fd00::2]:52103"),
        ("usbmuxd", "fe80::1%3"),
        ("ADB", "10.0.0.9:41234"),
        ("HDC", "10.0.0.10:8710"),
    ] {
        let transport = protocol::TransportKind::Wifi;
        let status = protocol::StatusData {
            transport: Some(transport), endpoint: Some(endpoint.into()), via: Some(via.into()), ..Default::default()
        };
        let result = to_result(Response::text_data("ready", Default::default(), Some(protocol::Data::Status(status))));
        let link = format!("transport=wifi endpoint={endpoint} via={via}");
        assert_eq!(serde_json::to_value(&result.content).unwrap()[0]["text"], format!("ready\n{link}"));
        let data = result.structured_content.unwrap();
        assert_eq!(data["transport"], "wifi");
        assert_eq!(data["endpoint"], endpoint);
        assert_eq!(data["via"], via);
        let list = to_result(Response::text(transport.describe_via(Some(endpoint), Some(via))));
        assert_eq!(serde_json::to_value(&list.content).unwrap()[0]["text"], link);
    }
}

#[test]
fn alert_check_after_actions_but_not_buttons_or_reads() {
    assert!(wants_alert_check(&Request::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), seconds: 0.3, hold: 0.0 }));
    assert!(wants_alert_check(&Request::LaunchApp { app: "微信".into() }));
    assert!(!wants_alert_check(&Request::PressButton { button: "home".into() }));
    assert!(!wants_alert_check(&Request::TerminateApp { app: "微信".into() }));
    assert!(!wants_alert_check(&Request::Status));
}

#[test]
fn toolkit_tools_plus_wait_for_batch_and_devices() {
    let names: Vec<_> = tools().iter().map(|t| t.name.to_string()).collect();
    assert_eq!(names.len(), 18);
    // the developer tools only with PHONE_USE_DEV_TOOLS
    let dev: Vec<_> = tools_with(true).iter().skip(18).map(|t| t.name.to_string()).collect();
    assert_eq!(dev, DEV_TOOLS);
    assert_eq!(tools_with(false).len(), 18);
    for n in [
        "phone_status",
        "phone_screenshot",
        "phone_scroll_collect",
        "phone_tap_element",
        "phone_open_url",
        "phone_list_devices",
        "phone_select_device",
    ] {
        assert!(names.contains(&n.to_owned()), "{n}");
    }
    for t in tools_with(true).into_iter().filter(|t| t.name != "phone_batch") {
        let no_required = t.input_schema.get("required").unwrap().as_array().unwrap().is_empty();
        assert_eq!(to_request(&t.name, &Map::new()).is_ok(), no_required, "{}", t.name);
    }
}

/// 注解与工具实际行为一致：看界面的只读，改界面的不是；每个参数都有说明
#[test]
fn annotations_and_param_docs() {
    for t in tools_with(true) {
        let a = t.annotations.as_ref().unwrap_or_else(|| panic!("{} 没有注解", t.name));
        assert!(a.title.is_some(), "{}", t.name);
        let probe = || {
            let props = t.input_schema["properties"].as_object().unwrap();
            let mut m = Map::new();
            for k in t.input_schema["required"].as_array().unwrap() {
                let k = k.as_str().unwrap();
                let v = match props[k]["type"].as_str() {
                    Some("number") => json!(1),
                    Some("array") => json!([{"tool": "wait", "seconds": 0}]),
                    _ if k == "button" => json!("home"),
                    _ => json!("x"),
                };
                m.insert(k.to_owned(), v);
            }
            m
        };
        let read_only = match to_request(&t.name, &probe()) {
            Ok(r) => !r.is_device_action(),
            Err(_) => false, // phone_batch
        };
        assert_eq!(a.read_only_hint, Some(read_only), "{}", t.name);
        for (k, v) in t.input_schema["properties"].as_object().unwrap() {
            let d = v["description"].as_str().unwrap_or_default();
            assert!(!d.is_empty(), "{}.{k} 缺少说明", t.name);
        }
    }
}

#[test]
fn defaults_match_toolkit() {
    assert_eq!(
        to_request("phone_long_press", &args(json!({"x": 1, "y": 2}))).unwrap(),
        to_request("phone_long_press", &args(json!({"x": 1, "y": 2, "seconds": 1.0}))).unwrap(),
        "the device Request has no omitted/default seconds provenance"
    );
    assert_eq!(
        to_request("phone_list_elements", &Map::new()).unwrap(),
        Request::ListElements { filter: String::new(), limit: 150, max_age_ms: 0, keep_locked: false }
    );
    assert_eq!(
        to_request("phone_swipe", &args(json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4}))).unwrap(),
        Request::Swipe { from: (1.0, 2.0), to: (3.0, 4.0), seconds: 0.3, hold: 0.0 }
    );
    assert_eq!(
        to_request("phone_long_press", &args(json!({"x": 1, "y": 2}))).unwrap(),
        Request::LongPress { x: 1.0, y: 2.0, seconds: 1.0 }
    );
    assert_eq!(
        to_request("phone_type_text", &args(json!({"text": "设置"}))).unwrap(),
        Request::TypeText { text: "设置".into(), submit: false }
    );
}

#[test]
fn then_is_offered_on_actions_only() {
    let has_then = |name: &str| {
        let t = tools().into_iter().find(|t| t.name == name).unwrap();
        t.input_schema["properties"].get("then").is_some()
    };
    for n in ["phone_tap", "phone_tap_element", "phone_swipe", "phone_type_text", "phone_launch_app", "phone_batch"] {
        assert!(has_then(n), "{n}");
    }
    for n in ["phone_status", "phone_screenshot", "phone_list_elements", "phone_wait_for"] {
        assert!(!has_then(n), "{n}");
    }
    let then = |v: Value| parse_then(&args(v)).map(|o| o.then);
    assert_eq!(
        parse_then(&Map::new()).unwrap(),
        ThenOpts { then: Then::None, settle_ms: THEN_SETTLE_MS, settle_auto: true }
    );
    assert_eq!(then(json!({"then": "elements", "then_filter": "设置"})).unwrap(), Then::Elements("设置".into()));
    assert_eq!(then(json!({"then": "screenshot"})).unwrap(), Then::Screenshot(None));
    assert_eq!(
        then(json!({"then": "screenshot", "then_region": [0, 295, 430, 460]})).unwrap(),
        Then::Screenshot(Some((0.0, 295.0, 430.0, 460.0)))
    );
    assert!(then(json!({"then": "screenshot", "then_region": [0, 1, 2]})).is_err());
    assert!(then(json!({"then": "screenshot", "then_region": [0, 1, 0, 5]})).is_err());
    assert!(then(json!({"then": "video"})).is_err());
    assert_eq!(parse_then(&args(json!({"then": "screenshot", "then_settle": 5}))).unwrap().settle_ms, 5000);
    assert!(parse_then(&args(json!({"then_settle": 30}))).is_err());
}

/// #158: an argument the tool doesn't take is refused, not dropped (a wait for disappearance ran as a wait for
/// appearance and answered at once)
#[test]
fn unknown_arguments_are_refused() {
    // Unknown names may carry caller secrets; only the tool's known arguments are listed.
    let e = check_args("phone_wait_for", &args(json!({"text": "飞行模式", "until": "disappeared"})), &[], true)
        .unwrap_err();
    assert!(!e.contains("until") && e.contains("state") && e.contains("timeout"), "{e}");
    assert!(check_args("phone_wait_for", &args(json!({"text": "x", "state": "disappeared"})), &[], true).is_ok());
    assert!(check_args("phone_type_text", &args(json!({"text": "", "replace": true})), &[], true).is_ok());
    // misspelt
    assert!(check_args("phone_type_text", &args(json!({"text": "a", "sumbit": true})), &[], true).is_err());
    // every documented argument, then on an action, null for a default
    assert!(
        check_args(
            "phone_type_text",
            &args(json!({"text": "a", "submit": true, "then": "elements",
        "then_filter": "x", "then_settle": 1})),
            &[],
            true
        )
        .is_ok()
    );
    assert!(check_args("phone_list_elements", &args(json!({"limit": null})), &[], true).is_ok());
    // then only where the schema lists it
    assert!(check_args("phone_screenshot", &args(json!({"then": "elements"})), &[], true).is_err());
    assert!(check_args("phone_status", &args(json!({})), &[], true).is_ok());
    assert!(check_args("phone_batch", &args(json!({"steps": [], "then": "screenshot"})), &[], true).is_ok());
    // developer tools and the confirm tool have their own; a tool this server doesn't know is left alone
    assert!(check_args("phone_web_eval", &args(json!({"expression": "1", "timeout": 2})), &[], true).is_ok());
    assert!(check_args(task::CONFIRM_TOOL, &args(json!({"action": "a", "detail": "b", "x": 1})), &[], false).is_err());
    assert!(check_args("no_such_tool", &args(json!({"x": 1})), &[], true).is_ok());
}

#[test]
fn batch_steps_refuse_unknown_arguments() {
    let bad = |step: Value| batch_steps(&args(json!({"steps": [step]}))).unwrap_err();
    let e = bad(json!({"tool": "phone_wait_for", "text": "x", "until": "disappeared"}));
    assert!(e.contains("第 1 步") && e.contains("Unsupported tool parameter") && !e.contains("until"), "{e}");
    // a step's then would be ignored (the batch's then applies): refused, not dropped
    assert!(bad(json!({"tool": "phone_tap", "x": 1, "y": 2, "then": "elements"})).contains("then"));
    let e = bad(json!({"tool": "wait", "seconds": 1, "secs": 2}));
    assert!(e.contains("Unsupported tool parameter") && !e.contains("secs"), "{e}");
}

#[test]
fn element_lists_declare_their_output_schema() {
    let tools = standard_tools();
    let declared: Vec<_> = tools.iter().filter(|t| t.output_schema.is_some()).map(|t| &*t.name).collect();
    assert_eq!(declared, ["phone_list_elements"]);
    let schema = tools.iter().find(|t| t.name == "phone_list_elements").and_then(|t| t.output_schema.clone());
    assert_eq!(schema.unwrap()["required"], json!(["elements"]));
}

#[test]
fn batch_steps_are_checked_before_anything_runs() {
    let steps = batch_steps(&args(json!({"steps": [
        {"tool": "phone_tap_element", "text": "One"},
        {"tool": "wait", "seconds": 0.5},
        {"tool": "phone_tap", "x": 1, "y": 2},
        {"tool": "phone_wait_for", "text": "完成", "timeout": 3}
    ]})))
    .unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[1], Step::Wait(std::time::Duration::from_millis(500)));
    assert_eq!(
        steps[3],
        Step::Request {
            tool: "phone_wait_for".into(),
            req: Request::WaitFor {
                text: "完成".into(),
                timeout_ms: 3000,
                selector: protocol::ElementSelector::default()
            }
        }
    );
    // 第 2 步参数错：一步都不执行，报出是第几步
    let e =
        batch_steps(&args(json!({"steps": [{"tool": "phone_tap", "x": 1, "y": 2}, {"tool": "phone_tap", "x": 1}]})))
            .unwrap_err();
    assert!(e.contains("第 2 步"), "{e}");
    // what the daemon would refuse (here a drag held past the gesture limit) stops the batch before step 1 runs
    let e = batch_steps(&args(json!({"steps": [
        {"tool": "phone_tap", "x": 1, "y": 2},
        {"tool": "phone_swipe", "from_x": 1, "from_y": 1, "to_x": 2, "to_y": 2, "seconds": 6, "hold": 5}
    ]})))
    .unwrap_err();
    assert!(e.contains("第 2 步") && e.contains("hold"), "{e}");
    // 看界面的工具、未知工具、批量套批量都不行
    for bad in ["phone_screenshot", "phone_batch", "rm"] {
        assert!(batch_steps(&args(json!({"steps": [{"tool": bad}]}))).is_err(), "{bad}");
    }
    assert!(batch_steps(&args(json!({"steps": [{"tool": "wait", "seconds": 9}]}))).is_err());
    assert!(batch_steps(&args(json!({"steps": []}))).is_err());
    let many: Vec<Value> = (0..21).map(|_| json!({"tool": "wait", "seconds": 0})).collect();
    assert!(batch_steps(&args(json!({"steps": many}))).is_err());
}

#[test]
fn reuse_elements_only_affects_tap_element_steps() {
    let steps = |reuse: bool| {
        batch_steps(&args(json!({"reuse_elements": reuse, "steps": [
            {"tool": "phone_tap_element", "text": "One"},
            {"tool": "phone_tap", "x": 1, "y": 2}
        ]})))
        .unwrap()
    };
    assert_eq!(
        steps(true)[0],
        Step::Request {
            tool: "phone_tap_element".into(),
            req: Request::TapElement {
                text: "One".into(),
                index: 0,
                max_age_ms: BATCH_REUSE_MS,
                scroll: None,
                selector: protocol::ElementSelector::default(),
            }
        }
    );
    assert!(matches!(&steps(false)[0], Step::Request { req: Request::TapElement { max_age_ms: 0, .. }, .. }));
    assert_eq!(steps(true)[1], steps(false)[1]);
}

#[test]
fn missed_tap_is_read_from_outcome() {
    let missed = protocol::Outcome { tapped_nothing: true, ..Default::default() };
    assert!(tap_missed(Some(missed)));
    assert!(!tap_missed(Some(protocol::Outcome::default())));
    assert!(!tap_missed(None));
}

#[test]
fn wait_for_timeout_is_bounded() {
    assert_eq!(
        to_request("phone_wait_for", &args(json!({"text": "x"}))).unwrap(),
        Request::WaitFor { text: "x".into(), timeout_ms: 5000, selector: protocol::ElementSelector::default() }
    );
    assert_eq!(
        to_request("phone_wait_for", &args(json!({"text": "", "id": "spinner", "state": "disappeared"}))).unwrap(),
        Request::WaitForDisappearance {
            text: String::new(),
            timeout_ms: 5000,
            selector: protocol::ElementSelector { id: Some("spinner".into()), ..Default::default() },
        }
    );
    assert!(to_request("phone_wait_for", &args(json!({"text": "x", "timeout": 60}))).is_err());
}

#[test]
fn text_replacement_is_forwarded_only_when_requested() {
    let changed = to_request("phone_type_text", &args(json!({"text": "蓝牙", "replace": true}))).unwrap();
    assert_eq!(serde_json::to_value(changed).unwrap()["op"], "replace_text");
    let default = to_request("phone_type_text", &args(json!({"text": "蓝牙"}))).unwrap();
    assert_eq!(serde_json::to_value(default).unwrap()["op"], "type_text");
}

#[test]
fn wait_for_accepts_disappeared_and_rejects_unknown_state() {
    let req = to_request("phone_wait_for", &args(json!({"text": "设置", "state": "disappeared"}))).unwrap();
    assert_eq!(serde_json::to_value(req).unwrap()["op"], "wait_for_disappearance");
    assert!(to_request("phone_wait_for", &args(json!({"text": "设置", "state": "any"}))).is_err());
}

#[test]
fn element_limit_is_reported_in_structured_content() {
    let reply: Response = serde_json::from_value(json!({
        "kind": "text", "text": "one element, 16 more",
        "data": {
            "type": "elements",
            "elements": [{"type":"Button","label":"设置","x":16,"y":16,"width":44,"height":44}],
            "matched_count": 17, "truncated": true
        }
    }))
    .unwrap();
    let result = serde_json::to_value(to_result(reply)).unwrap();
    assert_eq!(result["structuredContent"]["elements"].as_array().unwrap().len(), 1);
    assert_eq!(result["structuredContent"]["matched_count"], 17);
    assert_eq!(result["structuredContent"]["truncated"], true);
}

#[test]
fn wrong_typed_parameters_are_errors_not_defaults() {
    let args = |v: Value| v.as_object().unwrap().clone();
    assert!(to_request("phone_tap_element", &args(json!({"text": "设置", "index": -1}))).is_err());
    assert!(to_request("phone_list_elements", &args(json!({"limit": 1.5}))).is_err());
    assert!(to_request("phone_swipe", &args(json!({"from_x": 1, "from_y": 2, "to_x": "x", "to_y": 4}))).is_err());
    // 写成字符串的数字照收（toolkit 的 pydantic 也收）
    assert_eq!(
        to_request("phone_tap_element", &args(json!({"text": "设置", "index": "2"}))).unwrap(),
        Request::TapElement {
            text: "设置".into(),
            index: 2,
            max_age_ms: 0,
            scroll: None,
            selector: protocol::ElementSelector::default(),
        }
    );
    assert_eq!(
        to_request("phone_list_elements", &args(json!({"limit": null}))).unwrap(),
        Request::ListElements { filter: String::new(), limit: 150, max_age_ms: 0, keep_locked: false }
    );
}

#[test]
fn screenshot_region_needs_all_four() {
    assert_eq!(to_request("phone_screenshot", &Map::new()).unwrap(), Request::Screenshot { region: None });
    assert_eq!(
        to_request("phone_screenshot", &args(json!({"x": 0, "y": 55, "width": 430, "height": 40}))).unwrap(),
        Request::Screenshot { region: Some((0.0, 55.0, 430.0, 40.0)) }
    );
    assert_eq!(
        to_request("phone_screenshot", &args(json!({"x": 10, "y": 10}))).unwrap_err(),
        "放大区域要同时给出 x、y、width、height"
    );
}

/// 回归用例 #17：预期内的错误要作为工具错误、带可读文字返回
#[test]
fn errors_become_tool_errors_with_text() {
    let r = to_result(Response::error("button 只能是 home / volume_up / volume_down / lock"));
    assert_eq!(r.is_error, Some(true));
    assert!(matches!(&r.content[0], ContentBlock::Text(t) if t.text.contains("button 只能是")));
    let img = to_result(Response::Image { jpeg_base64: "AAAA".into(), caption: "430x932 点".into(), geometry: None });
    assert_eq!(img.content.len(), 2);
    assert!(img.structured_content.is_none());
    let with_geo = to_result(Response::Image {
        jpeg_base64: "AAAA".into(),
        caption: "430x932 点".into(),
        geometry: Some(protocol::ImageGeometry {
            width: 430,
            height: 932,
            point_width: 430.0,
            point_height: 932.0,
            region: protocol::ImageRegion { x: 0.0, y: 0.0, width: 430.0, height: 932.0 },
            coordinate_scale: 1.0,
        }),
    });
    let sc = with_geo.structured_content.unwrap();
    assert_eq!(sc["type"], "screenshot");
    assert_eq!(sc["point_width"], 430.0);
    assert_eq!(sc["coordinate_scale"], 1.0);
    assert!(to_request("phone_nope", &Map::new()).is_err());
}

#[tokio::test]
async fn m2b_scroll_side_delivery_survives_success_error_and_collection() {
    let req = Request::TapElement {
        text: "Target".into(),
        index: 0,
        max_age_ms: 0,
        scroll: Some(protocol::ScrollSearch { max: 3, down: true }),
        selector: Default::default(),
    };
    let mut error = protocol::ExecutionError::new(
        protocol::ErrorCode::Cancelled,
        Delivery::NotSent,
        FailureStage::Readback,
        Default::default(),
    );
    error.side_effect_delivery = Some(Delivery::Sent);
    for response in [
        Response::text_with(
            "No target",
            protocol::Outcome {
                tapped_nothing: true,
                delivery: Some(Delivery::NotSent),
                side_effect_delivery: Some(Delivery::Sent),
                ..Default::default()
            },
        ),
        Response::Error {
            message: "Cancelled".into(),
            retry_as_gesture: false,
            failure: Some(protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Readback }),
            error: Some(Box::new(error)),
        },
    ] {
        let result = finish_response(&req, response, parse_then(&Map::new()).unwrap(), false, None, |_| async {
            panic!("no followup")
        })
        .await;
        let facts = result.structured_content.unwrap();
        assert_eq!(facts["delivery"], "not_sent");
        assert_eq!(facts["side_effect_delivery"], "sent");
    }
    let result = to_result(Response::Text {
        text: "collected".into(),
        outcome: Some(protocol::Outcome { delivery: Some(Delivery::Sent), ..Default::default() }),
        data: Some(protocol::Data::ScrollCollection {
            stop_reason: protocol::ScrollStop::End,
            scrolls: 3,
            rows: vec![],
            matched: None,
        }),
    });
    let facts = result.structured_content.unwrap();
    assert_eq!(facts["delivery"], "sent");
    assert_eq!(facts["stop_reason"], "end");
}

#[tokio::test]
async fn system_fixed_hold_survives_mcp_direct_and_then_results() {
    let response = Response::text_with(
        "Using the system-fixed hold duration",
        protocol::Outcome { system_fixed_hold: true, delivery: Some(protocol::Delivery::Sent), ..Default::default() },
    );
    let result = to_result(response.clone());
    assert_eq!(result.structured_content.unwrap()["system_fixed_hold"], true);
    let request = Request::LongPress { x: 1., y: 2., seconds: 1. };
    for then in [false, true] {
        let opts = if then {
            parse_then(&args(json!({"then":"screenshot","then_settle":0}))).unwrap()
        } else {
            parse_then(&Map::new()).unwrap()
        };
        let result = finish_response(&request, response.clone(), opts, false, None, |_| async {
            Response::Image { jpeg_base64: String::new(), caption: "screen".into(), geometry: None }
        })
        .await;
        assert_eq!(result.structured_content.unwrap()["system_fixed_hold"], true);
    }
    let legacy = to_result(Response::text("Legacy long-press"));
    assert!(legacy.structured_content.is_none());
}

#[tokio::test]
async fn then_elements_requests_tree_evidence_and_screenshot_requests_pixels() {
    for elements in [false, true] {
        let opts = parse_then(&args(json!({"then":if elements {"elements"} else {"screenshot"}}))).unwrap();
        let req = Request::Tap { x: 1., y: 2., count: 1 };
        finish_response(&req, Response::text("Tapped"), opts, false, None, |request| async move {
            match request {
                Request::Settle { scope, .. } => {
                    assert_eq!(
                        scope,
                        Some(if elements { protocol::SettleScope::Tree } else { protocol::SettleScope::Pixels })
                    );
                    Response::text("checked")
                }
                Request::ListElements { .. } => Response::text("rows"),
                Request::Screenshot { .. } => {
                    Response::Image { jpeg_base64: String::new(), caption: String::new(), geometry: None }
                }
                _ => panic!("unexpected followup"),
            }
        })
        .await;
    }
}

#[tokio::test]
async fn legacy_names_environment_and_dev_tool_policy() {
    const CHILD: &str = "ICTL_TEST_ALIAS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for value in ["0", "1", "true"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::legacy_names_environment_and_dev_tool_policy", "--nocapture"])
                .env(CHILD, "1")
                .env(protocol::env::LEGACY_TOOL_NAMES, value)
                .env_remove(protocol::env::DEV_TOOLS)
                .status()
                .unwrap();
            assert!(status.success());
        }
        return;
    }
    let legacy = std::env::var(protocol::env::LEGACY_TOOL_NAMES).unwrap() == "1";
    let listed = advertised_tool_names(tools_with(true).into_iter().chain([confirm_tool()]).collect());
    assert!(listed.iter().all(|tool| tool.name.starts_with(if legacy { "iphone_" } else { "phone_" })));
    let server = McpServer { socket: PathBuf::from("/tmp/unused-alias-policy.sock"), task: false, lease: None };
    for name in ["phone_install_app", "iphone_install_app"] {
        let call = CallToolRequestParams::new(name).with_arguments(args(json!({"path":"/tmp/test.ipa"})));
        let CallToolResponse::Complete(result) = server.call_tool_inner(call).await.unwrap() else { panic!() };
        let body = serde_json::to_string(&result).unwrap();
        assert!(body.contains("PHONE_USE_DEV_TOOLS=1"), "{body}");
        assert!(body.contains("phone_install_app"), "{body}");
    }
}

#[tokio::test]
async fn permanent_aliases_dispatch_direct_and_mixed_batch_calls_over_socket() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let socket = PathBuf::from(format!("/tmp/ictl-aliases-{}.sock", std::process::id()));
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let daemon = tokio::spawn(async move {
        for expected in [
            "screenshot",
            "screenshot",
            "daemon",
            "press_button",
            "press_button",
            "daemon",
            "press_button",
            "press_button",
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["op"], expected);
            let response = match expected {
                "daemon" => Response::text(json!({"device":{"udid":"test-phone"}}).to_string()),
                "screenshot" => {
                    Response::Image { jpeg_base64: String::new(), caption: "screen".into(), geometry: None }
                }
                _ => Response::text("Pressed"),
            };
            let mut wire = serde_json::to_vec(&response).unwrap();
            wire.push(b'\n');
            stream.get_mut().write_all(&wire).await.unwrap();
        }
    });
    let server = McpServer { socket: socket.clone(), task: false, lease: None };
    for (name, arguments) in [
        ("phone_screenshot", json!({})),
        ("iphone_screenshot", json!({})),
        (
            "phone_batch",
            json!({"steps":[{"tool":"iphone_press_button","button":"home"},{"tool":"phone_press_button","button":"home"}]}),
        ),
        (
            "iphone_batch",
            json!({"steps":[{"tool":"phone_press_button","button":"home"},{"tool":"iphone_press_button","button":"home"}]}),
        ),
    ] {
        let call = CallToolRequestParams::new(name).with_arguments(args(arguments));
        let CallToolResponse::Complete(result) = server.call_tool_inner(call).await.unwrap() else { panic!() };
        assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
    }
    daemon.await.unwrap();
    std::fs::remove_file(socket).unwrap();
}
