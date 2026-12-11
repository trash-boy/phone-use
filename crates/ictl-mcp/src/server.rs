use super::*;

#[derive(Debug, Clone)]
pub struct McpServer {
    pub socket: PathBuf,
    /// This process works for a task (`PHONE_USE_TASK_TOKEN`, see [`task`]); over HTTP a request may instead
    /// carry a task's token in [`protocol::TASK_TOKEN_HEADER`] (`request_token`)
    pub task: bool,
    /// Held for the length of each tool call ([`serve_stdio`]); `None` where the process holds one of its own
    pub lease: Option<Lease>,
}

/// Takes the host's shared maintenance lease (`ictl_daemon::maintenance::shared`): an update waits while it is held
pub type Lease = fn() -> std::io::Result<std::fs::File>;

/// How long a tool call waits for an update that holds the maintenance lock before it goes on without the lease
/// (the daemon then answers, or `protocol::connect` waits for it to be back)
pub(crate) const LEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// The lease for one tool call: taken, waited for while an update runs, or `None` (going on without)
pub(crate) async fn hold(take: Lease) -> Option<std::fs::File> {
    let started = std::time::Instant::now();
    loop {
        match take() {
            Ok(f) => return Some(f),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && started.elapsed() < LEASE_WAIT => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(_) => return None,
        }
    }
}

