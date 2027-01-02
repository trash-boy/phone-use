//! Bridge the one device controlled by a local daemon to an executor relay.
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use phone_use_daemon::protocol::{self, Request, Response};
use phone_use_relay::{Node, RelayBackend};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;

const POLL: Duration = Duration::from_secs(1);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct ControlledDevice {
    udid: String,
    name: String,
    product_type: String,
    // Route metadata belongs to the snapshot, never the HELLO identity.
    #[serde(skip)]
    transport: Option<protocol::TransportKind>,
}

impl ControlledDevice {
    fn identity(&self) -> Value {
        // Snapshots don't expose USB VID/PID. These stable interface identifiers satisfy the
        // relay identity contract; serialNumber, rather than VID/PID, identifies the phone.
        let (platform, vendor, product) = if self.udid.starts_with("android:") {
            ("android", 0x18d1, 0x4ee7)
        } else if self.udid.starts_with("harmony:") {
            ("harmony", 0x12d1, 0x107e)
        } else {
            ("ios", 0x05ac, 0x12a8)
        };
        let info = phone_use_ios_device::DeviceInfo { product_type: self.product_type.clone(), ..Default::default() };
        let model =
            if platform == "ios" { info.model_name().unwrap_or(&self.product_type) } else { &self.product_type };
        // The gateway displays productName; it doesn't read deviceName or model from HELLO.
        let label = match (self.name.is_empty(), model.is_empty() || model == self.name) {
            (true, _) => model.to_owned(),
            (false, true) => self.name.clone(),
            (false, false) => format!("{} ({model})", self.name),
        };
        let label: String = label
            .chars()
            .scan(0, |units, c| {
                *units += c.len_utf16();
                (*units <= 256).then_some(c)
            })
            .collect();
        json!({"platform": platform, "serialNumber": self.udid,
            "vendorId": vendor, "productId": product, "productName": label,
            "deviceName": self.name, "model": model})
    }
}

/// A daemon-issued credential and the connection that owns it. Draining events keeps
/// the daemon responsive even on long tasks. Dropping the backend abandons the lease.
struct LocalTask {
    token: String,
    events: tokio::task::JoinHandle<()>,
}

impl Drop for LocalTask {
    fn drop(&mut self) {
        self.events.abort();
    }
}

struct DaemonBackend {
    socket: PathBuf,
    device: ControlledDevice,
    allow_dev_tools: bool,
    task: Option<LocalTask>,
}

impl RelayBackend for DaemonBackend {
    fn identity(&self) -> Value {
        self.device.identity()
    }

    async fn handle(&mut self, request: Value) -> Response {
        self.handle_with(request, protocol::connect(&self.socket)).await
    }

    fn supports_task_lease(&self) -> bool {
        true
    }

    async fn task_lease(&mut self, active: bool) -> Response {
        if !active {
            if let Some(task) = self.task.take() {
                let finish = Request::TaskFinish { ok: true, summary: "Gateway lease released".into() };
                let call = protocol::call(&self.socket, &finish, Some(SNAPSHOT_TIMEOUT));
                // Even a timeout releases the lease by closing the event stream.
                if !matches!(protocol::as_task(Some(task.token.clone()), None, call).await, Ok(Response::Text { .. })) {
                    return preflight_error("Daemon did not confirm gateway lease release");
                }
            }
            return Response::text("released");
        }
        if self.task.is_some() {
            return preflight_error("Gateway already holds a daemon lease");
        }
        let open = async {
            let (opened, mut stream) = protocol::open_task_on(
                &self.socket,
                "Gateway device lease",
                "phone-use node",
                &[],
                Some(&self.device.udid),
            )
            .await
            .ok()?;
            // Older daemons may ignore expect_udid. Verify the bound identity before
            // forwarding anything because task admission pins requests to its own UDID.
            let first = stream.next().await?;
            if first.event != "task"
                || first.data["id"] != opened.id
                || first.data["udid"] != self.device.udid
                || opened.token.is_empty()
            {
                return None;
            }
            let events = tokio::spawn(async move {
                while let Some(event) = stream.next().await {
                    if event.event == "done" {
                        break;
                    }
                }
            });
            Some(LocalTask { token: opened.token, events })
        };
        let Ok(Some(task)) = tokio::time::timeout(SNAPSHOT_TIMEOUT, open).await else {
            return preflight_error("Daemon could not grant an exclusive lease for this device");
        };
        self.task = Some(task);
        Response::text("acquired")
    }
}

