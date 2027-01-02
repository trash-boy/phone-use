use phone_use_mcp::contract::{ArgPolicy, ParseContext, TrustPolicy, convert_tool_call};
use serde_json::{Value, json};

fn parse(
    name: &str,
    args: Value,
    mode: ArgPolicy,
    trust: TrustPolicy,
) -> Result<phone_use_mcp::contract::ParsedInvocation, phone_use_mcp::contract::ToolContractError> {
    convert_tool_call(name, args.as_object().unwrap(), &ParseContext::new(mode, trust))
}

#[test]
fn stable_argument_errors_never_echo_content_or_unknown_keys() {
    let secret = "token_password_approvalToken_type_text_SECRET";
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        for (args, code) in [
            (json!({"x":1}), "INVALID_ARGUMENT"),
            (json!({"x":[],"y":2}), "INVALID_ARGUMENT"),
            (json!({"x":1,"y":2,secret:secret}), "UNSUPPORTED_PARAMETER"),
        ] {
            let error = parse("phone_tap", args, mode, TrustPolicy::Remote).unwrap_err();
            assert_eq!(error.code.as_str(), code);
            assert!(!format!("{error:?} {error}").contains(secret));
        }
    }
}

#[test]
fn compatible_types_do_not_expand_remote_trust() {
    assert!(parse("phone_tap", json!({"x":"1","y":"2"}), ArgPolicy::Compatible, TrustPolicy::Remote).is_ok());
    assert!(parse("phone_tap", json!({"x":"1","y":2}), ArgPolicy::Strict, TrustPolicy::Local).is_err());
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        assert!(parse("phone_open_url", json!({"url":"prefs:root=General"}), mode, TrustPolicy::Remote).is_err());
        assert!(parse("phone_open_url", json!({"url":"prefs:root=General"}), mode, TrustPolicy::Local).is_ok());
        assert!(parse("phone_tap", json!({"x":null,"y":1}), mode, TrustPolicy::Local).is_err());
    }
    assert!(parse("phone_list_elements", json!({"limit":null}), ArgPolicy::Compatible, TrustPolicy::Local).is_ok());
    assert!(parse("phone_list_elements", json!({"limit":null}), ArgPolicy::Strict, TrustPolicy::Local).is_ok());
}

fn sample(key: &str, schema: &Value) -> Value {
    if let Some(values) = schema["enum"].as_array() {
        return values[0].clone();
    }
    match key {
        "steps" => json!([{"tool":"phone_tap","x":1,"y":2}]),
        "then_region" => json!([0, 0, 10, 10]),
        "button" => json!("home"),
        "url" => json!("https://example.com/"),
        "one_gesture" => json!(false),
        _ => match schema["type"].as_str().unwrap() {
            "string" => json!("sample"),
            "number" | "integer" => json!(1),
            "boolean" => json!(false),
            other => panic!("missing fixture {key}: {other}"),
        },
    }
}

#[test]
fn every_catalog_tool_and_advertised_field_has_a_parser_case() {
    for tool in phone_use_mcp::contract::catalog() {
        let properties = tool.input_schema["properties"].as_object().unwrap();
        let mut minimal = serde_json::Map::new();
        for key in tool.input_schema["required"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            minimal.insert(key.to_owned(), sample(key, &properties[key]));
        }
        let full = properties
            .iter()
            .map(|(key, schema)| (key.clone(), sample(key, schema)))
            .collect::<serde_json::Map<_, _>>();
        for args in [minimal.clone(), full].into_iter().chain(properties.iter().map(|(key, schema)| {
            let mut args = minimal.clone();
            args.insert(key.clone(), sample(key, schema));
            if ["x", "y", "width", "height"].contains(&key.as_str()) && tool.name == "phone_screenshot" {
                args.extend(json!({"x":0,"y":0,"width":10,"height":10}).as_object().unwrap().clone());
            }
            args
        })) {
            let strict =
                convert_tool_call(&tool.name, &args, &ParseContext::new(ArgPolicy::Strict, TrustPolicy::Local));
            let compatible =
                convert_tool_call(&tool.name, &args, &ParseContext::new(ArgPolicy::Compatible, TrustPolicy::Local));
            assert!(strict.is_ok(), "{} {args:?}: {strict:?}", tool.name);
            assert_eq!(strict, compatible, "{} {args:?}", tool.name);
        }
    }
}