/// The task token an HTTP request carries ([`protocol::TASK_TOKEN_HEADER`]); `None` over stdio
pub(crate) fn request_token(context: &RequestContext<RoleServer>) -> Option<String> {
    let parts = context.extensions.get::<http::request::Parts>()?;
    let t = parts.headers.get(protocol::TASK_TOKEN_HEADER)?.to_str().ok()?.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// MCP over HTTP (Streamable HTTP, one session per client) for the viewer's `/mcp`
pub type HttpService = rmcp::transport::streamable_http_server::StreamableHttpService<
    McpServer,
    rmcp::transport::streamable_http_server::session::local::LocalSessionManager,
>;

/// The service behind `/mcp`. It doesn't check `Host` or `Origin`: the viewer does, with the names of its page
pub fn http_service(socket: PathBuf) -> HttpService {
    use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
    let config = StreamableHttpServerConfig::default().with_allowed_hosts(Vec::<String>::new());
    StreamableHttpService::new(
        move || Ok(McpServer { socket: socket.clone(), task: false, lease: None }),
        std::sync::Arc::default(),
        config,
    )
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> InitializeResult {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(instructions())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut t = tools();
        if self.task || request_token(&context).is_some() {
            t.push(confirm_tool());
        }
        Ok(ListToolsResult::with_all_items(advertised_tool_names(t)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut request = request;
        canonicalize_tool_call(&mut request.name, request.arguments.get_or_insert_default());
        let trace = fresh_trace();
        if let Err(error) = contract::convert_tool_call(
            &request.name,
            &request.arguments.clone().unwrap_or_default(),
            &contract::ParseContext::new(protocol::ArgPolicy::Compatible, contract::TrustPolicy::Local),
        ) {
            return Ok(contract_error_result(&error, &trace).into());
        }
        let result = protocol::with_trace(trace.clone(), self.call_tool_scoped(request, context)).await?;
        Ok(match result {
            CallToolResponse::Complete(result) => with_execution_result(result, &trace, None).into(),
            other => other,
        })
    }
}

fn fresh_trace() -> protocol::TraceContext {
    let id = uuid::Uuid::new_v4().to_string();
    protocol::TraceContext {
        trace_id: id.clone(),
        operation_id: id,
        span_id: uuid::Uuid::new_v4().to_string(),
        ..Default::default()
    }
}

impl McpServer {
    async fn call_tool_scoped(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // an idle server holds nothing (an update can go ahead between calls); a call holds the lease to its end
        let _lease = match self.lease {
            Some(take) => hold(take).await,
            None => None,
        };
        let token = request_token(&context);
        if !self.task && token.is_none() {
            return self.call_tool_cancellable(request, &context).await;
        }
        // every request of this call goes out with the HTTP request's token (over stdio: the process's)
        protocol::as_task(token, None, self.call_tool_in_task(request, context)).await
    }
    /// [`ServerHandler::call_tool`] for a task's agent
    async fn call_tool_in_task(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // working for a task: the daemon holds or refuses the calls; announce each so the page shows the tool
        let name = request.name.clone();
        let args = request.arguments.clone().unwrap_or_default();
        let work = async {
            if request.name == task::CONFIRM_TOOL {
                if let Err(e) = check_args(&request.name, &args, &[], false) {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(e)]).into());
                }
                let r = match task::confirm(&self.socket, &args).await {
                    Ok(m) => CallToolResult::success(vec![ContentBlock::text(m)]),
                    Err(m) => CallToolResult::error(vec![ContentBlock::text(m)]),
                };
                return Ok(r.into());
            }
            match task::before(&self.socket, &request.name, &args).await {
                task::Before::Go(step) => {
                    let t0 = std::time::Instant::now();
                    let r = protocol::as_task(None, Some(step), self.call_tool_inner(request)).await;
                    if let Ok(CallToolResponse::Complete(c)) = &r {
                        let v = serde_json::to_value(c).unwrap_or_default();
                        task::after(&self.socket, step, &v, t0.elapsed().as_millis() as u64).await;
                    }
                    r
                }
                task::Before::Refuse(m) => {
                    Ok(input_error(m, &name, Delivery::NotSent, Some(FailureStage::Preflight)).into())
                }
            }
        };
        tokio::select! {
            r = work => r,
            _ = context.ct.cancelled() => Ok(input_error(ictl_l10n::tr!("调用已取消", "Call cancelled"), &name, Delivery::Unknown, None).into()),
        }
    }

    async fn call_tool_cancellable(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // rmcp 收到取消通知只是置这个令牌，不会中止处理：自己停下。丢掉进行中的调用会断开到守护进程的连接，
        // 守护进程那边还在排队的请求随之放弃（protocol::call），phone_batch 剩下的步骤也不再执行
        let name = request.name.clone();
        tokio::select! {
            r = self.call_tool_inner(request) => r,
            _ = context.ct.cancelled() => Ok(input_error(ictl_l10n::tr!("调用已取消", "Call cancelled"), &name, Delivery::Unknown, None).into()),
        }
    }

    pub(crate) async fn call_tool_inner(&self, request: CallToolRequestParams) -> Result<CallToolResponse, ErrorData> {
        let mut request = request;
        canonicalize_tool_call(&mut request.name, request.arguments.get_or_insert_default());
        let trace = protocol::current_trace().unwrap_or_else(fresh_trace);
        if let Err(error) = contract::convert_tool_call(
            &request.name,
            &request.arguments.clone().unwrap_or_default(),
            &contract::ParseContext::new(protocol::ArgPolicy::Compatible, contract::TrustPolicy::Local),
        ) {
            return Ok(contract_error_result(&error, &trace).into());
        }
        let result = protocol::with_trace(trace.clone(), self.execute_tool_inner(request)).await?;
        Ok(match result {
            CallToolResponse::Complete(result) => with_execution_result(result, &trace, None).into(),
            other => other,
        })
    }

    async fn execute_tool_inner(&self, request: CallToolRequestParams) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        if let Err(e) = check_args(&request.name, &args, &[], true) {
            return Ok(input_error(e, &request.name, Delivery::NotSent, Some(FailureStage::Preflight)).into());
        }
        let then = match parse_then(&args) {
            Ok(t) => t,
            Err(e) => return Ok(input_error(e, &request.name, Delivery::NotSent, Some(FailureStage::Preflight)).into()),
        };
        if request.name == "phone_batch" {
            return Ok(self.batch(&args, then).await.into());
        }
        if DEV_TOOLS.contains(&&*request.name) && !dev_tools_enabled() {
            let name = &request.name;
            return Ok(to_result(Response::error(ictl_l10n::trf!(
                "{name} 是开发者工具,要先设 PHONE_USE_DEV_TOOLS=1",
                "{name} is a developer tool; set PHONE_USE_DEV_TOOLS=1 first"
            )))
            .into());
        }
        let req = match to_request(&request.name, &args) {
            Ok(r) => r,
            Err(e) => return Ok(input_error(e, &request.name, Delivery::NotSent, Some(FailureStage::Preflight)).into()),
        };
        // then 只对操作类工具有意义；看界面的工具本身就是返回界面
        // A single input and its readbacks must all apply to the same device. Tasks already pin theirs.
        let udid = if req.reports_delivery() && !matches!(req, Request::SelectDevice { .. }) && !protocol::in_task() {
            match self.controlled_udid().await {
                Ok(id) => Some(id),
                Err((message, stage)) => {
                    return Ok(input_error(message, &request.name, Delivery::NotSent, Some(stage)).into());
                }
            }
        } else {
            None
        };
        let resp = self.call_on(&req, udid.as_deref()).await;
        let expect_udid = udid.as_deref();
        Ok(finish_response(&req, resp, then, true, expect_udid, |read| async move {
            self.call_on(&read, expect_udid).await
        })
        .await
        .into())
    }

    async fn call(&self, req: &Request) -> Response {
        self.call_on(req, None).await
    }

    /// `expect_udid`：守护进程正在控制的不是这台就不执行（见 [`protocol::EXPECT_UDID`]）
    async fn call_on(&self, req: &Request, expect_udid: Option<&str>) -> Response {
        // 守护进程正忙（例如在自动解锁）时会排队；最多等 150 秒，免得 agent 一直挂着。An install uploads the package and
        // can take several minutes on its own
        let wait = if matches!(req, Request::InstallApp { .. }) { 660 } else { 150 };
        // in a task the daemon holds calls while the user has paused or taken over, as long as that takes
        let wait = (!protocol::in_task()).then(|| Duration::from_secs(wait));
        protocol::exchange_on(&self.socket, req, wait, expect_udid, None, None).await.unwrap_or_else(|e| {
            let reason = e.source;
            let message = if e.failure.stage == FailureStage::Connect {
                ictl_l10n::trf!(
                    "连不上守护进程({}):{reason};确认守护进程在运行(phone-use status)",
                    "Can't reach the daemon ({}): {reason}; make sure the daemon is running (phone-use status)",
                    self.socket.display()
                )
            } else {
                ictl_l10n::trf!("守护进程请求失败: {reason}", "Daemon request failed: {reason}")
            };
            Response::error(message).with_failure(e.failure.delivery, e.failure.stage)
        })
    }

    /// 操作完成后：按 then 等界面稳定，再附上元素列表或截图（等稳定时顺带提醒弹窗）。
    /// Complete an action through the same result contract as the remote gateway.
    async fn finish(
        &self,
        text: String,
        failed: bool,
        opts: ThenOpts,
        alert_check: bool,
        settle: bool,
        input: Option<InputResult<'_>>,
    ) -> CallToolResult {
        let udid = input.as_ref().and_then(|i| i.udid);
        finish_action(text, failed, opts, alert_check, settle, input, None, |req| async move {
            self.call_on(&req, udid).await
        })
        .await
    }

    /// The cached daemon snapshot includes device.udid on older daemons as well.
    async fn controlled_udid(&self) -> Result<String, (String, FailureStage)> {
        match self.call(&Request::Daemon).await {
            Response::Text { text, .. } => {
                if let Ok(snapshot) = serde_json::from_str::<Value>(&text)
                    && let Some(id) = snapshot["device"]["udid"].as_str().filter(|id| !id.is_empty())
                {
                    return Ok(id.to_owned());
                }
            }
            Response::Error { message, failure, .. } => {
                return Err((message, failure.map_or(FailureStage::Preflight, |f| f.stage)));
            }
            Response::Image { .. } => {}
        }
        Err((
            ictl_l10n::tr!(
                "无法确定当前控制的设备，操作未执行",
                "Cannot identify the controlled device; action not sent"
            )
            .into(),
            FailureStage::Preflight,
        ))
    }

    /// 按顺序执行；某一步出错就停，说明是第几步、后面几步没执行。出错时也按 then 附上当前界面，方便看停在哪
    async fn batch(&self, args: &Map<String, Value>, then: ThenOpts) -> CallToolResult {
        let steps = match batch_steps(args) {
            Ok(s) => s,
            Err(e) => return to_result(Response::error(e)),
        };
        let total = steps.len();
        // 每一步都要求还是开始时控制的那台：自动选设备时拔掉它会改控另一台，剩下的步骤不能落到那台上
        let udid = self.controlled_udid().await.ok();
        let mut delivery = BatchDelivery::default();
        let mut lines = Vec::new();
        // 最后一步是不是需要查弹窗的操作
        let mut check = false;
        for (i, step) in steps.into_iter().enumerate() {
            let n = i + 1;
            match step {
                Step::Wait(d) => {
                    tokio::time::sleep(d).await;
                    lines.push(ictl_l10n::trf!("{n}. wait → 等了 {} 秒", "{n}. wait → waited {} s", d.as_secs_f64()));
                }
                Step::Request { tool, req } => {
                    let response = self.call_on(&req, udid.as_deref()).await;
                    delivery.record(&req, &response);
                    match response {
                        // 按名字没点到（toolkit 兼容：单独调用时是普通结果）在批量里要停下：后面的步骤都建立在它点中的前提上
                        Response::Text { text, outcome, .. } if tool == "phone_tap_element" && tap_missed(outcome) => {
                            lines.push(format!("{n}. {tool} → {text}"));
                            if n < total {
                                lines.push(ictl_l10n::trf!(
                                    "第 {n} 步没点到,后面 {} 步没有执行",
                                    "Step {n} tapped nothing, the remaining {} step(s) didn't run",
                                    total - n
                                ));
                            }
                            return delivery.finish(self.finish(lines.join("\n"), true, then, false, true, None).await);
                        }
                        Response::Text { text, outcome, .. } => {
                            check = wants_alert_check(&req) && !outcome.is_some_and(|o| o.alert_reported);
                            lines.push(format!("{n}. {tool} → {text}"));
                        }
                        Response::Image { caption, .. } => lines.push(format!("{n}. {tool} → {caption}")),
                        Response::Error { message, .. } => {
                            lines.push(ictl_l10n::trf!(
                                "{n}. {tool} → 出错:{message}",
                                "{n}. {tool} → error: {message}"
                            ));
                            if n < total {
                                lines.push(ictl_l10n::trf!(
                                    "第 {n} 步出错,后面 {} 步没有执行",
                                    "Step {n} failed, the remaining {} step(s) didn't run",
                                    total - n
                                ));
                            }
                            return delivery.finish(self.finish(lines.join("\n"), true, then, true, true, None).await);
                        }
                    }
                }
            }
        }
        delivery.finish(self.finish(lines.join("\n"), false, then, check, true, None).await)
    }
}

/// 在 stdin/stdout 上运行 MCP 服务直到客户端断开
/// The MCP server on stdin/stdout. `lease` is taken for each tool call, not for the life of the process: agents keep
/// this process running for hours, and an update has to wait only for calls under way
/// `task_token`: the task to work for, given by the caller; without it the environment's
/// ([`crate::task::join_from_env`])
pub async fn serve_stdio(socket: PathBuf, lease: Option<Lease>, task_token: Option<String>) -> anyhow::Result<()> {
    let task = match task_token {
        Some(t) => {
            protocol::join_task(t.trim());
            true
        }
        None => task::join_from_env(),
    };
    let running = McpServer { socket, task, lease }.serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
