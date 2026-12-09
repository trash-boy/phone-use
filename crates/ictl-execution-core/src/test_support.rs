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
    pub trees: VecDeque<Snapshot>,
    pub reads: Rc<Cell<u32>>,
    pub cancel_on_read: Option<CancelHandle>,
}
impl FakeBackend {
    pub fn new(trees: Vec<Snapshot>) -> Self {
        Self { trees: trees.into(), reads: Rc::default(), cancel_on_read: None }
    }
}
impl DeviceBackend for FakeBackend {
    fn snapshot<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Snapshot, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.reads.set(self.reads.get() + 1);
            if let Some(cancel) = &self.cancel_on_read {
                cancel.cancel();
            }
            let tree = if self.trees.len() > 1 { self.trees.pop_front() } else { self.trees.front().cloned() };
            tree.ok_or_else(|| ExecutionError::Backend("fake script exhausted".into()))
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