#[test]
fn batch_nested_types_and_then_explicitness_are_preserved() {
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        assert!(
            parse("phone_batch", json!({"steps":[{"tool":"wait","seconds":0}]}), mode, TrustPolicy::Remote).is_ok()
        );
        assert!(
            parse(
                "phone_batch",
                json!({"steps":[{"tool":"phone_open_url","url":"file:///secret"}]}),
                mode,
                TrustPolicy::Remote
            )
            .is_err()
        );
        assert!(
            parse(
                "phone_batch",
                json!({"steps":[{"tool":"phone_tap","x":1,"y":2,"then":"elements"}]}),
                mode,
                TrustPolicy::Local
            )
            .is_err()
        );
    }
    let auto = parse("phone_tap", json!({"x":1,"y":2}), ArgPolicy::Strict, TrustPolicy::Local).unwrap();
    let explicit =
        parse("phone_tap", json!({"x":1,"y":2,"then_settle":0}), ArgPolicy::Strict, TrustPolicy::Local).unwrap();
    assert_ne!(auto, explicit);
}

#[test]
fn legacy_wire_and_tool_payloads_converge_without_accepting_bad_types() {
    use phone_use_mcp::contract::read_payload;
    let cx = ParseContext::new(ArgPolicy::Compatible, TrustPolicy::Remote);
    let native = json!({"op":"type_text","text":"secret","submit":false,"futureOptional":true});
    let legacy_tool = json!({"tool":"phone_type_text","args":{"text":"secret","submit":"false"}});
    assert_eq!(read_payload(native, &cx), read_payload(legacy_tool, &cx));
    assert!(read_payload(json!({"op":"tap","x":"1","y":2}), &cx).is_err());
    let err = read_payload(json!({"op":"type_text","text":{"token":"secret"}}), &cx).unwrap_err();
    assert!(!format!("{err:?}").contains("secret"));
}

#[test]
fn schema_required_fields_and_wrong_types_have_stable_codes_for_every_tool() {
    for tool in phone_use_mcp::contract::catalog() {
        let props = tool.input_schema["properties"].as_object().unwrap();
        let mut args = serde_json::Map::new();
        for key in tool.input_schema["required"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            args.insert(key.into(), sample(key, &props[key]));
        }
        for key in args.keys() {
            let mut missing = args.clone();
            missing.remove(key);
            let error =
                convert_tool_call(&tool.name, &missing, &ParseContext::new(ArgPolicy::Strict, TrustPolicy::Local))
                    .unwrap_err();
            assert_eq!(error.code.as_str(), "INVALID_ARGUMENT", "{} {key}", tool.name);
        }
        for key in props.keys() {
            let mut wrong = args.clone();
            wrong.insert(key.clone(), json!({"secret":"value"}));
            let error =
                convert_tool_call(&tool.name, &wrong, &ParseContext::new(ArgPolicy::Strict, TrustPolicy::Local))
                    .unwrap_err();
            assert_eq!(error.code.as_str(), "INVALID_ARGUMENT", "{} {key}", tool.name);
        }
    }
}