fn preflight_error(message: &str) -> Response {
    Response::error(message).with_failure(protocol::Delivery::NotSent, protocol::FailureStage::Preflight)
}

impl DaemonBackend {
    fn prepare(&self, json: Value) -> Result<(Request, Value), Response> {
        let request: Request = serde_json::from_value(json.clone())
            .map_err(|_| preflight_error(phone_use_l10n::tr!("网关节点请求无效", "Invalid gateway node request")))?;
        // Exhaustive on purpose: adding a protocol operation must include a security decision here.
        let allowed = match &request {
            Request::Status
            | Request::Screenshot { .. }
            | Request::Observe { .. }
            | Request::ListElements { .. }
            | Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::TapElement { .. }
            | Request::Swipe { .. }
            | Request::LongPress { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::PressButton { .. }
            | Request::Touch { .. }
            | Request::ListApps { .. }
            | Request::LaunchApp { .. }
            | Request::TerminateApp { .. }
            | Request::OpenUrl { .. }
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::ScrollCollect(..)
            | Request::Settle { .. }
            | Request::AlertCheck
            | Request::ListDevices => true,
            Request::InstallApp { .. }
            | Request::UninstallApp { .. }
            | Request::WebTargets
            | Request::WebEval { .. }
            | Request::AppLogs { .. }
            | Request::CrashReports { .. } => self.allow_dev_tools,
            Request::Resign { .. }
            | Request::AndroidUnlock { .. }
            | Request::UnlockReset
            | Request::UnlockResetDevice { .. }
            | Request::SetupStep { .. }
            | Request::WdaForward { .. }
            | Request::ScreenStream
            | Request::MjpegStream
            | Request::TaskOpen { .. }
            | Request::TaskEvents { .. }
            | Request::TaskList
            | Request::TaskControl { .. }
            | Request::TaskAgent
            | Request::TaskCheck
            | Request::TaskStep { .. }
            | Request::TaskStepDone { .. }
            | Request::TaskConfirm { .. }
            | Request::TaskNote { .. }
            | Request::TaskFinish { .. }
            | Request::SelectDevice { .. }
            | Request::PinCurrent { .. }
            | Request::Daemon
            | Request::WifiPair { .. }
            | Request::WifiIosPair { .. }
            | Request::WifiIosPin { .. }
            | Request::WifiIosList
            | Request::WifiPairQr { .. }
            | Request::WifiConnect { .. }
            | Request::WifiDisconnect { .. }
            | Request::WifiEnable { .. }
            | Request::WifiList
            | Request::Doctor => false,
        };
        if !allowed {
            return Err(preflight_error(phone_use_l10n::tr!(
                "不允许通过网关节点执行",
                "Not allowed through a gateway node"
            )));
        }
        // Re-serialize only protocol fields. Never pass caller task tokens, task identity,
        // view/admission overrides, or other extra keys to the trusted local socket.
        let mut forwarded = serde_json::to_value(&request)
            .map_err(|_| preflight_error(phone_use_l10n::tr!("网关节点请求无效", "Invalid gateway node request")))?;
        forwarded[protocol::EXPECT_UDID] = self.device.udid.clone().into();
        forwarded[protocol::CANCEL_ON_CLOSE] = true.into();
        forwarded[protocol::LANG] = phone_use_l10n::lang().code().into();
        forwarded[protocol::RELAY_INPUT_BLOCKED] = (json["relay_input_blocked"] == true).into();
        if let Some(task) = &self.task {
            if task.events.is_finished() {
                return Err(preflight_error("Gateway daemon lease ended"));
            }
            forwarded[protocol::TASK] = task.token.clone().into();
        }
        // The relay supplies a duration, never its host's monotonic clock. Start the local
        // deadline before connecting so that socket and daemon queue delays count too.
        if let Some(remaining) = json.get("relay_remaining_ms") {
            let ms = remaining
                .as_u64()
                .filter(|ms| *ms > 0)
                .ok_or_else(|| preflight_error("Action expired before daemon dispatch"))?;
            let now = protocol::monotonic_ns().map_err(|_| preflight_error("Action clock unavailable"))?;
            let budget = Duration::from_millis(ms).min(protocol::ACTION_LIFETIME);
            forwarded[protocol::ACTION_DEADLINE] = now.saturating_add(budget.as_nanos() as u64).into();
        }
        if let Some(trace) = json
            .get(protocol::TRACE_CONTEXT)
            .and_then(|v| serde_json::from_value::<protocol::TraceContext>(v.clone()).ok())
            .filter(protocol::TraceContext::is_valid)
        {
            // Diagnostic IDs only, with no gateway task identity or arbitrary nested fields.
            forwarded[protocol::TRACE_CONTEXT] = json!({"traceId": trace.trace_id,
                "spanId": trace.span_id, "parentSpanId": trace.parent_span_id, "operationId": trace.operation_id});
        }
        Ok((request, forwarded))
    }

    async fn handle_with<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        request: Value,
        connect: impl Future<Output = std::io::Result<S>>,
    ) -> Response {
        let (request, forwarded) = match self.prepare(request) {
            Ok(request) => request,
            Err(response) => return response,
        };
        let exchange = async {
            // Admission must finish before the connection future is ever polled.
            let mut stream = BufReader::new(connect.await?);
            let mut line = forwarded.to_string();
            line.push('\n');
            stream.get_mut().write_all(line.as_bytes()).await?;
            let mut reply = String::new();
            stream.read_line(&mut reply).await?;
            protocol::ExecutionResponse::decode_daemon(&request, &reply).map_err(std::io::Error::other)
            // No half-close: dropping this future on CANCEL closes the entire connection.
        };
        exchange.await.unwrap_or_else(|e| Response::error(format!("Daemon call failed: {e}")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Empty,
    Device(ControlledDevice),
    Stopped,
}

impl Selection {
    // The daemon namespaces Android/Harmony IDs. Display metadata may change
    // during a lease and must not disconnect the selected physical device.
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Device(a), Self::Device(b)) => a.udid == b.udid,
            _ => self == other,
        }
    }
}

