fn text_screen() -> ictl_device::ax::AxScreen {
    let field = ictl_ax::Element {
        object: Some(ictl_ax::ObjectRef { pid: 42, id: 2, is_app: false }),
        xc_type: 49,
        focused: true,
        enabled: true,
        visible: true,
        value_readable: true,
        value: "canary".into(),
        ..Default::default()
    };
    assert_eq!(ictl_ax::node::kind(&field), "TextField");
    ictl_device::ax::AxScreen {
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
