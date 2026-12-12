//! Schema-only models for WASM. The server build uses rmcp's equivalent models.
use serde_json::{Map, Value};
use std::{borrow::Cow, sync::Arc};
#[derive(Debug, Clone)]
pub struct Tool {
    pub name: Cow<'static, str>,
    pub input_schema: Arc<Map<String, Value>>,
    pub output_schema: Option<Arc<Map<String, Value>>>,
    pub annotations: Option<ToolAnnotations>,
}
impl Tool {
    pub fn new(name: &'static str, _description: impl Into<String>, schema: Map<String, Value>) -> Self {
        Self { name: name.into(), input_schema: Arc::new(schema), output_schema: None, annotations: None }
    }
    pub fn with_annotations(mut self, a: ToolAnnotations) -> Self {
        self.annotations = Some(a);
        self
    }
    pub fn with_raw_output_schema(mut self, s: Arc<Map<String, Value>>) -> Self {
        self.output_schema = Some(s);
        self
    }
}
#[derive(Debug, Clone, Default)]
pub struct ToolAnnotations;
impl ToolAnnotations {
    pub fn with_title(_title: &str) -> Self {
        Self
    }
    pub fn read_only(self, _: bool) -> Self {
        self
    }
    pub fn open_world(self, _: bool) -> Self {
        self
    }
    pub fn destructive(self, _: bool) -> Self {
        self
    }
    pub fn idempotent(self, _: bool) -> Self {
        self
    }
}
