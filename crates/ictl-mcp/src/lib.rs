//! MCP stdio 服务。工具名、参数、返回文本与 iphone-control-toolkit 一致（docs/decisions.md D10），
//! 切换时 agent 侧不用改。本 crate 不直接碰设备，全部经守护进程控制接口（Unix socket）。
//!
//! 手写 `ServerHandler`（不用宏）：参数 schema 直接写 JSON，省掉 schemars；
//! 参数到请求的转换（[`to_request`]）是纯函数，可单测。
//!
//! - `schema`：服务说明、工具定义（名字、说明、参数 schema、注解）
//! - `args`：参数校验和到请求的转换（[`to_request`]、[`parse_then`]、[`check_args`]）
//! - `batch`：`phone_batch` 的步骤（[`batch_steps`]）
//! - `result`：守护进程的回答到工具结果，输入的投递状态
//! - `server`：[`McpServer`]（stdio 和 HTTP），工具调用的执行

#[cfg(feature = "server")]
use std::path::PathBuf;
#[cfg(feature = "server")]
use std::time::Duration;

use ictl_protocol::{self as protocol, MAX_TAP_COUNT, Request};
#[cfg(feature = "server")]
use ictl_protocol::{Delivery, FailureStage, Response};
#[cfg(feature = "server")]
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, InitializeResult, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Map, Value, json};

#[cfg(feature = "server")]
pub mod task;
#[cfg(not(feature = "server"))]
pub mod task {
    pub const CONFIRM_TOOL: &str = "phone_confirm";
}
pub mod contract;
#[cfg(not(feature = "server"))]
mod portable_catalog;
#[cfg(not(feature = "server"))]
use portable_catalog::{Tool, ToolAnnotations};

mod names;
pub use names::*;

mod args;
mod batch;
#[cfg(feature = "server")]
mod execution;
#[cfg(feature = "server")]
mod result;
mod schema;
#[cfg(feature = "server")]
mod server;
pub use args::*;
pub use batch::*;
#[cfg(feature = "server")]
pub use execution::*;
#[cfg(feature = "server")]
pub use result::*;
pub use schema::*;
#[cfg(feature = "server")]
pub use server::*;

#[cfg(all(test, feature = "server"))]
mod tests;
