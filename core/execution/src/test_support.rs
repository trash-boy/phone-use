//! Scripted read-only backend and virtual clock, shared by native and WASM contract consumers.
use crate::{
    context::{CancelHandle, Clock, ExecutionContext, ExecutionError, LocalFuture},
    model::*,
};
use std::{cell::Cell, collections::VecDeque, rc::Rc, time::Duration};

#[derive(Default)]
pub struct FakeClock(pub Cell<Duration>);
impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
    fn sleep(&self, duration: Duration) -> LocalFuture<'_, ()> {
        Box::pin(async move {
            self.0.set(self.0.get() + duration);
        })
    }
}
pub struct FakeBackend {
    pub screenshot_evidence: bool,
    pub pixels: VecDeque<Vec<u8>>,
    pub capture_hangs: bool,
    pub snapshot_failure: Option<String>,
    pub captures: Rc<Cell<u32>>,
    pub trees: VecDeque<Snapshot>,
    pub reads: Rc<Cell<u32>>,
    pub cancel_on_read: Option<CancelHandle>,
}
impl FakeBackend {
    pub fn new(trees: Vec<Snapshot>) -> Self {
        Self {
            screenshot_evidence: false,
            pixels: VecDeque::new(),
            capture_hangs: false,
            trees: trees.into(),
            reads: Rc::default(),
            cancel_on_read: None,
            snapshot_failure: None,
            captures: Rc::default(),
        }
    }
}
impl DeviceBackend for FakeBackend {
    fn snapshot<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.reads.set(self.reads.get() + 1);
            if let Some(message) = &self.snapshot_failure {
                return Err(ExecutionError::Backend(message.clone()));
            }
            if let Some(cancel) = &self.cancel_on_read {
                cancel.cancel();
            }
            let tree = if self.trees.len() > 1 { self.trees.pop_front() } else { self.trees.front().cloned() };
            tree.ok_or_else(|| ExecutionError::Backend("fake script exhausted".into()))
        })
    }
    fn screenshot<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<CapturedImage, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.captures.set(self.captures.get() + 1);
            if self.capture_hangs {
                std::future::pending::<()>().await;
            }
            let pixels = if self.pixels.len() > 1 { self.pixels.pop_front() } else { self.pixels.front().cloned() };
            Ok(CapturedImage {
                rgba: pixels.unwrap_or_else(|| vec![0, 0, 0, 255]),
                width: 1,
                height: 1,
                stamp: ObservationStamp::default(),
                captured_at: cx.now(),
            })
        })
    }
    fn stability_sources(&self) -> Vec<crate::settle::EvidenceSource> {
        if self.screenshot_evidence { vec![crate::settle::EvidenceSource::Screenshot] } else { vec![] }
    }
    fn stability_probe<'a>(
        &'a mut self,
        _source: crate::settle::EvidenceSource,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<crate::settle::StabilityEvidence>, ExecutionError>> {
        Box::pin(async move {
            let image = self.screenshot(cx).await?;
            Ok(Some(crate::settle::StabilityEvidence {
                sequence: u64::from(self.captures.get()),
                captured_at: cx.now(),
                stamp: image.stamp,
                foreground: Knowledge::Unknown,
                fingerprint: crate::settle::pixel_fingerprint(image.width, image.height, &image.rgba).unwrap(),
                reliable: true,
                loading: Knowledge::Unknown,
            }))
        })
    }
}
pub fn node(label: &str) -> UiNode {
    UiNode {
        key: NodeKey(0),
        order: 0,
        role: None,
        raw_type: "android.widget.TextView".into(),
        type_aliases: vec!["TextView".into()],
        label: Some(label.into()),
        value: None,
        description: None,
        identifier: None,
        identifier_aliases: vec![],
        editable: Knowledge::Known(false),
        enabled: Knowledge::Unknown,
        visible: Knowledge::Known(true),
        covered: Knowledge::Unknown,
        bounds: Rect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 },
    }
}
pub fn snapshot(mut nodes: Vec<UiNode>) -> Snapshot {
    for (i, node) in nodes.iter_mut().enumerate() {
        node.key = NodeKey(i as u32);
        node.order = i as u32;
    }
    Snapshot {
        stamp: ObservationStamp::default(),
        captured_at: Duration::ZERO,
        raw_node_count: nodes.len(),
        nodes,
        quality: SnapshotQuality::Complete,
        full_screen_cover: Knowledge::Known(false),
    }
}