#[cfg(feature = "server")]
#[test]
fn error_envelope_and_legacy_fields_are_additive_and_content_free() {
    use phone_use_protocol::{Delivery, FailureStage, Response, TraceContext};
    let trace = TraceContext { trace_id: "trace".into(), operation_id: "op".into(), ..Default::default() };
    for secret in ["token_SECRET", "password_SECRET", "approvalToken_SECRET", "type_text_SECRET"] {
        let result = phone_use_mcp::with_execution_result(
            phone_use_mcp::to_result(Response::error(secret).with_failure(Delivery::Unknown, FailureStage::Readback)),
            &trace,
            None,
        );
        let data = result.structured_content.unwrap();
        assert_eq!(data["delivery"], "unknown");
        assert_eq!(data["stage"], "readback");
        assert_eq!(data["operationId"], "op");
        assert_eq!(data["readback"]["screen"], "not_requested");
        assert!(!data["error"].to_string().contains(secret));
        assert_eq!(data["error"]["retryable"], false);
    }
}

#[test]
fn revoked_and_stale_capabilities_refuse_calls_and_unknown_does_not_claim_support() {
    use phone_use_mcp::contract::check_capabilities;
    use phone_use_protocol::{Availability, CapabilitySnapshot, CapabilityState, Support};
    let request = phone_use_protocol::Request::Tap { x: 1., y: 2., count: 1 };
    let mut snapshot = CapabilitySnapshot::default();
    assert_eq!(snapshot.availability("streaming_touch", 0), Availability::Unknown);
    snapshot
        .entries
        .insert("coordinate_input".into(), CapabilityState { support: Support::Unsupported, ..Default::default() });
    assert_eq!(check_capabilities(&request, &snapshot, 0).unwrap_err().code.as_str(), "UNSUPPORTED_CAPABILITY");
    let entry = snapshot.entries.get_mut("coordinate_input").unwrap();
    entry.support = Support::Native;
    entry.availability = Availability::Unavailable;
    assert_eq!(check_capabilities(&request, &snapshot, 0).unwrap_err().code.as_str(), "CAPABILITY_UNAVAILABLE");
    snapshot.entries.get_mut("coordinate_input").unwrap().availability = Availability::Available;
    assert!(check_capabilities(&request, &snapshot, 0).is_ok());
    assert_eq!(check_capabilities(&request, &snapshot, 10_000).unwrap_err().code.as_str(), "CAPABILITY_STALE");
}

#[test]
fn compatible_remote_never_grants_host_developer_tools() {
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        for name in ["phone_install_app", "phone_uninstall_app", "phone_web_eval", "phone_app_logs"] {
            assert_eq!(
                parse(name, json!({}), mode, TrustPolicy::Remote).unwrap_err().code.as_str(),
                "UNSUPPORTED_CAPABILITY"
            );
        }
    }
}

#[test]
fn plain_wire_cannot_silently_drop_mcp_composition_and_apps_need_a_name() {
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        assert!(parse("phone_launch_app", json!({"app":"  "}), mode, TrustPolicy::Local).is_err());
        let invocation =
            parse("phone_tap", json!({"x":1,"y":2,"then":"screenshot"}), mode, TrustPolicy::Remote).unwrap();
        assert_eq!(invocation.into_plain_request().unwrap_err().code.as_str(), "UNSUPPORTED_PARAMETER");
        assert!(
            phone_use_mcp::contract::read_payload(
                json!({"tool":"phone_tap","args":{"x":1,"y":2,"then":"screenshot"}}),
                &ParseContext::new(mode, TrustPolicy::Remote)
            )
            .is_err()
        );
    }
}

#[test]
fn native_host_request_discriminant_takes_precedence_over_tool_fields() {
    let value = json!({"op":"task_step","tool":"phone_tap","args":{"x":1,"y":2}});
    let request = phone_use_mcp::contract::read_payload(
        value.clone(),
        &ParseContext::new(ArgPolicy::Compatible, TrustPolicy::Local),
    )
    .unwrap();
    assert_eq!(request, serde_json::from_value::<phone_use_protocol::Request>(value).unwrap());
    assert!(
        phone_use_mcp::contract::read_payload(
            json!({"op":"unknown","tool":"phone_tap","args":{"x":1,"y":2}}),
            &ParseContext::new(ArgPolicy::Compatible, TrustPolicy::Local)
        )
        .is_err()
    );
}

