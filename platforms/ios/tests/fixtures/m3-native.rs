// Shared M3/M4 AX mechanism fixture. No device connection or host service is replaced in production.
fn ax_sample(labels: &[&str]) -> phone_use_ios_device::ax::AxScreen {
    let mut app = vec![phone_use_ios_ax::Element { xc_type: 2, frame: Some((0., 0., 430., 932.)), ..Default::default() }];
    app.extend(labels.iter().enumerate().map(|(i, label)| phone_use_ios_ax::Element {
        xc_type: 9,
        label: (*label).into(),
        identifier: format!("row-{i}"),
        parent: Some(0),
        frame: Some((10., 100. + 60. * i as f64, 200., 40.)),
        visible: true,
        enabled: true,
        ..Default::default()
    }));
    phone_use_ios_device::ax::AxScreen {
        app,
        app_pid: 42,
        app_complete: true,
        app_cutoff: None,
        overlays: Vec::new(),
        overlays_complete: true,
        overlays_cutoff: None,
        springboard_front: false,
        at: std::time::Instant::now(),
    }
}
