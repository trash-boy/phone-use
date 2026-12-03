//! The subset of `ictl_protocol::Request` / `Response` the HarmonyOS executor speaks, with the same serde shape.
//!
//! `ictl-protocol` does not build for wasm32 yet (it carries the daemon's Unix-socket client), so the executor
//! mirrors the wire format here. `tests::protocol_contract` checks both directions against the real types; once
//! `ictl-protocol` builds in the browser these mirrors can be replaced by the shared types without a wire change.

use serde::{Deserialize, Serialize};

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    Auto,
    Exact,
    Contains,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ElementSelector {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub mode: MatchMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ScrollSearch {
    pub down: bool,
    pub max: u32,
}

/// Requests the executor answers. Unknown ops fail to parse and are reported as unsupported.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Screenshot {
        #[serde(default)]
        region: Option<(f64, f64, f64, f64)>,
    },
    Observe {
        limit: usize,
        #[serde(default)]
        snapshot_timeout_ms: u64,
    },
    ListElements {
        #[serde(default)]
        filter: String,
        limit: usize,
    },
    Tap {
        x: f64,
        y: f64,
        #[serde(default = "one")]
        count: u32,
    },
    TapSequence {
        points: Vec<(f64, f64)>,
    },
    TapElement {
        text: String,
        #[serde(default)]
        index: usize,
        #[serde(default)]
        scroll: Option<ScrollSearch>,
        #[serde(default)]
        selector: ElementSelector,
    },
    LongPress {
        x: f64,
        y: f64,
        #[serde(default)]
        seconds: f64,
    },
    Swipe {
        from: (f64, f64),
        to: (f64, f64),
        #[serde(default)]
        seconds: f64,
        #[serde(default)]
        hold: f64,
    },
    TypeText {
        text: String,
        #[serde(default)]
        submit: bool,
    },
    ReplaceText {
        text: String,
        #[serde(default)]
        submit: bool,
    },
    PressButton {
        button: String,
    },
    ListApps {
        #[serde(default)]
        include_system: bool,
    },
    LaunchApp {
        app: String,
    },
    TerminateApp {
        app: String,
    },
    OpenUrl {
        url: String,
    },
    Settle {
        #[serde(default)]
        max_ms: u64,
    },
    AlertCheck,
    WaitFor {
        text: String,
        timeout_ms: u64,
        #[serde(default)]
        selector: ElementSelector,
    },
    WaitForDisappearance {
        text: String,
        timeout_ms: u64,
        #[serde(default)]
        selector: ElementSelector,
    },
    ListDevices,
    Daemon,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tapped_nothing: bool,
}

/// An element on screen: type, text, and box (top left, size) in screenshot coordinates.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ElementData {
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Data {
    Elements { elements: Vec<ElementData>, matched_count: Option<usize>, truncated: Option<bool> },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ImageRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageGeometry {
    pub width: u32,
    pub height: u32,
    pub point_width: f64,
    pub point_height: f64,
    pub region: ImageRegion,
    pub coordinate_scale: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Response {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Data>,
    },
    Image {
        jpeg_base64: String,
        caption: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        geometry: Option<ImageGeometry>,
    },
    Error {
        message: String,
    },
}

impl Response {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into(), outcome: None, data: None }
    }
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error { message: message.into() }
    }
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|e| serde_json::json!({"kind":"error","message":e.to_string()}))
    }
}