#[test]
fn known_fields_are_diagnostic_without_echoing_values_or_unknown_keys() {
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        for args in [json!({"y":3}), json!({"x":[],"y":3}), json!({"x":-1,"y":3})] {
            let error = parse("phone_tap", args, mode, TrustPolicy::Remote).unwrap_err();
            assert_eq!(error.to_string(), "Invalid x");
            #[cfg(feature = "server")]
            {
                let result = phone_use_mcp::contract_error_result(&error, &Default::default());
                assert_eq!(serde_json::to_value(result).unwrap()["content"][0]["text"], "Invalid x");
                assert_eq!(error.envelope(Default::default()).message, "Invalid x");
            }
        }
        let error =
            parse("phone_batch", json!({"steps":[{"tool":"phone_tap","x":1}]}), mode, TrustPolicy::Remote).unwrap_err();
        assert_eq!(error.step, Some(1));
        assert!(error.to_string().contains("Invalid y"));
    }
}

#[test]
fn cross_field_and_legacy_unknown_parameter_diagnostics_remain_safe() {
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        assert_eq!(
            parse("phone_open_url", json!({"url":"file:///secret"}), mode, TrustPolicy::Remote)
                .unwrap_err()
                .to_string(),
            "Invalid url"
        );
        let error = parse("phone_batch", json!({"steps":[{"tool":"wait","seconds":6}]}), mode, TrustPolicy::Remote)
            .unwrap_err();
        assert_eq!(error.step, Some(1));
        assert!(error.to_string().contains("Invalid seconds"));
        for key in ["until", "secs", "approvalToken_SECRET"] {
            let error =
                parse("phone_tap", json!({"x":1,"y":2,key:"password_SECRET"}), mode, TrustPolicy::Remote).unwrap_err();
            assert!(!error.to_string().contains(key));
            assert!(!error.to_string().contains("password_SECRET"));
        }
    }
}

// Frozen rows from legacy protocol::tool_to_request and gateway's device-scope/blocked-tool guards.
// Both actual gateway entry parsers consume the same fixture in their socket-free unit tests.
#[test]
fn remote_must_reject_denied_boundary_table() {
    let rows: Vec<Value> = serde_json::from_str(include_str!("fixtures/remote-denied.json")).unwrap();
    for row in rows {
        let tool = row["tool"].as_str().unwrap();
        let args = row["args"].as_object().unwrap();
        for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
            let cx = ParseContext::new(mode, TrustPolicy::Remote);
            let error = convert_tool_call(tool, args, &cx).expect_err(row["label"].as_str().unwrap());
            assert_eq!(error.envelope(Default::default()).delivery, phone_use_protocol::Delivery::NotSent);
            if phone_use_mcp::BATCH_TOOLS.contains(&tool) {
                let mut step = args.clone();
                step.insert("tool".into(), json!(tool));
                let batch = json!({"steps":[step]});
                let error = convert_tool_call("phone_batch", batch.as_object().unwrap(), &cx).unwrap_err();
                assert_eq!(error.step, Some(1), "{}", row["label"]);
            }
            // Valid native payloads cannot bypass the same remote trust checks at relay/raw-request boundaries.
            let _: phone_use_protocol::Request = serde_json::from_value(row["native"].clone()).unwrap();
            assert!(phone_use_mcp::contract::read_payload(row["native"].clone(), &cx).is_err(), "{}", row["label"]);
            if let Some(button) = args.get("button") {
                assert!(parse(tool, json!({"button":button}), mode, TrustPolicy::Local).is_ok());
            }
        }
    }
}

