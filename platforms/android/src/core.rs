//! Android observation adapter. Policy lives in phone-use-execution on both native and WASM.
use super::*;
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock, TraceContext},
    model::{
        DeviceBackend, Knowledge, NodeKey, ObservationStamp, SensitiveValue, Snapshot, SnapshotQuality,
        UiNode as CoreNode,
    },
    wait::{WaitEvidence, wait_for},
};

pub(super) fn next_device_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct GeometryEvidence {
    pub(super) screen: Option<(f64, f64)>,
    pub(super) rotation: Option<u32>,
}

fn map_node(n: &UiNode, i: usize) -> CoreNode {
    let editable = n.editable();
    CoreNode {
        key: NodeKey(i as u32),
        order: i as u32,
        role: match n.kind.as_str() {
            _ if editable => Some("TextField".into()),
            "EditText" | "AutoCompleteTextView" | "MultiAutoCompleteTextView" => Some("TextField".into()),
            "Button" | "ImageButton" => Some("Button".into()),
            "TextView" => Some("StaticText".into()),
            _ => None,
        },
        raw_type: n.raw_type.clone(),
        type_aliases: vec![n.kind.clone()],
        // Do not use UiNode::label(): that projection conflates text, description and ID.
        label: (!editable).then(|| n.text.clone()),
        value: editable.then(|| SensitiveValue::new(n.text.clone())),
        description: Some(n.desc.clone()),
        identifier: Some(n.id.clone()),
        identifier_aliases: n.id.rsplit_once(":id/").map(|(_, s)| vec![s.into()]).unwrap_or_default(),
        editable: Knowledge::Known(editable),
        enabled: if n.enabled_known { Knowledge::Known(n.enabled) } else { Knowledge::Unknown },
        visible: Knowledge::Known(true),
        covered: Knowledge::Unknown,
        bounds: Rect { x: n.x, y: n.y, width: n.right - n.x, height: n.bottom - n.y },
    }
}

pub(super) fn mapped(nodes: &[UiNode], stamp: ObservationStamp, captured_at: Duration) -> Snapshot {
    Snapshot {
        stamp,
        captured_at,
        nodes: nodes.iter().enumerate().map(|(i, n)| map_node(n, i)).collect(),
        raw_node_count: nodes.len(),
        quality: SnapshotQuality::Complete,
        full_screen_cover: Knowledge::Known(false),
    }
}

/// The visible-node parser is intentionally forgiving. Absence needs stricter raw evidence.
pub(super) fn raw_evidence(xml: &str) -> (usize, SnapshotQuality) {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(xml);
    let (mut count, mut depth, mut root, mut partial) = (0, 0usize, false, false);
    loop {
        match reader.read_event() {
            Ok(event @ (Event::Start(_) | Event::Empty(_))) => {
                let empty = matches!(event, Event::Empty(_));
                let (Event::Start(node) | Event::Empty(node)) = event else { unreachable!() };
                // Count raw nodes, including hidden/occluded nodes, before the visible projection.
                if node.name().as_ref() == "node" {
                    count += 1;
                    let body = node.attributes_raw();
                    let attrs = text::attributes(body);
                    if !attrs.iter().any(|(key, value)| *key == "bounds" && text::bounds(value).is_some())
                        || attrs.iter().any(|(key, value)| {
                            matches!(*key, "text" | "content-desc") && value.chars().count() > 1024
                                || *key == "resource-id" && value.chars().count() > 512
                        })
                    {
                        partial = true;
                    }
                    if node.attributes().any(|attr| attr.is_err()) {
                        partial = true;
                    }
                }
                root |= node.name().as_ref() == "hierarchy" || node.name().as_ref() == "displays";
                if !empty {
                    depth += 1;
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                partial = true;
                break;
            }
            _ => {}
        }
    }
    (
        count,
        if partial || depth != 0 || !root || count >= 5000 {
            SnapshotQuality::Partial
        } else {
            SnapshotQuality::Complete
        },
    )
}

struct AndroidBackend<'a, S, I> {
    executor: &'a mut AndroidExecutor<S, I>,
    nodes: Vec<UiNode>,
    screen: Option<(f64, f64)>,
}
impl<S: Shell, I: Images> DeviceBackend for AndroidBackend<'_, S, I> {
    fn snapshot<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Snapshot, ExecutionError>> {
        Box::pin(async move {
            let xml = self.executor.dump_core(cx).await?;
            cx.checkpoint()?;
            let (nodes, screen) = text::ui_nodes(&xml)
                .ok_or_else(|| ExecutionError::Backend("The Android UI hierarchy is unavailable".into()))?;
            self.executor.core_revision += 1;
            let rotation =
                xml.split_once("<hierarchy").and_then(|(_, rest)| rest.split_once('>')).and_then(|(body, _)| {
                    text::attributes(body)
                        .into_iter()
                        .find(|(key, _)| *key == "rotation")
                        .and_then(|(_, value)| value.parse::<u32>().ok())
                });
            let geometry = GeometryEvidence { screen, rotation };
            if self.executor.core_geometry != Some(geometry) {
                self.executor.core_geometry_generation += 1;
                self.executor.core_geometry = Some(geometry);
            }
            let mut tree = mapped(
                &nodes,
                ObservationStamp {
                    device_epoch: self.executor.core_epoch,
                    geometry_generation: self.executor.core_geometry_generation,
                    revision: self.executor.core_revision,
                    ..Default::default()
                },
                cx.now(),
            );
            // The visible-node parser filters invisible/occluded/invalid bounds and caps visible nodes at 5000.
            // Preserve raw evidence separately; truncated or malformed projections cannot prove absence.
            (tree.raw_node_count, tree.quality) = raw_evidence(&xml);
            // Multi-window occlusion filtering cannot rule out a full-screen overlay yet.
            if text::unresolved_window_cover(&xml) {
                tree.full_screen_cover = Knowledge::Unknown;
            }
            self.nodes = nodes;
            self.screen = screen;
            Ok(tree)
        })
    }
}

impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    pub(super) async fn core_read(
        &self,
        command: &str,
        limit: Duration,
        cx: &ExecutionContext<'_>,
    ) -> std::result::Result<String, ExecutionError> {
        cx.checkpoint()?;
        cx.run(async {
            self.exec_text(command, limit.min(cx.remaining())).await.map_err(|e| ExecutionError::Backend(e.to_string()))
        })
        .await
    }

    pub(super) async fn dump_core(&self, cx: &ExecutionContext<'_>) -> std::result::Result<String, ExecutionError> {
        let path = UI_DUMP;
        if self.windows_dump.load(Ordering::Relaxed) {
            let result = self
                .core_read(
                    &format!("uiautomator dump --windows --compressed {path} 2>&1 && cat {path}; rm -f {path}"),
                    LAYOUT,
                    cx,
                )
                .await;
            cx.checkpoint()?;
            if let Ok(xml) = &result
                && let Some((diagnostics, _)) = xml.split_once("<displays>")
                && !text::reports_error(diagnostics)
                && !diagnostics.to_ascii_lowercase().contains("usage")
            {
                return Ok(xml.clone());
            }
            if result.as_ref().is_ok_and(|output| text::windows_dump_unsupported(output)) {
                self.windows_dump.store(false, Ordering::Relaxed);
            }
        }
        self.core_read(
            &format!("uiautomator dump --compressed {path} >/dev/null 2>&1 && cat {path}; rm -f {path}"),
            LAYOUT,
            cx,
        )
        .await
    }

    pub(super) async fn core_view(&self, cx: &ExecutionContext<'_>) -> Result<View> {
        if let Ok(out) = self.core_read("dumpsys input | grep Viewport", DISPLAY, cx).await
            && let Some((w, h, orientation)) = text::input_viewport(&out)
        {
            return Ok(View::for_display(Display {
                width: w.into(),
                height: h.into(),
                orientation: Some(orientation),
            }));
        }
        cx.checkpoint()?;
        if self.shell.requires_live_geometry() {
            anyhow::bail!("Android live viewport unavailable");
        }
        if let Some(view) = self.view {
            return Ok(view);
        }
        let frame =
            cx.run(async { self.images.frame().await.map_err(|e| ExecutionError::Backend(e.to_string())) }).await?;
        if let Some(frame) = frame {
            let (w, h) = self.images.size(&frame.bitmap);
            return Ok(View::for_display(frame.display.unwrap_or(Display {
                width: w.into(),
                height: h.into(),
                orientation: None,
            })));
        }
        let png = cx
            .run(async {
                self.sh("screencap -p", CAPTURE.min(cx.remaining()))
                    .await
                    .map_err(|e| ExecutionError::Backend(e.to_string()))
            })
            .await?;
        let (w, h) = text::image_size(&png).ok_or_else(|| anyhow!("Android display geometry unavailable"))?;
        Ok(View::for_native(w.into(), h.into()))
    }

    pub(super) async fn wait_core(
        &mut self,
        wanted: &str,
        present: bool,
        timeout_ms: u64,
        selector: &ElementSelector,
    ) -> Result<Response> {
        let clock = RuntimeClock::default();
        let cx = ExecutionContext::new(&clock, self.core_cancel.clone(), Duration::from_millis(timeout_ms));
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = format!("{:x}", NEXT.fetch_add(1, Ordering::Relaxed));
        let trace = self.core_trace.take().map(|trace| *trace).unwrap_or_else(|| TraceContext {
            trace_id: id.clone(),
            span_id: id.clone(),
            operation_id: id,
            ..Default::default()
        });
        let mut backend = AndroidBackend { executor: self, nodes: vec![], screen: None };
        let report = wait_for(&mut backend, wanted, present, selector, &cx, &trace).await;
        let found = match report.result {
            Ok(found) => found,
            Err(ExecutionError::BudgetExhausted) => {
                let action = if present {
                    phone_use_l10n::tr!("出现", "appear")
                } else {
                    phone_use_l10n::tr!("消失", "disappear")
                };
                let evidence =
                    if report.evidence == WaitEvidence::InsufficientEvidence { " (InsufficientEvidence)" } else { "" };
                return Ok(Response::error(phone_use_l10n::trf!(
                    "等待 \"{wanted}\" {action}超时{evidence}",
                    "Timed out waiting for \"{wanted}\" to {action}{evidence}"
                ))
                .with_failure(report.delivery, FailureStage::Readback));
            }
            Err(error) => {
                return Ok(Response::error(error.to_string()).with_failure(report.delivery, FailureStage::Readback));
            }
        };
        if let Some(index) = found.index.filter(|_| present) {
            let view = match (backend.executor.view, backend.screen) {
                (Some(view), _) => view,
                (_, Some((w, h))) if w > 0.0 && h > 0.0 => View::for_native(w, h),
                _ => {
                    // Only presentation needs geometry. No extra hierarchy read or settle.
                    backend.executor.core_view(&cx).await?
                }
            };
            backend.executor.view = Some(view);
            cx.checkpoint()?;
            let e = element(&view, &backend.nodes[index]);
            let (cx, cy) = e.center();
            return Ok(text(phone_use_l10n::trf!(
                "已出现 {} \"{}\" @({cx:.0},{cy:.0}){}",
                "Appeared: {} \"{}\" @({cx:.0},{cy:.0}){}",
                e.kind,
                e.label,
                contains_note(found.fallback)
            )));
        }
        cx.checkpoint()?;
        Ok(text(phone_use_l10n::trf!("已消失 \"{wanted}\"", "Gone: \"{wanted}\"")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_evidence_preserves_hidden_nodes_and_rejects_partial_trees() {
        let valid = r#"<hierarchy><node text="Other" visible-to-user="false" bounds="[0,0][1,1]"/></hierarchy>"#;
        assert_eq!(raw_evidence(valid), (1, SnapshotQuality::Complete));
        for partial in [
            "<hierarchy><node text=\"Other\"/></hierarchy>",
            "<hierarchy><node bounds=\"[0,0][1,1]\"></hierarchy>",
            "<hierarchy><node bounds=\"[0,0][1,1]\"/>",
            "<hierarchy><node bounds=\"bad\"/></hierarchy>",
        ] {
            assert_eq!(raw_evidence(partial).1, SnapshotQuality::Partial, "{partial}");
        }
        let capped = format!("<hierarchy>{}</hierarchy>", r#"<node bounds="[0,0][1,1]"/>"#.repeat(5001));
        assert_eq!(raw_evidence(&capped), (5001, SnapshotQuality::Partial));
    }

    #[test]
    fn mapping_keeps_input_value_out_of_labels_and_debug() {
        let (nodes, _) = text::ui_nodes(r#"<hierarchy><node text="secret-value" class="android.widget.EditText" resource-id="pkg:id/field" bounds="[0,0][10,10]"/></hierarchy>"#).unwrap();
        let node = map_node(&nodes[0], 0);
        assert_eq!(node.raw_type, "android.widget.EditText");
        assert_eq!(node.identifier_aliases, vec!["field"]);
        assert_eq!(node.label, None);
        assert_eq!(node.value.as_ref().unwrap().expose(), "secret-value");
        assert!(!format!("{node:?}").contains("secret-value"));
        assert_eq!(node.enabled, Knowledge::Unknown);
    }
}

#[cfg(test)]
mod smoke_tests {
    use super::*;
    #[test]
    fn custom_edittext_subclass_maps_to_sensitive_text_field() {
        let xml = r#"<hierarchy><node class="miuix.androidbasewidget.widget.ClearableEditText" text="private" content-desc="Search" bounds="[0,0][100,50]"/></hierarchy>"#;
        let (nodes, _) = text::ui_nodes(xml).unwrap();
        let snapshot = mapped(&nodes, ObservationStamp::default(), Duration::ZERO);
        let field = &snapshot.nodes[0];
        assert_eq!(field.role.as_deref(), Some("TextField"));
        assert_eq!(field.editable, Knowledge::Known(true));
        assert!(field.label.is_none());
        assert_eq!(field.value.as_ref().unwrap().expose(), "private");
    }
}
