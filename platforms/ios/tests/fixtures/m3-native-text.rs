fn text_screen() -> phone_use_ios_device::ax::AxScreen {
    let field = phone_use_ios_ax::Element {
        object: Some(phone_use_ios_ax::ObjectRef { pid: 42, id: 2, is_app: false }),
        xc_type: 49,
        focused: true,
        enabled: true,
        visible: true,
        value_readable: true,
        value: "canary".into(),
        ..Default::default()
    };
    assert_eq!(phone_use_ios_ax::node::kind(&field), "TextField");
    phone_use_ios_device::ax::AxScreen {
        app: vec![field],
        app_complete: true,
        app_cutoff: None,
        overlays: vec![],
        overlays_complete: true,
        overlays_cutoff: None,
        app_pid: 42,
        springboard_front: false,
        at: std::time::Instant::now(),
    }
}