#[test]
fn strict_optional_nulls_keep_contract_defaults_but_required_nulls_name_the_field() {
    let swipe = json!({"from_x":1,"from_y":2,"to_x":3,"to_y":4,"seconds":null,"hold":null});
    assert_eq!(
        parse("phone_swipe", swipe, ArgPolicy::Strict, TrustPolicy::Remote).unwrap().into_plain_request().unwrap(),
        phone_use_protocol::Request::Swipe { from: (1., 2.), to: (3., 4.), seconds: 0.3, hold: 0. }
    );
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        assert_eq!(
            parse("phone_tap", json!({"x":null,"y":3}), mode, TrustPolicy::Remote).unwrap_err().to_string(),
            "Invalid x"
        );
        assert_eq!(
            parse("phone_type_text", json!({"text":null}), mode, TrustPolicy::Remote).unwrap_err().to_string(),
            "Invalid text"
        );
        assert_eq!(
            parse("phone_batch", json!({"steps":[{"tool":"wait","seconds":null}]}), mode, TrustPolicy::Remote)
                .unwrap_err()
                .message,
            "Invalid seconds"
        );
        assert!(parse("phone_tap", json!({"x":1,"y":2,"unknown":null}), mode, TrustPolicy::Remote).is_err());
    }
    // Check every optional catalog field, including then_settle (null must remain Auto, not Explicit).
    for tool in phone_use_mcp::contract::catalog() {
        let props = tool.input_schema["properties"].as_object().unwrap();
        let required = tool.input_schema["required"].as_array().unwrap();
        let mut minimal = serde_json::Map::new();
        for key in required {
            let key = key.as_str().unwrap();
            minimal.insert(key.into(), sample(key, &props[key]));
        }
        for key in props.keys().filter(|key| !required.contains(&json!(key))) {
            let mut args = minimal.clone();
            args.insert(key.clone(), Value::Null);
            for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
                let cx = ParseContext::new(mode, TrustPolicy::Local);
                assert_eq!(
                    convert_tool_call(&tool.name, &args, &cx),
                    convert_tool_call(&tool.name, &minimal, &cx),
                    "{} {key}",
                    tool.name
                );
            }
        }
    }
}

#[test]
fn remote_pool_selection_is_an_explicit_host_grant_and_host_operations_stay_local() {
    use phone_use_mcp::contract::{
        HostCommand, ParsedInvocation, RemoteScope, advertised_tools, catalog, read_payload,
    };
    use phone_use_protocol::Request;
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        let pinned = ParseContext::new(mode, TrustPolicy::Remote);
        let pool = pinned.with_remote_scope(RemoteScope::Pool);
        let args = json!({"device":"auto"});
        assert!(convert_tool_call("phone_select_device", args.as_object().unwrap(), &pinned).is_err());
        assert!(matches!(
            convert_tool_call("phone_select_device", args.as_object().unwrap(), &pool).unwrap(),
            ParsedInvocation::Host(HostCommand::SelectDevice(_))
        ));
        // Neither the argument mode nor client-supplied context-looking fields grant scope.
        assert!(
            parse(
                "phone_press_button",
                json!({"button":"power","trust":"Local","remote_scope":"Pool"}),
                mode,
                TrustPolicy::Remote
            )
            .is_err()
        );
        for request in [
            Request::Resign { force: false },
            Request::UnlockReset,
            Request::Doctor,
            Request::WifiPair { addr: "phone:1".into(), code: "012345".into() },
            Request::WifiPairQr { name: "studio-a".into(), password: "test".into(), timeout: 120 },
            Request::WifiConnect { addr: "phone:2".into(), platform: None },
            Request::WifiDisconnect { addr: "phone:2".into(), platform: None },
            Request::WifiEnable { port: 5555, platform: None },
            Request::WifiList,
            Request::WdaForward { udid: "phone".into() },
            Request::PinCurrent { udid: "phone".into(), expect_token: "token".into() },
            Request::TaskCheck,
            Request::TaskAgent,
            Request::TaskList,
            Request::TaskStep { tool: "phone_tap".into(), args: json!({"x":1,"y":2}) },
            Request::TaskConfirm { action: "send".into(), detail: "test".into() },
        ] {
            let wire = serde_json::to_value(request).unwrap();
            assert!(read_payload(wire.clone(), &pool).is_err());
            assert!(read_payload(wire, &ParseContext::new(mode, TrustPolicy::Local)).is_ok());
        }
        let tools = advertised_tools(catalog(), &pool);
        assert!(tools.iter().any(|tool| tool.name == "phone_select_device"));
        assert!(
            !tools
                .iter()
                .any(|tool| tool.name == "phone_confirm" || phone_use_mcp::DEV_TOOLS.contains(&tool.name.as_ref()))
        );
        let buttons = tools.iter().find(|tool| tool.name == "phone_press_button").unwrap();
        assert_eq!(
            buttons.input_schema["properties"]["button"]["enum"],
            json!(["home", "back", "volume_up", "volume_down", "lock"])
        );
    }
    for button in phone_use_mcp::contract::REMOTE_BUTTONS {
        assert!(parse("phone_press_button", json!({"button":button}), ArgPolicy::Strict, TrustPolicy::Remote).is_ok());
    }
    for url in ["https://example.com", "http://example.com", "tel:123", "sms:123", "mailto:test@example.com"] {
        assert!(parse("phone_open_url", json!({"url":url}), ArgPolicy::Strict, TrustPolicy::Remote).is_ok());
    }
}

