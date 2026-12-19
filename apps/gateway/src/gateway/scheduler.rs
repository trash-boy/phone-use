//! Session admission, command deduplication, serial execution, and delivery receipts.
use super::*;
use phone_use_execution::control::ControlPhase;

pub(super) enum CommandOrigin<'a> {
    Manual { human_authorized: bool, original: Option<crate::control::InputIntent> },
    Task(&'a crate::control::TaskLease, crate::tasks::StepDispatch),
}

fn unavailable_control() -> ApiError {
    ApiError::new(409, "Control unavailable; take a fresh observation before input; reconcile if executor stop or contact release is unknown")
        .preflight(phone_use_protocol::ErrorCode::OperationNeedsReconciliation)
}

fn queue_full() -> ApiError {
    ApiError::new(429, "Command queue full").preflight(phone_use_protocol::ErrorCode::ControlBusy)
}

impl Session {
    pub(super) async fn wait_result(
        &self,
        mut result: watch::Receiver<Option<Result<Output>>>,
        cancel: CancellationToken,
    ) -> Result<Output> {
        loop {
            if let Some(value) = result.borrow().clone() {
                return value;
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(ApiError::new(410, "Session closed")),
                _ = cancel.cancelled() => return Err(ApiError::new(409, "Request cancelled; sent action is not retried")),
                changed = result.changed() => {
                    if changed.is_err() { return Err(ApiError::unavailable("Operation unavailable")); }
                }
            }
        }
    }
    /// Queues a job, or joins an identical shared read that has not finished yet.
    /// Shared I/O belongs to the session; each waiter retains its own admission until it stops waiting.
    pub(super) async fn enqueue(&self, mut job: Job) -> Result<(JobResult, Option<crate::control::Admission>)> {
        let key = job.request.shared_key();
        // Admission and the sharing boundary must be ordered by the same lock. A
        // non-shareable job (including every input) ends the current read group
        // *on successful enqueue*, not when the worker eventually dispatches it.
        // Existing waiters still own their receivers and finish normally.
        let mut shared = self.shared_reads.lock().await;
        let Some(key) = key else {
            let result = job.result.clone();
            self.jobs.try_send(job).map_err(|_| queue_full())?;
            shared.clear();
            return Ok((result, None));
        };
        if job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
            return Err(
                ApiError::new(409, "Read admission revoked").preflight(phone_use_protocol::ErrorCode::LeaseRevoked)
            );
        }
        let waiter_admission = job.admission.take();
        if let Some(existing) = shared.get(&key)
            && existing.result.borrow().is_none()
        {
            let mut links = existing.links.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(owner) = links.first() {
                eprintln!(
                    "event=shared_read_waiter trace={} operation={} io_trace={} shared=true io_accounting=owned device_requests=0",
                    job.trace.context.trace_id, job.trace.context.operation_id, owner.trace_id
                );
            }
            links.push(job.trace.context.clone());
            if let JobRequest::Command(_, CommandSource::Task(step)) = &job.request {
                step.follow_read(&existing.receipt);
            }
            return Ok((existing.result.clone(), waiter_admission));
        }
        // A shared read outlives any one waiter's cancellation; each waiter still stops waiting on its own.
        job.cancel = self.cancel.clone();
        let receipt = crate::tasks::ReadReply::default();
        if let JobRequest::Command(_, source) = &mut job.request {
            if let CommandSource::Task(step) = source {
                step.follow_read(&receipt);
            }
            *source = CommandSource::Shared(receipt.clone());
        }
        let result = job.result.clone();
        let links = job.links.clone();
        links.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(job.trace.context.clone());
        self.jobs.try_send(job).map_err(|_| queue_full())?;
        shared.insert(key, SharedRead { result: result.clone(), links, receipt });
        Ok((result, waiter_admission))
    }
    pub async fn run_command(&self, input: Value, cancel: CancellationToken) -> Result<Value> {
        self.run_command_at(
            input,
            cancel,
            Instant::now(),
            phone_use_protocol::ActionDeadline::admit()
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?,
        )
        .await
    }
    pub(super) async fn run_command_at(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: phone_use_protocol::ActionDeadline,
    ) -> Result<Value> {
        self.run_command_admitted(input, cancel, entered, deadline, self.manual_origin(false)).await
    }
    pub(crate) async fn run_task_command(
        &self,
        input: Value,
        step: crate::tasks::StepDispatch,
        lease: &crate::control::TaskLease,
    ) -> Result<Value> {
        let entered = Instant::now();
        let deadline = phone_use_protocol::ActionDeadline::admit()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.run_command_admitted(input, step.cancel.clone(), entered, deadline, CommandOrigin::Task(lease, step)).await
    }
    #[cfg(test)]
    pub(crate) fn approval_token_for_test(&self) -> &str {
        &self.approval_token
    }
    #[cfg(test)]
    pub(crate) fn control_lease(&self) -> Option<phone_use_execution::control::ControlLease> {
        self.control.fence().lease(phone_use_execution::control::Owner::Actor).ok()
    }
    pub(super) fn manual_admission(&self) -> Result<crate::control::Admission> {
        self.control.manual().map_err(ApiError::from).inspect_err(|_| {
            eprintln!(
                "{} event=control_rejected session={} namespace={} category=control_busy stage=manual_admission",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace
            );
        })
    }
    /// Control for a task. Commands already admitted — the page's live preview polls screenshots one after another,
    /// an MCP client may be mid-call — are waited for (up to [`TASK_ADMISSION_WAIT`]) rather than refused; new ones
    /// are refused meanwhile, and previews show the cached frame. Another task owning the session is refused at once
    pub(crate) async fn claim_task(&self) -> Result<crate::control::TaskLease> {
        let lease = self.control.task_after(TASK_ADMISSION_WAIT).await.inspect_err(|_| {
            eprintln!(
                "{} event=control_rejected session={} namespace={} category=control_busy stage=task_admission",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace
            );
        })?;
        if self.node_lease.load(Ordering::Acquire) {
            let node = self.controller.get().ok_or_else(|| ApiError::unavailable("Node not connected"))?;
            crate::control::bind_node(lease, node.clone()).await
        } else {
            Ok(lease)
        }
    }
    /// Bind potential writes before reading the body. This takes no manual
    /// permit, so a slow upload cannot keep the device occupied. A read may
    /// still proceed without a write grant, including during recovery.
    pub(super) fn manual_origin(&self, human_authorized: bool) -> CommandOrigin<'static> {
        let original = self.control.input_intent(!human_authorized);
        CommandOrigin::Manual { human_authorized, original }
    }
    pub(super) async fn run_command_admitted(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: phone_use_protocol::ActionDeadline,
        origin: CommandOrigin<'_>,
    ) -> Result<Value> {
        if device_uid(self.device.platform, input["deviceId"].as_str().unwrap_or("")).ok().as_deref()
            != Some(self.device.serial_number.as_str())
        {
            return Err(ApiError::new(409, "Device identity mismatch"));
        }
        let request_id = input["requestId"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
            })
            .ok_or_else(|| ApiError::new(400, "Invalid requestId"))?;
        let (typed, request) =
            parse_command(input["tool"].as_str().unwrap_or(""), input.get("args").unwrap_or(&json!({})))?;
        if self.device.platform == Platform::Ios && request["op"] == "press_button" && request["button"] == "back" {
            return Err(ApiError::new(400, "Back is supported on Android only"));
        }
        if mcp_changes_device(&typed)
            && !matches!(origin, CommandOrigin::Manual { human_authorized: true, .. })
            && self.control.fence().snapshot().phase == ControlPhase::HumanOwned
        {
            return Err(ApiError::new(
                403,
                "Human control credentials required; execution token cannot act as the human owner",
            ));
        }
        let deadline = typed.requires_control().then_some(deadline);
        let fingerprint = request.to_string();
        let mut commands = self.commands.lock().await;
        let trace = crate::mcp::CallTrace::capture();
        let (receiver, trace, _admission) = if let Some(entry) = commands.cached.get(request_id) {
            if entry.fingerprint != fingerprint {
                return Err(ApiError::new(409, "requestId already used for another command"));
            }
            (entry.result.subscribe(), entry.trace.clone(), None)
        } else {
            let key = commands.used.prepare(request_id, self.limits.command_ids).await?;
            // Reserve a candidate while holding the command lock, but only
            // evict it when this command has actually been accepted.
            let eviction = if commands.cached.len() >= self.limits.replies {
                Some(
                    commands
                        .order
                        .iter()
                        .position(|id| commands.cached.get(id).is_some_and(|entry| entry.result.borrow().is_some()))
                        .ok_or_else(queue_full)?,
                )
            } else {
                None
            };
            let (admission, source) = match origin {
                CommandOrigin::Task(lease, step) => (Some(self.control.task_job(lease)?), CommandSource::Task(step)),
                CommandOrigin::Manual { human_authorized, original } => {
                    let permit =
                        typed.requires_control().then(|| self.control.manual_for(!human_authorized)).transpose()?;
                    // Check after admission so neither body I/O nor time spent
                    // waiting on the command ledger can renew a stale grant.
                    if mcp_changes_device(&typed)
                        && !original
                            .as_ref()
                            .zip(permit.as_ref())
                            .is_some_and(|(intent, admission)| intent.valid_for(admission))
                    {
                        return Err(unavailable_control());
                    }
                    (permit, CommandSource::Manual)
                }
            };
            let (sender, waiter_admission) = self
                .enqueue(Job {
                    links: Default::default(),
                    trace: trace.clone(),
                    request: JobRequest::Command(request, source),
                    result: watch::channel(None).0,
                    cancel: cancel.clone(),
                    queued_at: entered,
                    deadline,
                    admission,
                })
                .await?;
            let receiver = sender.subscribe();
            if let Some(index) = eviction {
                let expired = commands.order.remove(index).expect("locked command cache position");
                commands.cached.remove(&expired);
            }
            commands.used.record(key);
            commands.order.push_back(request_id.to_owned());
            commands
                .cached
                .insert(request_id.to_owned(), CachedCommand { fingerprint, result: sender, trace: trace.clone() });
            (receiver, trace, waiter_admission)
        };
        drop(commands);
        self.wait_result(receiver, cancel).await.map(|mut output| {
            if output.value.is_object() {
                output.value["operationId"] = json!(trace.context.operation_id);
                output.value["trace"] = json!(trace.context);
                if let Some(error) = output.value.get_mut("error").filter(|e| e.is_object()) {
                    error["operationId"] = json!(trace.context.operation_id);
                    error["traceId"] = json!(trace.context.trace_id);
                }
            }
            output.value
        })
    }
    pub(super) async fn work(self: Arc<Self>, mut jobs: mpsc::Receiver<Job>) {
        loop {
            let job = tokio::select! {biased;_=self.cancel.cancelled()=>break,job=jobs.recv()=>match job{Some(j)=>j,None=>break}};
            let typed = match &job.request {
                JobRequest::Command(v, _) => serde_json::from_value::<phone_use_protocol::Request>(v.clone()).ok(),
                _ => None,
            };
            let queue_ms = job.queued_at.elapsed().as_millis() as u64;
            let mut result =
                if job.cancel.is_cancelled() || job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
                    Err(ApiError::new(409, "Request cancelled; sent action is not retried").with_execution(
                        phone_use_protocol::ExecutionError::new(
                            phone_use_protocol::ErrorCode::Cancelled,
                            phone_use_protocol::Delivery::NotSent,
                            phone_use_protocol::FailureStage::Preflight,
                            job.trace.context.clone(),
                        ),
                    ))
                } else {
                    crate::mcp::CALL_TRACE
                        .scope(
                            job.trace.clone(),
                            self.execute_bound(
                                job.request,
                                job.cancel,
                                job.deadline,
                                job.queued_at,
                                job.admission.as_ref().and_then(|a| a.lease().cloned()),
                            ),
                        )
                        .await
                };
            if let Ok(Output { value, .. }) = &mut result
                && value.is_object()
            {
                value["timings"]["queueMs"] = json!(queue_ms);
                value["trace"] = json!(job.trace.context);
                let links = job.links.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if links.len() > 1 {
                    value["traceLinks"] = json!(
                        links
                            .iter()
                            .enumerate()
                            .map(|(index, context)| {
                                let mut link = json!(context);
                                link["shared"] = json!(true);
                                link["role"] = json!(if index == 0 { "owner" } else { "waiter" });
                                link["ioTraceId"] = json!(job.trace.context.trace_id);
                                link
                            })
                            .collect::<Vec<_>>()
                    );
                }
                value["operationId"] = json!(job.trace.context.operation_id);
                if let Some(request) = typed
                    && let Ok(response) = serde_json::from_value::<phone_use_protocol::Response>(value.clone())
                {
                    let facts =
                        phone_use_protocol::ExecutionResponse::new(response, &request, job.trace.context.clone());
                    // Distinguish an explicit unknown receipt from the conservative
                    // fallback synthesized for legacy replies without delivery facts.
                    value.as_object_mut().unwrap().remove("deliveryInferred");
                    let reported = phone_use_protocol::DeliveryFacts::reported(value);
                    if facts.delivery == phone_use_protocol::Delivery::Unknown && reported.primary.is_none() {
                        value["deliveryInferred"] = json!(true);
                    }
                    value["delivery"] = json!(reported.primary.unwrap_or(facts.delivery));
                    if value.get("error").is_none()
                        && let Some(error) = facts.error
                    {
                        value["error"] = json!(error);
                    }
                }
            }
            let result = result.map_err(|error| {
                if error.execution.is_some() {
                    error
                } else {
                    error.with_execution(phone_use_protocol::ExecutionError::legacy_error_adapter(
                        None,
                        job.trace.context.clone(),
                    ))
                }
            });
            eprintln!(
                "event=execution_job trace={} operation={} queue_ms={queue_ms} ok={}",
                job.trace.context.trace_id,
                job.trace.context.operation_id,
                result.is_ok()
            );
            job.result.send_replace(Some(result));
            self.shared_reads.lock().await.retain(|_, read| read.result.borrow().is_none());
        }
        while let Ok(job) = jobs.try_recv() {
            job.result.send_replace(Some(Err(ApiError::new(410, "Session closed").with_execution(
                phone_use_protocol::ExecutionError::new(
                    phone_use_protocol::ErrorCode::DeviceDisconnected,
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_protocol::FailureStage::Preflight,
                    job.trace.context.clone(),
                ),
            ))));
        }
        self.shared_reads.lock().await.clear();
    }
    fn check_deadline(
        &self,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
        stage: &str,
    ) -> Result<()> {
        if deadline.is_some_and(|deadline| {
            entered.elapsed() >= phone_use_protocol::ACTION_LIFETIME || deadline.expired().unwrap_or(true)
        }) {
            eprintln!(
                "{} event=action_rejected session={} namespace={} category=expired stage={stage} queue_age_ms={} budget_ms=30000",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace,
                entered.elapsed().as_millis()
            );
            return Err(ApiError::new(409, "Action expired before dispatch; request was not sent").with_execution(
                phone_use_protocol::ExecutionError::new(
                    phone_use_protocol::ErrorCode::DeadlineExceeded,
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_protocol::FailureStage::Preflight,
                    crate::mcp::CallTrace::capture().context.clone(),
                ),
            ));
        }
        Ok(())
    }
    #[cfg(test)]
    pub(super) async fn execute(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
    ) -> Result<Output> {
        let lease = self
            .control
            .fence()
            .lease(if self.control.fence().snapshot().phase == phone_use_execution::control::ControlPhase::HumanOwned {
                phone_use_execution::control::Owner::Human
            } else {
                phone_use_execution::control::Owner::Actor
            })
            .ok();
        self.execute_bound(request, cancel, deadline, entered, lease).await
    }
    pub(super) async fn execute_bound(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
        lease: Option<phone_use_execution::control::ControlLease>,
    ) -> Result<Output> {
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let typed = match &request {
            JobRequest::Command(value, _) => serde_json::from_value::<phone_use_protocol::Request>(value.clone()).ok(),
            _ => None,
        };
        let changes = typed.as_ref().is_some_and(mcp_changes_device);
        let lease = lease.filter(|_| typed.as_ref().is_none_or(phone_use_protocol::Request::requires_control));
        let flight = match lease.as_ref().filter(|_| changes) {
            Some(lease) => self.control.fence().start(lease).ok(),
            None => None,
        };
        if changes && flight.is_none() {
            if matches!(request, JobRequest::Command(_, CommandSource::Manual | CommandSource::Task(_))) {
                return Err(unavailable_control());
            }
            return Ok(Output::value(
                serde_json::to_value(
                    phone_use_protocol::Response::error("Stale or unavailable control fence; input not sent")
                        .with_failure(
                            phone_use_protocol::Delivery::NotSent,
                            phone_use_protocol::FailureStage::Preflight,
                        ),
                )
                .unwrap(),
            ));
        }
        // MCP observations are credited by the receiving caller, never by the
        // worker: a cancelled or dropped waiter may never consume its result.
        let mcp = matches!(&request, JobRequest::Command(_, CommandSource::Mcp));
        let cached_preview = matches!(&request, JobRequest::Preview) && self.control.task_owned();
        let observation = self.control.fence().observation();
        let mut dispatch = crate::browser::Dispatch { deadline, lease, ..Default::default() };
        let mut result = self.execute_inner(request, cancel.clone(), entered, &mut dispatch).await;
        if let Some(flight) = flight {
            if !dispatch.sent {
                flight.finish(
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_execution::control::ContactRelease::NotNeeded,
                );
                if let Err(error) = &mut result
                    && error.execution.is_none()
                {
                    let (code, status, message) = if deadline.is_some_and(|d| d.expired().unwrap_or(true)) {
                        (
                            phone_use_protocol::ErrorCode::DeadlineExceeded,
                            409,
                            "Action expired before dispatch; request was not sent",
                        )
                    } else if cancel.is_cancelled() {
                        (
                            phone_use_protocol::ErrorCode::Cancelled,
                            409,
                            "Cancelled before dispatch; request was not sent",
                        )
                    } else if dispatch.lease.as_ref().is_some_and(|lease| lease.check().is_err()) {
                        (
                            phone_use_protocol::ErrorCode::LeaseRevoked,
                            409,
                            "Control revoked before dispatch; request was not sent",
                        )
                    } else {
                        (
                            phone_use_protocol::ErrorCode::DeviceDisconnected,
                            error.status,
                            "Device not available before dispatch; request was not sent",
                        )
                    };
                    *error = ApiError::new(status, message).with_execution(phone_use_protocol::ExecutionError::new(
                        code,
                        phone_use_protocol::Delivery::NotSent,
                        phone_use_protocol::FailureStage::Preflight,
                        crate::mcp::CallTrace::capture().context.clone(),
                    ));
                }
            } else if let Ok(output) = &result
                && let Some(typed) = &typed
                && let Ok(response) = serde_json::from_value::<phone_use_protocol::Response>(output.value.clone())
            {
                let (delivery, release) = phone_use_execution::control::response_facts(typed, &response);
                flight.finish(delivery, release);
            }
            // Lost/malformed receipts after dispatch deliberately drop the flight as Unknown.
        }
        if !mcp
            && !changes
            && !cached_preview
            && self.mcp_activity.needs_reobserve().await
            && let Ok(out) = &result
            && self.valid_observation(typed.as_ref(), &out.value).await
        {
            self.mcp_activity.observed_elsewhere(observation).await;
        }
        result
    }
    async fn execute_inner(
        &self,
        mut request: JobRequest,
        cancel: CancellationToken,
        entered: Instant,
        dispatch: &mut crate::browser::Dispatch,
    ) -> Result<Output> {
        let deadline = dispatch.deadline;
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let observe = matches!(request, JobRequest::Observe { .. });
        let include_elements = matches!(request, JobRequest::Observe { include_elements: true, .. });
        if matches!(request, JobRequest::Preview) && self.control.task_owned() {
            return Ok(Output::value(self.cached_preview().await));
        }
        let status_read = matches!(&request, JobRequest::Command(value, _) if matches!(value["op"].as_str(), Some("status" | "daemon")));
        // Recovery status reads bypass current backend health only after the browser's first Ready.
        // Connecting/pairing still waits for the explicit browser readiness event.
        let controller = if status_read
            && !self.cancel.is_cancelled()
            && self.controller.get().is_some_and(|controller| controller.state().was_ready)
        {
            self.controller.get().ok_or_else(|| ApiError::unavailable("Device relay is not connected"))
        } else {
            self.ready().await
        };
        self.check_deadline(deadline, entered, "gateway_ready")?;
        let controller = controller?;
        let command = match &request {
            JobRequest::Command(value, _) => serde_json::from_value::<phone_use_protocol::Request>(value.clone()).ok(),
            _ => None,
        };
        let changes = command.as_ref().is_some_and(mcp_changes_device);
        if !changes && self.control.fence().snapshot().phase != phone_use_execution::control::ControlPhase::ActorOwned {
            dispatch.lease = None;
        }
        dispatch.input_blocked = dispatch.lease.is_none();
        dispatch.frame_guard = match &mut request {
            JobRequest::Observe { frame_guard: Some(guard), include_elements } => {
                dispatch.app_check = guard.app_check.take();
                if *include_elements {
                    dispatch.early_image = guard.image.take();
                }
                Some(guard.id)
            }
            JobRequest::Command(_, CommandSource::Task(step)) => step.frame_guard,
            _ => None,
        };
        let guarded = dispatch.frame_guard.is_some();
        match &request {
            JobRequest::Command(_, CommandSource::Task(step)) if changes => dispatch.step = Some(step.clone()),
            JobRequest::Command(_, CommandSource::Task(step)) => {
                let read = crate::tasks::ReadReply::default();
                step.follow_read(&read);
                dispatch.read = Some(read);
            }
            JobRequest::Command(_, CommandSource::Shared(read)) => dispatch.read = Some(read.clone()),
            _ => {}
        }
        let native = move |r| controller.request_with_fence(r, self.limits.device_timeout, cancel, dispatch);
        if let JobRequest::Command(request, source) = request {
            let mcp = matches!(source, CommandSource::Mcp);
            if mcp
                && changes
                && let Some(message) = self.mcp_activity.action_blocked().await
            {
                return Ok(Output::value(
                    serde_json::to_value(phone_use_protocol::Response::error(message).with_failure(
                        phone_use_protocol::Delivery::NotSent,
                        phone_use_protocol::FailureStage::Preflight,
                    ))
                    .unwrap(),
                ));
            }
            // A pure status read cannot change the displayed pixels. Preserve
            // invalidation for inputs and reads which may implicitly unlock.
            if command.as_ref().is_none_or(phone_use_protocol::Request::requires_control)
                && let Some(frame) = self.latest_screen.lock().await.as_mut()
            {
                frame.fresh = false;
            }
            let result = native(request.clone()).await.map_err(native_error)?;
            // Publish full-screen captures inside the serial worker, before notifying
            // the MCP waiter. A late caller must never resurrect a pre-input frame.
            if mcp && request["op"] == "screenshot" && request["region"].is_null() && result["kind"] == "image" {
                let preview = json!({
                    "imageBase64": result["jpeg_base64"], "caption": result["caption"],
                    "coordinateMapping": coordinate_mapping(&result), "elementsText": "",
                    "deviceId": self.device.serial_number, "capturedAt": chrono::Utc::now().to_rfc3339(),
                });
                let jpeg = crate::model::decode_image(&preview);
                self.cache_screen(preview, jpeg).await;
            }
            return Ok(Output::value(result));
        }
        let capture = Instant::now();
        let mut result = if observe {
            let response = native(json!({"op":"observe","limit":if include_elements { 80 } else { 0 },"snapshot_timeout_ms":if include_elements { 1000 } else { 0 }}))
                .await
                .map_err(|_| ApiError::unavailable(if guarded { "WebUSB frame guard unavailable" } else { "WDA observation unavailable" }))?;
            if response["kind"] != "text" {
                if crate::error::recoverable_wda_error(response["message"].as_str().unwrap_or("")) {
                    return Err(ApiError::unavailable("WDA observation unavailable"));
                }
                return Err(ApiError::unavailable(if guarded {
                    "WebUSB frame guard could not verify the screen or foreground app"
                } else {
                    "Observation unavailable"
                }));
            }
            let value: Value = serde_json::from_str(response["text"].as_str().unwrap_or(""))
                .map_err(|_| ApiError::unavailable("Invalid native observation"))?;
            if value["deviceId"] != self.device.serial_number
                || !value["imageBase64"].is_string()
                || !value["caption"].is_string()
            {
                return Err(ApiError::unavailable("Invalid native observation identity or image"));
            }
            value
        } else {
            let image = native(json!({"op":"screenshot","region":null}))
                .await
                .map_err(|_| ApiError::unavailable("暂时无法读取设备截图，请稍后刷新画面。"))?;
            if image["kind"] != "image" {
                return Err(ApiError::unavailable("Screenshot unavailable"));
            }
            json!({"imageBase64":image["jpeg_base64"],"caption":image["caption"],"coordinateMapping":coordinate_mapping(&image),"elementsText":"","deviceId":self.device.serial_number,
                "timings":{"screenshotMs":capture.elapsed().as_millis() as u64}})
        };
        result["capturedAt"] = json!(chrono::Utc::now().to_rfc3339());
        // Decoded once here; the task loop, OCR and the binary screen route reuse these bytes.
        let jpeg = crate::model::decode_image(&result);
        let mut preview = result.clone();
        preview["elementsText"] = json!("");
        preview.as_object_mut().unwrap().remove("elementsError");
        let revision = self.cache_screen(preview, jpeg.clone()).await;
        if !observe {
            // Stamp the exact capture, not whichever frame is current when the waiter wakes.
            result["frameRevision"] = json!(revision);
            result["frameETag"] = json!(CapturedScreen::etag(revision, true));
        }
        Ok(Output { value: result, jpeg })
    }
}
