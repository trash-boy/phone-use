use crate::context::{ExecutionContext, ExecutionError, LocalFuture};
pub use ictl_protocol::screen::Rect;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObservationStamp {
    pub device_epoch: u64,
    pub control_generation: u64,
    pub geometry_generation: u64,
    pub revision: u64,
}

/// Snapshot-local ordinal only. A key must always travel with its snapshot's stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeKey(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Knowledge<T> {
    Known(T),
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotQuality {
    Complete,
    Partial,
    Unavailable,
}

/// Kept separate from display labels; no implicit serialization or plaintext debug output.
#[derive(Clone)]
pub struct SensitiveValue(String);
impl SensitiveValue {
    pub fn new(value: String) -> Self {
        Self(value)
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for SensitiveValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// M2a projection of §4. Unknown platform facts stay unknown. No cross-snapshot tracking or handles yet.
#[derive(Debug, Clone)]
pub struct UiNode {
    pub key: NodeKey,
    pub order: u32,
    pub role: Option<String>,
    pub raw_type: String,
    pub type_aliases: Vec<String>,
    pub label: Option<String>,
    pub value: Option<SensitiveValue>,
    pub description: Option<String>,
    pub identifier: Option<String>,
    pub identifier_aliases: Vec<String>,
    pub editable: Knowledge<bool>,
    pub enabled: Knowledge<bool>,
    pub visible: Knowledge<bool>,
    pub covered: Knowledge<bool>,
    pub bounds: Rect,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub stamp: ObservationStamp,
    pub captured_at: Duration,
    pub nodes: Vec<UiNode>,
    /// Before visibility, EditText and selector filtering.
    pub raw_node_count: usize,
    pub quality: SnapshotQuality,
    pub full_screen_cover: Knowledge<bool>,
}

/// Read-only M2a boundary; deliberately no Send/Sync bounds and no spawn.
/// Input, focus and stability primitives will be added with their real platform consumers.
pub trait DeviceBackend {
    fn snapshot<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Snapshot, ExecutionError>>;
}