#[test]
fn p2_native_regions_and_local_payload_bounds() {
    use phone_use_mcp::contract::read_payload;
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        let cx = ParseContext::new(mode, TrustPolicy::Local);
        for value in [
            json!({"op":"tap","x":-1,"y":0}),
            json!({"op":"screenshot","region":[0,0,0,2]}),
            json!({"op":"screenshot","region":[0,-1,2,2]}),
            json!({"op":"type_text","text":"bad\0"}),
            json!({"op":"type_text","text":"x".repeat(phone_use_protocol::tools::MAX_TEXT+1)}),
        ] {
            assert!(read_payload(value.clone(), &cx).is_err(), "{value:?}");
        }
        assert!(
            parse(
                "phone_tap",
                json!({"x":1,"y":2,"then":"screenshot","then_region":[-1,0,2,2]}),
                mode,
                TrustPolicy::Local
            )
            .is_err()
        );
        assert!(
            parse("phone_screenshot", json!({"x":0,"y":0,"width":0,"height":1}), mode, TrustPolicy::Local).is_err()
        );
    }
}

#[test]
fn p2_invocation_debug_redacts_all_content() {
    for (name, args) in [
        ("phone_type_text", json!({"text":"SYNTHETIC_SECRET"})),
        ("phone_type_text", json!({"text":"SYNTHETIC_SECRET","replace":true})),
        ("phone_open_url", json!({"url":"https://example.com/SYNTHETIC_SECRET?token=SYNTHETIC_SECRET"})),
        ("phone_batch", json!({"steps":[{"tool":"phone_type_text","text":"SYNTHETIC_SECRET"}]})),
    ] {
        let parsed = parse(name, args, ArgPolicy::Strict, TrustPolicy::Local).unwrap();
        assert!(!format!("{parsed:?}").contains("SYNTHETIC_SECRET"));
    }
}

#[test]
fn p2_remote_batch_button_schema_matches_trust() {
    let tools = phone_use_mcp::contract::advertised_tools(
        phone_use_mcp::contract::catalog(),
        &ParseContext::new(ArgPolicy::Strict, TrustPolicy::Remote),
    );
    let batch = tools.iter().find(|t| t.name == "phone_batch").unwrap();
    let button = batch.input_schema["properties"]["steps"]["items"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| {
            s["properties"]["tool"]["const"] == "phone_press_button"
                || s["properties"]["tool"]["enum"] == json!(["phone_press_button"])
        })
        .unwrap();
    assert_eq!(button["properties"]["button"]["enum"], json!(phone_use_mcp::contract::REMOTE_BUTTONS));
}