fn selection_from_snapshot(text: &str) -> Result<Selection> {
    #[derive(Deserialize)]
    struct Snapshot {
        device: Option<ControlledDevice>,
        transport: Option<protocol::TransportKind>,
    }
    let snapshot: Snapshot = serde_json::from_str(text)?;
    let Some(mut device) = snapshot.device.filter(|d| !d.udid.is_empty()) else {
        return Ok(Selection::Empty);
    };
    device.transport = snapshot.transport;
    Ok(Selection::Device(device))
}

async fn selected(socket: &Path) -> Result<Selection> {
    match protocol::call(socket, &Request::Daemon, Some(SNAPSHOT_TIMEOUT)).await? {
        Response::Text { text, .. } => selection_from_snapshot(&text),
        _ => bail!("The daemon refused its snapshot"),
    }
}

async fn initial_selection(socket: &Path) -> Result<Selection> {
    selected(socket).await.with_context(|| phone_use_l10n::trf!(
        "无法连接本地守护进程（{}）。请先运行 phone-use service start 或 phone-use daemon，并检查 --socket / --instance",
        "Cannot reach the local daemon at {}. Start it with phone-use service start or phone-use daemon, and check --socket / --instance",
        socket.display()
    ))
}

pub async fn run(socket: &Path, gateway: &str, origin: Option<&str>, allow_dev_tools: bool) -> Result<()> {
    let token = std::env::var("CONTROL_ACCESS_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .context("Set CONTROL_ACCESS_TOKEN to the gateway's access token")?;
    let node = Node::new_secure(gateway, &token, origin)?;
    let initial = initial_selection(socket).await?;
    follow(
        socket,
        &node,
        allow_dev_tools,
        initial,
        async {
            let _ = tokio::signal::ctrl_c().await;
        },
        POLL,
    )
    .await;
    Ok(())
}

async fn follow(
    socket: &Path,
    node: &Node,
    allow_dev_tools: bool,
    initial: Selection,
    stop: impl Future<Output = ()>,
    poll: Duration,
) {
    let (tx, mut rx) = watch::channel(initial);
    let observe = async {
        tokio::pin!(stop);
        loop {
            let selection = tokio::select! {
                _ = &mut stop => break,
                result = selected(socket) => result.unwrap_or(Selection::Empty),
            };
            tx.send_if_modified(|old| {
                // Retain the latest label for the next HELLO, but only wake the
                // serving loop (ending this session) for an identity change.
                let changed = !old.same_target(&selection);
                if let (Selection::Device(before), Selection::Device(after)) = (&*old, &selection)
                    && !changed
                    && before.transport != after.transport
                    && let Some(route) = after.transport
                {
                    eprintln!("phone-use node: route changed {}", route.describe(None));
                }
                *old = selection;
                changed
            });
            tokio::select! {
                _ = &mut stop => break,
                _ = tokio::time::sleep(poll) => {},
            }
        }
        tx.send_replace(Selection::Stopped);
    };
    let serve = async {
        let mut backoff = Duration::from_secs(1);
        loop {
            let selection = rx.borrow_and_update().clone();
            match selection {
                Selection::Stopped => break,
                Selection::Empty => {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
                Selection::Device(device) => {
                    if let Some(route) = device.transport {
                        eprintln!("phone-use node: bridging device {}", route.describe(None));
                    }
                    let mut backend = DaemonBackend { socket: socket.to_owned(), device, allow_dev_tools, task: None };
                    let started = tokio::time::Instant::now();
                    let result = node
                        .serve(&mut backend, async {
                            let _ = rx.changed().await;
                        })
                        .await;
                    drop(backend); // release a disconnected relay's lease before reconnect backoff
                    if result.is_ok() {
                        backoff = Duration::from_secs(1);
                        continue;
                    }
                    // Upstream errors may reflect credentials. Only a fixed diagnostic is logged.
                    eprintln!("phone-use node: gateway session disconnected; retrying");
                    if started.elapsed() >= MAX_BACKOFF {
                        backoff = Duration::from_secs(1);
                    }
                    tokio::select! {
                        _ = rx.changed() => { backoff = Duration::from_secs(1); },
                        _ = tokio::time::sleep(backoff) => { backoff = (backoff * 2).min(MAX_BACKOFF); },
                    }
                }
            }
        }
    };
    tokio::join!(observe, serve);
}

/// Keep the viewer's one local relay attached to the device selected by the daemon.
#[cfg(feature = "console")]
pub(crate) async fn follow_embedded(socket: &Path, gateway: &phone_use_gateway::Embedded) {
    let mut current = Selection::Empty;
    loop {
        let selection = selected(socket).await.unwrap_or(Selection::Empty);
        if let Selection::Device(device) = &selection {
            let mut backend =
                DaemonBackend { socket: socket.to_owned(), device: device.clone(), allow_dev_tools: false, task: None };
            match gateway.attach(backend.identity()).await {
                Ok(mut attachment) => {
                    let device_id = attachment.device_id().to_owned();
                    let stop = async {
                        loop {
                            tokio::time::sleep(POLL).await;
                            if !selected(socket).await.unwrap_or(Selection::Empty).same_target(&selection) {
                                break;
                            }
                        }
                    };
                    let _ = phone_use_relay::serve_in_process(
                        &mut backend,
                        &device_id,
                        attachment.to_gateway.clone(),
                        &mut attachment.from_gateway,
                        stop,
                    )
                    .await;
                    attachment.detach().await;
                }
                Err(_) => {
                    if !current.same_target(&selection) {
                        eprintln!("phone-use viewer: local console attachment unavailable; retrying");
                    }
                }
            }
        }
        current = selection;
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests;