#[test]
fn p2_basic_device_wda_and_then_capabilities_are_checked() {
    use phone_use_protocol::{Availability, CapabilitySnapshot, CapabilityState, Request, Support};
    let requests = [
        Request::PressButton { button: "home".into() },
        Request::LaunchApp { app: "app".into() },
        Request::TerminateApp { app: "app".into() },
        Request::OpenUrl { url: "https://example.com".into() },
    ];
    for id in ["device", "wda"] {
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.entries.insert(
            id.into(),
            CapabilityState { support: Support::Native, availability: Availability::Unavailable, ..Default::default() },
        );
        for req in &requests {
            assert!(phone_use_mcp::contract::check_capabilities(req, &snapshot, 0).is_err(), "{id} {req:?}");
        }
    }
    let mut snapshot = CapabilitySnapshot::default();
    snapshot.entries.insert("elements".into(), CapabilityState { support: Support::Unsupported, ..Default::default() });
    let mut cx = ParseContext::new(ArgPolicy::Strict, TrustPolicy::Local);
    cx.capabilities = Some(&snapshot);
    for (name, args) in [
        ("phone_press_button", json!({"button":"home","then":"elements"})),
        ("phone_batch", json!({"steps":[{"tool":"phone_tap","x":1,"y":2}],"then":"elements"})),
    ] {
        assert!(convert_tool_call(name, args.as_object().unwrap(), &cx).is_err());
    }
    assert!(phone_use_mcp::contract::read_payload(json!({"op":"list_elements"}), &cx).is_err());
}

#[test]
fn p2_independent_native_capabilities_do_not_inherit_a_wda_outage() {
    use phone_use_protocol::{Availability, CapabilitySnapshot, CapabilityState, Request, Support};
    let mut snapshot = CapabilitySnapshot::default();
    snapshot.entries.insert(
        "wda".into(),
        CapabilityState { support: Support::Native, availability: Availability::Unavailable, ..Default::default() },
    );
    snapshot.entries.insert(
        "screenshot".into(),
        CapabilityState { support: Support::Native, availability: Availability::Available, ..Default::default() },
    );
    let request = Request::Screenshot { region: None };
    assert!(phone_use_mcp::contract::check_capabilities(&request, &snapshot, 0).is_ok());
    snapshot.entries.get_mut("screenshot").unwrap().dependencies.push("wda".into());
    assert!(phone_use_mcp::contract::check_capabilities(&request, &snapshot, 0).is_err());
}

#[test]
fn permanent_aliases_cover_the_entire_catalog_and_batch_parser() {
    use phone_use_mcp::{TOOL_ALIASES, canonical_tool_name};
    let catalog = phone_use_mcp::contract::catalog();
    assert_eq!(catalog.len(), TOOL_ALIASES.len() + 1);
    for tool in catalog {
        assert_eq!(canonical_tool_name(&tool.name), Some(tool.name.as_ref()));
        if let Some(&(legacy, _)) = TOOL_ALIASES.iter().find(|&&(_, canonical)| canonical == tool.name) {
            let props = tool.input_schema["properties"].as_object().unwrap();
            let minimal = tool.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|key| {
                    let key = key.as_str().unwrap();
                    (key.to_owned(), sample(key, &props[key]))
                })
                .collect();
            for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
                let cx = ParseContext::new(mode, TrustPolicy::Local);
                let expected = convert_tool_call(&tool.name, &minimal, &cx).unwrap();
                assert_eq!(convert_tool_call(legacy, &minimal, &cx).unwrap(), expected);
            }
        }
    }
    assert_eq!(canonical_tool_name("iphone_unknown"), None);
    for (legacy, canonical) in TOOL_ALIASES {
        assert_eq!(canonical_tool_name(legacy), Some(*canonical));
    }
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        let cx = ParseContext::new(mode, TrustPolicy::Local);
        let args = json!({"x":12,"y":34});
        assert_eq!(
            convert_tool_call("iphone_tap", args.as_object().unwrap(), &cx),
            convert_tool_call("phone_tap", args.as_object().unwrap(), &cx)
        );
        let canonical = json!({"steps":[{"tool":"phone_tap","x":12,"y":34},{"tool":"wait","seconds":0}]});
        let mixed = json!({"steps":[{"tool":"iphone_tap","x":12,"y":34},{"tool":"wait","seconds":0}]});
        for name in ["phone_batch", "iphone_batch"] {
            assert_eq!(
                convert_tool_call(name, mixed.as_object().unwrap(), &cx),
                convert_tool_call("phone_batch", canonical.as_object().unwrap(), &cx)
            );
        }
    }
}

#[test]
fn legacy_aliases_cannot_bypass_remote_policy_directly_or_in_batch() {
    use phone_use_mcp::contract::{RemoteScope, tool_allowed};
    let rows: Vec<Value> = serde_json::from_str(include_str!("fixtures/remote-denied.json")).unwrap();
    for mode in [ArgPolicy::Strict, ArgPolicy::Compatible] {
        for scope in [RemoteScope::Device, RemoteScope::Pool] {
            let cx = ParseContext::new(mode, TrustPolicy::Remote).with_remote_scope(scope);
            for row in &rows {
                let canonical = row["tool"].as_str().unwrap();
                let legacy = phone_use_mcp::TOOL_ALIASES.iter().find(|&&(_, name)| name == canonical).unwrap().0;
                let args = row["args"].as_object().unwrap();
                assert_eq!(tool_allowed(legacy, &cx), tool_allowed(canonical, &cx));
                assert_eq!(convert_tool_call(legacy, args, &cx), convert_tool_call(canonical, args, &cx));
                let mut step = args.clone();
                step.insert("tool".into(), json!(legacy));
                let alias_batch = json!({"steps":[step]});
                step.insert("tool".into(), json!(canonical));
                let canonical_batch = json!({"steps":[step]});
                for batch in ["phone_batch", "iphone_batch"] {
                    let actual = convert_tool_call(batch, alias_batch.as_object().unwrap(), &cx).unwrap_err();
                    let expected =
                        convert_tool_call("phone_batch", canonical_batch.as_object().unwrap(), &cx).unwrap_err();
                    assert_eq!(actual, expected);
                    assert_eq!(actual.step, Some(1));
                }
            }
        }
    }
}

#[test]
fn advertised_names_switch_as_a_set_and_keep_canonical_schemas() {
    let canonical = phone_use_mcp::contract::catalog();
    let old = phone_use_mcp::tool_names_with_legacy(canonical.clone(), true);
    let restored = phone_use_mcp::tool_names_with_legacy(old, false);
    assert!(restored.iter().map(|t| &t.name).eq(canonical.iter().map(|t| &t.name)));
    assert!(restored.iter().all(|tool| tool.name.starts_with("phone_")));
    assert_eq!(phone_use_mcp::canonical_tool_name("iphone_request_human_takeover"), None);
    for legacy in [false, true] {
        let listed = phone_use_mcp::tool_names_with_legacy(canonical.clone(), legacy);
        for (actual, original) in listed.iter().zip(&canonical) {
            assert_eq!(actual.input_schema, original.input_schema);
            assert_eq!(phone_use_mcp::canonical_tool_name(&actual.name), Some(original.name.as_ref()));
            if actual.name != "phone_request_human_takeover" {
                assert!(actual.name.starts_with(if legacy { "iphone_" } else { "phone_" }));
            }
        }
        let batch =
            listed.iter().find(|tool| phone_use_mcp::canonical_tool_name(&tool.name) == Some("phone_batch")).unwrap();
        for step in batch.input_schema["properties"]["steps"]["items"]["oneOf"].as_array().unwrap() {
            let name = step["properties"]["tool"]["const"].as_str().unwrap();
            assert!(name == "wait" || name.starts_with("phone_"));
        }
    }
}
